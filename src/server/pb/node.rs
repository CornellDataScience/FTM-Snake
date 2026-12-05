//! The one task that owns this server's match, like `lobby::run` does for
//! `--NONE`. It follows the same game rules, plus three primary/backup rules:
//!
//! - It serves players only while the latest view says `primary` and that
//!   view is less than [`LEASE`] old.
//! - As primary, every change is sent to the backup and acknowledged before
//!   players hear about it (see [`Node::publish`]).
//! - As backup, it stores the newest snapshot and, when promoted, restores it.
use std::time::Duration;

use rand::{RngCore, SeedableRng, rngs::StdRng};
use tokio::{
    sync::{mpsc, oneshot, watch},
    time::{Instant, MissedTickBehavior, interval},
};

use crate::{
    config::GameConfig,
    game::Status,
    handoff::{Handoff, HandoffPlayer},
    player::Direction,
    protocol::{GameState, LobbyPlayer, ServerMessage, SnakeState},
    round::Round,
    view::Role,
};

use super::replica::{ReplicaMessage, Replicator};

const MAX_NAME_LENGTH: usize = 20;
/// Same speed as `--NONE`: one cell every 100 ms.
const TICK: Duration = Duration::from_millis(100);
/// Stop serving when the view server has not answered for this long. The view
/// server promotes the backup after 500 ms, so the old primary is already quiet.
pub(super) const LEASE: Duration = Duration::from_millis(300);
/// How often the lease and the rejoin grace period are checked.
const CHECK_EVERY: Duration = Duration::from_millis(25);
/// After a takeover, lobby players get this long to rejoin before they are dropped.
const REJOIN_GRACE: Duration = Duration::from_secs(3);

pub(super) type Outbox = mpsc::Sender<ServerMessage>;
type JoinReply = oneshot::Sender<Result<String, String>>;

/// The latest `view` reply from the view server.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub(super) struct CurrentView {
    pub viewnum: u64,
    pub role: Role,
    pub primary: crate::view::Member,
    pub backup: Option<crate::view::Member>,
}

/// Everything the other tasks can tell the node.
pub(super) enum Event {
    /// `player_id` set means "reattach me": the browser is rejoining after a takeover.
    Join {
        name: String,
        player_id: Option<String>,
        conn: u64,
        outbox: Outbox,
        reply: JoinReply,
    },
    Direction {
        player_id: String,
        direction: Direction,
    },
    SetReady {
        player_id: String,
        ready: bool,
    },
    /// `conn` says which socket left, so an old socket cannot drop a rejoined player.
    Leave {
        player_id: String,
        conn: u64,
    },
    Disconnected {
        player_id: String,
        conn: u64,
    },
    /// From the primary, over the `/pb` route.
    Snapshot {
        handoff: Handoff,
        reply: oneshot::Sender<ReplicaMessage>,
    },
    /// From the ping task. `at` is when the reply arrived.
    View {
        view: CurrentView,
        at: Instant,
    },
}

struct Player {
    id: String,
    name: String,
    ready: bool,
    disconnected: bool,
    /// The socket this player is on now, if any. Never part of the snapshot.
    conn: Option<(u64, Outbox)>,
}

/// Something to do once the backup has the new state.
enum Outgoing {
    Message(Outbox, ServerMessage),
    Reply(JoinReply, Result<String, String>),
}

pub(super) async fn run(
    mut events: mpsc::Receiver<Event>,
    config: GameConfig,
    serving: watch::Sender<bool>,
) {
    let mut node = Node::new(config, serving, Replicator::new());
    let mut ticker = interval(TICK);
    // Skip missed deadlines instead of racing through a backlog of moves.
    ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut checks = interval(CHECK_EVERY);

    loop {
        let was_playing = node.playing();
        tokio::select! {
            event = events.recv() => match event {
                Some(event) => node.handle(event),
                None => break,
            },
            _ = ticker.tick(), if was_playing => node.tick(),
            _ = checks.tick() => node.check(Instant::now()),
        }
        if !was_playing && node.playing() {
            ticker.reset();
        }
        node.publish().await;
    }
}

pub(super) struct Node {
    config: GameConfig,
    view: Option<CurrentView>,
    view_at: Option<Instant>,
    serving: bool,
    /// Tells every player connection whether to stay open.
    serving_signal: watch::Sender<bool>,

    // The match. Everything here except outboxes and `rng` is in a snapshot.
    players: Vec<Player>,
    next_id: u64,
    round: Option<Round>,
    rng: StdRng,
    seq: u64,
    rejoin_deadline: Option<Instant>,

    /// Backup side: the newest snapshot from the primary.
    stored: Option<Handoff>,
    /// Primary side: the link to the backup.
    replicator: Replicator,
    /// Set by any change the backup has not seen yet.
    dirty: bool,
    /// Held back until the backup acknowledges the change that caused them.
    outgoing: Vec<Outgoing>,
}

impl Node {
    pub(super) fn new(
        config: GameConfig,
        serving_signal: watch::Sender<bool>,
        replicator: Replicator,
    ) -> Self {
        Self {
            config,
            view: None,
            view_at: None,
            serving: false,
            serving_signal,
            players: Vec::new(),
            next_id: 1,
            round: None,
            rng: StdRng::from_entropy(),
            seq: 0,
            rejoin_deadline: None,
            stored: None,
            replicator,
            dirty: false,
            outgoing: Vec::new(),
        }
    }

    fn playing(&self) -> bool {
        self.serving && self.round.is_some()
    }

    pub(super) fn handle(&mut self, event: Event) {
        match event {
            Event::View { view, at } => self.on_view(view, at),
            Event::Snapshot { handoff, reply } => {
                let _ = reply.send(self.on_snapshot(handoff));
            }
            Event::Join { reply, .. } if !self.serving => {
                let _ = reply.send(Err("This server is not the primary right now".into()));
            }
            // Only the primary plays. A backup has no players to move.
            _ if !self.serving => {}
            Event::Join {
                name,
                player_id,
                conn,
                outbox,
                reply,
            } => self.join(name, player_id, (conn, outbox), reply),
            Event::Direction {
                player_id,
                direction,
            } => {
                // Not replicated by itself: the next tick carries the pending
                // turn, and a rejoining browser sends its last direction again.
                if let Some(round) = &mut self.round {
                    round.set_direction(&player_id, direction);
                }
            }
            Event::SetReady { player_id, ready } => {
                if self.round.is_some() {
                    return;
                }
                if let Some(player) = self.player_mut(&player_id) {
                    player.ready = ready;
                }
                self.changed_lobby();
                self.start_if_ready();
            }
            Event::Leave { player_id, conn } | Event::Disconnected { player_id, conn } => {
                let on_this_socket = self
                    .player_mut(&player_id)
                    .is_some_and(|p| p.conn.as_ref().is_some_and(|(c, _)| *c == conn));
                if !on_this_socket {
                    return;
                }
                if self.round.is_some() {
                    // Their snake keeps its last direction until it crashes.
                    if let Some(player) = self.player_mut(&player_id) {
                        player.disconnected = true;
                        player.conn = None;
                    }
                } else {
                    self.players.retain(|p| p.id != player_id);
                }
                self.changed_lobby();
                self.start_if_ready();
            }
        }
    }

    fn join(
        &mut self,
        name: String,
        player_id: Option<String>,
        conn: (u64, Outbox),
        reply: JoinReply,
    ) {
        // Rejoin: same roster entry, so `next_id` does not move.
        if let Some(id) = player_id
            && let Some(player) = self.player_mut(&id)
        {
            player.disconnected = false;
            player.conn = Some(conn.clone());
            self.outgoing.push(Outgoing::Message(
                conn.1.clone(),
                ServerMessage::Welcome {
                    player_id: id.clone(),
                },
            ));
            self.changed_lobby();
            if let Some(round) = &self.round {
                let state = game_state(round, &self.players);
                self.outgoing
                    .push(Outgoing::Message(conn.1, ServerMessage::State { state }));
            }
            self.outgoing.push(Outgoing::Reply(reply, Ok(id)));
            return;
        }

        // An unknown id (for example, dropped after the grace period) joins as new.
        let name = name.trim().to_string();
        if let Err(reason) = self.check_join(&name) {
            self.outgoing.push(Outgoing::Reply(reply, Err(reason)));
            return;
        }
        let id = self.next_id.to_string();
        self.next_id += 1;
        // Welcome first, so the client knows its ID before anything else.
        self.outgoing.push(Outgoing::Message(
            conn.1.clone(),
            ServerMessage::Welcome {
                player_id: id.clone(),
            },
        ));
        self.players.push(Player {
            id: id.clone(),
            name,
            ready: false,
            disconnected: false,
            conn: Some(conn),
        });
        self.changed_lobby();
        self.outgoing.push(Outgoing::Reply(reply, Ok(id)));
    }

    /// Move every snake once.
    pub(super) fn tick(&mut self) {
        let Some(round) = &mut self.round else { return };
        let status = round.tick();
        let state = game_state(round, &self.players);
        self.dirty = true;
        if status == Status::Running {
            self.broadcast(ServerMessage::State { state });
            return;
        }
        let winner_id = round.winner().map(str::to_string);
        self.broadcast(ServerMessage::GameOver { winner_id, state });
        self.round = None;
        self.players.retain(|p| !p.disconnected);
        for player in &mut self.players {
            player.ready = false;
        }
        self.changed_lobby();
    }

    /// Lease and rejoin-grace timers.
    pub(super) fn check(&mut self, now: Instant) {
        if !self.serving {
            return;
        }
        if self.view_at.is_none_or(|at| now.duration_since(at) > LEASE) {
            self.stop_serving("no view from the view server for 300 ms");
            return;
        }
        if self.rejoin_deadline.is_some_and(|deadline| now >= deadline) {
            self.rejoin_deadline = None;
            // During a round they stay listed, as in `--NONE`, until it ends.
            if self.round.is_none() && self.players.iter().any(|p| p.disconnected) {
                self.players.retain(|p| !p.disconnected);
                self.changed_lobby();
                self.start_if_ready();
            }
        }
    }

    fn on_view(&mut self, view: CurrentView, at: Instant) {
        let was_backup = self.view.as_ref().is_some_and(|v| v.role == Role::Backup);
        self.view_at = Some(at);
        if view.role == Role::Backup {
            if self.serving {
                self.stop_serving("the view server says this server is now the backup");
            }
            if !was_backup {
                // The primary's state wins. Start empty and wait for its snapshot.
                self.forget_match();
                println!("view {}: backup of {}", view.viewnum, view.primary.id);
            }
        }
        let backup_url = match view.role {
            Role::Primary => view.backup.as_ref().map(|m| m.url.as_str()),
            Role::Backup => None,
        };
        if self.replicator.set_backup(backup_url) {
            // A new backup gets the whole match before the next step.
            self.dirty = true;
        }
        let promoted = view.role == Role::Primary && !self.serving;
        self.view = Some(view);
        if promoted {
            self.start_serving(at);
        }
    }

    /// Backup side. Keeps the snapshot only for the current view and a newer `seq`.
    pub(super) fn on_snapshot(&mut self, handoff: Handoff) -> ReplicaMessage {
        let current = self
            .view
            .as_ref()
            .filter(|v| v.role == Role::Backup && !self.serving)
            .map(|v| v.viewnum);
        let stored_seq = self
            .stored
            .as_ref()
            .filter(|s| s.viewnum == handoff.viewnum)
            .map(|s| s.seq);
        if current != Some(handoff.viewnum) || stored_seq.is_some_and(|seq| handoff.seq < seq) {
            return ReplicaMessage::Ignored {
                viewnum: current.unwrap_or(0),
                seq: stored_seq.unwrap_or(0),
            };
        }
        let ack = ReplicaMessage::Ack {
            viewnum: handoff.viewnum,
            seq: handoff.seq,
        };
        // An equal `seq` is a resend after a lost ack: acknowledge it again.
        if stored_seq != Some(handoff.seq) {
            self.stored = Some(handoff);
        }
        ack
    }

    fn start_serving(&mut self, now: Instant) {
        if let Some(handoff) = self.stored.take() {
            let restored = handoff.restore();
            self.seq = restored.seq;
            self.next_id = restored.next_id;
            self.round = restored.round;
            self.players = restored
                .players
                .into_iter()
                .map(|p| Player {
                    id: p.id,
                    name: p.name,
                    ready: p.ready,
                    // Nobody has a socket here yet. Rejoining clears this.
                    disconnected: true,
                    conn: None,
                })
                .collect();
            println!(
                "took over: restored snapshot {} from view {}",
                handoff.seq, handoff.viewnum
            );
        }
        if !self.players.is_empty() {
            self.rejoin_deadline = Some(now + REJOIN_GRACE);
        }
        self.serving = true;
        self.serving_signal.send_replace(true);
        self.dirty = true;
        let viewnum = self.view.as_ref().map_or(0, |v| v.viewnum);
        println!("view {viewnum}: primary, serving players");
    }

    fn stop_serving(&mut self, why: &str) {
        self.serving = false;
        self.serving_signal.send_replace(false);
        // Their sockets are closing. Rejoining reattaches them by id.
        for player in &mut self.players {
            player.disconnected = true;
            player.conn = None;
        }
        self.outgoing.clear();
        println!("stopped serving: {why}");
    }

    fn forget_match(&mut self) {
        self.players.clear();
        self.round = None;
        self.next_id = 1;
        self.rejoin_deadline = None;
        self.stored = None;
        self.dirty = false;
    }

    /// Sends the new state to the backup and waits for the ack, then lets
    /// players see it. With no backup, or a backup that does not answer in
    /// time, players see it right away and the backup is retried later.
    pub(super) async fn publish(&mut self) {
        if self.dirty && self.serving {
            self.dirty = false;
            self.seq += 1;
            let handoff = self.capture();
            self.replicator.replicate(&handoff).await;
        }
        for outgoing in self.outgoing.drain(..) {
            match outgoing {
                // A client that falls behind loses messages instead of stalling the game.
                Outgoing::Message(outbox, message) => {
                    let _ = outbox.try_send(message);
                }
                Outgoing::Reply(reply, result) => {
                    let _ = reply.send(result);
                }
            }
        }
    }

    pub(super) fn capture(&self) -> Handoff {
        let roster: Vec<_> = self
            .players
            .iter()
            .map(|p| HandoffPlayer {
                id: p.id.clone(),
                name: p.name.clone(),
                ready: p.ready,
                disconnected: p.disconnected,
            })
            .collect();
        let viewnum = self.view.as_ref().map_or(0, |v| v.viewnum);
        Handoff::capture(
            viewnum,
            self.seq,
            self.next_id,
            &roster,
            self.round.as_ref(),
        )
    }

    /// Starts once at least two players have joined and everyone is ready.
    fn start_if_ready(&mut self) {
        if self.round.is_some() || self.players.len() < 2 || !self.players.iter().all(|p| p.ready) {
            return;
        }
        let owners = self.players.iter().map(|p| p.id.clone()).collect();
        let seed = self.rng.next_u64();
        let round = match Round::new(self.config, owners, seed) {
            Ok(round) => round,
            Err(message) => {
                self.broadcast(ServerMessage::Error { message });
                return;
            }
        };
        let round = self.round.insert(round);
        // Show the starting board before the first move.
        let state = game_state(round, &self.players);
        self.dirty = true;
        self.broadcast(ServerMessage::State { state });
    }

    fn player_mut(&mut self, player_id: &str) -> Option<&mut Player> {
        self.players.iter_mut().find(|p| p.id == player_id)
    }

    /// Same rules as `--NONE`.
    fn check_join(&self, name: &str) -> Result<(), String> {
        if self.round.is_some() {
            return Err("A game is in progress, try again when it ends".into());
        }
        if name.is_empty() {
            return Err("Enter a name to join".into());
        }
        if name.chars().count() > MAX_NAME_LENGTH {
            return Err(format!("Names can be at most {MAX_NAME_LENGTH} characters"));
        }
        if self.players.iter().any(|p| p.name == name) {
            return Err(format!("{name} is already taken"));
        }
        if self.players.len() >= self.config.player_capacity() {
            return Err(format!(
                "This board has room for {} players; use a larger board for more",
                self.config.player_capacity()
            ));
        }
        Ok(())
    }

    fn changed_lobby(&mut self) {
        self.dirty = true;
        let players = self
            .players
            .iter()
            .map(|p| LobbyPlayer {
                id: p.id.clone(),
                name: p.name.clone(),
                ready: p.ready,
                disconnected: p.disconnected,
            })
            .collect();
        self.broadcast(ServerMessage::Lobby { players });
    }

    fn broadcast(&mut self, message: ServerMessage) {
        for (_, outbox) in self.players.iter().filter_map(|p| p.conn.as_ref()) {
            self.outgoing
                .push(Outgoing::Message(outbox.clone(), message.clone()));
        }
    }

    #[cfg(test)]
    pub(super) fn next_id(&self) -> u64 {
        self.next_id
    }

    #[cfg(test)]
    pub(super) fn stored(&self) -> Option<&Handoff> {
        self.stored.as_ref()
    }

    #[cfg(test)]
    pub(super) fn is_serving(&self) -> bool {
        self.serving
    }

    #[cfg(test)]
    pub(super) fn round(&self) -> Option<&Round> {
        self.round.as_ref()
    }
}

/// The browser's view of a round; the same as `--NONE` sends.
fn game_state(round: &Round, players: &[Player]) -> GameState {
    let game = round.game();
    let board = game.board();
    let snakes = game.snakes().iter().zip(round.owners());
    GameState {
        width: board.width,
        height: board.height,
        snakes: snakes
            .map(|(snake, id)| {
                let player = players.iter().find(|p| p.id == *id);
                SnakeState {
                    id: id.clone(),
                    name: player.map(|p| p.name.clone()).unwrap_or_default(),
                    segments: snake.segments().collect(),
                    alive: snake.is_alive(),
                    score: snake.length() as u32,
                    disconnected: player.is_none_or(|p| p.disconnected),
                }
            })
            .collect(),
        apples: game.apples().to_vec(),
    }
}

//! The game task: owns every connected player and the running round, and is
//! the only code that changes shared state. Connections talk to it by sending
//! `Event`s. `Mode` chooses whether a round runs directly (--NONE) or through
//! a simulated Paxos cluster (--PAXOS); the lobby itself is the same.

use std::collections::HashSet;

use rand::{RngCore, SeedableRng, rngs::StdRng, seq::SliceRandom};
use tokio::{
    sync::{mpsc, oneshot},
    time::{Instant, MissedTickBehavior, interval_at},
};

use crate::{
    config::GameConfig,
    game::Status,
    player::Direction,
    protocol::{LobbyPlayer, QuorumLoss, ServerMessage},
};

mod cluster_log;
mod engine;
mod snapshot;
use engine::Engine;
pub use engine::{DEFAULT_CLUSTER_EVERY, DEFAULT_SABOTEUR_PERCENT, Mode, Saboteurs};
use snapshot::snapshot;

const MAX_NAME_LENGTH: usize = 20;
/// A turn may be aimed at most this many ticks ahead; further out is ignored.
const MAX_HOLD_TICKS: u64 = 12;
const MAX_HELD_INPUTS: usize = 64;

/// A turn waiting for its tick.
struct HeldInput {
    tick: u64,
    player_id: String,
    direction: Direction,
    sequence: Option<u64>,
}

/// Messages waiting to be written to one client's socket.
pub type Outbox = mpsc::Sender<ServerMessage>;

/// Everything a connection can tell the game task.
pub enum Event {
    /// Replies with the new player's ID, or a reason the join was refused.
    Join {
        name: String,
        outbox: Outbox,
        reply: oneshot::Sender<Result<String, String>>,
    },
    Direction {
        player_id: String,
        direction: Direction,
        /// The browser's request number; used for --PAXOS receipts.
        sequence: Option<u64>,
        /// Hold the turn until this game tick (see `ClientMessage::Direction`).
        tick: Option<u64>,
    },
    DestroyNode {
        player_id: String,
        node_id: u64,
    },
    SetReady {
        player_id: String,
        ready: bool,
    },
    /// The player sent `leave`.
    Leave {
        player_id: String,
    },
    /// The socket closed or failed, or heartbeats stopped, without a `leave`.
    Disconnected {
        player_id: String,
    },
}

/// One joined player, as the game task sees them.
struct Player {
    id: String,
    name: String,
    ready: bool,
    /// Lost during a game; the player stays listed until the game ends.
    disconnected: bool,
    outbox: Outbox,
}

impl Player {
    fn lobby_entry(&self) -> LobbyPlayer {
        LobbyPlayer {
            id: self.id.clone(),
            name: self.name.clone(),
            ready: self.ready,
            disconnected: self.disconnected,
        }
    }

    /// Queues a message without waiting: a client that falls behind loses
    /// messages instead of stalling the game.
    fn notify(&self, message: ServerMessage) {
        let _ = self.outbox.try_send(message);
    }
}

/// Runs until every connection's sender is dropped.
pub async fn run(mut events: mpsc::Receiver<Event>, config: GameConfig, mode: Mode) {
    let mut lobby = Lobby::new(config, mode, StdRng::from_entropy());
    let mut ticker = tick_clock(mode);

    loop {
        tokio::select! {
            event = events.recv() => match event {
                Some(event) => {
                    let was_waiting = lobby.round.is_none();
                    lobby.handle(event);
                    if was_waiting && lobby.round.is_some() { ticker.reset(); }
                },
                None => break,
            },
            _ = ticker.tick(), if lobby.round.is_some() => lobby.tick(),
        }
    }
}

/// The first tick comes one period after a round starts, after its initial board.
fn tick_clock(mode: Mode) -> tokio::time::Interval {
    let period = Engine::period(mode);
    let mut ticker = interval_at(Instant::now() + period, period);
    // Skip missed deadlines instead of racing through a backlog of moves.
    ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
    ticker
}

struct Lobby {
    config: GameConfig,
    mode: Mode,
    players: Vec<Player>,
    next_id: u64,
    /// `None` while players wait in the lobby.
    round: Option<Engine>,
    /// Players allowed to destroy computers this round (--PAXOS only):
    /// ceil(25% of the round's players) by default.
    saboteurs: HashSet<String>,
    /// Turns aimed at a future tick, waiting for the tick before it.
    held: Vec<HeldInput>,
    /// Clock periods left before the round's first move. While above zero,
    /// everyone sees the starting board and the engine does not advance.
    countdown: u32,
    rng: StdRng,
}

impl Lobby {
    fn new(config: GameConfig, mode: Mode, rng: StdRng) -> Self {
        Self {
            config,
            mode,
            players: Vec::new(),
            next_id: 1,
            round: None,
            saboteurs: HashSet::new(),
            held: Vec::new(),
            countdown: 0,
            rng,
        }
    }

    fn handle(&mut self, event: Event) {
        match event {
            Event::Join {
                name,
                outbox,
                reply,
            } => {
                let name = name.trim().to_string();
                if let Err(reason) = self.check_join(&name) {
                    let _ = reply.send(Err(reason));
                    return;
                }
                let id = self.next_id.to_string();
                self.next_id += 1;
                let player = Player {
                    id: id.clone(),
                    name,
                    ready: false,
                    disconnected: false,
                    outbox,
                };
                // Welcome first, so the client knows its ID before anything else.
                player.notify(ServerMessage::Welcome {
                    player_id: id.clone(),
                });
                self.players.push(player);
                self.broadcast_lobby();
                let _ = reply.send(Ok(id));
            }
            Event::Direction {
                player_id,
                direction,
                sequence,
                tick,
            } => {
                let Some(round) = &mut self.round else { return };
                let played = round.game().ticks();
                match tick {
                    // Aimed at a later tick than the next one: wait for it, so
                    // two turns for consecutive ticks do not collide.
                    Some(tick) if tick > played + 1 => {
                        if tick <= played + MAX_HOLD_TICKS && self.held.len() < MAX_HELD_INPUTS {
                            self.held.push(HeldInput {
                                tick,
                                player_id,
                                direction,
                                sequence,
                            });
                        }
                    }
                    _ => round.direction(&player_id, direction, sequence),
                }
            }
            Event::DestroyNode { player_id, node_id } => self.destroy(&player_id, node_id),
            Event::SetReady { player_id, ready } => {
                if self.round.is_some() {
                    return;
                }
                if let Some(player) = self.player_mut(&player_id) {
                    player.ready = ready;
                }
                self.broadcast_lobby();
                self.start_if_ready();
            }
            Event::Leave { player_id } | Event::Disconnected { player_id } => {
                if self.round.is_some() {
                    // Their snake keeps its last direction until it crashes.
                    if let Some(player) = self.player_mut(&player_id) {
                        player.disconnected = true;
                    }
                } else {
                    self.players.retain(|p| p.id != player_id);
                }
                self.broadcast_lobby();
                self.start_if_ready();
            }
        }
    }

    /// Advance the round's engine once. In --NONE that moves every snake; in
    /// --PAXOS it advances the cluster, which moves snakes when a tick executes.
    fn tick(&mut self) {
        if self.round.is_none() {
            return;
        }
        if self.countdown > 0 {
            self.count_down();
            return;
        }
        let Some(round) = &mut self.round else { return };
        let advance = round.advance();
        self.release_held();
        for (player_id, message) in advance.private {
            if let Some(player) = self.players.iter().find(|p| p.id == player_id) {
                player.notify(message);
            }
        }
        if let Some(cluster) = advance.cluster {
            self.broadcast(ServerMessage::Cluster { cluster });
        }
        let round = self.round.as_ref().expect("checked above");
        let state = snapshot(round.game(), round.owners(), &self.players);
        if let Some(loss) = advance.abort {
            let message = format!(
                "Too many computers went down: only {} of {} are left, and Paxos needs {} to agree on a move",
                loss.alive, loss.total, loss.majority
            );
            self.broadcast(ServerMessage::Notice { message });
            self.end_round(None, state, Some(loss));
            return;
        }
        if !advance.moved {
            return;
        }
        if round.game().status() == Status::Running {
            self.broadcast(ServerMessage::State { state });
            return;
        }
        let winner_id = round.winner().map(str::to_string);
        self.end_round(winner_id, state, None);
    }

    /// Hands over every held turn whose tick is now the next one.
    fn release_held(&mut self) {
        let Some(round) = &mut self.round else { return };
        let next = round.game().ticks() + 1;
        let mut waiting = Vec::new();
        for input in std::mem::take(&mut self.held) {
            if input.tick <= next {
                round.direction(&input.player_id, input.direction, input.sequence);
            } else {
                waiting.push(input);
            }
        }
        self.held = waiting;
    }

    /// One clock period of the pre-round countdown. Announces each new whole
    /// second, then "go" (`0`) on the period before the first move.
    fn count_down(&mut self) {
        let before = self.countdown_seconds();
        self.countdown -= 1;
        let after = self.countdown_seconds();
        if after != before {
            self.broadcast(ServerMessage::Countdown { seconds: after });
        }
    }

    /// Whole seconds left in the countdown, rounded up.
    fn countdown_seconds(&self) -> u32 {
        let period = Engine::period(self.mode);
        let left = period * self.countdown;
        left.as_millis().div_ceil(1000) as u32
    }

    fn end_round(
        &mut self,
        winner_id: Option<String>,
        state: crate::protocol::GameState,
        quorum_lost: Option<QuorumLoss>,
    ) {
        if let Some(cluster) = self.round.as_mut().and_then(Engine::cluster_view) {
            self.broadcast(ServerMessage::Cluster { cluster });
        }
        self.broadcast(ServerMessage::GameOver {
            winner_id,
            state,
            quorum_lost,
        });
        self.round = None;
        self.countdown = 0;
        self.held.clear();
        self.saboteurs.clear();
        self.players.retain(|p| !p.disconnected);
        for player in &mut self.players {
            player.ready = false;
        }
        self.broadcast_lobby();
    }

    /// A saboteur crash-stops one simulated computer.
    fn destroy(&mut self, player_id: &str, node_id: u64) {
        let Some(player) = self.players.iter().find(|p| p.id == player_id) else {
            return;
        };
        let refuse = |message: &str| {
            player.notify(ServerMessage::Notice {
                message: message.into(),
            })
        };
        let Some(round) = &mut self.round else {
            return refuse("Computers can only be destroyed during a round");
        };
        if !self.saboteurs.contains(player_id) {
            return refuse("Only this round's saboteurs can destroy computers");
        }
        if self.countdown > 0 {
            return refuse("Wait for the countdown to finish before destroying computers");
        }
        match round.destroy(node_id) {
            Ok(cluster) => {
                let message = format!("{} destroyed computer {node_id}", player.name);
                self.broadcast(ServerMessage::Notice { message });
                if !cluster.has_quorum {
                    let alive = cluster.nodes.len()
                        - cluster
                            .nodes
                            .iter()
                            .filter(|n| n.role == crate::protocol::NodeRole::Crashed)
                            .count();
                    let message = format!(
                        "Too many computers are down: {alive} of {} left, Paxos needs {}. The game is frozen.",
                        cluster.nodes.len(),
                        cluster.majority
                    );
                    self.broadcast(ServerMessage::Notice { message });
                }
                self.broadcast(ServerMessage::Cluster { cluster });
            }
            Err(message) => refuse(&message),
        }
    }

    /// Starts once at least two players have joined and everyone is ready.
    fn start_if_ready(&mut self) {
        if self.round.is_some() || self.players.len() < 2 || !self.players.iter().all(|p| p.ready) {
            return;
        }
        let owners = self.players.iter().map(|p| p.id.clone()).collect();
        let seed = self.rng.next_u64();
        let round = match Engine::start(self.mode, self.config, owners, seed) {
            Ok(round) => round,
            Err(message) => {
                self.broadcast(ServerMessage::Error { message });
                return;
            }
        };
        let round = self.round.insert(round);
        let period = Engine::period(self.mode);
        self.countdown = (Engine::countdown(self.mode).as_nanos() / period.as_nanos()) as u32;
        // Show the starting board before the first move.
        let state = snapshot(round.game(), round.owners(), &self.players);
        let cluster = round.cluster_view();
        self.broadcast(ServerMessage::State { state });
        if let Mode::Paxos { saboteurs, .. } = self.mode {
            let count = saboteurs.count(self.players.len());
            self.saboteurs = self
                .players
                .choose_multiple(&mut self.rng, count)
                .map(|p| p.id.clone())
                .collect();
            for player in &self.players {
                player.notify(ServerMessage::Role {
                    saboteur: self.saboteurs.contains(&player.id),
                });
            }
        }
        if let Some(cluster) = cluster {
            self.broadcast(ServerMessage::Cluster { cluster });
        }
        if self.countdown > 0 {
            self.broadcast(ServerMessage::Countdown {
                seconds: self.countdown_seconds(),
            });
        }
    }

    fn player_mut(&mut self, player_id: &str) -> Option<&mut Player> {
        self.players.iter_mut().find(|p| p.id == player_id)
    }

    /// Why a player with this name cannot join right now, if any reason applies.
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

    fn broadcast_lobby(&self) {
        self.broadcast(ServerMessage::Lobby {
            players: self.players.iter().map(Player::lobby_entry).collect(),
        });
    }

    fn broadcast(&self, message: ServerMessage) {
        for player in &self.players {
            player.notify(message.clone());
        }
    }
}

#[cfg(test)]
mod tests;

//! Messages exchanged with the web client; must match web/src/protocol.ts.
use serde::{Deserialize, Serialize};

use crate::{Point, consensus::types::Ballot, player::Direction};

/// Browser → server.
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientMessage {
    Join {
        name: String,
    }, // "join"
    Direction {
        direction: Direction,
        /// Reserved for replicated-mode retries; NONE ignores it.
        #[serde(default)]
        sequence: Option<u64>,
        /// The game tick this turn is meant for (the state numbered `tick` is
        /// the first to show it). Earlier arrivals wait for it; late ones apply
        /// on the next tick. Omitted: apply on the next tick.
        #[serde(default)]
        tick: Option<u64>,
    }, // "direction"
    SetReady {
        ready: bool,
    }, // "set_ready"
    /// `--PAXOS` saboteurs only: crash-stop one simulated computer.
    DestroyNode {
        node_id: u64,
    }, // "destroy_node"
    Leave, // "leave"
    /// Sent every 100 ms. `t` (the browser's clock, any unit) is echoed back
    /// in a `pong` so the browser can measure its round trip.
    Heartbeat {
        #[serde(default)]
        t: Option<f64>,
    }, // "heartbeat"
}

/// Server → browser.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMessage {
    /// Reserved for replicated modes, after a chosen batch has been applied.
    /// The standalone server does not emit consensus receipts.
    InputApplied {
        sequence: u64,
        tick: u64,
        duplicate: bool,
    },
    Welcome {
        player_id: String,
    }, // "welcome"
    /// Reply to a heartbeat that carried `t`.
    Pong {
        t: f64,
    }, // "pong"
    State {
        state: GameState,
    }, // "state"
    Lobby {
        players: Vec<LobbyPlayer>,
    }, // "lobby"
    /// `winner_id` is `None` (JSON `null`) for a draw or a stopped round.
    GameOver {
        winner_id: Option<String>,
        state: GameState,
        /// `--PAXOS` only: set when the round stopped because too many
        /// computers were destroyed, rather than because snakes crashed.
        #[serde(skip_serializing_if = "Option::is_none")]
        quorum_lost: Option<QuorumLoss>,
    }, // "game_over"
    Error {
        message: String,
    }, // "error"
    /// `--PAXOS` only: every computer's state and recent peer traffic.
    Cluster {
        cluster: ClusterState,
    }, // "cluster"
    /// `--PAXOS` only, sent at round start: may this player destroy computers?
    Role {
        saboteur: bool,
    }, // "role"
    /// Informational event for the activity feed; does not interrupt play.
    Notice {
        message: String,
    }, // "notice"
    /// `--PAXOS` only: whole seconds until snakes start moving, sent at
    /// round start and once a second after; `0` means "go".
    Countdown {
        seconds: u32,
    }, // "countdown"
}

/// Why a `--PAXOS` round stopped early: fewer computers are alive than a
/// majority needs, so no move can be decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct QuorumLoss {
    pub alive: usize,
    pub total: usize,
    /// Computers needed to agree on a move.
    pub majority: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct GameState {
    /// Ticks played; 0 is the starting board.
    pub tick: u64,
    pub width: i16,
    pub height: i16,
    pub snakes: Vec<SnakeState>,
    pub apples: Vec<Point>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SnakeState {
    pub id: String,
    pub name: String,
    /// Head first, then body, then tail.
    pub segments: Vec<Point>,
    pub alive: bool,
    pub score: u32,
    /// Network disconnect; independent of in-game `alive`.
    pub disconnected: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct LobbyPlayer {
    pub id: String,
    pub name: String,
    pub ready: bool,
    /// Network disconnect; player stays in the list when true.
    pub disconnected: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ClusterState {
    /// Simulated milliseconds since the round started.
    pub time_ms: u64,
    pub majority: usize,
    /// Enough computers are alive to make progress.
    pub has_quorum: bool,
    /// Without a majority: milliseconds until the round is stopped.
    pub stop_in_ms: Option<u64>,
    /// The computer whose replica the board shows.
    pub view_node: u64,
    /// Slot number of every node's `log[0]`.
    pub log_start: u64,
    pub nodes: Vec<NodeState>,
    /// Peer messages sent since the previous update, one per (from, to, kind).
    pub traffic: Vec<Traffic>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeRole {
    Leader,
    /// Won phase 1; re-proposing earlier slots before accepting new ticks.
    Recovering,
    /// Running phase 1 (sent P1a, collecting P1b).
    Candidate,
    Follower,
    Crashed,
}

#[derive(Debug, Clone, Serialize)]
pub struct NodeState {
    pub id: u64,
    pub role: NodeRole,
    /// The acceptor's adopted ballot.
    pub ballot: Option<Ballot>,
    /// The node this one believes is leading.
    pub leader: Option<u64>,
    pub executed_through: Option<u64>,
    pub next_tick: u64,
    /// Accepted p-values held by this acceptor.
    pub accepted: usize,
    /// Quorum progress of the current scout or commander.
    pub votes: Option<Votes>,
    pub log: Vec<SlotState>,
    /// Peer messages sent and received (self-messages excluded from `sent`).
    pub sent: u64,
    pub received: u64,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Votes {
    /// 1 counts P1b replies, 2 counts P2b replies for `slot`.
    pub phase: u8,
    pub slot: Option<u64>,
    pub have: usize,
    pub need: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SlotStatus {
    Empty,
    Accepted,
    Decided,
    Executed,
}

#[derive(Debug, Clone, Serialize)]
pub struct SlotState {
    pub status: SlotStatus,
    /// Left out when false: most slots are not no-ops.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub noop: bool,
    /// Ballot counter of the accepted p-value, if any.
    pub ballot: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Traffic {
    pub from: u64,
    pub to: u64,
    pub kind: &'static str,
}

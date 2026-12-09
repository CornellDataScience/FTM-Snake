//! Messages exchanged with the game server.
//!
//! Mirrored by `src/protocol.rs`; change both files together. The Rust side
//! matches these shapes with `#[serde(tag = "type", rename_all = "snake_case")]`
//! on the message enums and `#[serde(rename_all = "lowercase")]` on
//! `Direction`. `Point` is an `(i16, i16)` tuple, which serde writes as `[x, y]`.

export type Point = [x: number, y: number];

export type Direction = "up" | "down" | "left" | "right";

export interface SnakeState {
  id: string;
  name: string;
  /** Head first, then body, then tail. */
  segments: Point[];
  alive: boolean;
  score: number;
  /** Network disconnect; independent of in-game `alive`. */
  disconnected: boolean;
}

export interface GameState {
  /** Ticks played; 0 is the starting board. */
  tick: number;
  width: number;
  height: number;
  snakes: SnakeState[];
  apples: Point[];
}

export interface LobbyPlayer {
  id: string;
  name: string;
  ready: boolean;
  /** Network disconnect; player stays in the list when true. */
  disconnected: boolean;
}

export interface Ballot {
  counter: number;
  node_id: number;
}

/** Leader: active; recovering: won phase 1, re-proposing old slots; candidate: running phase 1. */
export type NodeRole = "leader" | "recovering" | "candidate" | "follower" | "crashed";

export type SlotStatus = "empty" | "accepted" | "decided" | "executed";

export interface SlotState {
  status: SlotStatus;
  /** Absent (false) for ordinary slots. */
  noop?: boolean;
  /** Ballot counter of the accepted p-value. */
  ballot: number | null;
}

export interface Votes {
  /** 1 counts P1b replies; 2 counts P2b replies for `slot`. */
  phase: 1 | 2;
  slot: number | null;
  have: number;
  need: number;
}

export interface NodeState {
  id: number;
  role: NodeRole;
  /** The acceptor's adopted ballot. */
  ballot: Ballot | null;
  leader: number | null;
  executed_through: number | null;
  next_tick: number;
  accepted: number;
  votes: Votes | null;
  log: SlotState[];
  sent: number;
  received: number;
  error: string | null;
}

export type MessageKind =
  | "P1a"
  | "P1b"
  | "P2a"
  | "P2b"
  | "Preempted"
  | "Decision"
  | "Heartbeat"
  | "HeartbeatReply"
  | "CatchUp"
  | "CatchUpReply";

export interface Traffic {
  from: number;
  to: number;
  kind: MessageKind;
}

/** `--PAXOS` only: every simulated computer, sent about three times a second. */
export interface ClusterState {
  time_ms: number;
  majority: number;
  has_quorum: boolean;
  /** Without a majority: milliseconds until the server stops the round. */
  stop_in_ms: number | null;
  /** The computer whose replica the board shows. */
  view_node: number;
  /** Slot number of every node's `log[0]`. */
  log_start: number;
  nodes: NodeState[];
  /** Peer messages since the previous update. */
  traffic: Traffic[];
}

export type ClientMessage =
  | { type: "join"; name: string }
  | { type: "direction"; direction: Direction; sequence?: number; tick?: number }
  | { type: "set_ready"; ready: boolean }
  | { type: "destroy_node"; node_id: number }
  | { type: "leave" }
  /** `t` is echoed back in a `pong`, to measure the round trip. */
  | { type: "heartbeat"; t?: number };

export type ServerMessage =
  | { type: "input_applied"; sequence: number; tick: number; duplicate: boolean }
  | { type: "welcome"; player_id: string }
  | { type: "pong"; t: number }
  | { type: "state"; state: GameState }
  | { type: "lobby"; players: LobbyPlayer[] }
  | {
      type: "game_over";
      winner_id: string | null;
      state: GameState;
      /** `--PAXOS` only: the round stopped because too many computers went down. */
      quorum_lost?: QuorumLoss;
    }
  | { type: "error"; message: string }
  | { type: "cluster"; cluster: ClusterState }
  | { type: "role"; saboteur: boolean }
  | { type: "notice"; message: string }
  /** `--PAXOS` only: whole seconds until snakes move; `0` means "go". */
  | { type: "countdown"; seconds: number };

/** Fewer computers are alive than a majority needs, so no move can be decided. */
export interface QuorumLoss {
  alive: number;
  total: number;
  /** Computers needed to agree on a move. */
  majority: number;
}

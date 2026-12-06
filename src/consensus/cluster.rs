//! The `--PAXOS` host: several simulated computers in one process.
//!
//! Each node has its own `PaxosServer` (acceptor, scout, commanders), its own
//! `Replica` and its own timers. Nodes share NO state: they talk only through
//! the simulated network below, which delays each message by a random latency.
//! Time is simulated in milliseconds and advances by `STEP` per `step()` call,
//! so the cluster is deterministic for a given seed and testable without Tokio.
//!
//! Destroying a node is crash-stop: it stops handling messages and timers, and
//! messages addressed to it are dropped. Messages it already sent still arrive.
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    time::Duration,
};

use rand::{Rng, SeedableRng, rngs::StdRng};

use super::{
    paxos::PaxosServer,
    proposer::Proposer,
    replica::{ExecutedSlot, Replica},
    session::TickSession,
    types::*,
};
use crate::{
    config::GameConfig,
    game::{Game, Status},
    player::Direction,
    protocol::{ClusterState, NodeRole, NodeState, SlotState, SlotStatus, Traffic, Votes},
};

/// How far simulated time advances per `step()`; the host calls it this often.
pub const STEP: Duration = Duration::from_millis(10);
/// Game speed matches the standalone server: one proposed tick per 100 ms.
const TICK_MS: u64 = 100;
/// Simulated one-way network delay between computers. Lower means moves are
/// decided sooner after each deadline (less input lag); the browser animation
/// is slowed down separately, so it stays readable.
const MIN_LATENCY_MS: u64 = 2;
const MAX_LATENCY_MS: u64 = 8;
/// Slots shown per node in the cluster view.
const LOG_WINDOW: u64 = 16;
pub const MAX_NODES: usize = 9;

struct Node {
    session: TickSession<PaxosServer>,
    alive: bool,
    timers: Vec<(u64, TimerEvent)>,
    sent: u64,
    received: u64,
    error: Option<String>,
}

impl Node {
    fn paxos(&self) -> &PaxosServer {
        &self.session.proposer
    }
}

struct Packet {
    from: NodeId,
    to: NodeId,
    message: PaxosMessage,
}

/// A client receipt: the input was decided and executed (`input_applied`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Receipt {
    pub player_id: String,
    pub sequence: u64,
    pub tick: u64,
    pub duplicate: bool,
}

#[derive(Debug, Default)]
pub struct StepReport {
    /// The most advanced replica executed a new game tick.
    pub moved: bool,
    pub receipts: Vec<Receipt>,
}

pub struct Cluster {
    nodes: Vec<Node>,
    now: u64,
    next_deadline: u64,
    /// Keyed by (delivery time, send order) so equal times keep FIFO order.
    network: BTreeMap<(u64, u64), Packet>,
    sent: u64,
    rng: StdRng,
    /// Every slot below this has been reported to clients.
    next_report: u64,
    receipts: Vec<Receipt>,
    moved: bool,
    traffic: HashSet<(NodeId, NodeId, &'static str)>,
    next_sequence: HashMap<String, u64>,
}

impl Cluster {
    /// Every node starts from the same config, roster and seed (the match
    /// setup is chosen by the lobby, outside Paxos). Node IDs are 1..=count.
    pub fn new(
        config: GameConfig,
        owners: Vec<String>,
        seed: u64,
        node_count: usize,
    ) -> Result<Self, String> {
        if !(1..=MAX_NODES).contains(&node_count) {
            return Err(format!("A cluster needs 1 to {MAX_NODES} nodes"));
        }
        let members: Vec<NodeId> = (1..=node_count as NodeId).collect();
        let mut nodes = Vec::with_capacity(node_count);
        for &id in &members {
            let replica = Replica::new(config, owners.clone(), seed)?;
            nodes.push(Node {
                session: TickSession::new(PaxosServer::new(id, members.clone()), replica),
                alive: true,
                timers: Vec::new(),
                sent: 0,
                received: 0,
                error: None,
            });
        }
        let mut cluster = Self {
            nodes,
            now: 0,
            next_deadline: TICK_MS,
            network: BTreeMap::new(),
            sent: 0,
            rng: StdRng::seed_from_u64(seed ^ 0x9e37_79b9_7f4a_7c15),
            next_report: 0,
            receipts: Vec::new(),
            moved: false,
            traffic: HashSet::new(),
            next_sequence: HashMap::new(),
        };
        for index in 0..cluster.nodes.len() {
            let effects = cluster.nodes[index].session.proposer.start();
            cluster.run_effects(index, effects);
        }
        cluster.deliver_due();
        Ok(cluster)
    }

    pub fn now_ms(&self) -> u64 {
        self.now
    }

    pub fn majority(&self) -> usize {
        self.nodes.len() / 2 + 1
    }

    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    pub fn alive_count(&self) -> usize {
        self.nodes.iter().filter(|node| node.alive).count()
    }

    pub fn has_quorum(&self) -> bool {
        self.alive_count() >= self.majority()
    }

    /// A browser input reaches every live replica, so whichever node leads
    /// next still has it queued. `sequence` is the browser's request number.
    pub fn input(&mut self, player_id: &str, direction: Direction, sequence: Option<u64>) {
        let next = self.next_sequence.entry(player_id.to_string()).or_insert(0);
        let sequence = sequence.unwrap_or(*next);
        *next = (*next).max(sequence.saturating_add(1));
        let input = PlayerInput {
            request_id: ClientRequestId {
                client_id: player_id.to_string(),
                sequence,
            },
            direction,
        };
        for node in self.nodes.iter_mut().filter(|node| node.alive) {
            node.session.receive_input(input.clone());
        }
    }

    /// Crash-stops a computer. Its in-memory acceptor and replica are lost
    /// for good: crash-stop nodes never rejoin the same log.
    pub fn destroy(&mut self, node_id: NodeId) -> Result<(), String> {
        let node = node_id
            .checked_sub(1)
            .and_then(|index| self.nodes.get_mut(index as usize))
            .ok_or_else(|| format!("There is no computer {node_id}"))?;
        if !node.alive {
            return Err(format!("Computer {node_id} is already destroyed"));
        }
        node.alive = false;
        node.timers.clear();
        Ok(())
    }

    /// Advances simulated time by `STEP`, delivering messages, firing timers
    /// and proposing a game tick at each deadline.
    pub fn step(&mut self) -> StepReport {
        let end = self.now + STEP.as_millis() as u64;
        while self.now < end {
            self.now += 1;
            self.fire_timers();
            self.deliver_due();
            if self.now >= self.next_deadline {
                self.next_deadline += TICK_MS;
                self.on_deadline();
                self.deliver_due();
            }
        }
        StepReport {
            moved: std::mem::take(&mut self.moved),
            receipts: std::mem::take(&mut self.receipts),
        }
    }

    /// The live replica furthest ahead, which the browsers see. If every node
    /// is gone, the most advanced dead one is shown frozen.
    fn view_index(&self) -> usize {
        let progress = |node: &Node| (node.alive, node.session.replica().slot_num());
        (0..self.nodes.len())
            .max_by_key(|&index| (progress(&self.nodes[index]), std::cmp::Reverse(index)))
            .expect("at least one node")
    }

    pub fn replica(&self) -> &Replica {
        self.nodes[self.view_index()].session.replica()
    }

    pub fn game(&self) -> &Game {
        self.replica().game()
    }

    pub fn owners(&self) -> &[String] {
        self.replica().owners()
    }

    pub fn winner(&self) -> Option<&str> {
        match self.game().status() {
            Status::Winner(snake) => Some(&self.owners()[snake]),
            Status::Running | Status::Draw => None,
        }
    }

    /// Per-node state for the browser, and the traffic since the last call.
    pub fn view(&mut self) -> ClusterState {
        let highest = self
            .nodes
            .iter()
            .filter_map(|node| {
                let paxos = node.paxos();
                paxos
                    .acceptor()
                    .highest_accepted_slot()
                    .max(node.session.replica().executed_through())
            })
            .max()
            .map_or(0, |slot| slot.0);
        let log_start = (highest + 1).saturating_sub(LOG_WINDOW);
        let view_node = self.nodes[self.view_index()].paxos().node_id;
        let mut traffic: Vec<_> = self
            .traffic
            .drain()
            .map(|(from, to, kind)| Traffic { from, to, kind })
            .collect();
        traffic.sort_by_key(|t| (t.from, t.to, t.kind));
        ClusterState {
            time_ms: self.now,
            majority: self.majority(),
            has_quorum: self.has_quorum(),
            // The lobby's engine knows the grace period; it fills this in.
            stop_in_ms: None,
            view_node,
            log_start,
            nodes: self
                .nodes
                .iter()
                .map(|node| node_state(node, log_start))
                .collect(),
            traffic,
        }
    }

    fn on_deadline(&mut self) {
        for index in 0..self.nodes.len() {
            let node = &mut self.nodes[index];
            if !node.alive || !matches!(node.paxos().leader_state(), LeaderState::Active(_)) {
                continue;
            }
            match node.session.on_deadline() {
                Ok(progress) => {
                    self.report(&progress.executed);
                    self.run_effects(index, progress.effects);
                }
                Err(error) => node.error = Some(format!("{error:?}")),
            }
        }
    }

    fn fire_timers(&mut self) {
        for index in 0..self.nodes.len() {
            let now = self.now;
            let node = &mut self.nodes[index];
            let (due, later): (Vec<_>, Vec<_>) =
                node.timers.drain(..).partition(|&(at, _)| at <= now);
            node.timers = later;
            for (_, timer) in due {
                let result = self.nodes[index].session.proposer.on_timer(timer);
                self.handle(index, result);
            }
        }
    }

    /// Delivers every message due by now, including any sent while delivering
    /// (a node's messages to itself arrive immediately).
    fn deliver_due(&mut self) {
        while let Some(entry) = self.network.first_entry() {
            if entry.key().0 > self.now {
                break;
            }
            let packet = entry.remove();
            let index = (packet.to - 1) as usize;
            let node = &mut self.nodes[index];
            if !node.alive {
                continue;
            }
            node.received += 1;
            let result = node
                .session
                .proposer
                .on_message(packet.from, packet.message);
            self.handle(index, result);
        }
    }

    fn handle(&mut self, index: usize, result: Result<Vec<Effect>, ProtocolError>) {
        match result {
            Ok(effects) => self.run_effects(index, effects),
            Err(error) => self.nodes[index].error = Some(format!("{error:?}")),
        }
    }

    /// The host side of the protocol: send, schedule, execute decisions, and
    /// walk a new leader through recovery into Active.
    fn run_effects(&mut self, index: usize, effects: Vec<Effect>) {
        let mut queue = std::collections::VecDeque::from(effects);
        while let Some(effect) = queue.pop_front() {
            if !self.nodes[index].alive {
                return;
            }
            match effect {
                Effect::Send { to, message } => self.send(index, to, message),
                Effect::Schedule { timer, after } => {
                    let at = self.now + after.as_millis() as u64;
                    self.nodes[index].timers.push((at, timer));
                }
                Effect::Decision(decision) => {
                    let node = &mut self.nodes[index];
                    match node.session.on_decision(decision) {
                        Ok(executed) => {
                            self.report(&executed);
                            queue.extend(self.recovery_progress(index));
                        }
                        Err(error) => node.error = Some(format!("{error:?}")),
                    }
                }
                Effect::Phase1Complete(plan) => {
                    let node = &mut self.nodes[index];
                    node.session.begin_recovery();
                    if let Err(error) = node.session.proposer.begin_recovery(&plan) {
                        node.error = Some(format!("{error:?}"));
                        continue;
                    }
                    for (slot, command) in &plan.proposals {
                        let result = node.session.proposer.repropose(*slot, command);
                        queue.extend(result.effects);
                    }
                    queue.extend(self.recovery_progress(index));
                }
                Effect::LeaderReady(ballot) => {
                    let node = &mut self.nodes[index];
                    let LeaderState::Recovering { through, .. } = node.paxos().leader_state()
                    else {
                        continue;
                    };
                    let ready = node
                        .session
                        .reconcile_after_recovery(through)
                        .and_then(|()| node.session.proposer.activate(ballot));
                    if let Err(error) = ready {
                        node.error = Some(format!("{error:?}"));
                    }
                }
            }
        }
    }

    /// While recovering, tell phase 1 how far this replica has executed.
    fn recovery_progress(&mut self, index: usize) -> Vec<Effect> {
        let node = &mut self.nodes[index];
        if !matches!(node.paxos().leader_state(), LeaderState::Recovering { .. }) {
            return vec![];
        }
        let executed = node.session.replica().executed_through();
        node.session
            .proposer
            .on_recovery_executed(executed)
            .unwrap_or_default()
    }

    fn send(&mut self, index: usize, to: NodeId, message: PaxosMessage) {
        let from = self.nodes[index].paxos().node_id;
        let latency = if from == to {
            0
        } else {
            self.rng.gen_range(MIN_LATENCY_MS..=MAX_LATENCY_MS)
        };
        if from != to {
            self.nodes[index].sent += 1;
            self.traffic.insert((from, to, message_kind(&message)));
        }
        self.sent += 1;
        self.network.insert(
            (self.now + latency, self.sent),
            Packet { from, to, message },
        );
    }

    /// The first node to execute a slot reports it; later replicas are quiet.
    fn report(&mut self, executed: &[ExecutedSlot]) {
        for entry in executed {
            if entry.slot.0 < self.next_report {
                continue;
            }
            self.next_report = entry.slot.0 + 1;
            if entry.tick.is_some() {
                self.moved = true;
            }
            for result in &entry.results {
                self.receipts.push(Receipt {
                    player_id: result.request_id.client_id.clone(),
                    sequence: result.request_id.sequence,
                    tick: result.tick.0,
                    duplicate: result.duplicate,
                });
            }
        }
    }

    #[cfg(test)]
    pub(super) fn paxos(&self, node_id: NodeId) -> &PaxosServer {
        self.nodes[(node_id - 1) as usize].paxos()
    }

    #[cfg(test)]
    pub(super) fn node_replica(&self, node_id: NodeId) -> &Replica {
        self.nodes[(node_id - 1) as usize].session.replica()
    }

    #[cfg(test)]
    pub(super) fn is_alive(&self, node_id: NodeId) -> bool {
        self.nodes[(node_id - 1) as usize].alive
    }

    #[cfg(test)]
    pub(super) fn errors(&self) -> Vec<String> {
        self.nodes.iter().filter_map(|n| n.error.clone()).collect()
    }
}

pub fn message_kind(message: &PaxosMessage) -> &'static str {
    match message {
        PaxosMessage::P1a { .. } => "P1a",
        PaxosMessage::P1b { .. } => "P1b",
        PaxosMessage::P2a(_) => "P2a",
        PaxosMessage::P2b(_) => "P2b",
        PaxosMessage::Preempted { .. } => "Preempted",
        PaxosMessage::Decision(_) => "Decision",
        PaxosMessage::Heartbeat { .. } => "Heartbeat",
        PaxosMessage::HeartbeatReply { .. } => "HeartbeatReply",
        PaxosMessage::CatchUp { .. } => "CatchUp",
        PaxosMessage::CatchUpReply { .. } => "CatchUpReply",
    }
}

fn node_state(node: &Node, log_start: u64) -> NodeState {
    let paxos = node.paxos();
    let replica = node.session.replica();
    let role = if !node.alive {
        NodeRole::Crashed
    } else {
        match paxos.leader_state() {
            LeaderState::Follower => NodeRole::Follower,
            LeaderState::Scouting(_) => NodeRole::Candidate,
            LeaderState::Recovering { .. } => NodeRole::Recovering,
            LeaderState::Active(_) => NodeRole::Leader,
        }
    };
    let votes = if let Some(scout) = paxos.scout() {
        Some(Votes {
            phase: 1,
            slot: None,
            have: scout.p1b.len(),
            need: paxos.majority(),
        })
    } else {
        paxos.commanders().values().next().map(|commander| Votes {
            phase: 2,
            slot: Some(commander.pvalue.slot.0),
            have: commander.p2b.len(),
            need: paxos.majority(),
        })
    };
    let executed = replica.executed_through();
    let log = (log_start..log_start + LOG_WINDOW)
        .map(|slot| {
            let slot = Slot(slot);
            let accepted = paxos.acceptor().accepted(slot);
            let decided = paxos.decided(slot);
            let status = if executed >= Some(slot) {
                SlotStatus::Executed
            } else if decided.is_some() {
                SlotStatus::Decided
            } else if accepted.is_some() {
                SlotStatus::Accepted
            } else {
                SlotStatus::Empty
            };
            let command = decided.or(accepted.map(|pvalue| &pvalue.command));
            SlotState {
                status,
                noop: command == Some(&Command::Noop),
                ballot: accepted.map(|pvalue| pvalue.ballot.counter),
            }
        })
        .collect();
    NodeState {
        id: paxos.node_id,
        role,
        ballot: paxos.acceptor().ballot(),
        leader: if node.alive { paxos.leader() } else { None },
        executed_through: executed.map(|slot| slot.0),
        next_tick: replica.next_tick().0,
        accepted: paxos.acceptor().accepted_count(),
        votes: if node.alive { votes } else { None },
        log,
        sent: node.sent,
        received: node.received,
        error: node.error.clone(),
    }
}

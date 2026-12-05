//! One PaxosServer owns the protocol state, following Section 4's Lab 3 layout.
//! Scout and Commander are records, not separate actors. Phase 1 (election and
//! prepare) lives in phase1.rs, phase 2 (propose and decide) in phase2.rs, and
//! leader liveness plus catch-up in heartbeat.rs. All three are methods on this
//! same owner and share its single acceptor state.
//!
//! The server owns no sockets or clocks: every handler returns `Effect`s for the
//! host to execute (send a message, schedule a timer, deliver a decision).
use std::{
    collections::{BTreeMap, HashSet},
    time::Duration,
};

use super::{acceptor::AcceptorState, phase1::Scout, phase2::Commander, types::*};

/// Leader heartbeat period.
pub const HEARTBEAT_INTERVAL: Duration = Duration::from_millis(50);
/// A follower suspects the leader after this long without a heartbeat. Each
/// node adds `HEARTBEAT_STAGGER` per position in `members`, so elections after
/// a crash rarely start at the same moment and compete.
pub const HEARTBEAT_TIMEOUT: Duration = Duration::from_millis(250);
pub const HEARTBEAT_STAGGER: Duration = Duration::from_millis(100);
pub const P1A_RETRY: Duration = Duration::from_millis(150);
pub const P2A_RETRY: Duration = Duration::from_millis(150);
/// Decisions per catch-up reply.
pub const CATCH_UP_LIMIT: usize = 256;

pub struct PaxosServer {
    pub node_id: NodeId,
    pub members: Vec<NodeId>,
    pub(super) acceptor: AcceptorState,
    pub(super) leader_state: LeaderState,
    pub(super) scout: Option<Scout>,
    /// One commander per slot in flight: many during recovery, at most one
    /// fresh tick while Active (this game's one-outstanding-tick policy).
    pub(super) commanders: BTreeMap<Slot, Commander>,
    /// Highest ballot counter seen in any message; elections go above it.
    pub(super) max_counter: u64,
    /// Who this server believes is leading, from heartbeats and P2a.
    pub(super) leader: Option<NodeId>,
    /// Set by leader traffic, cleared by each HeartbeatCheck.
    pub(super) heard_from_leader: bool,
    /// Every decision learned so far, for catch-up and conflict detection.
    pub(super) decided: BTreeMap<Slot, Command>,
    /// Reported by the replica through `Proposer::on_executed`.
    pub(super) executed_through: Option<Slot>,
    /// Next slot for a fresh proposal while leading.
    pub(super) next_slot: u64,
    /// The fresh proposal not yet executed; released by `on_executed`.
    pub(super) fresh: Option<Slot>,
    /// The leader's view of each follower's execution progress.
    pub(super) peer_progress: BTreeMap<NodeId, Option<Slot>>,
    /// Our executed_through at the previous heartbeat, while behind the leader.
    pub(super) behind_since: Option<Option<Slot>>,
    scheduled: HashSet<TimerEvent>,
}

impl PaxosServer {
    pub fn new(node_id: NodeId, members: Vec<NodeId>) -> Self {
        Self {
            node_id,
            members,
            acceptor: AcceptorState::default(),
            leader_state: LeaderState::Follower,
            scout: None,
            commanders: BTreeMap::new(),
            max_counter: 0,
            leader: None,
            heard_from_leader: false,
            decided: BTreeMap::new(),
            executed_through: None,
            next_slot: 0,
            fresh: None,
            peer_progress: BTreeMap::new(),
            behind_since: None,
            scheduled: HashSet::new(),
        }
    }

    /// Arms the failure detector. The first configured member campaigns at once
    /// so a new match does not wait a full timeout for its first leader.
    pub fn start(&mut self) -> Vec<Effect> {
        let mut effects: Vec<_> = self.schedule_heartbeat_check().into_iter().collect();
        if self.members.first() == Some(&self.node_id) {
            effects.extend(self.start_election());
        }
        effects
    }

    pub fn leader_state(&self) -> LeaderState {
        self.leader_state
    }
    pub fn acceptor(&self) -> &AcceptorState {
        &self.acceptor
    }
    pub fn scout(&self) -> Option<&Scout> {
        self.scout.as_ref()
    }
    pub fn commanders(&self) -> &BTreeMap<Slot, Commander> {
        &self.commanders
    }
    pub fn leader(&self) -> Option<NodeId> {
        self.leader
    }
    pub fn decided(&self, slot: Slot) -> Option<&Command> {
        self.decided.get(&slot)
    }
    pub fn peer_progress(&self) -> &BTreeMap<NodeId, Option<Slot>> {
        &self.peer_progress
    }

    /// Distinct configured members needed for a quorum.
    pub fn majority(&self) -> usize {
        self.members.len() / 2 + 1
    }

    /// The ballot this server is campaigning or leading with, if any.
    pub fn leading_ballot(&self) -> Option<Ballot> {
        match self.leader_state {
            LeaderState::Follower => None,
            LeaderState::Scouting(ballot)
            | LeaderState::Recovering { ballot, .. }
            | LeaderState::Active(ballot) => Some(ballot),
        }
    }

    /// Rejects outsiders, then dispatches to the phase handlers.
    pub fn on_message(
        &mut self,
        from: NodeId,
        message: PaxosMessage,
    ) -> Result<Vec<Effect>, ProtocolError> {
        if !self.members.contains(&from) {
            return Ok(vec![]);
        }
        match message {
            PaxosMessage::P1a { ballot, from_slot } => self.on_p1a(from, ballot, from_slot),
            PaxosMessage::P1b { ballot, accepted } => self.on_p1b(from, ballot, accepted),
            PaxosMessage::P2a(pvalue) => self.on_p2a(from, pvalue),
            PaxosMessage::P2b(pvalue) => self.on_p2b(from, pvalue),
            PaxosMessage::Preempted { ballot } => self.on_preempted(ballot),
            PaxosMessage::Decision(decision) => {
                self.on_decision(decision).map(|e| e.into_iter().collect())
            }
            PaxosMessage::Heartbeat {
                ballot,
                executed_through,
            } => self.on_heartbeat(from, ballot, executed_through),
            PaxosMessage::HeartbeatReply {
                ballot,
                executed_through,
            } => self.on_heartbeat_reply(from, ballot, executed_through),
            PaxosMessage::CatchUp { from_slot } => self.on_catch_up(from, from_slot),
            PaxosMessage::CatchUpReply { decisions, .. } => {
                let mut effects = Vec::new();
                for decision in decisions {
                    effects.extend(self.on_decision(decision)?);
                }
                Ok(effects)
            }
        }
    }

    pub fn on_timer(&mut self, timer: TimerEvent) -> Result<Vec<Effect>, ProtocolError> {
        self.scheduled.remove(&timer);
        match timer {
            TimerEvent::HeartbeatCheck | TimerEvent::P1aRetry => self.on_phase1_timer(timer),
            TimerEvent::P2aRetry => self.on_phase2_timer(),
            TimerEvent::Heartbeat => Ok(self.on_heartbeat_timer()),
        }
    }

    /// Records a learned decision. Returns the local Decision effect for the
    /// host to execute, or nothing for a repeat. Validation happens here, never
    /// in the replica: a P2a alone is never executed.
    pub(super) fn on_decision(
        &mut self,
        decision: Decision,
    ) -> Result<Option<Effect>, ProtocolError> {
        if let Some(command) = self.decided.get(&decision.slot) {
            if *command != decision.command {
                return Err(ProtocolError::ConflictingDecision(decision.slot));
            }
            return Ok(None);
        }
        // Someone else finished this slot; stop retrying our own proposal for it.
        self.commanders.remove(&decision.slot);
        self.decided.insert(decision.slot, decision.command.clone());
        Ok(Some(Effect::Decision(decision)))
    }

    /// Notes a ballot seen anywhere, so our next election goes above it.
    pub(super) fn observe(&mut self, ballot: Ballot) {
        self.max_counter = self.max_counter.max(ballot.counter);
    }

    /// Loses leadership or abandons a campaign. In-flight proposals are left
    /// to the next leader's recovery, which finds any that were accepted.
    pub(super) fn step_down(&mut self) {
        self.leader_state = LeaderState::Follower;
        self.scout = None;
        self.commanders.clear();
        self.fresh = None;
        self.peer_progress.clear();
        // Give the new leader a full timeout before suspecting it.
        self.heard_from_leader = true;
    }

    /// Every configured member, including this server.
    pub(super) fn broadcast(&self, message: PaxosMessage) -> Vec<Effect> {
        self.members
            .iter()
            .map(|&to| Effect::Send {
                to,
                message: message.clone(),
            })
            .collect()
    }

    /// Every member except this server.
    pub(super) fn send_to_others(&self, message: PaxosMessage) -> Vec<Effect> {
        self.members
            .iter()
            .filter(|&&to| to != self.node_id)
            .map(|&to| Effect::Send {
                to,
                message: message.clone(),
            })
            .collect()
    }

    /// Schedules `timer` unless one is already pending.
    pub(super) fn schedule(&mut self, timer: TimerEvent, after: Duration) -> Option<Effect> {
        self.scheduled
            .insert(timer)
            .then_some(Effect::Schedule { timer, after })
    }

    pub(super) fn schedule_heartbeat_check(&mut self) -> Option<Effect> {
        let position = self
            .members
            .iter()
            .position(|&id| id == self.node_id)
            .unwrap_or(0) as u32;
        self.schedule(
            TimerEvent::HeartbeatCheck,
            HEARTBEAT_TIMEOUT + HEARTBEAT_STAGGER * position,
        )
    }
}

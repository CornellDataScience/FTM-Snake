//! Leader liveness and replica catch-up (Section 4 pages 29-37).
//! The leader heartbeats every follower; followers that hear nothing for a
//! timeout campaign (phase1.rs). Heartbeats carry execution progress, so a
//! follower that stays behind can ask the leader for the decisions it missed.
use super::{
    paxos::{CATCH_UP_LIMIT, HEARTBEAT_INTERVAL, PaxosServer},
    types::*,
};

impl PaxosServer {
    pub(super) fn on_heartbeat_timer(&mut self) -> Vec<Effect> {
        let Some(ballot) = self.leading_ballot() else {
            return vec![];
        };
        if matches!(self.leader_state, LeaderState::Scouting(_)) {
            return vec![];
        }
        let mut effects = self.send_to_others(PaxosMessage::Heartbeat {
            ballot,
            executed_through: self.executed_through,
        });
        effects.extend(self.schedule(TimerEvent::Heartbeat, HEARTBEAT_INTERVAL));
        effects
    }

    /// Accept a heartbeat from a current-or-newer leader; tell a stale one
    /// about our newer ballot so it steps down.
    pub(super) fn on_heartbeat(
        &mut self,
        from: NodeId,
        ballot: Ballot,
        leader_executed: Option<Slot>,
    ) -> Result<Vec<Effect>, ProtocolError> {
        self.observe(ballot);
        if let Some(current) = self.acceptor.ballot().filter(|&current| current > ballot) {
            return Ok(vec![Effect::Send {
                to: from,
                message: PaxosMessage::Preempted { ballot: current },
            }]);
        }
        if self.leading_ballot().is_some_and(|mine| mine < ballot) {
            self.step_down();
        }
        self.heard_from_leader = true;
        self.leader = Some(from);
        let mut effects = vec![Effect::Send {
            to: from,
            message: PaxosMessage::HeartbeatReply {
                ballot,
                executed_through: self.executed_through,
            },
        }];
        // Decisions usually arrive on their own; only ask when we made no
        // progress across two heartbeats while the leader was ahead.
        if leader_executed > self.executed_through {
            if self.behind_since == Some(self.executed_through) {
                effects.push(Effect::Send {
                    to: from,
                    message: PaxosMessage::CatchUp {
                        from_slot: Slot(self.executed_through.map_or(0, |slot| slot.0 + 1)),
                    },
                });
            }
            self.behind_since = Some(self.executed_through);
        } else {
            self.behind_since = None;
        }
        Ok(effects)
    }

    pub(super) fn on_heartbeat_reply(
        &mut self,
        from: NodeId,
        ballot: Ballot,
        executed_through: Option<Slot>,
    ) -> Result<Vec<Effect>, ProtocolError> {
        if self.leading_ballot() == Some(ballot) {
            self.peer_progress.insert(from, executed_through);
        }
        Ok(vec![])
    }

    /// Any replica can answer from the decisions it has learned.
    pub(super) fn on_catch_up(
        &mut self,
        from: NodeId,
        from_slot: Slot,
    ) -> Result<Vec<Effect>, ProtocolError> {
        let mut decisions: Vec<Decision> = self
            .decided
            .range(from_slot..)
            .take(CATCH_UP_LIMIT + 1)
            .map(|(&slot, command)| Decision {
                slot,
                command: command.clone(),
            })
            .collect();
        let complete = decisions.len() <= CATCH_UP_LIMIT;
        decisions.truncate(CATCH_UP_LIMIT);
        Ok(vec![Effect::Send {
            to: from,
            message: PaxosMessage::CatchUpReply {
                decisions,
                complete,
            },
        }])
    }
}

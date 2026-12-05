//! GROUP 1: leader election and the prepare phase (P1a / P1b).
//! The Scout role gathers a majority; it shares PaxosServer's one acceptor state.
use std::collections::BTreeMap;

use super::{
    paxos::{P1A_RETRY, PaxosServer},
    types::*,
};

pub struct Scout {
    pub ballot: Ballot,
    /// Slots before this were already executed by the scout, hence decided;
    /// P1b only needs to report accepted p-values from here on.
    pub from_slot: Slot,
    /// Distinct configured acceptors only. Retransmissions do not add votes;
    /// paginated accepted histories must be complete before constructing a plan.
    pub p1b: BTreeMap<NodeId, AcceptedHistory>,
}

impl PaxosServer {
    /// Suspect the leader: choose a ballot above every one seen, enter
    /// Scouting and send P1a to every member, including ourselves.
    pub fn start_election(&mut self) -> Vec<Effect> {
        self.max_counter += 1;
        let ballot = Ballot {
            counter: self.max_counter,
            node_id: self.node_id,
        };
        let from_slot = Slot(self.executed_through.map_or(0, |slot| slot.0 + 1));
        self.leader_state = LeaderState::Scouting(ballot);
        self.leader = None;
        self.commanders.clear();
        self.fresh = None;
        self.scout = Some(Scout {
            ballot,
            from_slot,
            p1b: BTreeMap::new(),
        });
        let mut effects = self.broadcast(PaxosMessage::P1a { ballot, from_slot });
        effects.extend(self.schedule(TimerEvent::P1aRetry, P1A_RETRY));
        effects
    }

    /// Adopt a ballot at least as high as ours and report accepted p-values
    /// from `from_slot`, or tell the sender about our higher ballot.
    pub fn on_p1a(
        &mut self,
        from: NodeId,
        ballot: Ballot,
        from_slot: Slot,
    ) -> Result<Vec<Effect>, ProtocolError> {
        self.observe(ballot);
        let accepted = match self.acceptor.on_p1a(ballot) {
            Ok(accepted) => accepted,
            Err(_) => {
                let current = self.acceptor.ballot().expect("only a set ballot rejects");
                return Ok(vec![Effect::Send {
                    to: from,
                    message: PaxosMessage::Preempted { ballot: current },
                }]);
            }
        };
        if self.leading_ballot().is_some_and(|mine| mine < ballot) {
            self.step_down();
        }
        if from != self.node_id {
            // A live candidate exists; do not immediately compete with it.
            self.heard_from_leader = true;
        }
        let accepted = match accepted {
            AcceptedHistory::Complete(entries) => AcceptedHistory::Complete(
                entries
                    .into_iter()
                    .filter(|pvalue| pvalue.slot >= from_slot)
                    .collect(),
            ),
            page => page,
        };
        Ok(vec![Effect::Send {
            to: from,
            message: PaxosMessage::P1b { ballot, accepted },
        }])
    }

    /// Collect a majority of complete P1b histories for this scout's ballot.
    /// For each slot, select the command with the highest accepted ballot;
    /// fill proven holes with no-ops. Emit Phase1Complete with the recovery plan.
    pub fn on_p1b(
        &mut self,
        from: NodeId,
        ballot: Ballot,
        accepted: AcceptedHistory,
    ) -> Result<Vec<Effect>, ProtocolError> {
        let majority = self.majority();
        let Some(scout) = self.scout.as_mut().filter(|scout| scout.ballot == ballot) else {
            return Ok(vec![]); // Stale reply to an abandoned campaign.
        };
        // We never paginate; a lone page cannot prove that other slots are empty.
        if !matches!(accepted, AcceptedHistory::Complete(_)) {
            return Ok(vec![]);
        }
        scout.p1b.insert(from, accepted);
        if scout.p1b.len() < majority {
            return Ok(vec![]);
        }

        let scout = self.scout.take().expect("checked above");
        let mut best: BTreeMap<Slot, PValue> = BTreeMap::new();
        for history in scout.p1b.into_values() {
            let AcceptedHistory::Complete(entries) = history else {
                continue;
            };
            for pvalue in entries.into_iter().filter(|p| p.slot >= scout.from_slot) {
                match best.get(&pvalue.slot) {
                    Some(old) if old.ballot >= pvalue.ballot => {}
                    _ => {
                        best.insert(pvalue.slot, pvalue);
                    }
                }
            }
        }
        let through = best.keys().next_back().copied().max(self.executed_through);
        let proposals = match through {
            Some(last) => (scout.from_slot.0..=last.0)
                .map(|slot| {
                    let command = best
                        .remove(&Slot(slot))
                        .map_or(Command::Noop, |pvalue| pvalue.command);
                    (Slot(slot), command)
                })
                .collect(),
            None => vec![],
        };
        self.leader = Some(self.node_id);
        let mut effects = vec![Effect::Phase1Complete(RecoveryPlan {
            ballot,
            proposals,
            through,
        })];
        // Start heartbeats now so followers do not campaign during recovery.
        effects.extend(self.schedule(TimerEvent::Heartbeat, std::time::Duration::ZERO));
        Ok(effects)
    }

    /// A higher ballot revokes leadership and fresh-proposal readiness. The
    /// failure detector decides when to campaign again (Section 4).
    pub fn on_preempted(&mut self, ballot: Ballot) -> Result<Vec<Effect>, ProtocolError> {
        self.observe(ballot);
        if self.leading_ballot().is_some_and(|mine| mine < ballot) {
            self.step_down();
        }
        Ok(vec![])
    }

    /// HeartbeatCheck: campaign if a follower heard nothing from a leader since
    /// the last check. P1aRetry: resend P1a to members that have not answered.
    pub fn on_phase1_timer(&mut self, timer: TimerEvent) -> Result<Vec<Effect>, ProtocolError> {
        let mut effects = Vec::new();
        match timer {
            TimerEvent::HeartbeatCheck => {
                if self.leader_state == LeaderState::Follower && !self.heard_from_leader {
                    effects.extend(self.start_election());
                }
                self.heard_from_leader = false;
                effects.extend(self.schedule_heartbeat_check());
            }
            TimerEvent::P1aRetry => {
                if let Some(scout) = &self.scout {
                    let message = PaxosMessage::P1a {
                        ballot: scout.ballot,
                        from_slot: scout.from_slot,
                    };
                    effects.extend(
                        self.members
                            .iter()
                            .filter(|id| !scout.p1b.contains_key(id))
                            .map(|&to| Effect::Send {
                                to,
                                message: message.clone(),
                            }),
                    );
                    effects.extend(self.schedule(TimerEvent::P1aRetry, P1A_RETRY));
                }
            }
            _ => return Err(ProtocolError::WrongState("not a phase 1 timer")),
        }
        Ok(effects)
    }

    /// Emit LeaderReady only after every recovery slot is decided AND executed.
    /// A P2b or a decision beyond a hole is not sufficient.
    pub fn on_recovery_executed(
        &mut self,
        executed_through: Option<Slot>,
    ) -> Result<Vec<Effect>, ProtocolError> {
        match self.leader_state {
            LeaderState::Recovering { ballot, through } if executed_through >= through => {
                Ok(vec![Effect::LeaderReady(ballot)])
            }
            LeaderState::Recovering { .. } => Ok(vec![]),
            _ => Err(ProtocolError::WrongState("not recovering")),
        }
    }
}

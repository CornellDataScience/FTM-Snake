//! GROUP 2: the propose phase (P2a / P2b), decisions and recovery proposals.
use std::collections::BTreeSet;

use super::{
    paxos::{P2A_RETRY, PaxosServer},
    proposer::{ProposalOutcome, ProposalResult, Proposer},
    types::*,
};

/// The Commander role tracks one proposed p-value and distinct acceptor replies.
pub struct Commander {
    pub pvalue: PValue,
    pub p2b: BTreeSet<NodeId>,
}

impl PaxosServer {
    /// Install Group 1's recovery plan and enter Recovering. The host then calls
    /// `repropose` for each planned slot, which re-proposes the selected command
    /// under the NEW ballot, preserving original slots and game-tick numbers.
    pub fn begin_recovery(&mut self, plan: &RecoveryPlan) -> Result<(), ProtocolError> {
        if self.leader_state != LeaderState::Scouting(plan.ballot) {
            return Err(ProtocolError::WrongState(
                "recovery plan for another ballot",
            ));
        }
        self.leader_state = LeaderState::Recovering {
            ballot: plan.ballot,
            through: plan.through,
        };
        let after_plan = plan.through.map_or(0, |slot| slot.0 + 1);
        let after_executed = self.executed_through.map_or(0, |slot| slot.0 + 1);
        self.next_slot = after_plan.max(after_executed);
        Ok(())
    }

    /// Enter Active only after Group 1's LeaderReady, executed-through covers
    /// recovery, and TickSession::reconcile_after_recovery has run.
    pub fn activate(&mut self, ballot: Ballot) -> Result<(), ProtocolError> {
        match self.leader_state {
            LeaderState::Recovering { ballot: b, through } if b == ballot => {
                if self.executed_through < through {
                    return Err(ProtocolError::RecoveryNotExecuted);
                }
                self.leader_state = LeaderState::Active(ballot);
                Ok(())
            }
            _ => Err(ProtocolError::WrongState("activate without recovery")),
        }
    }

    /// Reply P2b only after accepting the p-value at the EXACT adopted ballot.
    /// On a lower ballot, reply Preempted; a higher ballot needs a successful P1a
    /// first, so it is dropped (the commander will retry). Never acknowledge a
    /// rejected P2a.
    pub fn on_p2a(&mut self, from: NodeId, pvalue: PValue) -> Result<Vec<Effect>, ProtocolError> {
        self.observe(pvalue.ballot);
        let ballot = pvalue.ballot;
        if self.acceptor.on_p2a(pvalue.clone()).is_ok() {
            if from != self.node_id {
                self.heard_from_leader = true;
                self.leader = Some(from);
            }
            return Ok(vec![Effect::Send {
                to: from,
                message: PaxosMessage::P2b(pvalue),
            }]);
        }
        match self.acceptor.ballot() {
            Some(current) if current > ballot => Ok(vec![Effect::Send {
                to: from,
                message: PaxosMessage::Preempted { ballot: current },
            }]),
            _ => Ok(vec![]),
        }
    }

    /// Match ballot + slot + command to a commander's proposal, counting only
    /// distinct configured acceptors. After a majority, send Decision to the
    /// other replicas and emit Effect::Decision locally.
    pub fn on_p2b(&mut self, from: NodeId, pvalue: PValue) -> Result<Vec<Effect>, ProtocolError> {
        let majority = self.majority();
        let Some(commander) = self
            .commanders
            .get_mut(&pvalue.slot)
            .filter(|commander| commander.pvalue == pvalue)
        else {
            return Ok(vec![]); // Stale, mismatched or already decided.
        };
        commander.p2b.insert(from);
        if commander.p2b.len() < majority {
            return Ok(vec![]);
        }
        let commander = self.commanders.remove(&pvalue.slot).expect("checked above");
        let decision = Decision {
            slot: commander.pvalue.slot,
            command: commander.pvalue.command,
        };
        let mut effects = self.send_to_others(PaxosMessage::Decision(decision.clone()));
        effects.extend(self.on_decision(decision)?);
        Ok(effects)
    }

    /// Resend every unfinished P2a to the acceptors that have not replied.
    pub fn on_phase2_timer(&mut self) -> Result<Vec<Effect>, ProtocolError> {
        if self.commanders.is_empty() {
            return Ok(vec![]);
        }
        let mut effects: Vec<Effect> = self
            .commanders
            .values()
            .flat_map(|commander| {
                self.members
                    .iter()
                    .filter(|id| !commander.p2b.contains(id))
                    .map(|&to| Effect::Send {
                        to,
                        message: PaxosMessage::P2a(commander.pvalue.clone()),
                    })
            })
            .collect();
        effects.extend(self.schedule(TimerEvent::P2aRetry, P2A_RETRY));
        Ok(effects)
    }

    /// Starts a commander for `pvalue` and sends P2a to every member.
    fn command(&mut self, pvalue: PValue) -> Vec<Effect> {
        let mut effects = self.broadcast(PaxosMessage::P2a(pvalue.clone()));
        self.commanders.insert(
            pvalue.slot,
            Commander {
                pvalue,
                p2b: BTreeSet::new(),
            },
        );
        effects.extend(self.schedule(TimerEvent::P2aRetry, P2A_RETRY));
        effects
    }
}

impl Proposer for PaxosServer {
    fn propose(&mut self, batch: &TickBatch) -> ProposalResult {
        let ballot = match self.leader_state {
            LeaderState::Follower | LeaderState::Scouting(_) => {
                return ProposalResult::refused(ProposalOutcome::NotLeader);
            }
            LeaderState::Recovering { .. } => {
                return ProposalResult::refused(ProposalOutcome::Recovering);
            }
            LeaderState::Active(_) if self.fresh.is_some() => {
                return ProposalResult::refused(ProposalOutcome::Busy);
            }
            LeaderState::Active(ballot) => ballot,
        };
        let slot = Slot(self.next_slot);
        self.next_slot += 1;
        self.fresh = Some(slot);
        ProposalResult {
            outcome: ProposalOutcome::Proposed(slot),
            effects: self.command(PValue {
                ballot,
                slot,
                command: Command::Tick(batch.clone()),
            }),
        }
    }

    /// Recovery only: re-propose a planned slot's command under the new ballot.
    fn repropose(&mut self, slot: Slot, command: &Command) -> ProposalResult {
        let LeaderState::Recovering { ballot, .. } = self.leader_state else {
            return ProposalResult::refused(match self.leader_state {
                LeaderState::Active(_) => ProposalOutcome::Busy,
                _ => ProposalOutcome::NotLeader,
            });
        };
        // A slot this server already learned is re-proposed anyway: the vote
        // re-sends its Decision to replicas that may still be missing it.
        self.next_slot = self.next_slot.max(slot.0 + 1);
        ProposalResult {
            outcome: ProposalOutcome::Proposed(slot),
            effects: self.command(PValue {
                ballot,
                slot,
                command: command.clone(),
            }),
        }
    }

    /// Releases the unresolved fresh proposal only after ordered execution.
    fn on_executed(&mut self, slot: Slot) {
        self.executed_through = self.executed_through.max(Some(slot));
        if self.fresh == Some(slot) {
            self.fresh = None;
        }
    }
}

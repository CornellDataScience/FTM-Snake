//! What runs a started round. The lobby (players, readiness, broadcasts) is
//! the same in every mode; only how directions reach the game differs.
use std::time::Duration;

use super::cluster_log::ClusterLog;
use crate::{
    config::GameConfig,
    consensus::cluster::{self, Cluster},
    game::Game,
    player::Direction,
    protocol::{ClusterState, QuorumLoss, ServerMessage},
    round::Round,
};

/// How the lobby runs rounds, chosen once at startup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Directions change the game directly; one move per 100 ms.
    Standalone,
    /// Directions go to a simulated Multi-Paxos cluster of `nodes` computers;
    /// random players per round (see [`Saboteurs`]) may destroy computers.
    ///
    /// `cluster_every` is how many cluster steps (10 ms) pass between cluster
    /// views for the browser's panel.
    Paxos {
        nodes: usize,
        saboteurs: Saboteurs,
        cluster_every: u64,
    },
}

/// How many players per round may destroy computers: a share of the players
/// in the round, rounded up, optionally capped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Saboteurs {
    /// Share of players, 0 to 100.
    pub percent: u8,
    /// Upper limit on the number of saboteurs; `None` means no limit.
    pub max: Option<usize>,
}

/// Default share of players who become saboteurs.
pub const DEFAULT_SABOTEUR_PERCENT: u8 = 25;

impl Default for Saboteurs {
    fn default() -> Self {
        Self {
            percent: DEFAULT_SABOTEUR_PERCENT,
            max: None,
        }
    }
}

impl Saboteurs {
    /// Saboteurs among `players`: `ceil(percent% of players)`, then capped at
    /// `max`. Never more than `players`.
    pub fn count(self, players: usize) -> usize {
        let share = (players * usize::from(self.percent.min(100))).div_ceil(100);
        share.min(self.max.unwrap_or(usize::MAX)).min(players)
    }
}

/// Simulated time after quorum loss before the round is abandoned.
const QUORUM_GRACE_MS: u64 = 3_000;
/// `--PAXOS` rounds show every snake's start for this long before moving.
const PAXOS_COUNTDOWN: Duration = Duration::from_secs(3);
/// Cluster views go out every this many cluster steps by default (300 ms,
/// every third game tick). Each view is ~5 KB, far larger than a game state, so
/// sending fewer keeps the socket free for moves. Traffic accumulates between
/// views. `--cluster-hz` changes it.
pub const DEFAULT_CLUSTER_EVERY: u64 = 30;

pub(super) enum Engine {
    Standalone(Round),
    Paxos {
        cluster: Cluster,
        steps: u64,
        /// Steps between cluster views.
        view_every: u64,
        quorum_lost_at: Option<u64>,
        log: ClusterLog,
    },
}

/// The outcome of one engine clock period.
#[derive(Default)]
pub(super) struct Advance {
    /// The visible game moved; publish a new snapshot.
    pub moved: bool,
    /// (player ID, message) pairs for one player only.
    pub private: Vec<(String, ServerMessage)>,
    pub cluster: Option<ClusterState>,
    /// End the round now, without a winner: the cluster lost its majority.
    pub abort: Option<QuorumLoss>,
}

impl Engine {
    pub fn start(
        mode: Mode,
        config: GameConfig,
        owners: Vec<String>,
        seed: u64,
    ) -> Result<Self, String> {
        Ok(match mode {
            Mode::Standalone => Self::Standalone(Round::new(config, owners, seed)?),
            Mode::Paxos {
                nodes,
                cluster_every,
                ..
            } => Self::Paxos {
                cluster: Cluster::new(config, owners, seed, nodes)?,
                steps: 0,
                view_every: cluster_every.max(1),
                quorum_lost_at: None,
                log: ClusterLog::default(),
            },
        })
    }

    /// How long a new round waits, showing the starting board, before moving.
    pub fn countdown(mode: Mode) -> Duration {
        match mode {
            Mode::Standalone => Duration::ZERO,
            Mode::Paxos { .. } => PAXOS_COUNTDOWN,
        }
    }

    /// How often the lobby calls `advance`.
    pub fn period(mode: Mode) -> Duration {
        match mode {
            Mode::Standalone => Duration::from_millis(100),
            Mode::Paxos { .. } => cluster::STEP,
        }
    }

    pub fn game(&self) -> &Game {
        match self {
            Self::Standalone(round) => round.game(),
            Self::Paxos { cluster, .. } => cluster.game(),
        }
    }

    pub fn owners(&self) -> &[String] {
        match self {
            Self::Standalone(round) => round.owners(),
            Self::Paxos { cluster, .. } => cluster.owners(),
        }
    }

    pub fn winner(&self) -> Option<&str> {
        match self {
            Self::Standalone(round) => round.winner(),
            Self::Paxos { cluster, .. } => cluster.winner(),
        }
    }

    pub fn direction(&mut self, player_id: &str, direction: Direction, sequence: Option<u64>) {
        match self {
            // NONE ignores sequences and applies the turn directly.
            Self::Standalone(round) => round.set_direction(player_id, direction),
            Self::Paxos { cluster, .. } => cluster.input(player_id, direction, sequence),
        }
    }

    pub fn destroy(&mut self, node_id: u64) -> Result<ClusterState, String> {
        match self {
            Self::Standalone(_) => Err("Only --PAXOS servers have computers to destroy".into()),
            Self::Paxos {
                cluster,
                quorum_lost_at,
                log,
                ..
            } => {
                cluster.destroy(node_id)?;
                if !cluster.has_quorum() {
                    // The grace period starts now, not at the next step.
                    quorum_lost_at.get_or_insert(cluster.now_ms());
                }
                let view = decorate(cluster.view(), *quorum_lost_at, cluster.now_ms());
                log.observe(&view);
                Ok(view)
            }
        }
    }

    pub fn cluster_view(&mut self) -> Option<ClusterState> {
        match self {
            Self::Standalone(_) => None,
            Self::Paxos {
                cluster,
                quorum_lost_at,
                log,
                ..
            } => {
                let view = decorate(cluster.view(), *quorum_lost_at, cluster.now_ms());
                log.observe(&view);
                Some(view)
            }
        }
    }

    pub fn advance(&mut self) -> Advance {
        match self {
            Self::Standalone(round) => {
                round.tick();
                Advance {
                    moved: true,
                    ..Advance::default()
                }
            }
            Self::Paxos {
                cluster,
                steps,
                view_every,
                quorum_lost_at,
                log,
            } => {
                let report = cluster.step();
                *steps += 1;
                let private = report
                    .receipts
                    .into_iter()
                    .map(|receipt| {
                        let message = ServerMessage::InputApplied {
                            sequence: receipt.sequence,
                            tick: receipt.tick,
                            duplicate: receipt.duplicate,
                        };
                        (receipt.player_id, message)
                    })
                    .collect();
                let now = cluster.now_ms();
                let abort = if cluster.has_quorum() {
                    *quorum_lost_at = None;
                    None
                } else {
                    let since = *quorum_lost_at.get_or_insert(now);
                    (now - since >= QUORUM_GRACE_MS).then(|| QuorumLoss {
                        alive: cluster.alive_count(),
                        total: cluster.node_count(),
                        majority: cluster.majority(),
                    })
                };
                let quorum_lost_at = *quorum_lost_at;
                Advance {
                    moved: report.moved,
                    private,
                    cluster: (*steps % *view_every == 0).then(|| {
                        let view = decorate(cluster.view(), quorum_lost_at, now);
                        log.observe(&view);
                        view
                    }),
                    abort,
                }
            }
        }
    }
}

/// Adds what only the engine knows to a cluster view: how long until a round
/// without a majority is stopped.
fn decorate(mut view: ClusterState, quorum_lost_at: Option<u64>, now: u64) -> ClusterState {
    view.stop_in_ms = quorum_lost_at.map(|since| QUORUM_GRACE_MS.saturating_sub(now - since));
    view
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saboteurs_are_a_quarter_of_players_rounded_up() {
        let policy = Saboteurs::default();
        for (players, expected) in [
            (1, 1),
            (2, 1),
            (3, 1),
            (4, 1),
            (5, 2),
            (8, 2),
            (9, 3),
            (12, 3),
            (13, 4),
            (75, 19),
            (100, 25),
        ] {
            assert_eq!(policy.count(players), expected, "{players} players");
        }
        assert_eq!(policy.count(0), 0);
    }

    #[test]
    fn saboteur_cap_and_percent_are_respected() {
        let capped = Saboteurs {
            percent: 25,
            max: Some(10),
        };
        assert_eq!(capped.count(36), 9);
        assert_eq!(capped.count(75), 10);
        assert_eq!(
            Saboteurs {
                max: Some(0),
                ..capped
            }
            .count(8),
            0
        );
        let half = Saboteurs {
            percent: 50,
            max: None,
        };
        assert_eq!((half.count(2), half.count(3)), (1, 2));
        let all = Saboteurs {
            percent: 100,
            max: None,
        };
        assert_eq!(all.count(7), 7);
        let none = Saboteurs {
            percent: 0,
            max: None,
        };
        assert_eq!(none.count(7), 0);
        // Never more saboteurs than players, even with a huge cap or percent.
        let wild = Saboteurs {
            percent: 255,
            max: Some(1000),
        };
        assert_eq!(wild.count(3), 3);
    }
}

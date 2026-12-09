//! Startup options, separate from the rules reused by every game mode.
use crate::{
    config::{GameConfig, SPAWN_SPACING},
    consensus::cluster::MAX_NODES,
    lobby::{DEFAULT_CLUSTER_EVERY, Mode, Saboteurs},
};

pub const DEFAULT_NODES: usize = 3;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ServerMode {
    /// Original single-server game, with no replication or consensus log.
    #[default]
    None,
    /// Reserved for a future primary/backup implementation.
    PrimaryBackup,
    /// Multi-Paxos across simulated computers in this process.
    Paxos,
}

#[derive(Debug, Clone, Copy)]
pub struct ServerOptions {
    pub mode: ServerMode,
    pub game: GameConfig,
    /// --PAXOS cluster size.
    pub nodes: usize,
    /// --PAXOS share of players per round who may destroy computers.
    pub saboteurs: Saboteurs,
    /// --PAXOS cluster steps (10 ms) between cluster views for the browser.
    pub cluster_every: u64,
}

impl Default for ServerOptions {
    fn default() -> Self {
        Self {
            mode: ServerMode::default(),
            game: GameConfig::default(),
            nodes: DEFAULT_NODES,
            saboteurs: Saboteurs::default(),
            cluster_every: DEFAULT_CLUSTER_EVERY,
        }
    }
}

impl ServerOptions {
    pub const HELP: &str =
        "Usage: server [--NONE | --PB | --PAXOS] [--width 25] [--height 25] [--apples 3]
              [--nodes 3] [--saboteur-percent 25] [--saboteurs N]
              [--cluster-hz 3.3]

Modes (choose one):
  --NONE   Original standalone server at 10 moves/second (default).
  --PB     Primary/backup placeholder; exits without starting a server.
  --PAXOS  Multi-Paxos: every tick is decided by a simulated cluster of
           computers. The browser shows each computer's state.

Paxos options (only with --PAXOS):
  --nodes      Computers in the cluster, 1 to 9 (default 3).
  --saboteur-percent  Share of players per round who may destroy computers,
                      rounded up: 2 players -> 1, 5 -> 2, 9 -> 3 (default 25).
  --saboteurs  Optional cap on saboteurs per round (default: no cap).
  --cluster-hz  Cluster panel updates per second, 0.5 to 10 (default 3.3). Each
                update is ~5 KB, about 80% of what a player receives.

Dimensions are in cells. Each player gets a 5 x 5 starting area.
A round starts when at least two players join and everyone is ready.
SNAKE_BIND_ADDRESS overrides the default listener, 0.0.0.0:8080.";

    /// Small explicit parser; add another match arm to expose a new setting.
    pub fn from_args(args: impl IntoIterator<Item = String>) -> Result<Self, String> {
        let mut options = Self::default();
        let mut mode_chosen = false;
        let mut paxos_option = None;
        let mut args = args.into_iter();
        while let Some(flag) = args.next() {
            let mut value = || {
                args.next()
                    .ok_or_else(|| format!("Missing value for {flag}"))
            };
            let mode = match flag.as_str() {
                "--NONE" => ServerMode::None,
                "--PB" => ServerMode::PrimaryBackup,
                "--PAXOS" => ServerMode::Paxos,
                "--width" => {
                    options.game.board.width = parse_dimension(&value()?, "Width")?;
                    continue;
                }
                "--height" => {
                    options.game.board.height = parse_dimension(&value()?, "Height")?;
                    continue;
                }
                "--nodes" => {
                    options.nodes = value()?
                        .parse()
                        .ok()
                        .filter(|nodes| (1..=MAX_NODES).contains(nodes))
                        .ok_or(format!("Nodes must be an integer from 1 to {MAX_NODES}"))?;
                    paxos_option = Some(flag);
                    continue;
                }
                "--saboteur-percent" => {
                    options.saboteurs.percent = value()?
                        .parse()
                        .ok()
                        .filter(|percent| *percent <= 100)
                        .ok_or("Saboteur percent must be an integer from 0 to 100")?;
                    paxos_option = Some(flag);
                    continue;
                }
                "--cluster-hz" => {
                    let hz: f64 = value()?
                        .parse()
                        .ok()
                        .filter(|hz| (0.5..=10.0).contains(hz))
                        .ok_or("Cluster Hz must be a number from 0.5 to 10")?;
                    options.cluster_every = (100.0 / hz).round() as u64;
                    paxos_option = Some(flag);
                    continue;
                }
                "--saboteurs" => {
                    options.saboteurs.max = Some(
                        value()?
                            .parse()
                            .map_err(|_| "Saboteurs must be a nonnegative integer")?,
                    );
                    paxos_option = Some(flag);
                    continue;
                }
                "--apples" => {
                    options.game.apple_count = value()?
                        .parse()
                        .map_err(|_| "Apples must be a nonnegative integer")?;
                    continue;
                }
                _ => return Err(format!("Unknown option: {flag}")),
            };
            if std::mem::replace(&mut mode_chosen, true) {
                return Err("Choose only one server mode: --NONE, --PB or --PAXOS".into());
            }
            options.mode = mode;
        }
        if let Some(flag) = paxos_option
            && options.mode != ServerMode::Paxos
        {
            return Err(format!("{flag} only applies to --PAXOS"));
        }
        options.game.validate()?;
        Ok(options)
    }

    /// The lobby mode for a playable server mode.
    pub fn lobby_mode(&self) -> Option<Mode> {
        match self.mode {
            ServerMode::None => Some(Mode::Standalone),
            ServerMode::Paxos => Some(Mode::Paxos {
                nodes: self.nodes,
                saboteurs: self.saboteurs,
                cluster_every: self.cluster_every,
            }),
            ServerMode::PrimaryBackup => None,
        }
    }
}

fn parse_dimension(value: &str, name: &str) -> Result<i16, String> {
    value.parse().map_err(|_| {
        format!(
            "{name} must be an integer from {SPAWN_SPACING} to {}",
            i16::MAX
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lobby::DEFAULT_CLUSTER_EVERY;
    use crate::lobby::DEFAULT_SABOTEUR_PERCENT;

    fn parse(args: &[&str]) -> Result<GameConfig, String> {
        ServerOptions::from_args(args.iter().map(|arg| arg.to_string())).map(|options| options.game)
    }

    #[test]
    fn standalone_is_default_and_modes_can_mix_with_game_options() {
        assert_eq!(ServerOptions::from_args([]).unwrap().mode, ServerMode::None);
        for (flag, mode) in [
            ("--NONE", ServerMode::None),
            ("--PB", ServerMode::PrimaryBackup),
            ("--PAXOS", ServerMode::Paxos),
        ] {
            for args in [
                vec![flag, "--width", "60", "--apples", "0"],
                vec!["--width", "60", flag, "--apples", "0"],
                vec!["--width", "60", "--apples", "0", flag],
            ] {
                let options = ServerOptions::from_args(args.into_iter().map(String::from)).unwrap();
                assert_eq!(options.mode, mode);
                assert_eq!(options.game.board.width, 60);
                assert_eq!(options.game.apple_count, 0);
            }
        }
    }

    #[test]
    fn multiple_mode_flags_are_rejected_instead_of_silently_overriding() {
        for first in ["--NONE", "--PB", "--PAXOS"] {
            for second in ["--NONE", "--PB", "--PAXOS"] {
                let error = ServerOptions::from_args([first.into(), second.into()]).unwrap_err();
                assert!(error.contains("Choose only one server mode"));
            }
        }
    }

    #[test]
    fn defaults_and_custom_options() {
        let defaults = parse(&[]).unwrap();
        assert_eq!(
            (
                defaults.board.width,
                defaults.board.height,
                defaults.apple_count
            ),
            (25, 25, 3)
        );
        let custom = parse(&["--width", "60", "--height", "40", "--apples", "20"]).unwrap();
        assert_eq!(
            (custom.board.width, custom.board.height, custom.apple_count),
            (60, 40, 20)
        );
        assert_eq!(custom.player_capacity(), 96);
        assert_eq!(parse(&["--apples", "0"]).unwrap().apple_count, 0);
    }

    #[test]
    fn paxos_cluster_options() {
        let options = ServerOptions::from_args(
            ["--nodes", "5", "--PAXOS", "--saboteurs", "2"].map(String::from),
        )
        .unwrap();
        assert_eq!(
            options.lobby_mode(),
            Some(Mode::Paxos {
                nodes: 5,
                saboteurs: Saboteurs {
                    percent: DEFAULT_SABOTEUR_PERCENT,
                    max: Some(2)
                },
                cluster_every: DEFAULT_CLUSTER_EVERY
            })
        );
        let slow =
            ServerOptions::from_args(["--PAXOS", "--cluster-hz", "1"].map(String::from)).unwrap();
        assert_eq!(slow.cluster_every, 100);
        for hz in ["0.4", "10.5", "abc", "0"] {
            assert!(
                ServerOptions::from_args(["--PAXOS", "--cluster-hz", hz].map(String::from))
                    .is_err(),
                "accepted --cluster-hz {hz}"
            );
        }
        assert!(
            ServerOptions::from_args(["--NONE", "--cluster-hz", "2"].map(String::from)).is_err()
        );
        let defaults = ServerOptions::from_args(["--PAXOS".to_string()]).unwrap();
        assert_eq!(defaults.nodes, 3);
        assert_eq!(defaults.saboteurs.percent, 25);
        assert_eq!(defaults.saboteurs.max, None);
        let percent =
            ServerOptions::from_args(["--PAXOS", "--saboteur-percent", "50"].map(String::from))
                .unwrap();
        assert_eq!(percent.saboteurs.percent, 50);
        for args in [
            vec!["--PAXOS", "--nodes", "0"],
            vec!["--PAXOS", "--nodes", "10"],
            vec!["--PAXOS", "--saboteurs", "-1"],
            vec!["--PAXOS", "--saboteur-percent", "101"],
            vec!["--PAXOS", "--saboteur-percent", "-5"],
            vec!["--NONE", "--saboteur-percent", "25"],
            vec!["--nodes", "3"],
            vec!["--NONE", "--saboteurs", "1"],
        ] {
            assert!(
                ServerOptions::from_args(args.iter().map(|a| a.to_string())).is_err(),
                "accepted {args:?}"
            );
        }
    }

    #[test]
    fn existing_production_command_line_still_parses() {
        let options = ServerOptions::from_args(
            "--PAXOS --nodes 5 --width 45 --height 45 --apples 20 --saboteurs 10"
                .split(' ')
                .map(String::from),
        )
        .unwrap();
        // The old fixed count is now a cap; the share is still 25%.
        assert_eq!(options.saboteurs.percent, 25);
        assert_eq!(options.saboteurs.max, Some(10));
    }

    #[test]
    fn rejects_invalid_configuration_before_starting_server() {
        for args in [
            vec!["--unknown", "2"],
            vec!["--width"],
            vec!["--width", "abc"],
            vec!["--width", "0"],
            vec!["--height", "-1"],
            vec!["--width", "32768"],
            vec!["--width", "5", "--height", "5"],
            vec!["--apples", "-1"],
            vec!["--apples", "626"],
        ] {
            assert!(parse(&args).is_err(), "accepted invalid args: {args:?}");
        }
    }
}

//! Startup options, separate from the rules reused by every game mode.
use crate::config::{GameConfig, SPAWN_SPACING};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ServerMode {
    /// Original single-server game, with no replication or consensus log.
    #[default]
    None,
    /// One primary and one backup, chosen by the view server.
    PrimaryBackup,
    /// Reserved for the Multi-Paxos teaching implementation.
    Paxos,
}

#[derive(Debug, Clone, Default)]
pub struct ServerOptions {
    pub mode: ServerMode,
    pub game: GameConfig,
    /// `--PB` only: this server's name and the view server's address.
    pub primary_backup: Option<PrimaryBackupOptions>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrimaryBackupOptions {
    pub id: String,
    pub view: String,
}

impl ServerOptions {
    pub const HELP: &str =
        "Usage: server [--NONE | --PB --id s1 --view ws://127.0.0.1:8090 | --PAXOS]
              [--width 25] [--height 25] [--apples 3]

Modes (choose one):
  --NONE   Original standalone server at 10 moves/second (default).
  --PB     Primary or backup, as the view server decides. Needs --id (this
           server's name) and --view (the view server's ws:// address).
  --PAXOS  Multi-Paxos placeholder; exits without starting a server.

Dimensions are in cells. Each player gets a 5 x 5 starting area.
A round starts when at least two players join and everyone is ready.
SNAKE_BIND_ADDRESS overrides the default listener, 0.0.0.0:8080.";

    /// Small explicit parser; add another match arm to expose a new setting.
    pub fn from_args(args: impl IntoIterator<Item = String>) -> Result<Self, String> {
        let mut options = Self::default();
        let mut mode_chosen = false;
        let mut id = None;
        let mut view = None;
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
                "--id" => {
                    id = Some(value()?);
                    continue;
                }
                "--view" => {
                    view = Some(value()?);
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
        options.primary_backup = match (options.mode, id, view) {
            (ServerMode::PrimaryBackup, Some(id), Some(view)) => {
                Some(PrimaryBackupOptions::new(id, view)?)
            }
            (ServerMode::PrimaryBackup, _, _) => {
                return Err(
                    "--PB needs --id and --view, e.g. --id s1 --view ws://127.0.0.1:8090".into(),
                );
            }
            (_, None, None) => None,
            _ => return Err("--id and --view are only used with --PB".into()),
        };
        options.game.validate()?;
        Ok(options)
    }
}

impl PrimaryBackupOptions {
    fn new(id: String, view: String) -> Result<Self, String> {
        let id = id.trim().to_string();
        if id.is_empty() {
            return Err("--id must not be empty".into());
        }
        if !view.starts_with("ws://") {
            return Err(format!("--view must be a ws:// address, not {view}"));
        }
        Ok(Self { id, view })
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
                let mut args = args;
                if mode == ServerMode::PrimaryBackup {
                    args.extend(["--id", "s1", "--view", "ws://127.0.0.1:8090"]);
                }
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
    fn primary_backup_needs_an_id_and_a_view_and_nothing_else_takes_them() {
        let args = |list: &[&str]| ServerOptions::from_args(list.iter().map(|a| a.to_string()));
        let options = args(&["--PB", "--id", "s2", "--view", "ws://10.0.0.5:8090"]).unwrap();
        assert_eq!(
            options.primary_backup,
            Some(PrimaryBackupOptions {
                id: "s2".into(),
                view: "ws://10.0.0.5:8090".into()
            })
        );
        assert!(args(&["--NONE"]).unwrap().primary_backup.is_none());
        for bad in [
            vec!["--PB"],
            vec!["--PB", "--id", "s1"],
            vec!["--PB", "--view", "ws://127.0.0.1:8090"],
            vec!["--PB", "--id", " ", "--view", "ws://127.0.0.1:8090"],
            vec!["--PB", "--id", "s1", "--view", "127.0.0.1:8090"],
            vec!["--NONE", "--id", "s1"],
            vec!["--PAXOS", "--view", "ws://127.0.0.1:8090"],
        ] {
            assert!(args(&bad).is_err(), "accepted {bad:?}");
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

//! Server entry point. Keep mode selection here, networking in `connection`,
//! and standalone gameplay in `lobby`. Replicated runtimes can be added here
//! without putting consensus branches into the original game loop.
mod connection;
mod options;

pub use options::{ServerMode, ServerOptions};

use axum::{Router, routing::any, serve::ListenerExt};
use tokio::{net::TcpListener, sync::mpsc};

use crate::{
    config::GameConfig,
    lobby::{self, Mode},
};

const EVENT_CAPACITY: usize = 256;

/// Refuse unfinished modes before binding a port or accepting any players.
pub async fn run(options: ServerOptions, address: &str) -> Result<(), String> {
    let Some(mode) = options.lobby_mode() else {
        return Err(
            "--PB: primary/backup is a placeholder and is not implemented yet. Use --NONE or --PAXOS to play."
                .into(),
        );
    };
    run_lobby(mode, options.game, address).await
}

async fn run_lobby(mode: Mode, config: GameConfig, address: &str) -> Result<(), String> {
    config.validate()?;
    let listener = TcpListener::bind(address)
        .await
        .map_err(|error| format!("Cannot bind {address}: {error}"))?
        // Game messages are small and latency-sensitive: never wait to batch them.
        .tap_io(|tcp| {
            if let Err(error) = tcp.set_nodelay(true) {
                eprintln!("Cannot set TCP_NODELAY: {error}");
            }
        });
    let (events, receiver) = mpsc::channel(EVENT_CAPACITY);
    let app = Router::new()
        .route("/", any(connection::upgrade))
        .with_state(events);
    let game_task = tokio::spawn(lobby::run(receiver, config, mode));

    match mode {
        Mode::Standalone => println!("Mode: NONE (standalone, 10 moves/second)"),
        Mode::Paxos {
            nodes, saboteurs, ..
        } => println!(
            "Mode: PAXOS ({nodes} simulated computers, majority {}, {}% of players (rounded up{}) are saboteurs each round, 10 ticks/second)",
            nodes / 2 + 1,
            saboteurs.percent,
            saboteurs
                .max
                .map_or(String::new(), |max| format!(", at most {max}"))
        ),
    }
    println!(
        "Board: {} x {}, apples: {}, player capacity: {}",
        config.board.width,
        config.board.height,
        config.apple_count,
        config.player_capacity()
    );
    println!("listening on ws://{address}");

    let result = axum::serve(listener, app).await;
    game_task.abort();
    result.map_err(|error| format!("Server stopped: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn primary_backup_fails_before_attempting_to_bind() {
        let options = ServerOptions {
            mode: ServerMode::PrimaryBackup,
            ..ServerOptions::default()
        };
        let error = run(options, "invalid address").await.unwrap_err();
        assert!(error.contains("not implemented yet"), "{error}");
        assert!(error.contains("--NONE"), "{error}");
    }

    #[tokio::test]
    async fn paxos_is_a_playable_mode() {
        let options = ServerOptions {
            mode: ServerMode::Paxos,
            ..ServerOptions::default()
        };
        // It gets as far as binding, unlike the placeholder.
        let error = run(options, "invalid address").await.unwrap_err();
        assert!(error.contains("Cannot bind"), "{error}");
    }
}

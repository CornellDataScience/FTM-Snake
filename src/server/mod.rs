//! Server entry point. Keep mode selection here, networking in `connection`,
//! and standalone gameplay in `lobby`. `--PB` lives in `pb`, apart from the
//! original game loop.
mod connection;
mod options;
mod pb;

pub use options::{PrimaryBackupOptions, ServerMode, ServerOptions};

use axum::{Router, routing::any};
use tokio::{net::TcpListener, sync::mpsc};

use crate::{config::GameConfig, lobby};

const EVENT_CAPACITY: usize = 256;

/// Refuse unfinished modes before binding a port or accepting any players.
pub async fn run(options: ServerOptions, address: &str) -> Result<(), String> {
    match options.mode {
        ServerMode::None => run_standalone(options.game, address).await,
        ServerMode::PrimaryBackup => match options.primary_backup {
            Some(primary_backup) => pb::run(options.game, primary_backup, address).await,
            None => Err("--PB needs --id and --view".into()),
        },
        ServerMode::Paxos => Err(
            "--PAXOS: only the consensus interfaces/test adapter exist; the distributed server is not implemented yet. Use --NONE to play."
                .into(),
        ),
    }
}

async fn run_standalone(config: GameConfig, address: &str) -> Result<(), String> {
    config.validate()?;
    let listener = TcpListener::bind(address)
        .await
        .map_err(|error| format!("Cannot bind {address}: {error}"))?;
    let (events, receiver) = mpsc::channel(EVENT_CAPACITY);
    let app = Router::new()
        .route("/", any(connection::upgrade))
        .with_state(events);
    let game_task = tokio::spawn(lobby::run(receiver, config));

    println!("Mode: NONE (standalone, 10 moves/second)");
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
    async fn paxos_placeholder_fails_before_attempting_to_bind() {
        let options = ServerOptions {
            mode: ServerMode::Paxos,
            ..ServerOptions::default()
        };
        let error = run(options, "invalid address").await.unwrap_err();
        assert!(error.contains("not implemented yet"), "{error}");
        assert!(error.contains("--NONE"), "{error}");
    }

    #[tokio::test]
    async fn primary_backup_runs_and_gets_as_far_as_binding() {
        let options = ServerOptions {
            mode: ServerMode::PrimaryBackup,
            primary_backup: Some(PrimaryBackupOptions {
                id: "s1".into(),
                view: "ws://127.0.0.1:8090".into(),
            }),
            ..ServerOptions::default()
        };
        let error = run(options, "invalid address").await.unwrap_err();
        assert!(error.contains("Cannot bind"), "{error}");
    }
}

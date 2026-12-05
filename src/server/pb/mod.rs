//! `--PB`: one primary and one backup, as the view server decides.
//! See docs/primary-backup.md for the design.
//!
//! ```text
//!  ping.rs ──view──►┐
//!  connection.rs ──►│ node.rs (owns the match) ──snapshot──► backup's /pb
//!  replica.rs /pb ─►┘                          ◄────ack─────
//! ```
//!
//! Every task talks to the node over one channel, so, like `--NONE`, only
//! one task ever changes the match.
mod connection;
mod node;
mod ping;
mod replica;

use std::sync::{Arc, atomic::AtomicU64};

use axum::{Router, routing::any};
use tokio::{
    net::TcpListener,
    sync::{mpsc, watch},
};

use crate::config::GameConfig;

use super::options::PrimaryBackupOptions;

const EVENT_CAPACITY: usize = 256;

/// What every connection handler gets.
#[derive(Clone)]
struct Shared {
    events: mpsc::Sender<node::Event>,
    /// True while this server is primary. Player sockets close when it turns false.
    serving: watch::Receiver<bool>,
    /// Numbers each player socket, so an old socket cannot drop a rejoined player.
    next_conn: Arc<AtomicU64>,
}

pub(super) async fn run(
    config: GameConfig,
    options: PrimaryBackupOptions,
    address: &str,
) -> Result<(), String> {
    config.validate()?;
    let listener = TcpListener::bind(address)
        .await
        .map_err(|error| format!("Cannot bind {address}: {error}"))?;
    let listening = listener
        .local_addr()
        .map_err(|error| format!("Cannot read the listen address: {error}"))?;

    let (events, receiver) = mpsc::channel(EVENT_CAPACITY);
    let (serving_signal, serving) = watch::channel(false);
    let shared = Shared {
        events: events.clone(),
        serving,
        next_conn: Arc::new(AtomicU64::new(1)),
    };
    let app = Router::new()
        .route("/", any(connection::upgrade))
        .route("/pb", any(replica::upgrade))
        .with_state(shared);
    let node_task = tokio::spawn(node::run(receiver, config, serving_signal));
    let ping_task = tokio::spawn(ping::run(
        options.view.clone(),
        options.id.clone(),
        listening,
        events,
    ));

    println!("Mode: PB (primary/backup, 10 moves/second)");
    println!(
        "Board: {} x {}, apples: {}, player capacity: {}",
        config.board.width,
        config.board.height,
        config.apple_count,
        config.player_capacity()
    );
    println!(
        "server {} listening on ws://{listening}; view server {}",
        options.id, options.view
    );

    let result = axum::serve(listener, app).await;
    node_task.abort();
    ping_task.abort();
    result.map_err(|error| format!("Server stopped: {error}"))
}

#[cfg(test)]
mod tests;

//! One player's WebSocket in `--PB`. A copy of `server::connection` with two
//! changes: `join` passes `player_id` through for rejoins, and the socket
//! closes as soon as this server stops being primary.
use std::{sync::atomic::Ordering, time::Duration};

use axum::{
    extract::{
        State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    response::Response,
};
use tokio::{
    sync::{mpsc, oneshot},
    time::{Instant, sleep_until},
};

use crate::protocol::{ClientMessage, ServerMessage};

use super::{
    Shared,
    node::{Event, Outbox},
};

/// Browser heartbeats arrive every 25 ms; only they extend this deadline.
const HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(1);
const OUTBOX_CAPACITY: usize = 64;

pub(super) async fn upgrade(upgrade: WebSocketUpgrade, State(shared): State<Shared>) -> Response {
    upgrade.on_upgrade(move |socket| handle(socket, shared))
}

async fn handle(mut socket: WebSocket, mut shared: Shared) {
    if !*shared.serving.borrow_and_update() {
        // The browser asks the view server again when this closes.
        let message = "This server is not the primary right now".to_string();
        let _ = send(&mut socket, &ServerMessage::Error { message }).await;
        let _ = socket.send(Message::Close(None)).await;
        return;
    }
    let conn = shared.next_conn.fetch_add(1, Ordering::Relaxed);
    let (outbox, mut outbox_receiver) = mpsc::channel(OUTBOX_CAPACITY);

    let Some(player_id) = join(&mut socket, &shared, conn, outbox).await else {
        return;
    };
    println!("player {player_id} joined");

    let mut last_heartbeat = Instant::now();
    let left = loop {
        tokio::select! {
            text = next_text(&mut socket) => {
                let Some(text) = text else { break false };
                // Unreadable messages are skipped so a bad client cannot crash this task.
                let Ok(message) = serde_json::from_str::<ClientMessage>(&text) else {
                    continue;
                };
                let player_id = player_id.clone();
                let event = match message {
                    ClientMessage::Leave => break true,
                    ClientMessage::Heartbeat => {
                        last_heartbeat = Instant::now();
                        continue;
                    }
                    ClientMessage::Direction { direction, .. } => Event::Direction { player_id, direction },
                    ClientMessage::SetReady { ready } => Event::SetReady { player_id, ready },
                    // Already joined.
                    ClientMessage::Join { .. } => continue,
                };
                if shared.events.send(event).await.is_err() {
                    break false;
                }
            }
            Some(message) = outbox_receiver.recv() => {
                if send(&mut socket, &message).await.is_err() {
                    break false;
                }
            }
            // Stepping down closes every game socket.
            changed = shared.serving.changed() => {
                if changed.is_err() || !*shared.serving.borrow_and_update() {
                    let _ = socket.send(Message::Close(None)).await;
                    break false;
                }
            }
            _ = sleep_until(last_heartbeat + HEARTBEAT_TIMEOUT) => {
                println!("player {player_id} timed out");
                break false;
            }
        }
    };

    let event = if left {
        Event::Leave { player_id, conn }
    } else {
        Event::Disconnected { player_id, conn }
    };
    // Fails only if the node has stopped, and then there is nothing to tell.
    let _ = shared.events.send(event).await;
}

/// Waits for a `join` the node accepts. Refused joins get an `error` and may retry.
async fn join(
    socket: &mut WebSocket,
    shared: &Shared,
    conn: u64,
    outbox: Outbox,
) -> Option<String> {
    while let Some(text) = next_text(socket).await {
        // Before joining, every other message is ignored.
        let Ok(ClientMessage::Join { name, player_id }) = serde_json::from_str(&text) else {
            continue;
        };
        let (reply, answer) = oneshot::channel();
        let event = Event::Join {
            name,
            player_id,
            conn,
            outbox: outbox.clone(),
            reply,
        };
        shared.events.send(event).await.ok()?;
        match answer.await.ok()? {
            Ok(player_id) => return Some(player_id),
            Err(message) => send(socket, &ServerMessage::Error { message }).await.ok()?,
        }
    }
    None
}

/// The next text frame, skipping other frames. `None` once the socket closes.
pub(super) async fn next_text(socket: &mut WebSocket) -> Option<String> {
    while let Some(Ok(message)) = socket.recv().await {
        match message {
            Message::Text(text) => return Some(text.to_string()),
            Message::Close(_) => return None,
            _ => {}
        }
    }
    None
}

async fn send(socket: &mut WebSocket, message: &ServerMessage) -> Result<(), axum::Error> {
    let json = serde_json::to_string(message).expect("server messages always serialize");
    socket.send(Message::text(json)).await
}

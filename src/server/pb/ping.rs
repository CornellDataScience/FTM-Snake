//! Pings the view server about every 100 ms and hands each `view` reply to the node.
use std::{net::SocketAddr, time::Duration};

use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::json;
use tokio::{
    sync::mpsc,
    time::{Instant, MissedTickBehavior, interval, timeout},
};
use tokio_tungstenite::{MaybeTlsStream, connect_async, tungstenite::Message};

use super::node::{CurrentView, Event};

const PING_EVERY: Duration = Duration::from_millis(100);

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Reply {
    View(CurrentView),
    Error { message: String },
}

pub(super) async fn run(
    view_url: String,
    id: String,
    listening: SocketAddr,
    events: mpsc::Sender<Event>,
) {
    let mut ticker = interval(PING_EVERY);
    ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut link = None;
    let mut last_problem = String::new();

    loop {
        ticker.tick().await;
        if link.is_none() {
            match timeout(PING_EVERY, connect_async(view_url.as_str())).await {
                Ok(Ok((stream, _))) => {
                    let url = player_url(&stream, listening);
                    println!(
                        "connected to view server {view_url}; players reach this server at {url}"
                    );
                    link = Some((stream, url));
                }
                Ok(Err(error)) => report(
                    &mut last_problem,
                    format!("cannot reach view server: {error}"),
                ),
                Err(_) => report(
                    &mut last_problem,
                    "view server did not accept in time".into(),
                ),
            }
        }
        let Some((stream, url)) = &mut link else {
            continue;
        };

        let ping = json!({"type": "ping", "id": id, "url": url}).to_string();
        let exchange = async {
            stream.send(Message::text(ping)).await.ok()?;
            loop {
                if let Message::Text(text) = stream.next().await?.ok()? {
                    return serde_json::from_str::<Reply>(&text).ok();
                }
            }
        };
        match timeout(PING_EVERY, exchange).await {
            Ok(Some(Reply::View(view))) => {
                last_problem.clear();
                let event = Event::View {
                    view,
                    at: Instant::now(),
                };
                if events.send(event).await.is_err() {
                    return;
                }
            }
            // For example "view is full" when two other servers are registered.
            Ok(Some(Reply::Error { message })) => {
                report(&mut last_problem, format!("view server: {message}"))
            }
            Ok(None) | Err(_) => {
                report(
                    &mut last_problem,
                    "lost the view server; reconnecting".into(),
                );
                link = None;
            }
        }
    }
}

/// The address browsers use to reach this server. With a wildcard listener
/// (`0.0.0.0`), use the local address that reached the view server, which is
/// this machine's address on that network.
fn player_url(
    stream: &tokio_tungstenite::WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>,
    listening: SocketAddr,
) -> String {
    let mut ip = listening.ip();
    if ip.is_unspecified()
        && let MaybeTlsStream::Plain(tcp) = stream.get_ref()
        && let Ok(local) = tcp.local_addr()
    {
        ip = local.ip();
    }
    format!("ws://{}", SocketAddr::new(ip, listening.port()))
}

/// Prints a problem once instead of ten times a second.
fn report(last: &mut String, problem: String) {
    if *last != problem {
        println!("{problem}");
        *last = problem;
    }
}

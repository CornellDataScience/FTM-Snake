//! Primary → backup: the `snapshot` / `ack` messages. The view server never
//! sees these. The backup listens on `/pb`, next to the players' `/`.
use std::time::Duration;

use axum::{
    extract::{
        State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    response::Response,
};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use tokio::{
    net::TcpStream,
    sync::oneshot,
    time::{Instant, sleep, timeout_at},
};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async, tungstenite};

use crate::handoff::Handoff;

use super::{Shared, connection::next_text, node::Event};

/// How long the primary waits for an ack before publishing without one.
pub(super) const ACK_TIMEOUT: Duration = Duration::from_millis(200);
/// After a backup misses an ack, skip it for this long so the game keeps moving.
const RETRY_AFTER: Duration = Duration::from_secs(1);
/// A backup that has not heard its new view yet says `ignored`; try again soon.
const RESEND_AFTER: Duration = Duration::from_millis(20);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(super) enum ReplicaMessage {
    Snapshot {
        handoff: Handoff,
    },
    Ack {
        viewnum: u64,
        seq: u64,
    },
    /// Not stored: wrong view, or older than what the backup has.
    /// Carries the backup's own view number and stored `seq`.
    Ignored {
        viewnum: u64,
        seq: u64,
    },
}

type Link = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// The primary's connection to its backup.
pub(super) struct Replicator {
    /// The backup's `/pb` address from the latest view, if there is a backup.
    target: Option<String>,
    link: Option<Link>,
    /// While set, snapshots are not sent: the backup missed an ack recently.
    retry_at: Option<Instant>,
}

impl Replicator {
    pub(super) fn new() -> Self {
        Self {
            target: None,
            link: None,
            retry_at: None,
        }
    }

    /// Follows the backup named by the view. Returns true when a new backup
    /// appeared, so the caller sends the whole match before the next step.
    pub(super) fn set_backup(&mut self, player_url: Option<&str>) -> bool {
        let target = player_url.map(|url| format!("{}/pb", url.trim_end_matches('/')));
        if target == self.target {
            return false;
        }
        if let Some(target) = &target {
            println!("backup is now {target}");
        }
        self.target = target;
        self.link = None;
        self.retry_at = None;
        self.target.is_some()
    }

    /// Returns true once the backup has acknowledged `handoff`, or right away
    /// when there is no backup. Returns false if the backup missed it.
    pub(super) async fn replicate(&mut self, handoff: &Handoff) -> bool {
        let Some(target) = self.target.clone() else {
            return true;
        };
        if self.retry_at.is_some_and(|at| Instant::now() < at) {
            return false;
        }
        let deadline = Instant::now() + ACK_TIMEOUT;
        match timeout_at(deadline, self.send_until_acked(&target, handoff)).await {
            Ok(Ok(())) => {
                self.retry_at = None;
                true
            }
            Ok(Err(error)) => self.missed(&target, &error),
            Err(_) => self.missed(&target, "no ack in 200 ms"),
        }
    }

    fn missed(&mut self, target: &str, why: &str) -> bool {
        println!("backup {target} missed snapshot ({why}); continuing without it for 1 s");
        self.link = None;
        self.retry_at = Some(Instant::now() + RETRY_AFTER);
        false
    }

    async fn send_until_acked(&mut self, target: &str, handoff: &Handoff) -> Result<(), String> {
        let snapshot = ReplicaMessage::Snapshot {
            handoff: handoff.clone(),
        };
        let text = serde_json::to_string(&snapshot).expect("snapshots always serialize");
        loop {
            if self.link.is_none() {
                let (link, _) = connect_async(target)
                    .await
                    .map_err(|error| error.to_string())?;
                self.link = Some(link);
            }
            let link = self.link.as_mut().expect("connected above");
            link.send(tungstenite::Message::text(text.clone()))
                .await
                .map_err(|error| error.to_string())?;
            match read_reply(link, handoff).await? {
                Reply::Acked => return Ok(()),
                Reply::Ignored => sleep(RESEND_AFTER).await,
            }
        }
    }
}

enum Reply {
    Acked,
    Ignored,
}

/// Reads until the ack for this exact snapshot, or an `ignored`.
async fn read_reply(link: &mut Link, handoff: &Handoff) -> Result<Reply, String> {
    while let Some(message) = link.next().await {
        let message = message.map_err(|error| error.to_string())?;
        let tungstenite::Message::Text(text) = message else {
            continue;
        };
        match serde_json::from_str(&text) {
            Ok(ReplicaMessage::Ack { viewnum, seq })
                if viewnum == handoff.viewnum && seq == handoff.seq =>
            {
                return Ok(Reply::Acked);
            }
            Ok(ReplicaMessage::Ignored { .. }) => return Ok(Reply::Ignored),
            _ => {}
        }
    }
    Err("the backup closed the connection".into())
}

/// Backup side: one connection from the primary. Every snapshot gets one reply.
pub(super) async fn upgrade(upgrade: WebSocketUpgrade, State(shared): State<Shared>) -> Response {
    upgrade.on_upgrade(move |socket| serve(socket, shared))
}

async fn serve(mut socket: WebSocket, shared: Shared) {
    while let Some(text) = next_text(&mut socket).await {
        let Ok(ReplicaMessage::Snapshot { handoff }) = serde_json::from_str(&text) else {
            continue;
        };
        let (reply, answer) = oneshot::channel();
        if shared
            .events
            .send(Event::Snapshot { handoff, reply })
            .await
            .is_err()
        {
            return;
        }
        let Ok(answer) = answer.await else { return };
        let json = serde_json::to_string(&answer).expect("replies always serialize");
        if socket.send(Message::text(json)).await.is_err() {
            return;
        }
    }
}

use std::{
    sync::{Arc, atomic::AtomicU64},
    time::Duration,
};

use axum::{Router, routing::any};
use tokio::{
    net::TcpListener,
    sync::{mpsc, oneshot, watch},
    time::Instant,
};

use super::{
    Shared,
    node::{CurrentView, Event, Node, Outbox},
    replica::{self, ReplicaMessage, Replicator},
};
use crate::{
    config::GameConfig,
    handoff::Handoff,
    protocol::ServerMessage,
    view::{Member, Role},
};

fn member(id: &str) -> Member {
    Member {
        id: id.into(),
        url: format!("ws://127.0.0.1:1/{id}"),
    }
}

fn view(viewnum: u64, role: Role) -> CurrentView {
    CurrentView {
        viewnum,
        role,
        primary: member("s1"),
        backup: None,
    }
}

fn node() -> Node {
    Node::new(
        GameConfig::default(),
        watch::channel(false).0,
        Replicator::new(),
    )
}

fn see(node: &mut Node, view: CurrentView) {
    node.handle(Event::View {
        view,
        at: Instant::now(),
    });
}

fn handoff(viewnum: u64, seq: u64) -> Handoff {
    Handoff::capture(viewnum, seq, 1, &[], None)
}

/// Joins and runs the node's publish step, returning the reply and the player's inbox.
async fn join(
    node: &mut Node,
    name: &str,
    player_id: Option<&str>,
    conn: u64,
) -> (Result<String, String>, mpsc::Receiver<ServerMessage>) {
    let (outbox, inbox): (Outbox, _) = mpsc::channel(64);
    let (reply, answer) = oneshot::channel();
    node.handle(Event::Join {
        name: name.into(),
        player_id: player_id.map(String::from),
        conn,
        outbox,
        reply,
    });
    node.publish().await;
    (answer.await.unwrap(), inbox)
}

#[test]
fn backup_keeps_the_newest_seq_of_the_current_view_only() {
    let mut backup = node();
    see(&mut backup, view(2, Role::Backup));

    assert_eq!(
        backup.on_snapshot(handoff(2, 5)),
        ReplicaMessage::Ack { viewnum: 2, seq: 5 }
    );
    // Older seq: ignored, the stored one stays.
    assert!(matches!(
        backup.on_snapshot(handoff(2, 4)),
        ReplicaMessage::Ignored { viewnum: 2, seq: 5 }
    ));
    // Old view or a future view: ignored.
    assert!(matches!(
        backup.on_snapshot(handoff(1, 9)),
        ReplicaMessage::Ignored { .. }
    ));
    assert!(matches!(
        backup.on_snapshot(handoff(3, 9)),
        ReplicaMessage::Ignored { .. }
    ));
    assert_eq!(backup.stored().unwrap().seq, 5);
    // A resend of the same seq is acked again; a newer one replaces it.
    assert_eq!(
        backup.on_snapshot(handoff(2, 5)),
        ReplicaMessage::Ack { viewnum: 2, seq: 5 }
    );
    assert_eq!(
        backup.on_snapshot(handoff(2, 6)),
        ReplicaMessage::Ack { viewnum: 2, seq: 6 }
    );
    assert_eq!(backup.stored().unwrap().seq, 6);
}

#[test]
fn a_primary_does_not_store_snapshots() {
    let mut primary = node();
    see(&mut primary, view(1, Role::Primary));
    assert!(matches!(
        primary.on_snapshot(handoff(1, 1)),
        ReplicaMessage::Ignored { .. }
    ));
    assert!(primary.stored().is_none());
}

#[tokio::test]
async fn rejoining_with_a_known_id_keeps_next_id() {
    let mut primary = node();
    see(&mut primary, view(1, Role::Primary));
    let (ada, _) = join(&mut primary, "Ada", None, 1).await;
    let ada = ada.unwrap();
    assert_eq!(primary.next_id(), 2);

    let (again, mut inbox) = join(&mut primary, "Ada", Some(&ada), 2).await;
    assert_eq!(again.unwrap(), ada);
    assert_eq!(primary.next_id(), 2);
    assert!(matches!(
        inbox.try_recv(),
        Ok(ServerMessage::Welcome { player_id }) if player_id == ada
    ));

    // An id this server does not know is a new player.
    let (bea, _) = join(&mut primary, "Bea", Some("99"), 3).await;
    assert_eq!(bea.unwrap(), "2");
    assert_eq!(primary.next_id(), 3);
}

#[tokio::test]
async fn an_old_socket_closing_does_not_drop_the_rejoined_player() {
    let mut primary = node();
    see(&mut primary, view(1, Role::Primary));
    let (ada, _old) = join(&mut primary, "Ada", None, 1).await;
    let ada = ada.unwrap();
    let (_, _new) = join(&mut primary, "Ada", Some(&ada), 2).await;
    primary.handle(Event::Disconnected {
        player_id: ada.clone(),
        conn: 1,
    });
    assert!(!primary.capture().players[0].disconnected);
}

#[tokio::test]
async fn promotion_restores_the_backups_snapshot_without_a_new_board() {
    // Play a round on one node and capture it, as the primary would send it.
    let mut old = node();
    see(&mut old, view(1, Role::Primary));
    let (a, _ia) = join(&mut old, "Ada", None, 1).await;
    let (b, _ib) = join(&mut old, "Bea", None, 2).await;
    for id in [a.unwrap(), b.unwrap()] {
        old.handle(Event::SetReady {
            player_id: id,
            ready: true,
        });
    }
    old.tick();
    let sent = old.capture();
    let snakes: Vec<Vec<_>> = old
        .round()
        .unwrap()
        .game()
        .snakes()
        .iter()
        .map(|s| s.segments().collect())
        .collect();

    let mut backup = node();
    see(&mut backup, view(1, Role::Backup));
    assert!(matches!(
        backup.on_snapshot(sent),
        ReplicaMessage::Ack { .. }
    ));
    assert!(!backup.is_serving());

    see(&mut backup, view(2, Role::Primary));
    assert!(backup.is_serving());
    let restored = backup.round().expect("the round carries over");
    let restored: Vec<Vec<_>> = restored
        .game()
        .snakes()
        .iter()
        .map(|s| s.segments().collect())
        .collect();
    assert_eq!(restored, snakes);
    assert_eq!(backup.next_id(), 3);

    // Ada rejoins with her id and gets the running board.
    let (again, mut inbox) = join(&mut backup, "Ada", Some("1"), 7).await;
    assert_eq!(again.unwrap(), "1");
    let mut saw_state = false;
    while let Ok(message) = inbox.try_recv() {
        saw_state |= matches!(message, ServerMessage::State { .. });
    }
    assert!(saw_state);
}

#[tokio::test(start_paused = true)]
async fn the_primary_stops_serving_when_the_view_goes_quiet() {
    let mut primary = node();
    see(&mut primary, view(1, Role::Primary));
    primary.check(Instant::now() + Duration::from_millis(250));
    assert!(primary.is_serving());
    primary.check(Instant::now() + Duration::from_millis(350));
    assert!(!primary.is_serving());

    let (refused, _) = join(&mut primary, "Ada", None, 1).await;
    assert!(refused.is_err());
}

#[tokio::test]
async fn becoming_backup_drops_the_old_match() {
    let mut node = node();
    see(&mut node, view(1, Role::Primary));
    join(&mut node, "Ada", None, 1).await.0.unwrap();
    see(&mut node, view(2, Role::Backup));
    assert!(!node.is_serving());
    assert!(node.capture().players.is_empty());
}

/// A real backup behind `/pb`, and a primary that sends to it over a socket.
#[tokio::test]
async fn the_primary_publishes_only_after_the_backup_acks() {
    let (events, mut receiver) = mpsc::channel(16);
    let shared = Shared {
        events,
        serving: watch::channel(false).1,
        next_conn: Arc::new(AtomicU64::new(1)),
    };
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}", listener.local_addr().unwrap());
    let app = Router::new()
        .route("/pb", any(replica::upgrade))
        .with_state(shared);
    tokio::spawn(async move { axum::serve(listener, app).await });

    let (stored_tx, mut stored_rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let mut backup = node();
        see(&mut backup, view(1, Role::Backup));
        while let Some(event) = receiver.recv().await {
            backup.handle(event);
            let _ = stored_tx.send(backup.stored().map(|h| h.seq));
        }
    });

    let mut primary = node();
    let mut current = view(1, Role::Primary);
    current.backup = Some(Member {
        id: "s2".into(),
        url: url.clone(),
    });
    see(&mut primary, current);

    let (reply, mut inbox) = join(&mut primary, "Ada", None, 1).await;
    reply.unwrap();
    // By the time Ada hears anything, the backup has stored that step.
    assert!(matches!(
        inbox.try_recv(),
        Ok(ServerMessage::Welcome { .. })
    ));
    let mut latest = None;
    while let Ok(seq) = stored_rx.try_recv() {
        latest = seq;
    }
    assert_eq!(latest, Some(primary.capture().seq));

    // A snapshot from an older view is not acked.
    let mut stale = Replicator::new();
    stale.set_backup(Some(&url));
    assert!(!stale.replicate(&handoff(0, 99)).await);
}

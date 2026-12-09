use std::time::Duration;

use super::*;
use crate::Board;

const TICK: Duration = Duration::from_millis(100);

fn config() -> GameConfig {
    GameConfig {
        board: Board {
            width: 30,
            height: 20,
        },
        apple_count: 8,
    }
}

fn lobby() -> Lobby {
    Lobby::new(config(), Mode::Standalone, StdRng::seed_from_u64(5))
}

fn join(lobby: &mut Lobby, name: &str) -> (String, mpsc::Receiver<ServerMessage>) {
    let (outbox, receiver) = mpsc::channel(128);
    let (reply, mut answer) = oneshot::channel();
    lobby.handle(Event::Join {
        name: name.into(),
        outbox,
        reply,
    });
    (answer.try_recv().unwrap().unwrap(), receiver)
}

fn ready(lobby: &mut Lobby, id: &str) {
    lobby.handle(Event::SetReady {
        player_id: id.into(),
        ready: true,
    });
}

#[test]
fn waits_for_every_player_then_starts_with_configured_board() {
    let mut lobby = lobby();
    let joined: Vec<_> = (0..6)
        .map(|i| join(&mut lobby, &format!("Player{i}")))
        .collect();
    for (id, _) in &joined[..5] {
        ready(&mut lobby, id);
        assert!(lobby.round.is_none());
    }
    ready(&mut lobby, &joined[5].0);
    let round = lobby.round.as_ref().unwrap();
    assert_eq!(round.game().snakes().len(), 6);
    assert_eq!(
        (round.game().board().width, round.game().board().height),
        (30, 20)
    );
    assert_eq!(round.game().apples().len(), 8);
    assert!(lobby.check_join("Late player").is_err());
}

#[test]
fn one_ready_player_waits_for_company() {
    let mut lobby = lobby();
    let (id, _receiver) = join(&mut lobby, "Solo");
    ready(&mut lobby, &id);
    assert!(lobby.round.is_none());
}

#[test]
fn leaving_the_lobby_can_unblock_ready_players() {
    let mut lobby = lobby();
    let (a, _a) = join(&mut lobby, "A");
    let (b, _b) = join(&mut lobby, "B");
    let (c, _c) = join(&mut lobby, "C");
    ready(&mut lobby, &a);
    ready(&mut lobby, &b);
    lobby.handle(Event::Leave { player_id: c });
    assert_eq!(lobby.round.as_ref().unwrap().owners(), [a, b]);
}

#[test]
fn capacity_depends_on_board_size() {
    let mut lobby = lobby();
    let joined: Vec<_> = (0..lobby.config.player_capacity())
        .map(|i| join(&mut lobby, &format!("Player{i}")))
        .collect();
    assert_eq!(joined.len(), 24);
    assert!(
        lobby
            .check_join("Extra")
            .unwrap_err()
            .contains("larger board")
    );
}

#[test]
fn round_end_clears_readiness_and_removes_disconnected_players() {
    let mut lobby = lobby();
    let joined: Vec<_> = (0..4)
        .map(|i| join(&mut lobby, &format!("Player{i}")))
        .collect();
    for (id, _) in &joined {
        ready(&mut lobby, id);
    }
    lobby.handle(Event::Disconnected {
        player_id: joined[0].0.clone(),
    });
    assert!(lobby.players[0].disconnected);
    assert_eq!(lobby.round.as_ref().unwrap().game().snakes().len(), 4);
    for _ in 0..100 {
        lobby.tick();
        if lobby.round.is_none() {
            break;
        }
    }
    assert!(lobby.round.is_none());
    assert_eq!(lobby.players.len(), 3);
    assert!(lobby.players.iter().all(|p| !p.ready && !p.disconnected));
    for player in &mut lobby.players {
        player.ready = true;
    }
    lobby.start_if_ready();
    assert_eq!(lobby.round.as_ref().unwrap().game().snakes().len(), 3);
}
#[tokio::test(start_paused = true)]
async fn clock_moves_ten_times_per_second_and_skips_backlog() {
    let mut ticker = tick_clock(Mode::Standalone);
    ticker.reset();
    let start = tokio::time::Instant::now();
    ticker.tick().await;
    assert_eq!(
        tokio::time::Instant::now() - start,
        Duration::from_millis(100)
    );
    // Work takes half a period; the next deadline stays anchored.
    tokio::time::advance(TICK / 2).await;
    ticker.tick().await;
    assert!(tokio::time::Instant::now() - start < TICK * 2 + TICK / 4);
    // Simulate a long scheduling stall. One overdue opportunity is delivered;
    // the following opportunity must wait, rather than replaying ten ticks.
    tokio::time::advance(TICK * 10 + TICK / 2).await;
    ticker.tick().await;
    let after_stall = tokio::time::Instant::now();
    ticker.tick().await;
    assert!(tokio::time::Instant::now() > after_stall);
    assert!(tokio::time::Instant::now() - after_stall <= TICK);
}
#[test]
fn direction_changes_the_next_move_without_a_consensus_batch() {
    let mut lobby = lobby();
    let (a, mut a_messages) = join(&mut lobby, "A");
    let (b, _b_messages) = join(&mut lobby, "B");
    ready(&mut lobby, &a);
    ready(&mut lobby, &b);
    while a_messages.try_recv().is_ok() {}
    let head = lobby.round.as_ref().unwrap().game().snakes()[0].head();
    lobby.handle(Event::Direction {
        player_id: a,
        direction: Direction::Down,
        sequence: None,
        tick: None,
    });
    let snake = &lobby.round.as_ref().unwrap().game().snakes()[0];
    assert_eq!(snake.head(), head);
    assert_eq!(snake.next_head(), (head.0, head.1 + 1));
    assert!(a_messages.try_recv().is_err());
    lobby.tick();
    assert_eq!(
        lobby.round.as_ref().unwrap().game().snakes()[0].head(),
        (head.0, head.1 + 1)
    );
    // NONE broadcasts state, without claiming a chosen/committed input receipt.
    assert!(matches!(
        a_messages.try_recv().unwrap(),
        ServerMessage::State { .. }
    ));
    assert!(a_messages.try_recv().is_err());
}

fn paxos_lobby() -> Lobby {
    let mode = Mode::Paxos {
        nodes: 3,
        saboteurs: Saboteurs::default(),
        cluster_every: DEFAULT_CLUSTER_EVERY,
    };
    Lobby::new(config(), mode, StdRng::seed_from_u64(9))
}

fn drain(receiver: &mut mpsc::Receiver<ServerMessage>) -> Vec<ServerMessage> {
    std::iter::from_fn(|| receiver.try_recv().ok()).collect()
}

/// Ticks through the pre-round countdown; snakes can move on the next tick.
fn finish_countdown(lobby: &mut Lobby) {
    while lobby.countdown > 0 {
        lobby.tick();
    }
}

fn countdowns(messages: &[ServerMessage]) -> Vec<u32> {
    messages
        .iter()
        .filter_map(|m| match m {
            ServerMessage::Countdown { seconds } => Some(*seconds),
            _ => None,
        })
        .collect()
}

fn heads(lobby: &Lobby) -> Vec<crate::Point> {
    let round = lobby.round.as_ref().unwrap();
    round.game().snakes().iter().map(|s| s.head()).collect()
}

#[test]
fn paxos_round_shows_the_start_and_counts_down_three_seconds() {
    let mut lobby = paxos_lobby();
    let (a, mut a_messages) = join(&mut lobby, "A");
    let (b, _b) = join(&mut lobby, "B");
    ready(&mut lobby, &a);
    ready(&mut lobby, &b);
    let start = drain(&mut a_messages);
    assert!(
        start
            .iter()
            .any(|m| matches!(m, ServerMessage::State { state } if state.snakes.len() == 2)),
        "everyone sees both starting snakes"
    );
    assert_eq!(countdowns(&start), [3]);

    let before = heads(&lobby);
    let mut seen = Vec::new();
    let mut periods = 0;
    while lobby.countdown > 0 {
        lobby.tick();
        periods += 1;
        seen.extend(countdowns(&drain(&mut a_messages)));
        assert_eq!(heads(&lobby), before, "nothing moves during the countdown");
    }
    // 3 s of 10 ms cluster steps.
    assert_eq!(periods, 300);
    assert_eq!(seen, [2, 1, 0]);

    for _ in 0..50 {
        lobby.tick();
    }
    assert_ne!(heads(&lobby), before, "snakes move after \"go\"");
}

#[test]
fn standalone_rounds_start_without_a_countdown() {
    let mut lobby = lobby();
    let (a, mut a_messages) = join(&mut lobby, "A");
    let (b, _b) = join(&mut lobby, "B");
    ready(&mut lobby, &a);
    ready(&mut lobby, &b);
    assert_eq!(lobby.countdown, 0);
    assert!(countdowns(&drain(&mut a_messages)).is_empty());
}

#[test]
fn a_turn_pressed_during_the_countdown_is_the_first_move() {
    let mut lobby = paxos_lobby();
    let (a, _a) = join(&mut lobby, "A");
    let (b, _b) = join(&mut lobby, "B");
    ready(&mut lobby, &a);
    ready(&mut lobby, &b);
    let index = lobby
        .round
        .as_ref()
        .unwrap()
        .owners()
        .iter()
        .position(|id| *id == a)
        .unwrap();
    let start = heads(&lobby)[index];
    for _ in 0..150 {
        lobby.tick();
    }
    lobby.handle(Event::Direction {
        player_id: a,
        direction: Direction::Down,
        sequence: None,
        tick: None,
    });
    finish_countdown(&mut lobby);
    while heads(&lobby)[index] == start {
        lobby.tick();
    }
    assert_eq!(heads(&lobby)[index], (start.0, start.1 + 1));
}

#[test]
fn computers_cannot_be_destroyed_during_the_countdown() {
    let mut lobby = paxos_lobby();
    let (a, _a) = join(&mut lobby, "A");
    let (b, _b) = join(&mut lobby, "B");
    ready(&mut lobby, &a);
    ready(&mut lobby, &b);
    let saboteur = lobby.saboteurs.iter().next().unwrap().clone();
    let (_, mut messages) = if saboteur == a { (a, _a) } else { (b, _b) };
    drain(&mut messages);
    lobby.handle(Event::DestroyNode {
        player_id: saboteur,
        node_id: 1,
    });
    let replies = drain(&mut messages);
    assert!(
        replies.iter().any(
            |m| matches!(m, ServerMessage::Notice { message } if message.contains("countdown"))
        )
    );
    let cluster = lobby.round.as_mut().unwrap().cluster_view().unwrap();
    assert!(
        cluster
            .nodes
            .iter()
            .all(|n| n.role != crate::protocol::NodeRole::Crashed)
    );
}

#[test]
fn paxos_round_picks_one_saboteur_and_only_they_can_destroy() {
    let mut lobby = paxos_lobby();
    let (a, mut a_messages) = join(&mut lobby, "A");
    let (b, mut b_messages) = join(&mut lobby, "B");
    ready(&mut lobby, &a);
    ready(&mut lobby, &b);
    assert!(lobby.round.is_some());
    let role = |messages: &[ServerMessage]| {
        messages.iter().find_map(|m| match m {
            ServerMessage::Role { saboteur } => Some(*saboteur),
            _ => None,
        })
    };
    let a_role = role(&drain(&mut a_messages)).unwrap();
    let b_role = role(&drain(&mut b_messages)).unwrap();
    finish_countdown(&mut lobby);
    assert_ne!(a_role, b_role, "exactly one of two players is the saboteur");
    let (saboteur, bystander, mut saboteur_messages) = if a_role {
        (a, b, a_messages)
    } else {
        (b, a, b_messages)
    };

    lobby.handle(Event::DestroyNode {
        player_id: bystander,
        node_id: 2,
    });
    lobby.handle(Event::DestroyNode {
        player_id: saboteur.clone(),
        node_id: 2,
    });
    let messages = drain(&mut saboteur_messages);
    assert!(messages.iter().any(|m| matches!(m, ServerMessage::Notice { message } if message.contains("destroyed computer 2"))));
    let cluster = messages
        .iter()
        .rev()
        .find_map(|m| match m {
            ServerMessage::Cluster { cluster } => Some(cluster),
            _ => None,
        })
        .unwrap();
    let crashed: Vec<_> = cluster
        .nodes
        .iter()
        .filter(|n| n.role == crate::protocol::NodeRole::Crashed)
        .map(|n| n.id)
        .collect();
    assert_eq!(crashed, [2], "the bystander's request was refused");
}

#[test]
fn paxos_round_moves_snakes_and_ends_when_the_majority_is_lost() {
    let mut lobby = paxos_lobby();
    let (a, mut a_messages) = join(&mut lobby, "A");
    let (b, _b) = join(&mut lobby, "B");
    ready(&mut lobby, &a);
    ready(&mut lobby, &b);
    finish_countdown(&mut lobby);
    let start = lobby.round.as_ref().unwrap().game().snakes()[0].head();
    for _ in 0..50 {
        lobby.tick();
    }
    assert_ne!(
        lobby.round.as_ref().unwrap().game().snakes()[0].head(),
        start
    );
    drain(&mut a_messages);
    let saboteur = lobby.saboteurs.iter().next().unwrap().clone();
    for node_id in [1, 2] {
        lobby.handle(Event::DestroyNode {
            player_id: saboteur.clone(),
            node_id,
        });
    }
    let frozen = drain(&mut a_messages);
    assert!(
        frozen.iter().any(|m| matches!(m, ServerMessage::Notice { message } if message.contains("Too many computers"))),
        "players hear right away that the game is frozen"
    );
    let stop_in = frozen
        .iter()
        .rev()
        .find_map(|m| match m {
            ServerMessage::Cluster { cluster } => Some(cluster.stop_in_ms),
            _ => None,
        })
        .unwrap();
    assert_eq!(
        stop_in,
        Some(3_000),
        "the round-stop timer starts at the destroy"
    );
    for _ in 0..400 {
        lobby.tick();
        if lobby.round.is_none() {
            break;
        }
    }
    assert!(lobby.round.is_none(), "a frozen cluster ends the round");
    let messages = drain(&mut a_messages);
    assert!(
        messages.iter().any(
            |m| matches!(m, ServerMessage::Notice { message } if message.contains("Too many computers went down"))
        )
    );
    assert!(messages.iter().any(|m| matches!(
        m,
        ServerMessage::GameOver {
            winner_id: None,
            quorum_lost: Some(crate::protocol::QuorumLoss {
                alive: 1,
                total: 3,
                majority: 2
            }),
            ..
        }
    )));
}

#[test]
fn paxos_round_scales_saboteurs_with_player_count() {
    for (players, expected) in [(2, 1), (4, 1), (5, 2), (8, 2), (9, 3)] {
        let mut lobby = paxos_lobby();
        let mut ids = Vec::new();
        let mut inboxes = Vec::new();
        for i in 0..players {
            let (id, inbox) = join(&mut lobby, &format!("P{i}"));
            ids.push(id);
            inboxes.push(inbox);
        }
        for id in &ids {
            ready(&mut lobby, id);
        }
        assert!(lobby.round.is_some(), "{players} players should start");
        assert_eq!(lobby.saboteurs.len(), expected, "{players} players");
        let told: usize = inboxes
            .iter_mut()
            .map(|inbox| {
                drain(inbox)
                    .iter()
                    .filter(|m| matches!(m, ServerMessage::Role { saboteur: true }))
                    .count()
            })
            .sum();
        assert_eq!(told, expected, "role messages for {players} players");
    }
}

fn started_standalone() -> (Lobby, String, mpsc::Receiver<ServerMessage>) {
    let mut lobby = lobby();
    let (a, a_messages) = join(&mut lobby, "A");
    let (b, _b_messages) = join(&mut lobby, "B");
    ready(&mut lobby, &a);
    ready(&mut lobby, &b);
    (lobby, a, a_messages)
}

fn turn(lobby: &mut Lobby, id: &str, tick: Option<u64>) {
    lobby.handle(Event::Direction {
        player_id: id.into(),
        direction: Direction::Down,
        sequence: None,
        tick,
    });
}

#[test]
fn states_are_numbered_by_game_tick() {
    let (mut lobby, _a, mut a_messages) = started_standalone();
    let ticks = |messages: Vec<ServerMessage>| -> Vec<u64> {
        messages
            .into_iter()
            .filter_map(|m| match m {
                ServerMessage::State { state } => Some(state.tick),
                _ => None,
            })
            .collect()
    };
    assert_eq!(ticks(drain(&mut a_messages)), vec![0], "starting board");
    for _ in 0..3 {
        lobby.tick();
    }
    assert_eq!(ticks(drain(&mut a_messages)), vec![1, 2, 3]);
}

#[test]
fn a_turn_aimed_at_a_later_tick_waits_for_it() {
    let (mut lobby, a, _a_messages) = started_standalone();
    let head = lobby.round.as_ref().unwrap().game().snakes()[0].head();
    // Aimed at tick 3: the first two ticks must not turn.
    turn(&mut lobby, &a, Some(3));
    assert_eq!(lobby.held.len(), 1);
    lobby.tick();
    let first = lobby.round.as_ref().unwrap().game().snakes()[0].head();
    assert_ne!(first.1, head.1 + 1, "turned too early");
    assert_eq!(lobby.held.len(), 1, "still waiting after tick 1");
    lobby.tick(); // tick 2 played: tick 3 is next, so it is handed over
    assert!(lobby.held.is_empty());
    lobby.tick();
    let snake = &lobby.round.as_ref().unwrap().game().snakes()[0];
    let before_turn = snake.segments().nth(1).unwrap();
    assert_eq!(
        before_turn.1, first.1,
        "tick 3 is the first to show the turn"
    );
    assert_eq!(
        snake.head().1,
        before_turn.1 + 1,
        "head moved down on tick 3"
    );
}

#[test]
fn late_or_untargeted_turns_apply_on_the_next_tick() {
    for tick in [None, Some(0), Some(1)] {
        let (mut lobby, a, _a_messages) = started_standalone();
        let head = lobby.round.as_ref().unwrap().game().snakes()[0].head();
        turn(&mut lobby, &a, tick);
        assert!(lobby.held.is_empty(), "{tick:?} should not wait");
        lobby.tick();
        let after = lobby.round.as_ref().unwrap().game().snakes()[0].head();
        assert_eq!(after, (head.0, head.1 + 1), "{tick:?}");
    }
}

#[test]
fn far_future_turns_are_ignored_and_held_turns_clear_with_the_round() {
    let (mut lobby, a, _a_messages) = started_standalone();
    turn(&mut lobby, &a, Some(1_000));
    assert!(lobby.held.is_empty(), "too far ahead to hold");
    turn(&mut lobby, &a, Some(5));
    assert_eq!(lobby.held.len(), 1);
    lobby.end_round(None, snapshot_for_test(&lobby), None);
    assert!(lobby.held.is_empty());
}

fn snapshot_for_test(lobby: &Lobby) -> crate::protocol::GameState {
    let round = lobby.round.as_ref().unwrap();
    snapshot::snapshot(round.game(), round.owners(), &lobby.players)
}

#[test]
fn paxos_holds_a_turn_aimed_at_a_later_tick_until_it_is_next() {
    let mut lobby = paxos_lobby();
    let (a, _a_messages) = join(&mut lobby, "A");
    let (b, _b_messages) = join(&mut lobby, "B");
    ready(&mut lobby, &a);
    ready(&mut lobby, &b);
    finish_countdown(&mut lobby);
    let played = |lobby: &Lobby| lobby.round.as_ref().unwrap().game().ticks();
    assert_eq!(played(&lobby), 0);
    lobby.handle(Event::Direction {
        player_id: a,
        direction: Direction::Down,
        sequence: Some(0),
        tick: Some(4),
    });
    assert_eq!(lobby.held.len(), 1);
    // Ten cluster steps per game tick: nothing is released until tick 3 is played.
    while played(&lobby) < 3 {
        assert_eq!(
            lobby.held.len(),
            1,
            "released after tick {}",
            played(&lobby)
        );
        lobby.tick();
    }
    assert!(
        lobby.held.is_empty(),
        "handed to the cluster once tick 4 is next"
    );
}

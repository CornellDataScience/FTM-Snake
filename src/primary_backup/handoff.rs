//! Match snapshot carried from the primary to the backup.
//! [`Handoff::restore`] installs that state and does not call [`Round::new`].

use serde::{Deserialize, Serialize};

use crate::{
    Board, Point,
    game::{Game, Status},
    player::Direction,
    round::Round,
    snake::Snake,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Handoff {
    pub viewnum: u64,
    pub seq: u64,
    pub next_id: u64,
    pub players: Vec<HandoffPlayer>,
    pub round: Option<HandoffRound>,
}

/// One roster entry. Outboxes stay with the server that owns the sockets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffPlayer {
    pub id: String,
    pub name: String,
    pub ready: bool,
    pub disconnected: bool,
}

/// Board, snakes, and apples. No random stream: occupancy is rebuilt from segments.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffRound {
    pub width: i16,
    pub height: i16,
    pub apple_target: usize,
    pub owners: Vec<String>,
    pub apples: Vec<Point>,
    pub status: Status,
    pub head_on: Option<(Point, Point)>,
    pub snakes: Vec<HandoffSnake>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffSnake {
    pub segments: Vec<Point>,
    pub direction: Direction,
    pub pending_direction: Option<Direction>,
    pub alive: bool,
}

pub struct Restored {
    pub viewnum: u64,
    pub seq: u64,
    pub next_id: u64,
    pub players: Vec<HandoffPlayer>,
    pub round: Option<Round>,
}

impl Handoff {
    pub fn capture(
        viewnum: u64,
        seq: u64,
        next_id: u64,
        players: &[HandoffPlayer],
        round: Option<&Round>,
    ) -> Self {
        Self {
            viewnum,
            seq,
            next_id,
            players: players.to_vec(),
            round: round.map(HandoffRound::from_round),
        }
    }

    pub fn restore(&self) -> Restored {
        Restored {
            viewnum: self.viewnum,
            seq: self.seq,
            next_id: self.next_id,
            players: self.players.clone(),
            round: self.round.as_ref().map(HandoffRound::restore),
        }
    }
}

impl HandoffRound {
    fn from_round(round: &Round) -> Self {
        let game = round.game();
        let board = game.board();
        Self {
            width: board.width,
            height: board.height,
            apple_target: game.apple_count(),
            owners: round.owners().to_vec(),
            apples: game.apples().to_vec(),
            status: game.status(),
            head_on: game.head_on(),
            snakes: game.snakes().iter().map(HandoffSnake::from_snake).collect(),
        }
    }

    fn restore(&self) -> Round {
        let snakes = self.snakes.iter().map(HandoffSnake::restore).collect();
        let game = Game::restore(
            Board {
                width: self.width,
                height: self.height,
            },
            self.apple_target,
            snakes,
            self.apples.clone(),
            self.status,
            self.head_on,
        );
        Round::restore(game, self.owners.clone())
    }
}

impl HandoffSnake {
    fn from_snake(snake: &Snake) -> Self {
        Self {
            segments: snake.segments().collect(),
            direction: snake.direction(),
            pending_direction: snake.pending_direction(),
            alive: snake.is_alive(),
        }
    }

    fn restore(&self) -> Snake {
        Snake::restore(
            self.segments.clone(),
            self.direction,
            self.pending_direction,
            self.alive,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{config::GameConfig, player::Direction};
    use std::collections::HashSet;

    fn player(id: &str, name: &str, ready: bool, disconnected: bool) -> HandoffPlayer {
        HandoffPlayer {
            id: id.into(),
            name: name.into(),
            ready,
            disconnected,
        }
    }

    #[test]
    fn round_trip_keeps_the_roster_pending_turn_and_apples() {
        let config = GameConfig::default();
        let owners = vec!["1".into(), "2".into()];
        let mut round = Round::new(config, owners.clone(), 42).unwrap();
        let dealt_head = round.game().snakes()[0].head();
        let tail_before = round.game().snakes()[0].tail();
        round.tick();
        round.set_direction("1", Direction::Down);

        let apples = round.game().apples().to_vec();
        let head = round.game().snakes()[0].head();
        let segments: Vec<Point> = round.game().snakes()[0].segments().collect();
        assert_ne!(head, dealt_head);
        assert_eq!(
            round.game().snakes()[0].pending_direction(),
            Some(Direction::Down)
        );

        let players = vec![
            player("1", "Ada", true, false),
            player("2", "Bea", true, true),
        ];
        let handoff = Handoff::capture(4, 8, 11, &players, Some(&round));
        assert_eq!(handoff.viewnum, 4);
        assert_eq!(handoff.seq, 8);
        let encoded = serde_json::to_string(&handoff).unwrap();
        assert!(encoded.contains(r#""pending_direction":"down""#));
        let handoff: Handoff = serde_json::from_str(&encoded).unwrap();

        let restored = handoff.restore();
        assert_eq!(restored.viewnum, 4);
        assert_eq!(restored.seq, 8);
        assert_eq!(restored.next_id, 11);
        assert_eq!(restored.players, players);

        let mut round = restored.round.expect("the round was running");
        assert_eq!(round.owners(), owners.as_slice());
        assert_eq!(round.game().board().width, config.board.width);
        assert_eq!(round.game().board().height, config.board.height);
        assert_eq!(round.game().apple_count(), config.apple_count);
        assert_eq!(round.game().apples(), apples.as_slice());
        assert_eq!(round.game().status(), Status::Running);
        assert_eq!(round.game().head_on(), None);

        let snake = &round.game().snakes()[0];
        assert_eq!(snake.segments().collect::<Vec<_>>(), segments);
        assert_eq!(snake.direction(), Direction::Right);
        assert_eq!(snake.pending_direction(), Some(Direction::Down));
        assert!(snake.is_alive());
        let occupied: HashSet<_> = snake.segments().collect();
        for cell in &occupied {
            assert!(snake.occupies(*cell));
        }
        assert!(!snake.occupies(tail_before) || occupied.contains(&tail_before));
        let target = snake.next_head();
        assert_eq!(target, (head.0, head.1 + 1));

        let fresh = Round::new(config, owners, 42).unwrap();
        assert_eq!(fresh.game().snakes()[0].head(), dealt_head);
        assert!(fresh.game().snakes()[0].pending_direction().is_none());
        assert_ne!(
            round.game().snakes()[0].head(),
            fresh.game().snakes()[0].head()
        );

        round.tick();
        assert_eq!(round.game().snakes()[0].head(), target);
        assert!(round.game().snakes()[0].pending_direction().is_none());
    }

    #[test]
    fn restore_installs_a_dealt_board_without_calling_round_new() {
        let players = vec![player("a", "Ada", false, false)];
        let waiting = Handoff::capture(1, 0, 5, &players, None);
        let restored = waiting.restore();
        assert!(restored.round.is_none());
        assert_eq!(restored.next_id, 5);
        assert_eq!(restored.players, players);

        let apples = vec![(4, 4), (1, 8)];
        let game = Game::restore(
            Board {
                width: 10,
                height: 10,
            },
            5,
            vec![
                Snake::restore(
                    vec![(2, 2), (1, 2), (0, 2)],
                    Direction::Right,
                    Some(Direction::Up),
                    true,
                ),
                Snake::restore(vec![(7, 7), (8, 7), (9, 7)], Direction::Left, None, false),
            ],
            apples.clone(),
            Status::Winner(0),
            Some(((3, 2), (3, 3))),
        );
        let round = Round::restore(game, vec!["a".into(), "b".into()]);
        let handoff = Handoff::capture(
            2,
            3,
            9,
            &[
                player("a", "Ada", true, false),
                player("b", "Bea", false, true),
            ],
            Some(&round),
        );
        let handoff: Handoff =
            serde_json::from_str(&serde_json::to_string(&handoff).unwrap()).unwrap();
        let restored = handoff.restore();
        let round = restored.round.unwrap();
        assert_eq!(round.game().apples(), apples.as_slice());
        assert_eq!(round.game().apple_count(), 5);
        assert_eq!(round.game().status(), Status::Winner(0));
        assert_eq!(round.game().head_on(), Some(((3, 2), (3, 3))));
        assert_eq!(round.owners(), ["a", "b"]);
        let snakes = round.game().snakes();
        assert_eq!(snakes[0].pending_direction(), Some(Direction::Up));
        assert_eq!(snakes[0].next_head(), (2, 1));
        assert!(snakes[0].occupies((2, 2)));
        assert!(!snakes[0].occupies((3, 2)));
        assert!(!snakes[1].is_alive());
        assert_eq!(snakes[1].direction(), Direction::Left);
        assert!(snakes[1].pending_direction().is_none());
        assert_eq!(
            snakes[1].segments().collect::<Vec<_>>(),
            [(7, 7), (8, 7), (9, 7)]
        );
    }
}

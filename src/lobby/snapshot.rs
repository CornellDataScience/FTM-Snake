//! Builds the browser's view of a round.
use crate::{
    game::Game,
    protocol::{GameState, SnakeState},
};

use super::Player;

pub(super) fn snapshot(game: &Game, owners: &[String], players: &[Player]) -> GameState {
    let board = game.board();
    let snakes = game.snakes().iter().zip(owners);
    GameState {
        tick: game.ticks(),
        width: board.width,
        height: board.height,
        snakes: snakes
            .map(|(snake, id)| {
                let player = players.iter().find(|p| p.id == *id);
                SnakeState {
                    id: id.clone(),
                    name: player.map(|p| p.name.clone()).unwrap_or_default(),
                    segments: snake.segments().collect(),
                    alive: snake.is_alive(),
                    score: snake.length() as u32,
                    disconnected: player.is_none_or(|p| p.disconnected),
                }
            })
            .collect(),
        apples: game.apples().to_vec(),
    }
}

# View server, snapshot, and browser

Three pieces, none of them the running game loop. The other half is [primary-backup-runtime-plan.md](primary-backup-runtime-plan.md). It pings this view server, sends this snapshot to the backup, and honors `player_id` on join. Do not edit [`src/server/`](../src/server/mod.rs), [`src/lobby/mod.rs`](../src/lobby/mod.rs), or [`src/consensus/`](../src/consensus/mod.rs).

## Contract

These shapes are fixed. The primary/backup runtime consumes them and does not redesign them.

A game server pings about every 100 ms:

```json
{"type":"ping","id":"s1","url":"ws://127.0.0.1:8080"}
```

Reply:

```json
{"type":"view","viewnum":1,"role":"primary","primary":{"id":"s1","url":"ws://127.0.0.1:8080"},"backup":null}
```

`role` is `primary` or `backup`. `backup` is `null` when that slot is empty. `viewnum` only increases. A browser sends `{"type":"primary"}`, reads one reply, and closes: `{"type":"contact","viewnum":1,"url":"ws://127.0.0.1:8080"}`, or `{"type":"error","message":"no primary"}`. Promote a silent primary after 500 ms. The primary/backup runtime stops serving after 300 ms without a view.

`src/handoff.rs` is this plan's module. The primary/backup runtime serializes it between primary and backup and does not edit the file.

```rust
pub struct Handoff {
    pub viewnum: u64,
    pub seq: u64,
    pub next_id: u64,
    pub players: Vec<HandoffPlayer>, // id, name, ready, disconnected
    pub round: Option<HandoffRound>,
}
```

`HandoffRound` carries the board size, apple target, owners, apples, status, head-on cells, and each snake's segments, direction, pending direction, and alive flag. No outbox and no `StdRng`. Occupancy is rebuilt from segments. `Handoff::capture` reads a roster plus a `Round`. `Handoff::restore` installs that state. It must not call [`Round::new`](../src/round.rs), which deals a new board.

[`Join`](../src/protocol.rs) gains `player_id: Option<String>`, with the same field in [`web/src/protocol.ts`](../web/src/protocol.ts). Absent means a new player. Present means reattach that roster id. The primary/backup runtime implements the reattach. This plan only adds the field and sends it.

## Work

**View server.** A pure state machine, tested without sockets: first registrant is primary, second is backup, a third is rejected, a silent primary is promoted, an empty backup slot is filled by the next registrant, and `viewnum` only increases. A thin WebSocket binary around it. Ping replies are the only membership protocol. Nothing is pushed or written to disk.

```sh
cargo run --bin view -- --listen 0.0.0.0:8090
```

**Snapshot.** Add the getters this needs. [`Snake`](../src/snake.rs) does not currently expose `direction` or `pending_direction`. Add `restore` constructors on `Snake`, `Game`, and `Round` that install the handed-off fields and rebuild occupancy. Declare `pub mod view` and `pub mod handoff` in [`src/lib.rs`](../src/lib.rs). The primary/backup runtime does not edit `lib.rs`.

Test that a roster, `next_id`, and a round with a pending turn survive a round trip and the board is not rerolled. Apples in the snapshot stay put. A later tick on the restored round may use a fresh RNG.

**Browser.** `--NONE` is unchanged: the Lobby IP field is the game server. Add a checkbox, default off, that means "this address is the view server." When it is on, send `{"type":"primary"}`, open the game socket at `contact.url`, and do that again only when the game socket closes. Then `join` with the stored `player_id` and resend the last direction. No standing view socket. `input_applied` stays unused.

## Done when

View-server unit tests pass, and a manual client can ping two ids and then ask who the primary is. A handoff round trip keeps a pending turn. With the checkbox on, the page follows `contact` and sends `player_id` on the next join. `cargo test` for `--NONE` still passes.
# Primary/backup runtime

Turn `--PB` into the running primary and backup. The other half is [view-snapshot-browser-plan.md](view-snapshot-browser-plan.md). It owns the view server, the `Handoff` type, and the browser checkbox. Do not edit those, and do not edit [`src/lobby/mod.rs`](../src/lobby/mod.rs), [`src/game.rs`](../src/game.rs), [`src/snake.rs`](../src/snake.rs), [`src/round.rs`](../src/round.rs), [`src/lib.rs`](../src/lib.rs), or [`src/consensus/`](../src/consensus/mod.rs). Copy the lobby rules into the new runtime instead of calling [`lobby::run`](../src/lobby/mod.rs).

## Contract

Speak the JSON defined in the view, snapshot, and browser plan. Do not put view messages in [`src/protocol.rs`](../src/protocol.rs).

Ping about every 100 ms:

```json
{"type":"ping","id":"s1","url":"ws://127.0.0.1:8080"}
```

The reply is `{"type":"view","viewnum":1,"role":"primary","primary":{"id":"...","url":"..."},"backup":null}`. `role` is `primary` or `backup`. `backup` is `null` when empty. `viewnum` only increases. The view promotes a silent primary after 500 ms. Stop serving when no view has arrived for 300 ms, and close game sockets.

`Handoff` lives in `src/handoff.rs`, which the view, snapshot, and browser plan writes. Serialize that struct to the backup. Do not invent a second snapshot. `capture` reads the roster and round. `restore` rebuilds them and must already avoid [`Round::new`](../src/round.rs). Until `capture` exists, tests can build a `Handoff` by hand.

`Join` will have `player_id: Option<String>`. If it matches a roster entry, reattach that player's outbox and do not allocate a new id. If it is absent, allocate from `next_id` as the lobby does today.

The primary-to-backup message is this plan's. The view server never sees it.

```json
{"type":"snapshot","handoff":{}}
{"type":"ack","viewnum":1,"seq":4}
```

The backup stores a snapshot only when `viewnum` matches its current view and `seq` is newer, then acks. Anything older is ignored.

This plan can run before the view binary exists. Answer local pings with a fixed `role: primary`, then point `--view` at the real server.

## Work

Put the runtime in `src/server/pb.rs` and call it from the `--PB` arm of [`server::run`](../src/server/mod.rs). Add `--id` and `--view`, valid only with `--PB`. Keep `SNAKE_BIND_ADDRESS` as the listen address. Update the placeholder test so `--PB` is no longer expected to fail before binding. Leave the `--PAXOS` assertion as it is.

Only the primary runs the match, with the same rules as `--NONE`: join, at least two players, everyone ready starts the round, directions apply on the next 100 ms tick, disconnected snakes keep their last direction. Hold outboxes locally. They are not part of `Handoff`.

After each lobby change or tick, `capture` a handoff, send it to the backup URL from the latest view, and wait for the ack before `welcome`, `lobby`, `state`, or `game_over`. A join's oneshot reply waits too, so a client never keeps an id the backup does not have. With no backup, publish immediately. When a backup appears, send the current handoff before the next step.

The backup does not tick and does not accept players. It accepts the snapshot connection, stores the newest handoff, and acks. When a ping says `role` is `primary`, `restore` that handoff and start serving. A fresh RNG is only for apples spawned after promotion.

Serve only while the latest view says `primary` and is less than 300 ms old. Stepping down closes game sockets.

```sh
SNAKE_BIND_ADDRESS=0.0.0.0:8080 cargo run --bin server -- --PB --id s1 --view ws://127.0.0.1:8090
SNAKE_BIND_ADDRESS=0.0.0.0:8081 cargo run --bin server -- --PB --id s2 --view ws://127.0.0.1:8090
```

The view server listens on `0.0.0.0:8090`.

## Tests

- The stored handoff is the latest acked `seq` for the current `viewnum`. An older `seq` or an old `viewnum` is ignored.
- A join with an existing `player_id` does not advance `next_id`.
- `--PAXOS` still exits with "not implemented yet."

## Done when

Two `--PB` processes and the view server are running. Players join through the view address with the view-server checkbox on. Stopping the primary makes the backup the primary, and the browser rejoins the same ids. A step the backup never acked is gone. Both servers dying loses the match.

Update [`README.md`](../README.md) and [`docs/server.md`](server.md) with those commands and those limits. Leave the Multi-Paxos sections as they are.

```mermaid
sequenceDiagram
  participant V as ViewServer
  participant P as Primary
  participant B as Backup
  participant C as Client
  P->>B: Handoff seq n
  B->>P: Ack seq n
  P->>C: state
  Note over P: lease expires and sockets close
  B->>V: ping
  V->>B: you are primary
  C->>V: who is primary
  V->>C: the old backup
  C->>B: join with player_id and last direction
```

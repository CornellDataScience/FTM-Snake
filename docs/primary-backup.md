# Primary/backup

Two game servers share one match. A separate view server tells them which one
is primary. Only the primary runs the game and talks to players. The backup
keeps the latest snapshot and becomes primary if the old one goes quiet.
`--NONE` is unchanged and does not use any of this. `--PB` runs the game
servers.

This is not Multi-Paxos. There is no ballot, no quorum, and no replicated log.
There is one backup. A step the backup never acknowledged is gone when the
primary stops. If both game servers stop, the match is gone. The view server
keeps nothing on disk.

## Roles

- **View server**: remembers at most two game servers. It answers pings and
  tells a browser where the primary is. It does not see players, moves, or
  snapshots, and it pushes nothing.
- **Primary**: the game server whose latest view says `primary`. It runs the
  same match rules as `--NONE` and sends each new snapshot to the backup.
- **Backup**: the other registered game server. It stores a newer snapshot and
  acknowledges it. It does not tick and does not accept players until a ping
  says it is primary.
- **Browser**: with the view-server checkbox off, the Lobby IP is the game
  server, as in `--NONE`. With it on, the page asks the view server for the
  primary and opens that address.

## Membership

A game server pings about every 100 ms with its id and the WebSocket URL where
it accepts players. The reply names the current view: a `viewnum`, that
server's role, the primary, and the backup. The backup is empty until a second
server registers.

The first id to register is primary. The next is backup. A third is rejected
until a slot is empty. Pinging again refreshes that server's URL and the time
it was last heard from. `viewnum` starts at 1 and only increases, and only when
the primary itself changes.

A primary that has not pinged for 500 ms is replaced by its backup, if that
backup has been heard from more recently. The old primary can return later as
the backup. If both have gone silent, the next registrant becomes primary.
Asking who the primary is uses the same clock: the answer already reflects a
promotion.

A browser sends one "who is primary?" question, reads one reply, and closes.
The reply is the primary's player URL, or an error when there is no primary.
The page does not keep a view socket open.

## Snapshot

After a lobby change or a tick, the primary captures a handoff: the view
number, a sequence number, the next player id, the roster, and the round if
one is running. The roster is each player's id, name, readiness, and whether
they are disconnected. The round is the board size, apple target, owners,
apples, match status, head-on cells, and each snake's segments, direction,
pending direction, and alive flag.

Sockets are not in the snapshot. Each server keeps its own outgoing queues.
The random stream is not in it either. Restoring a handoff puts the snakes and
apples back where they were; it does not deal a new board. Occupancy is rebuilt
from the segments, so a pending turn is still the next move. Apples spawned
after promotion come from a fresh stream.

The primary sends that handoff to the backup URL from the latest view. The
backup keeps it only when the view number matches and the sequence is newer,
then acknowledges that view and sequence. Anything older is ignored. The
primary waits for the acknowledgment before it sends `welcome`, `lobby`,
`state`, or `game_over`. With no backup, it publishes immediately. A join's
reply waits too, so a client never keeps an id the backup does not have.

## Players and takeover

Join is the same message as `--NONE`, plus an optional `player_id`. Absent
means a new player and the next id is allocated. Present means reattach that
roster entry instead of allocating one. `--NONE` ignores the field.

The browser stores the id from `welcome` and the last direction it sent. If the
game socket closes while the view-server checkbox is on, the page asks who the
primary is again, opens that URL, joins with the stored id, and sends the last
direction again. `input_applied` stays unused.

The backup does not serve while it is backup. When a ping says it is primary,
it restores the newest acknowledged handoff and starts serving. It stops
serving if the latest view is not `primary` or is older than 300 ms, and it
closes its game sockets. The view server itself promotes after 500 ms, so a
quiet primary has already stepped down before its backup is told to take over.

## When the backup stops

The view server only replaces a silent *primary*, so a dead backup stays in the
view. The primary waits at most 200 ms for an ack. If none comes, it publishes
anyway and skips that backup for 1 s before trying again. Steps published that
way are not on any backup. A backup that comes back gets the whole match on the
next step, since every snapshot is the full state.

After a takeover, lobby players have 3 s to rejoin before they are dropped.
During a round they stay listed until it ends, as in `--NONE`.

## Files

- `src/primary_backup/view.rs`: who is primary and who is backup.
- `src/primary_backup/handoff.rs`: the snapshot and its capture and restore.
- `src/primary_backup/server.rs`: the view server's WebSocket listener.
- `src/bin/view.rs`: the `view` command.
- `src/server/pb/`: the `--PB` runtime. `node.rs` owns the match and the role,
  `replica.rs` is the snapshot/ack link, `ping.rs` talks to the view server, and
  `connection.rs` is one player's socket.
- `web/`: the checkbox, the one-shot primary lookup, and rejoin.
- `Snake`, `Game`, and `Round` expose the getters and restore constructors the
  snapshot needs. `Join` carries optional `player_id`.

`crate::view` and `crate::handoff` are the same modules.

## Run and check

```sh
cargo run --bin view -- --listen 0.0.0.0:8090
cargo run --bin server -- --NONE
cargo test --all-targets
```

The view server listens on `0.0.0.0:8090`. Two game servers listen on their
own ports and ping it:

```sh
SNAKE_BIND_ADDRESS=0.0.0.0:8080 cargo run --bin server -- --PB --id s1 --view ws://127.0.0.1:8090
SNAKE_BIND_ADDRESS=0.0.0.0:8081 cargo run --bin server -- --PB --id s2 --view ws://127.0.0.1:8090
```

Each game server tells browsers to use the address it reached the view server
from, so across a LAN give `--view` the view machine's LAN address. See
[the server guide](server.md).

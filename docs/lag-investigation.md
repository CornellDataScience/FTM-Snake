# Lag investigation (Dec 8, 2026)

Question: the live server (`wss://54-175-20-237.sslip.io`, EC2 us-east-1, `--PAXOS --nodes 5`,
45 x 45, 10 ticks/s) still feels laggy even though it is on WebSockets. What contributes?
Measured with `tools/lagbot.mjs` (2 bots, 60 s rounds on the live server while nobody else was
connected) and a local release server.

## Where the time goes

| Piece | Measured |
| --- | --- |
| Server cadence (box in the cloud to EC2, no VPN) | states every 100.0 ms (p50); lateness p50 1 ms, p95 23 ms |
| WebSocket ping, Mac on Wi-Fi + WARP (n=100) | min 20, p50 23, p95 52, max 53 ms |
| WebSocket ping, cloud box, no VPN (n=100) | min 24, p50 35, p95 43, max 50 ms |
| State lateness vs the 100 ms clock, **Mac** | p50 10, p95 **79**, p99 108, max 129 ms |
| State lateness vs the 100 ms clock, cloud box | p50 1, p95 **23**, p99 52, max 132 ms |
| Mac Wi-Fi first hop (ping to the gateway, 60 pkts) | avg 13, min 3, max 88, stddev **20** ms, 0% loss |
| Turn press -> turn visible (random phase), local `--NONE` | p50 48, p95 100 ms |
| Same, local `--PAXOS --nodes 5` | p50 76, p95 121 ms |
| Same, live, Mac | p50 116, p95 173 ms |
| Same, live, cloud box | p50 101, p95 154 ms |
| Browser frames (headless Chrome, local, cluster panel on) | 16.7 ms every frame; 1 of 2453 frames over 25 ms (max 67 ms) |

Conclusions:

- The server is not the bottleneck. Ticks leave on a steady 100 ms clock, CPU is about 2%, and
  `TCP_NODELAY` is already set on accepted sockets (`src/server/mod.rs`). From a cloud box with no
  VPN, jitter is small.
- The Mac's own path is. Its Wi-Fi hop alone has a 20 ms standard deviation with spikes to 88 ms,
  and WARP (MASQUE, colo EWR) was on during the test, so you get about 80 ms of p95 lateness
  versus about 23 ms elsewhere. The client's jitter buffer answers that with a 90-100 ms delay.
  Cisco AnyConnect's processes were running but `vpn state` did not report a connection, so its
  effect was not isolated. Disconnecting WARP and rerunning `tools/lagbot.mjs` is the direct test.
- Rendering is fine. The cluster panel's DOM work does not drop frames.
- `--PAXOS` adds about 28 ms to a turn compared with `--NONE` (the proposal batch closes on the
  100 ms deadline, then two simulated hops of 2-8 ms each and the 10 ms cluster step).
- Every turn is bounded by the 10 Hz game: on average about 50 ms waiting for the next tick, one
  RTT, plus the playout delay. That is inherent to the design, not a bug.

## Payload

State messages are about 450-550 B with 2 snakes (about 4 KB/s per player). The Paxos cluster view
is about 5.5 KB at 3.3 per second, which is **about 80%** of the roughly 18 KB/s each player
receives. It is cheap at these RTTs, but it shares a TCP stream with the moves. The cluster view and
the state are almost never sent in the same tick (views are every 30 cluster steps, a move executes
about 10-20 steps after each 100 ms deadline), so reordering them gains nothing.

## Client playout note

`web/src/playout.ts` chooses a delay of p95 lateness + 15 ms (minimum 20 ms), but sliding a snake
from one state to the next needs the *next* state to have already arrived, which takes a full
100 ms step. In an offline simulation (60 fps frames, states every 100 ms) the position ran at the
maximum 1.15x speed almost all the time and waited at the newest state about once per step, even
on a perfect network. It behaves like "start the slide when the state arrives", which is the
lowest-latency choice. Making it fully jitter-proof would need a delay of 100 ms + p95 + margin,
about 80-100 ms more latency, so it was left alone.

## Not changed (options)

- Predict your own snake locally (move your head on keypress, reconcile with the server): hides the
  RTT, tick wait and playout delay for your own snake (roughly 150-250 ms). Real work, with
  rubber-banding risk on reversals, eating and collisions.
- Raise the tick rate or send two half-steps: smoother and faster to react, but it changes the
  game speed and the Paxos tick (`TICK_MS`), and every client buffer.
- Shrink or slow the cluster view (delta log windows, 1-2 Hz, or send it only to players who have
  the panel open): saves about 14 KB/s per player, changes what the panel shows.
- Lower the simulated Paxos latency (`MIN_LATENCY_MS`/`MAX_LATENCY_MS` in
  `src/consensus/cluster.rs`): about 5-10 ms, but the demo animation gets harder to read.
- Shorter jitter window or p90 instead of p95 in the playout: about 15-20 ms less delay, more
  stutter on a jittery link.
- Move players off the Wi-Fi/VPN path (wired, or WARP split-tunnel for `sslip.io`): the biggest
  measured win.

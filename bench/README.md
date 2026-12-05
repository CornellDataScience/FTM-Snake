# Benchmarks: `--NONE` vs `--PAXOS` vs `--PB`

Timing tests for the three server modes. Bots play like browsers: they send a
heartbeat every 25 ms, ready up, steer to stay alive and press keys at random
moments. The harness records the wall-clock arrival of every `state` message.

All results below come from one Apple M2 laptop, with every process on the
same machine.

## Layout

| Path | What it is |
|---|---|
| `harness/bench.py` | Bots, process control and stats. Steady state and failovers on the **unmodified** servers. |
| `harness/fastest.py` | Maximum tick rate with the 100 ms tick removed. |
| `harness/delays.py` | PB (ack and no-ack) and Paxos under added server-to-server delay. |
| `harness/nack.py` | No-ack PB: replication loss, backup lag and rollback on failover. |
| `harness/proxy.py` | TCP proxy that delays each direction by a fixed number of ms. |
| `patches/` | Changes applied to throwaway server copies (see below). |
| `setup.sh` | Copies both checkouts, applies `patches/` and builds release binaries. |
| `results/` | Raw logs and JSON from the runs summarized here. |

The patches only ever go into copies. `setup.sh` never modifies a checkout.

| Patch | Applied to | Adds |
|---|---|---|
| `paxos` | `main` | `SNAKE_UNCAPPED`, `SNAKE_TICK_MS`, `SNAKE_LAT_MIN/MAX` knobs; `BENCH` tick counter |
| `pb_ack` | `primary-backup` | `SNAKE_UNCAPPED`, `SNAKE_ADVERTISE` (route PB traffic through the proxy); `BENCH` counter |
| `pb_noack` | `primary-backup` | Same as `pb_ack`, plus the primary never waits for the backup's ack |
| `pb_noack_stats` | `primary-backup` | `pb_noack` plus replication counters (`REPL`, `SEQ`, `STORED` lines) |
| `pb_noack_stats_t2` | `primary-backup` | `pb_noack_stats` with a 2 s ack timeout instead of 200 ms |

## Running

Requirements: Rust, and Python 3.12 with `websockets` (`pip install websockets`).

```sh
# 1. Build both checkouts normally (bench.py runs their own binaries).
(cd ~/FTM-Snake/FTM-Snake && git checkout main && cargo build --release --bins)
(cd ~/PBFTM/FTM-Snake && git checkout primary-backup && cargo build --release --bins)

# 2. Build the patched copies (about 2 minutes).
PAXOS_REPO=~/FTM-Snake/FTM-Snake PB_REPO=~/PBFTM/FTM-Snake bench/setup.sh

# 3. Run whatever you need.
cd bench/harness
python3 bench.py steady release 45      # 10 ticks/s: rate, jitter, input lag, CPU
python3 bench.py paxos_fail debug 15    # destroy the Paxos leader 15 times
python3 bench.py pb_fail debug 15       # kill the PB primary 15 times
python3 fastest.py 8                    # uncapped tick rate
python3 delays.py sweep                 # all modes at 0/5/20/50 ms delay
VARIANT=pb_noack_stats_t2 python3 nack.py   # no-ack loss and rollback
```

Environment variables: `PAXOS_REPO`, `PB_REPO`, `BENCH_WORK` (patched copies,
default `/tmp/snakebench-work`) and `BENCH_OUT` (results, default
`bench/results`). The tests use ports 18080–18092 and 18191–18192 on 127.0.0.1.

## Results

### Normal play (10 ticks/s, debug build, 45 s per mode)

| Mode | Ticks/s | Tick jitter (SD) | p99 tick | Input → screen (avg / p95) | CPU |
|---|---|---|---|---|---|
| `--NONE` | 10.0 | 1.9 ms | 104 ms | 59 / 93 ms | 2.9% |
| `--PB` | 10.0 | 1.8 ms | 105 ms | 60 / 94 ms | 4.4% |
| `--PAXOS`, 3 nodes | 10.0 | 10.8 ms | 127 ms | 78 / 135 ms | 9.0% |
| `--PAXOS`, 5 nodes | 9.9 | 10.9 ms | 137 ms | 81 / 132 ms | 10.1% |
| `--PAXOS`, 9 nodes | 9.9 | 8.9 ms | 133 ms | 82 / 134 ms | 12.2% |

The release build gives the same timing and 2–3% CPU for Paxos.

### Failover (15 crashes each, debug build)

| | Freeze (avg / median / range) | Snakes moving with no player connected |
|---|---|---|
| Paxos, leader destroyed | 628 / 601 / 493–802 ms | never |
| PB, primary SIGKILLed | 787 / 667 / 544–1099 ms | 4 of 15 times, 3–4 cells |

PB's slow case (about 1.09 s) is a race. The browser waits
`RECONNECT_DELAY_MS` (500 ms) before asking the view server for the primary,
and the view server also waits `PRIMARY_SILENCE` (500 ms) before promoting the
backup. When the browser asks first, it gets the dead primary, fails, and waits
another 500 ms. The new primary keeps ticking meanwhile, so snakes move with
nobody steering.

### Uncapped tick rate (release build)

| Mode | Max ticks/s | Time per tick |
|---|---|---|
| `--NONE` | ~227,000 | 4.4 µs |
| `--PAXOS`, 3 / 5 / 9 nodes | ~12,000 / 10,700 / 9,500 | 83–106 µs |
| `--PB` (ack) | ~3,900 | 253 µs |
| `--PB` (no-ack) | ~90,000–130,000 | — |

The Paxos cluster is simulated in one process, so its 5–25 ms network delays
cost no wall time in these runs. Ack PB is limited by a real WebSocket round
trip and a full JSON snapshot on every tick.

### Server-to-server delay (release build)

Input → screen at 10 ticks/s:

| One-way delay | Paxos (5 nodes) | PB ack | PB no-ack |
|---|---|---|---|
| 0 ms | 63 ms | 56 ms | 54 ms |
| 5 ms | 65 ms | 57 ms | 55 ms |
| 20 ms | 84 ms | 93 ms | 62 ms |
| 50 ms | 159 ms (p99 tick 204 ms) | unstable: 9.3 ticks/s, p99 tick 303 ms | 63 ms |

Maximum tick rate (Paxos measured per simulated second):

| One-way delay | Paxos | PB ack | PB no-ack |
|---|---|---|---|
| ~0 ms | 490 | 3,350 | ~90,000 |
| 5 ms | 99 | 79 | ~97,000 |
| 20 ms | 25 | 21 | ~133,000 |
| 50 ms | 9.9 | — (ran mostly without a backup) | ~115,000 |

Paxos and ack PB both manage about one tick per round trip. At 50 ms neither
can hold 10 ticks/s.

### No-ack PB: loss and rollback

"Rollback" is the primary's last `SEQ` minus the snapshot the backup restored.
The bots saw the same numbers.

**200 ms ack timeout (current code):**

| One-way delay | States never stored by backup | Sends timed out | Rollback if it crashes (avg / p95 / max) | Measured over 8 crashes |
|---|---|---|---|---|
| 0 ms | 0% | 0% | 0 / 0 / 0 | 0 |
| 20 ms | 0.5% | 0% | 0 / 0 / 0 | 0 |
| 50 ms | 92% | 100% | 7.0 / 12 / 17 ticks | 8.1 avg (1–13) |
| 100 ms | 100% | 100% | whole match | match lost 8/8 |
| 150 ms | 100% | 100% | whole match | match lost 8/8 |

**2 s ack timeout:**

| One-way delay | States never stored by backup | Sends timed out | Rollback if it crashes (avg / p95 / max) | Measured over 8 crashes |
|---|---|---|---|---|
| 0 ms | 0% | 0% | 0 / 0 / 0 | 0 |
| 20 ms | 0.5% | 0% | 0 / 0 / 0 | 0 |
| 50 ms | 4.5% | 0% | 0.6 / 1 / 6 | 0.5 avg |
| 100 ms | 52% | 0% | 1.7 / 2 / 9 | 0.75 avg |
| 150 ms | 68% | 0% | 2.7 / 4 / 11 | 1.4 avg |

At 100–150 ms with the longer timeout, many states never reach the backup
because the sender skips straight to the newest snapshot. That costs nothing,
since every snapshot holds the whole match.

## Findings worth acting on

1. **The 200 ms `ACK_TIMEOUT` (`src/server/pb/replica.rs`) breaks PB at about
   50 ms one-way.** A timeout drops the link, and a fresh link needs a WebSocket
   handshake plus a snapshot round trip, which can't fit in 200 ms. Ack PB
   stalls; no-ack PB updates its backup only about once a second, and not at
   all at 100 ms or more.
2. **The browser's reconnect delay races the view server's promotion delay**
   (both 500 ms). Make `RECONNECT_DELAY_MS` shorter than `PRIMARY_SILENCE`, or
   retry quickly when the lookup returns a dead server.
3. **After a takeover, the new primary ticks before players have rejoined.**
   Waiting for players, or for the end of the rejoin grace period, would stop
   snakes moving blind.
4. **No-ack replication with a longer timeout** is as fast as `--NONE` at every
   delay tested, and lost no ticks at 20 ms or less.

## Caveats

- Everything ran on one machine. Delays were added only between PB servers
  (through `proxy.py`) or inside the Paxos simulation, never between browsers
  and servers.
- Failover tests use the bot's view: the time from its last board before the
  crash to the first board where its snake moves again.
- Client-side rollback readings are sometimes impossible (90–293 ticks). That
  happens when a snake revisits a cell from earlier in the round. Use the
  server-side `rollback_ticks` instead.

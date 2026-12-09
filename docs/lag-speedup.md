# Making the game feel fast (lag-speedup)

Follow-up to `lag-investigation.md`. That note showed the server is not the bottleneck: the Mac's
Wi-Fi hop (ping stddev about 20 ms) and WARP add the jitter, and the client then waits for it.
This note covers how other real-time games hide that, what was built, and what it measured.

## How other games hide latency

- **Predict your own entity, reconcile with the server** (Gambetta, "Client-Side Prediction and
  Server Reconciliation", gabrielgambetta.com/client-side-prediction-server-reconciliation.html).
  Valve's Source engine does the same with `usercmd`s (developer.valvesoftware.com/wiki/Source_Multiplayer_Networking).
  Smooth the correction instead of snapping (4AM Games, "Smooth reconciliation").
- **Interpolate everyone else, slightly in the past** (Gambetta, "Entity Interpolation"; Source
  `cl_interp` 0.1 s). This is our `playout.ts`.
- **Delay-based netcode vs rollback** (GGPO; Ars Technica "Why rollback netcode is better";
  SnapNet). Our game is deterministic and only changes on a 100 ms tick, so the cheapest form is
  input delay with a target tick: the client says *which tick* the turn applies on.
- **.io snake games** (slither.io protocol notes in ClitherProject; snakey.monster analysis):
  ~47 ms server tick, small binary packets, own snake drawn locally. Our 10 Hz tick is slow, but
  the grid movement makes a higher rate a different game (see "Not done").
- **Slimmer snapshots** (Gaffer on Games, "Snapshot Compression" / "State Synchronization"):
  delta against an acknowledged baseline and keep a jitter buffer.
- **Clock sync** for a client-side tick clock: estimate one-way delay and offset from round
  trips and keep the best samples (lag-compensation write-ups, e.g. abratabia).

## What was built

1. **Tick-targeted turns + own-snake prediction** (opt in with `?predict=1`).
   - Server: states carry `tick`; `direction` may carry `tick` and is held until that tick is
     next (max 12 ticks, 64 held); heartbeats may carry `t`, answered by `pong`. All additive.
   - Client (`web/src/predict.ts`): a `ServerClock` estimates the server's tick clock; your snake
     is drawn from a local simulation, a turn shows at the next cell boundary after the key, each
     authoritative state re-anchors it, and a turn that arrives late is re-aimed one tick later.
   - Lead is `one-way + p95 jitter + 30 - 100` ms, clamped 0-150 (the cell boundary already gives
     about 100 ms of lead), eased at 25 ms/s so the head never jumps.
2. **Slimmer cluster view**: `--cluster-hz` (0.5-10, default unchanged) and `noop:false` omitted.
3. **Tools**: `tools/netem.mjs` (jitter/bandwidth proxy calibrated to the Mac: state lateness
   p50 ~13 / p95 ~71 ms), `tools/lagbrowser.mjs` (headless Chrome, press to visible turn),
   `tools/bench.sh`.

## Measured (local server with `--PAXOS`, headless Chrome through netem, 60 s, live turns only)

| Profile | Mode | press to visible p50 / p95 | own-head stall frames |
|---|---|---|---|
| Mac-like (sd 16, 7% spikes to 95 ms) | default | 146 / 220 ms | 10.7% |
| Mac-like | `?predict=1` | **66 / 115 ms** | 0.6% |
| Harsher (sd 20, 10% spikes to 90 ms) | default | 162 / 235 ms | 11.3% |
| Harsher | `?predict=1` | **65 / 114 ms** | 0.3% |

Turns that never showed: 1 of 81 default vs 0-1 of 79 predicted. Late turns re-aimed: 0 in
these runs (the lead absorbs the jitter). Rendering is not a factor (Chrome frames 16.7 ms).

Cluster view (2 bots, Paxos, jittery link):

| Setting | KB/s per client | state lateness p95 (uncapped) | state lateness p95 (700 kbps cap) |
|---|---|---|---|
| 3.3 Hz (today) | 12-16 | 73 ms | 85-96 ms |
| `--cluster-hz 1` | 7-8 | 62 ms | 63-80 ms |

Bytes drop by about half; latency only improves when the link is bandwidth-constrained
(a 4.4 KB view takes ~50 ms to serialize at 700 kbps, and the moves queue behind it).

## Ranked changes

1. Own-snake prediction + tick targeting: about -80 ms p50 and -105 ms p95; no stalls. Risk:
   medium (rubber-banding on eat/collision is not drawn specially; deaths still come from the
   server). Effort: done; needs a human play test. Server must be deployed first.
2. Take the Mac off WARP for the game host (split tunnel) or use wired: the biggest network win,
   no code. Steps below.
3. `--cluster-hz 1` (or 2): halves bytes, small latency gain on weak links. Risk: the panel
   updates less often (log still current at each view). Effort: a flag in the unit file.
4. Playout tuning: no change. A jitter-proof buffer costs 80-100 ms (see `lag-investigation.md`).
5. Lower Paxos latency constants: 5-10 ms, hurts the demo animation.

## Not done

- **Higher tick rate at constant speed**: movement is one cell per tick, so 2x ticks is 2x speed
  unless the game gets sub-cell movement and every rule (collisions, Paxos tick) changes.
  Prediction already removes most of the tick-wait cost from what the player sees.
- Delta snapshots: states are ~450 B; not worth it.

## WARP split tunnel (read-only check, nothing changed)

`warp-cli` 2026.8 is consumer WARP (no `mdm.xml`, `Switch Locked: false`), mode Exclude, so
excluding the server is allowed. To exclude the game server (run yourself):

    warp-cli tunnel ip add 54.175.20.237
    warp-cli tunnel host add 54-175-20-237.sslip.io     # optional; IP is more reliable
    warp-cli tunnel dump | grep 54.175                  # confirm
    # undo: warp-cli tunnel ip remove 54.175.20.237

Then re-run `node tools/lagbot.mjs wss://54-175-20-237.sslip.io 1 30` and compare lateness. Note
AnyConnect was also running on the Mac; if it is the route in use the exclusion won't help.

## Deploy order

1. Server (`cargo build --release`, restart). Old clients ignore the new fields. Optionally add
   `--cluster-hz 1` to ExecStart.
2. Web build with `?predict=1` available (Netlify, needs approval). Test with the flag, then
   consider making it the default.

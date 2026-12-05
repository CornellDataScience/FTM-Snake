"""Timing harness for FTM-Snake: --NONE vs --PAXOS vs --PB (unmodified servers).

usage: bench.py steady|paxos_fail|pb_fail [debug|release] [seconds|trials]

Bots join like browsers (heartbeat every 25 ms, ready up, steer to survive),
and record wall-clock arrival of every `state` message plus input latency.
"""
import asyncio, json, os, signal, statistics, subprocess, sys, time, random
from collections import deque

import websockets

HERE = os.path.dirname(os.path.abspath(__file__))
# Checkouts of `main` (Paxos) and `primary-backup` (PB), built with cargo.
PAXOS_REPO = os.path.expanduser(os.environ.get("PAXOS_REPO", "~/FTM-Snake/FTM-Snake"))
PB_REPO = os.path.expanduser(os.environ.get("PB_REPO", "~/PBFTM/FTM-Snake"))
# Patched server copies made by ../setup.sh.
WORK = os.path.expanduser(os.environ.get("BENCH_WORK", "/tmp/snakebench-work"))
OUT = os.path.expanduser(os.environ.get("BENCH_OUT", os.path.join(HERE, "..", "results")))
os.makedirs(OUT, exist_ok=True)
DIRS = {"up": (0, -1), "down": (0, 1), "left": (-1, 0), "right": (1, 0)}
OPP = {"up": "down", "down": "up", "left": "right", "right": "left"}
now = time.perf_counter


# ---------------------------------------------------------------- processes
class Proc:
    """A server process whose stdout lines are timestamped as they arrive."""

    def __init__(self, name, argv, env=None):
        self.name, self.lines = name, []
        e = dict(os.environ, **(env or {}))
        self.p = subprocess.Popen(argv, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                                  env=e, text=True, bufsize=1)
        loop = asyncio.get_event_loop()
        self.reader = loop.run_in_executor(None, self._read)

    def _read(self):
        for line in self.p.stdout:
            self.lines.append((now(), line.rstrip()))

    def find(self, text, after=0.0):
        return next((t for t, l in self.lines if t >= after and text in l), None)

    def kill(self, sig=signal.SIGKILL):
        if self.p.poll() is None:
            self.p.send_signal(sig)
        try:
            self.p.wait(timeout=3)
        except subprocess.TimeoutExpired:
            self.p.kill()

    def cpu_seconds(self):
        out = subprocess.run(["ps", "-o", "time=", "-p", str(self.p.pid)],
                             capture_output=True, text=True).stdout.strip()
        if not out:
            return None
        m, s = out.split(":")
        return int(m) * 60 + float(s)


async def wait_for(pred, timeout=10.0, step=0.01):
    end = now() + timeout
    while now() < end:
        if pred():
            return True
        await asyncio.sleep(step)
    return False


# ---------------------------------------------------------------- bot brain
def choose(state, me, current):
    w, h = state["width"], state["height"]
    blocked = set()
    heads = []
    mine = None
    for s in state["snakes"]:
        if not s["alive"]:
            continue
        segs = [tuple(p) for p in s["segments"]]
        blocked.update(segs[:-1])  # tail moves away (unless eating; accept risk)
        if s["id"] == me:
            mine = segs
        else:
            heads.append(segs[0])
    if not mine:
        return None
    hx, hy = mine[0]
    danger = {(x + dx, y + dy) for x, y in heads for dx, dy in DIRS.values()}
    apples = [tuple(a) for a in state["apples"]]

    def free(p):
        x, y = p
        return 0 <= x < w and 0 <= y < h and p not in blocked

    def area(start, limit=200):
        seen, q = {start}, deque([start])
        while q and len(seen) < limit:
            x, y = q.popleft()
            for dx, dy in DIRS.values():
                n = (x + dx, y + dy)
                if n not in seen and free(n):
                    seen.add(n); q.append(n)
        return len(seen)

    best, best_score = None, None
    for d, (dx, dy) in DIRS.items():
        if current and d == OPP[current]:
            continue
        n = (hx + dx, hy + dy)
        if not free(n):
            continue
        room = min(area(n), len(mine) + 30)
        dist = min((abs(n[0] - a[0]) + abs(n[1] - a[1]) for a in apples), default=0)
        score = (room, n not in danger, -dist, d == current)
        if best_score is None or score > best_score:
            best, best_score = d, score
    return best


# ---------------------------------------------------------------- bot
class Bot:
    def __init__(self, name, record):
        self.name, self.record = name, record
        self.player_id = None
        self.current = None
        self.last_dir = None
        self.pending = None  # (sent_at, direction, head_at_send)
        self.prev_head = None
        self.prev_t = None
        self.in_round = False
        self.ws = None
        self.closed = asyncio.Event()
        self.cluster = None
        self.saboteur = False
        self.rounds = 0
        self.dead_rounds = 0

    async def send(self, msg):
        try:
            await self.ws.send(json.dumps(msg))
        except Exception:
            pass

    async def connect(self, url, rejoin=False):
        self.ws = await websockets.connect(url, max_queue=None, open_timeout=3)
        self.closed = asyncio.Event()
        if rejoin and self.player_id:
            await self.send({"type": "join", "name": self.name, "player_id": self.player_id})
            if self.last_dir:
                await self.send({"type": "direction", "direction": self.last_dir})
        else:
            await self.send({"type": "join", "name": self.name})
        asyncio.create_task(self._heartbeat(self.ws))
        asyncio.create_task(self._recv(self.ws))

    async def _heartbeat(self, ws):
        while not self.closed.is_set():
            try:
                await ws.send('{"type":"heartbeat"}')
            except Exception:
                return
            await asyncio.sleep(0.025)

    async def _recv(self, ws):
        try:
            async for raw in ws:
                await self.on(json.loads(raw), now())
        except Exception:
            pass
        self.closed.set()

    async def _turn_later(self, d, delay):
        """A human presses keys at random moments, not right after a frame."""
        await asyncio.sleep(delay)
        if self.pending and self.pending[1] == d and self.pending[0] is None:
            self.pending = (now(), d)
            self.last_dir = d
            await self.send({"type": "direction", "direction": d})

    async def on(self, m, t):
        kind = m["type"]
        if kind == "welcome":
            self.player_id = m["player_id"]
            await self.send({"type": "set_ready", "ready": True})
        elif kind == "lobby":
            me = next((p for p in m["players"] if p["id"] == self.player_id), None)
            if me and not me["ready"] and not self.in_round:
                await self.send({"type": "set_ready", "ready": True})
        elif kind == "role":
            self.saboteur = m["saboteur"]
        elif kind == "cluster":
            self.cluster = (t, m["cluster"])
        elif kind == "game_over":
            self.in_round = False
            self.rounds += 1
            self.prev_head = self.prev_t = None
            self.current = self.pending = None
            self.record.round_end(t)
            await asyncio.sleep(0.05)
            await self.send({"type": "set_ready", "ready": True})
        elif kind == "state":
            st = m["state"]
            snake = next((s for s in st["snakes"] if s["id"] == self.player_id), None)
            if not snake:
                return
            head = tuple(snake["segments"][0])
            if not self.in_round:
                self.in_round = True
                self.record.round_start(t)
            else:
                self.record.state(self, t, head, self.prev_head, snake["alive"])
            # direction actually travelled
            if self.prev_head and snake["alive"]:
                mv = (head[0] - self.prev_head[0], head[1] - self.prev_head[1])
                moved = next((d for d, v in DIRS.items() if v == mv), None)
                if moved:
                    if self.pending and self.pending[0] is not None and moved == self.pending[1]:
                        self.record.latency(t - self.pending[0])
                        self.pending = None
                    self.current = moved
                    if self.pending and self.pending[0] is not None and now() - self.pending[0] > 1.0:
                        self.pending = None
            self.prev_head, self.prev_t = head, t
            if snake["alive"] and not self.pending:
                d = choose(st, self.player_id, self.current)
                if d and d != self.current:
                    self.pending = (None, d)
                    asyncio.create_task(self._turn_later(d, random.uniform(0, 0.08)))


# ---------------------------------------------------------------- recording
class Record:
    def __init__(self):
        self.gaps = []          # inter-state intervals within a round, per bot (s)
        self.lat = []           # input -> visible move (s)
        self.events = []        # (t, label)
        self.state_times = {}   # bot name -> [t]
        self.sim_samples = []   # (wall t, simulated ms) from cluster views
        self.blind = []

    def round_start(self, t): self.events.append((t, "round_start"))
    def round_end(self, t): self.events.append((t, "round_end"))

    def state(self, bot, t, head, prev, alive):
        if bot.prev_t is not None:
            self.gaps.append((bot.name, t, t - bot.prev_t, head, prev))
        self.state_times.setdefault(bot.name, []).append(t)

    def latency(self, dt): self.lat.append(dt)


def pct(xs, p):
    xs = sorted(xs)
    if not xs:
        return float("nan")
    k = (len(xs) - 1) * p / 100
    f = int(k)
    return xs[f] if f + 1 >= len(xs) else xs[f] + (xs[f + 1] - xs[f]) * (k - f)


def summarize(rec, bot_name, window=None):
    gaps = [g for n, t, g, *_ in rec.gaps if n == bot_name
            and (window is None or window[0] <= t <= window[1])]
    if not gaps:
        return {}
    ms = [g * 1000 for g in gaps]
    return {
        "states": len(ms) + 1,
        "ticks_per_s": 1000 / statistics.mean(ms),
        "interval_mean_ms": statistics.mean(ms),
        "interval_sd_ms": statistics.pstdev(ms),
        "p50_ms": pct(ms, 50), "p95_ms": pct(ms, 95), "p99_ms": pct(ms, 99),
        "max_ms": max(ms), "min_ms": min(ms),
        "late_over_120ms": sum(1 for x in ms if x > 120),
    }


def lat_summary(lat):
    ms = [x * 1000 for x in lat]
    if not ms:
        return {}
    return {"n": len(ms), "mean_ms": statistics.mean(ms), "p50_ms": pct(ms, 50),
            "p95_ms": pct(ms, 95), "p99_ms": pct(ms, 99), "max_ms": max(ms)}


# ---------------------------------------------------------------- scenarios
def server_bin(repo, profile):
    return os.path.join(repo, "target", profile, "server")


async def start_bots(url, n=2, rejoin_url=None):
    rec = Record()
    bots = [Bot(f"bot{i}", rec) for i in range(n)]
    for b in bots:
        await b.connect(url)
    return rec, bots


async def steady(mode, profile, seconds, nodes=5, port=18080):
    """Steady-state timing with 2 bots."""
    if mode == "pb":
        return await steady_pb(profile, seconds)
    argv = [server_bin(PAXOS_REPO, profile)]
    if mode == "paxos":
        argv += ["--PAXOS", "--nodes", str(nodes), "--saboteurs", "0"]
    else:
        argv += ["--NONE"]
    srv = Proc(mode, argv, {"SNAKE_BIND_ADDRESS": f"127.0.0.1:{port}"})
    await wait_for(lambda: srv.find("listening"), 5)
    rec, bots = await start_bots(f"ws://127.0.0.1:{port}")
    cpu0, t0 = srv.cpu_seconds(), now()
    # sample simulated vs wall time for paxos
    end = now() + seconds
    while now() < end:
        if bots[0].cluster:
            rec.sim_samples.append((bots[0].cluster[0], bots[0].cluster[1]["time_ms"]))
        await asyncio.sleep(0.1)
    cpu1, t1 = srv.cpu_seconds(), now()
    for b in bots:
        b.closed.set(); await b.ws.close()
    srv.kill(signal.SIGINT)
    return rec, bots, {"cpu_pct": 100 * (cpu1 - cpu0) / (t1 - t0) if cpu0 is not None else None}


class PB:
    def __init__(self, profile, base=18090):
        self.profile, self.base = profile, base
        self.view_url = f"ws://127.0.0.1:{base}"
        self.procs = {}

    async def start_view(self):
        self.view = Proc("view", [os.path.join(PB_REPO, "target", self.profile, "view"),
                                  "--listen", f"127.0.0.1:{self.base}"])
        await wait_for(lambda: self.view.find("listening"), 5)

    async def start(self, sid):
        port = self.base + (1 if sid == "s1" else 2)
        p = Proc(sid, [server_bin(PB_REPO, self.profile), "--PB", "--id", sid,
                       "--view", self.view_url],
                 {"SNAKE_BIND_ADDRESS": f"127.0.0.1:{port}"})
        self.procs[sid] = p
        await wait_for(lambda: p.find("view "), 5)
        return p

    async def lookup(self):
        try:
            async with websockets.connect(self.view_url, open_timeout=2) as ws:
                await ws.send('{"type":"primary"}')
                r = json.loads(await asyncio.wait_for(ws.recv(), 2))
                return r.get("url") if r["type"] == "contact" else None
        except Exception:
            return None

    def primary_id(self):
        # whichever process most recently printed "primary, serving players"
        best = None
        for sid, p in self.procs.items():
            if p.p.poll() is not None:
                continue
            t = p.find("primary, serving players")
            stopped = p.find("stopped serving", after=t or 0) if t else None
            if t and not stopped and (best is None or t > best[0]):
                best = (t, sid)
        return best and best[1]

    def stop(self):
        for p in list(self.procs.values()) + [self.view]:
            p.kill(signal.SIGINT)


async def pb_reconnect_loop(pb, bot, delay=0.5):
    """Mimics web/src/main.ts: on close wait 500 ms, look up primary, rejoin."""
    while True:
        await bot.closed.wait()
        if getattr(bot, "stop", False):
            return
        bot.disconnected_at = now()
        while True:
            await asyncio.sleep(delay)
            url = await pb.lookup()
            if url:
                try:
                    await bot.connect(url, rejoin=True)
                    break
                except Exception:
                    pass


async def pb_setup(profile, nbots=2):
    pb = PB(profile)
    await pb.start_view()
    await pb.start("s1")
    await pb.start("s2")
    await wait_for(lambda: pb.procs["s1"].find("backup is now"), 5)
    url = await pb.lookup()
    rec, bots = await start_bots(url, nbots)
    tasks = [asyncio.create_task(pb_reconnect_loop(pb, b)) for b in bots]
    return pb, rec, bots, tasks


async def pb_teardown(pb, bots, tasks):
    for b in bots:
        b.stop = True; b.closed.set()
        try: await b.ws.close()
        except Exception: pass
    for t in tasks: t.cancel()
    pb.stop()


async def steady_pb(profile, seconds):
    pb, rec, bots, tasks = await pb_setup(profile)
    p = pb.procs[pb.primary_id()]
    cpu0, t0 = p.cpu_seconds(), now()
    await asyncio.sleep(seconds)
    cpu1, t1 = p.cpu_seconds(), now()
    await pb_teardown(pb, bots, tasks)
    return rec, bots, {"cpu_pct": 100 * (cpu1 - cpu0) / (t1 - t0)}


# ---------------------------------------------------------------- failovers
def freeze_after(rec, bot, t_fail, horizon=5.0):
    """Last state before t_fail -> first state after it where the snake moved."""
    rows = [(t, h) for n, t, g, h, p in rec.gaps if n == bot]
    before = [r for r in rows if r[0] <= t_fail]
    if not before:
        return None
    t0, h0 = before[-1]
    after = [r for r in rows if t_fail < r[0] <= t_fail + horizon]
    first_any = after[0][0] if after else None
    moved = next((r for r in after if r[1] != h0), None)
    if not moved:
        return None
    t1, h1 = moved
    cells = abs(h1[0] - h0[0]) + abs(h1[1] - h0[1])
    return {"gap_ms": (t1 - t0) * 1000, "resume_at": t1, "last_before": t0,
            "first_msg_ms": (first_any - t_fail) * 1000 if first_any else None,
            "cells_moved": cells}


async def paxos_failovers(profile, trials, nodes=5, port=18085):
    srv = Proc("paxos", [server_bin(PAXOS_REPO, profile), "--PAXOS", "--nodes", str(nodes),
                         "--saboteurs", "2"], {"SNAKE_BIND_ADDRESS": f"127.0.0.1:{port}"})
    await wait_for(lambda: srv.find("listening"), 5)
    rec, bots = await start_bots(f"ws://127.0.0.1:{port}")
    results = []
    while len(results) < trials:
        # wait for a fresh round to run ~1.5-3 s
        await wait_for(lambda: bots[0].in_round and bots[0].cluster, 20)
        start_rounds = bots[0].rounds
        await asyncio.sleep(random.uniform(1.5, 3.0))
        if bots[0].rounds != start_rounds or not bots[0].in_round:
            continue
        cl = bots[0].cluster[1]
        leader = next((n["id"] for n in cl["nodes"] if n["role"] == "leader"), None)
        sab = next((b for b in bots if b.saboteur), None)
        if leader is None or sab is None:
            await asyncio.sleep(0.5); continue
        t_kill = now()
        await sab.send({"type": "destroy_node", "node_id": leader})
        await asyncio.sleep(3.0)
        if bots[0].rounds != start_rounds:
            continue  # round ended during measurement; discard
        # new leader time from server log (simulated) is also available
        f = freeze_after(rec, bots[0].name, t_kill)
        if f:
            f["detect_to_resume_ms"] = (f["resume_at"] - t_kill) * 1000
            results.append(f)
        # wait for this round to end so every trial starts with a full cluster
        await wait_for(lambda: bots[0].rounds != start_rounds, 60)
    for b in bots:
        b.closed.set(); await b.ws.close()
    srv.kill(signal.SIGINT)
    return results, srv


async def pb_failovers(profile, trials):
    pb, rec, bots, tasks = await pb_setup(profile)
    results = []
    while len(results) < trials:
        await wait_for(lambda: all(b.in_round for b in bots), 20)
        start_rounds = bots[0].rounds
        await asyncio.sleep(random.uniform(1.5, 3.0))
        if bots[0].rounds != start_rounds or not bots[0].in_round:
            continue
        sid = pb.primary_id()
        other = "s2" if sid == "s1" else "s1"
        if not pb.procs[other].find("backup of"):
            await asyncio.sleep(0.5); continue
        backup_proc = pb.procs[other]
        t_kill = now()
        pb.procs[sid].kill(signal.SIGKILL)
        await wait_for(lambda: backup_proc.find("primary, serving players", after=t_kill), 5)
        t_takeover = backup_proc.find("took over", after=t_kill)
        await wait_for(lambda: bots[0].prev_t and bots[0].prev_t > t_kill + 0.05
                       and not bots[0].closed.is_set(), 6)
        await asyncio.sleep(0.5)
        f = freeze_after(rec, bots[0].name, t_kill, horizon=6)
        ended = bots[0].rounds != start_rounds
        if f:
            f["takeover_ms"] = (t_takeover - t_kill) * 1000 if t_takeover else None
            f["reconnected_ms"] = (f["resume_at"] - t_kill) * 1000
            f["round_survived"] = not ended
            results.append(f)
        # restart the dead server so it comes back as backup, then let it sync
        await pb.start(sid)
        await wait_for(lambda: backup_proc.find("backup is now", after=t_kill), 5)
        await asyncio.sleep(1.0)
        if not ended:
            await wait_for(lambda: bots[0].rounds != start_rounds, 60)
    await pb_teardown(pb, bots, tasks)
    return results


# ---------------------------------------------------------------- main
def fmt(d):
    return ", ".join(f"{k}={v:.1f}" if isinstance(v, float) else f"{k}={v}" for k, v in d.items())


async def main():
    what = sys.argv[1]
    profile = sys.argv[2] if len(sys.argv) > 2 else "debug"
    secs = float(sys.argv[3]) if len(sys.argv) > 3 else 60
    out = {}
    if what == "steady":
        for mode, kw in [("none", {}), ("paxos3", {"nodes": 3}), ("paxos5", {"nodes": 5}),
                         ("paxos9", {"nodes": 9}), ("pb", {})]:
            m = "paxos" if mode.startswith("paxos") else mode
            rec, bots, extra = await steady(m, profile, secs, **kw)
            s = summarize(rec, bots[0].name)
            s["lat"] = lat_summary(rec.lat)
            s.update(extra)
            s["rounds"] = bots[0].rounds
            if rec.sim_samples and len(rec.sim_samples) > 2:
                (w0, s0), (w1, s1) = rec.sim_samples[0], rec.sim_samples[-1]
                # only meaningful within one round; take longest monotonic run
                runs, cur = [], [rec.sim_samples[0]]
                for a in rec.sim_samples[1:]:
                    if a[1] >= cur[-1][1]: cur.append(a)
                    else: runs.append(cur); cur = [a]
                runs.append(cur)
                r = max(runs, key=len)
                if r[-1][0] > r[0][0]:
                    s["sim_per_wall"] = (r[-1][1] - r[0][1]) / 1000 / (r[-1][0] - r[0][0])
            out[mode] = s
            print(mode, fmt({k: v for k, v in s.items() if k != "lat"}), flush=True)
            print("   latency", fmt(s["lat"]), flush=True)
    elif what == "paxos_fail":
        res, _ = await paxos_failovers(profile, int(secs))
        out["paxos_fail"] = res
        for r in res: print(fmt({k: v for k, v in r.items() if k not in ("resume_at", "last_before")}), flush=True)
    elif what == "pb_fail":
        res = await pb_failovers(profile, int(secs))
        out["pb_fail"] = res
        for r in res: print(fmt({k: v for k, v in r.items() if k not in ("resume_at", "last_before")}), flush=True)
    with open(os.path.join(OUT, f"{what}_{profile}.json"), "w") as f:
        json.dump(out, f, indent=1, default=str)


if __name__ == "__main__":
    asyncio.run(main())

"""PB (ack vs no-ack) and Paxos under added server-to-server delay.

usage: delays.py sweep | rerun | failover [trials] | synccheck DELAY_MS
env: DELAYS=0,5,20,50 CAPPED_S=15 UNCAPPED_S=6"""
import asyncio, json, os, re, signal, sys, statistics, random
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import bench
from bench import Proc, wait_for, now

V = bench.WORK
PY = sys.executable
CAPPED_S = float(os.environ.get("CAPPED_S", 15))
UNCAPPED_S = float(os.environ.get("UNCAPPED_S", 6))
BIG = ["--width", "100", "--height", "100"]
VIEW = 18090
DIRECT = {"s1": 18091, "s2": 18092}
PROXY = {"s1": 18191, "s2": 18192}


def bench_lines(procs):
    rows = []
    for p in procs:
        for _, l in p.lines:
            m = re.search(r"BENCH ticks=(\d+) secs=([\d.]+)(?: sim_ms=(\d+))?", l)
            if m and int(m[1]) > 0:
                rows.append((int(m[1]), float(m[2]), int(m[3] or 0)))
    return rows


def capped_summary(rec, bot):
    s = bench.summarize(rec, bot)
    l = bench.lat_summary(rec.lat)
    return {"ticks_per_s": s["ticks_per_s"], "jitter_sd_ms": s["interval_sd_ms"],
            "p99_tick_ms": s["p99_ms"], "late_pct": 100 * s["late_over_120ms"] / s["states"],
            "input_avg_ms": l["mean_ms"], "input_p95_ms": l["p95_ms"]}


async def keep_ready(bots, secs):
    end = now() + secs
    while now() < end:
        for b in bots:
            await b.send({"type": "set_ready", "ready": True})
        await asyncio.sleep(0.1)


async def close(bots):
    for b in bots:
        b.stop = True
        b.closed.set()
        try:
            await b.ws.close()
        except Exception:
            pass


# ------------------------------------------------------------------ paxos
async def paxos(delay, uncapped):
    lat = str(max(delay, 1))
    env = {"SNAKE_BIND_ADDRESS": "127.0.0.1:18080", "SNAKE_LAT_MIN": lat, "SNAKE_LAT_MAX": lat}
    argv = [f"{V}/paxos/target/release/server", "--PAXOS", "--nodes", "5", "--saboteurs", "0"]
    if uncapped:
        env.update(SNAKE_UNCAPPED="1", SNAKE_TICK_MS="1")
        argv += BIG
    srv = Proc("paxos", argv, env)
    await wait_for(lambda: srv.find("listening"), 5)
    rec, bots = await bench.start_bots("ws://127.0.0.1:18080")
    if uncapped:
        await keep_ready(bots, UNCAPPED_S)
    else:
        await asyncio.sleep(CAPPED_S)
    await close(bots)
    srv.kill(signal.SIGINT)
    await asyncio.sleep(0.2)
    if uncapped:
        rows = bench_lines([srv])
        t = sum(r[0] for r in rows); sim = sum(r[2] for r in rows) / 1000
        return {"max_ticks_per_s": t / sim if sim else 0, "rounds": len(rows),
                "note": "per simulated second"}
    return capped_summary(rec, bots[0].name)


# ------------------------------------------------------------------ PB
class PBCluster:
    def __init__(self, variant, delay, uncapped):
        self.variant, self.delay, self.uncapped = variant, delay, uncapped
        self.procs, self.proxies = {}, []
        self.view_url = f"ws://127.0.0.1:{VIEW}"

    async def up(self):
        self.view = Proc("view", [f"{V}/pb_ack/target/release/view", "--listen", f"127.0.0.1:{VIEW}"])
        await wait_for(lambda: self.view.find("listening"), 5)
        for sid in ("s1", "s2"):
            p = Proc("proxy", [PY, os.path.join(bench.HERE, "proxy.py"), str(PROXY[sid]), str(DIRECT[sid]),
                               str(self.delay)])
            self.proxies.append(p)
            await wait_for(lambda: p.find("proxy ready"), 5)
        await self.start("s1")
        await self.start("s2")
        await wait_for(lambda: self.procs["s1"].find("backup is now"), 5)

    async def start(self, sid):
        env = {"SNAKE_BIND_ADDRESS": f"127.0.0.1:{DIRECT[sid]}",
               "SNAKE_ADVERTISE": f"ws://127.0.0.1:{PROXY[sid]}"}
        argv = [f"{V}/{self.variant}/target/release/server", "--PB", "--id", sid, "--view", self.view_url]
        if self.uncapped:
            env["SNAKE_UNCAPPED"] = "1"
            argv += BIG
        p = Proc(sid, argv, env)
        self.procs[sid] = p
        await wait_for(lambda: p.find("view "), 5)
        return p

    async def lookup(self):
        """Primary URL, but players go straight to it (no proxy delay)."""
        url = await bench.PB.lookup(self)
        if url:
            for sid in DIRECT:
                url = url.replace(str(PROXY[sid]), str(DIRECT[sid]))
        return url

    primary_id = bench.PB.primary_id

    def down(self):
        for p in list(self.procs.values()) + [self.view] + self.proxies:
            p.kill(signal.SIGINT)


async def pb(variant, delay, uncapped):
    c = PBCluster(variant, delay, uncapped)
    await c.up()
    rec, bots = await bench.start_bots(await c.lookup())
    if uncapped:
        await keep_ready(bots, UNCAPPED_S)
    else:
        await asyncio.sleep(CAPPED_S)
    await close(bots)
    c.down()
    await asyncio.sleep(0.3)
    missed = sum(1 for p in c.procs.values() for _, l in p.lines if "missed snapshot" in l)
    if uncapped:
        rows = bench_lines(c.procs.values())
        t = sum(r[0] for r in rows); s = sum(r[1] for r in rows)
        if rows:
            return {"max_ticks_per_s": t / s, "rounds": len(rows), "missed": missed, "src": "server"}
        # Slow enough that no round finished: clients see every tick, so count them.
        cs = bench.summarize(rec, bots[0].name)
        return {"max_ticks_per_s": cs.get("ticks_per_s", 0), "rounds": len(rows), "missed": missed,
                "src": "client"}
    out = capped_summary(rec, bots[0].name)
    out["missed"] = missed
    return out


# ------------------------------------------------------------------ PB failover with rollback
class HistBot(bench.Bot):
    def __init__(self, *a):
        super().__init__(*a)
        self.heads = []
        self.rejoined_at = None
        self.rollbacks = []

    async def connect(self, url, rejoin=False):
        await super().connect(url, rejoin)
        if rejoin:
            self.rejoined_at = now()

    async def on(self, m, t):
        if m["type"] == "state":
            snake = next((s for s in m["state"]["snakes"] if s["id"] == self.player_id), None)
            if snake:
                head = tuple(snake["segments"][0])
                if self.rejoined_at and self.heads:
                    # first board from the new primary: how many ticks back is it?
                    back = next((i for i, h in enumerate(reversed(self.heads)) if h == head), None)
                    self.rollbacks.append(back)
                    self.rejoined_at = None
                self.heads.append(head)
        elif m["type"] == "game_over":
            self.heads = []
        await super().on(m, t)


async def pb_failover(variant, delay, trials):
    c = PBCluster(variant, delay, False)
    await c.up()
    rec = bench.Record()
    bots = [HistBot(f"bot{i}", rec) for i in range(2)]
    url = await c.lookup()
    for b in bots:
        await b.connect(url)
    tasks = [asyncio.create_task(bench.pb_reconnect_loop(c, b)) for b in bots]
    results = []
    while len(results) < trials:
        await wait_for(lambda: all(b.in_round for b in bots), 20)
        r0 = bots[0].rounds
        await asyncio.sleep(random.uniform(1.5, 3.0))
        if bots[0].rounds != r0 or not bots[0].in_round:
            continue
        sid = c.primary_id()
        other = "s2" if sid == "s1" else "s1"
        before = len(bots[0].rollbacks)
        t_kill = now()
        c.procs[sid].kill(signal.SIGKILL)
        ok = await wait_for(lambda: len(bots[0].rollbacks) > before, 8)
        await asyncio.sleep(0.5)
        f = bench.freeze_after(rec, bots[0].name, t_kill, horizon=8)
        if ok and f and bots[0].rounds == r0:
            results.append({"freeze_ms": f["gap_ms"], "rollback_ticks": bots[0].rollbacks[-1]})
        await c.start(sid)
        await wait_for(lambda: c.procs[other].find("backup is now", after=t_kill), 5)
        await asyncio.sleep(1.0)
        await wait_for(lambda: bots[0].rounds != r0, 60)
    for t in tasks:
        t.cancel()
    await close(bots)
    c.down()
    await asyncio.sleep(0.3)
    return results


# ------------------------------------------------------------------ main
async def main():
    what = sys.argv[1]
    delays = [int(x) for x in os.environ.get("DELAYS", "0,5,20,50").split(",")]
    out = {}
    if what == "sweep":
        for d in delays:
            for name, fn in [("paxos5", lambda u: paxos(d, u)),
                             ("pb_ack", lambda u: pb("pb_ack", d, u)),
                             ("pb_noack", lambda u: pb("pb_noack", d, u))]:
                capped = await fn(False)
                uncapped = await fn(True)
                out[f"{name}@{d}"] = {"capped": capped, "uncapped": uncapped}
                print(f"delay={d:>2}ms {name:9s} capped: {bench.fmt(capped)}", flush=True)
                print(f"              {'':9s} uncapped: {bench.fmt(uncapped)}", flush=True)
    elif what == "failover":
        trials = int(sys.argv[2]) if len(sys.argv) > 2 else 6
        for d in (0, 20):
            for variant in ("pb_ack", "pb_noack"):
                res = await pb_failover(variant, d, trials)
                out[f"{variant}@{d}"] = res
                print(f"delay={d}ms {variant}: " + "; ".join(bench.fmt(r) for r in res), flush=True)
    elif what == "rerun":
        for d in delays:
            for name, fn in [("paxos5", lambda: paxos(d, True)), ("pb_ack", lambda: pb("pb_ack", d, True)),
                             ("pb_noack", lambda: pb("pb_noack", d, True))]:
                r = await fn()
                out[f"{name}@{d}"] = r
                print(f"delay={d:>2}ms {name:9s} uncapped: {bench.fmt(r)}", flush=True)
    elif what == "synccheck":
        d = int(sys.argv[2])
        for variant in ("pb_ack", "pb_noack"):
            c = PBCluster(variant, d, False)
            await c.up()
            rec, bots = await bench.start_bots(await c.lookup())
            await wait_for(lambda: all(b.in_round for b in bots), 20)
            await asyncio.sleep(4)
            sid = c.primary_id(); other = "s2" if sid == "s1" else "s1"
            last = [l for _, l in c.procs[sid].lines if "missed" in l]
            t = now(); c.procs[sid].kill(signal.SIGKILL)
            await wait_for(lambda: c.procs[other].find("primary, serving players", after=t), 5)
            await asyncio.sleep(0.3)
            took = [l for tt, l in c.procs[other].lines if tt >= t]
            print(f"delay={d}ms {variant}: primary missed-snapshot lines={len(last)}; backup after kill: {took[:3]}", flush=True)
            await close(bots); c.down(); await asyncio.sleep(0.3)
    with open(os.path.join(bench.OUT, f"delays_{what}.json"), "w") as f:
        json.dump(out, f, indent=1)

if __name__ == "__main__":
    asyncio.run(main())

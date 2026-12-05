"""No-ack PB: replication loss, backup lag, and rollback on failover vs delay.

env: VARIANT=pb_noack_stats|pb_noack_stats_t2 DELAYS=0,20,50,100,150 STEADY_S=20 TRIALS=8"""
import asyncio, json, os, re, signal, sys, random, statistics
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import bench, delays
from bench import wait_for, now

VARIANT = os.environ.get("VARIANT", "pb_noack_stats")  # or pb_noack_stats_t2
DELAYS = [int(x) for x in os.environ.get("DELAYS", "0,20,50,100,150").split(",")]
STEADY_S = float(os.environ.get("STEADY_S", 20))
TRIALS = int(os.environ.get("TRIALS", 8))


def last_repl(proc):
    for _, l in reversed(proc.lines):
        if l.startswith("REPL "):
            return {k: int(v) for k, v in re.findall(r"(\w+)=(\d+)", l)}
    return None


def repl_summary(r):
    p = max(r["produced"], 1)
    return {"produced": r["produced"],
            "skipped_pct": 100 * (r["produced"] - r["sent"]) / p,       # superseded before sending
            "timed_out_pct": 100 * r["missed"] / max(r["sent"], 1),     # sent, no ack in 200 ms
            "unconfirmed_pct": 100 * (r["produced"] - r["acked"]) / p,  # never confirmed stored
            "lag_avg": r["lag_sum"] / max(r["lag_n"], 1),
            "lag_max": r["lag_max"],
            "in_sync_pct": 100 * r["lag_zero"] / max(r["lag_n"], 1)}


def lines(proc, tag):
    return [(t, int(l.split()[1])) for t, l in proc.lines if l.startswith(tag + " ")]


async def steady(d):
    c = delays.PBCluster(VARIANT, d, False)
    await c.up()
    rec, bots = await bench.start_bots(await c.lookup())
    await wait_for(lambda: all(b.in_round for b in bots), 20)
    sid = c.primary_id(); other = "s2" if sid == "s1" else "s1"
    t0 = now()
    await asyncio.sleep(STEADY_S)
    t1 = now()
    prim, back = c.procs[sid], c.procs[other]
    r = last_repl(prim)
    await delays.close(bots)
    c.down()
    await asyncio.sleep(0.3)
    seqs = [(t, q) for t, q in lines(prim, "SEQ") if t0 <= t <= t1]
    stored = lines(back, "STORED")
    stored_set = {q for _, q in stored}
    # Rollback if the primary crashed just before its next state: its seq minus the backup's.
    lag = []
    for (t, q), (tn, _) in zip(seqs, seqs[1:]):
        have = max((sq for st, sq in stored if st <= tn), default=0)
        lag.append(max(q - have, 0))
    p = max(r["produced"], 1)
    return {"states": len(seqs),
            "never_stored_pct": 100 * sum(1 for _, q in seqs if q not in stored_set) / max(len(seqs), 1),
            "skipped_pct": 100 * (r["produced"] - r["sent"]) / p,
            "timed_out_pct": 100 * r["missed"] / max(r["sent"], 1),
            "rollback_if_crash_avg": statistics.mean(lag) if lag else float("nan"),
            "rollback_if_crash_p95": bench.pct(lag, 95),
            "rollback_if_crash_max": max(lag) if lag else 0,
            "fully_in_sync_pct": 100 * sum(1 for x in lag if x == 0) / max(len(lag), 1)}


def last_seq_before(proc, t):
    seq = None
    for tt, l in proc.lines:
        if tt > t:
            break
        if l.startswith("SEQ "):
            seq = int(l[4:])
    return seq


async def failovers(d):
    c = delays.PBCluster(VARIANT, d, False)
    await c.up()
    rec = bench.Record()
    bots = [delays.HistBot(f"bot{i}", rec) for i in range(2)]
    url = await c.lookup()
    for b in bots:
        await b.connect(url)
    tasks = [asyncio.create_task(bench.pb_reconnect_loop(c, b)) for b in bots]
    out = []
    attempts = 0
    while len(out) < TRIALS and attempts < TRIALS * 3:
        attempts += 1
        await wait_for(lambda: all(b.in_round for b in bots), 20)
        r0 = bots[0].rounds
        await asyncio.sleep(random.uniform(2.0, 3.5))
        if bots[0].rounds != r0 or not bots[0].in_round:
            continue
        sid = c.primary_id()
        if sid is None:
            await asyncio.sleep(1); continue
        other = "s2" if sid == "s1" else "s1"
        nb = len(bots[0].rollbacks)
        t_kill = now()
        c.procs[sid].kill(signal.SIGKILL)
        last_seq = last_seq_before(c.procs[sid], t_kill)
        await wait_for(lambda: c.procs[other].find("primary, serving players", after=t_kill), 6)
        took = next((l for tt, l in c.procs[other].lines if tt >= t_kill and "took over" in l), None)
        restored = int(re.search(r"snapshot (\d+)", took)[1]) if took else None
        await wait_for(lambda: len(bots[0].rollbacks) > nb, 6)
        await asyncio.sleep(0.5)
        trial = {"primary_seq": last_seq, "restored_seq": restored,
                 "rollback_ticks": (last_seq - restored) if (last_seq and restored) else None,
                 "match_lost": took is None,
                 "client_rollback": bots[0].rollbacks[-1] if len(bots[0].rollbacks) > nb else "n/a"}
        f = bench.freeze_after(rec, bots[0].name, t_kill, horizon=8)
        trial["freeze_ms"] = f["gap_ms"] if f else None
        out.append(trial)
        print(f"  delay={d}ms trial {len(out)}: {bench.fmt(trial)}", flush=True)
        # bring the dead server back as backup and let it catch up
        await c.start(sid)
        await wait_for(lambda: c.procs[other].find("backup is now", after=t_kill), 5)
        await asyncio.sleep(1.5)
    for t in tasks:
        t.cancel()
    await delays.close(bots)
    c.down()
    await asyncio.sleep(0.3)
    return out


async def main():
    res = {}
    for d in DELAYS:
        s = await steady(d)
        print(f"delay={d:>3}ms steady: {bench.fmt(s)}", flush=True)
        f = await failovers(d)
        res[d] = {"steady": s, "failovers": f}
    json.dump(res, open(os.path.join(bench.OUT, f"nack_{VARIANT}.json"), "w"), indent=1)

asyncio.run(main())

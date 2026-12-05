"""Fastest possible tick rate with the 100 ms tick removed (SNAKE_UNCAPPED=1).

Uses the patched copies from ../setup.sh, which print `BENCH ticks=N secs=S`
at the end of every round. Counted on the server: at these rates the servers
drop most board updates for clients instead of stalling.

usage: fastest.py [seconds per mode]
"""
import asyncio, os, re, signal, sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import bench
import delays

SECS = float(sys.argv[1]) if len(sys.argv) > 1 else 8
BOARD = ["--width", "100", "--height", "100"]
UNCAPPED = {"SNAKE_UNCAPPED": "1"}


def parse(procs):
    rows = [(int(m[1]), float(m[2]))
            for p in procs for _, l in p.lines
            if (m := re.search(r"BENCH ticks=(\d+) secs=([\d.]+)", l)) and int(m[1]) > 0]
    t, s = sum(r[0] for r in rows), sum(r[1] for r in rows)
    return {"rounds": len(rows), "ticks": t, "ticks_per_s": t / s if s else 0,
            "us_per_tick": 1e6 * s / t if t else 0}


async def single(mode, nodes=None):
    argv = [os.path.join(bench.WORK, "paxos", "target", "release", "server")]
    argv += ["--PAXOS", "--nodes", str(nodes), "--saboteurs", "0"] if mode == "paxos" else ["--NONE"]
    srv = bench.Proc(mode, argv + BOARD, {"SNAKE_BIND_ADDRESS": "127.0.0.1:18080", **UNCAPPED})
    await bench.wait_for(lambda: srv.find("listening"), 5)
    rec, bots = await bench.start_bots("ws://127.0.0.1:18080")
    # Re-send "ready": at this speed a client's outbox fills and "game over" can be dropped.
    await delays.keep_ready(bots, SECS)
    await delays.close(bots)
    srv.kill(signal.SIGINT)
    await asyncio.sleep(0.2)
    return parse([srv])


async def pb():
    # No delay proxy needed here; delays.py covers PB under network delay.
    return await delays.pb("pb_ack", 0, True)


async def main():
    delays.UNCAPPED_S = SECS
    for name, coro in [("none", single("none")), ("paxos3", single("paxos", 3)),
                       ("paxos5", single("paxos", 5)), ("paxos9", single("paxos", 9)),
                       ("pb", pb())]:
        print(name, bench.fmt(await coro), flush=True)

asyncio.run(main())

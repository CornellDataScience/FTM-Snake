"""TCP proxy that delays every chunk by a fixed one-way delay, preserving order.
usage: proxy.py LISTEN_PORT TARGET_PORT DELAY_MS"""
import asyncio, sys, time

LISTEN, TARGET, DELAY = int(sys.argv[1]), int(sys.argv[2]), float(sys.argv[3]) / 1000


async def pump(reader, writer):
    q = asyncio.Queue()

    async def deliver():
        while True:
            due, data = await q.get()
            if data is None:
                break
            wait = due - time.perf_counter()
            if wait > 0:
                await asyncio.sleep(wait)
            writer.write(data)
            await writer.drain()
        writer.close()

    task = asyncio.create_task(deliver())
    try:
        while data := await reader.read(65536):
            q.put_nowait((time.perf_counter() + DELAY, data))
    except Exception:
        pass
    q.put_nowait((0, None))
    try:
        await task
    except Exception:
        pass


async def handle(cr, cw):
    try:
        ur, uw = await asyncio.open_connection("127.0.0.1", TARGET)
    except Exception:
        cw.close()
        return
    for s in (cw, uw):
        sock = s.get_extra_info("socket")
        if sock is not None:
            import socket
            sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
    await asyncio.gather(pump(cr, uw), pump(ur, cw))


async def main():
    server = await asyncio.start_server(handle, "127.0.0.1", LISTEN)
    print("proxy ready", flush=True)
    async with server:
        await server.serve_forever()

asyncio.run(main())

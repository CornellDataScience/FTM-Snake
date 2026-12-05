import net from "node:net";
import type { IncomingMessage } from "node:http";
import type { Duplex } from "node:stream";
import { defineConfig, type Plugin } from "vite";

/** Where `--PB` game servers register. Unreachable means `--NONE`. */
const VIEW_URL = process.env.SNAKE_VIEW_URL ?? "ws://127.0.0.1:8090";
/** The game server to use when no view server answers (`--NONE`). */
const FALLBACK_GAME_URL = process.env.SNAKE_GAME_URL ?? "ws://127.0.0.1:8080";
const VIEW_LOOKUP_TIMEOUT_MS = 300;

/** Asks the view server for the primary's URL; falls back to the fixed game server. */
function currentGameUrl(): Promise<string> {
  return new Promise((resolve) => {
    let settled = false;
    let socket: WebSocket;
    const finish = (url: string) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      try {
        socket.close();
      } catch {
        // Already closed.
      }
      resolve(url);
    };
    const timer = setTimeout(() => finish(FALLBACK_GAME_URL), VIEW_LOOKUP_TIMEOUT_MS);
    try {
      socket = new WebSocket(VIEW_URL);
    } catch {
      finish(FALLBACK_GAME_URL);
      return;
    }
    socket.addEventListener("open", () => socket.send(JSON.stringify({ type: "primary" })));
    socket.addEventListener("message", (event) => {
      try {
        const reply = JSON.parse(String(event.data)) as { type?: string; url?: string };
        finish(reply.type === "contact" && reply.url ? reply.url : FALLBACK_GAME_URL);
      } catch {
        finish(FALLBACK_GAME_URL);
      }
    });
    socket.addEventListener("error", () => finish(FALLBACK_GAME_URL));
    socket.addEventListener("close", () => finish(FALLBACK_GAME_URL));
  });
}

/**
 * Forwards `/ws` upgrades to whichever game server is primary right now, so a
 * crashed primary does not leave every browser pointed at a dead port. Rust
 * accepts WebSocket upgrades at `/`.
 */
function gameSocketProxy(): Plugin {
  return {
    name: "snake-game-socket-proxy",
    configureServer(server) {
      server.httpServer?.on("upgrade", (req: IncomingMessage, client: Duplex, head: Buffer) => {
        const path = (req.url ?? "").split("?", 1)[0];
        if (path !== "/ws") return;

        void currentGameUrl().then((gameUrl) => {
          const target = new URL(gameUrl);
          const port = Number(target.port) || 80;
          const upstream = net.connect(port, target.hostname);
          const drop = () => {
            upstream.destroy();
            client.destroy();
          };
          upstream.on("error", (error) => {
            server.config.logger.warn(`game socket proxy: ${gameUrl}: ${error.message}`, {
              timestamp: true,
            });
            drop();
          });
          client.on("error", drop);
          client.on("close", () => upstream.destroy());
          upstream.on("close", () => client.destroy());

          upstream.on("connect", () => {
            const lines = [`${req.method} / HTTP/${req.httpVersion}`];
            for (let i = 0; i < req.rawHeaders.length; i += 2) {
              const name = req.rawHeaders[i];
              const value = name.toLowerCase() === "host" ? target.host : req.rawHeaders[i + 1];
              lines.push(`${name}: ${value}`);
            }
            upstream.write(`${lines.join("\r\n")}\r\n\r\n`);
            if (head.length) upstream.write(head);
            upstream.pipe(client);
            client.pipe(upstream);
          });
        });
      });
    },
  };
}

export default defineConfig({
  plugins: [gameSocketProxy()],
  server: {
    host: "127.0.0.1",
    port: 5180,
    // The tunnel must never silently point at a different app on port 5180.
    strictPort: true,
  },
});

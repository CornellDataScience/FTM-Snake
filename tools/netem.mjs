// Tiny TCP delay/jitter proxy for testing the game on a bad link (no deps).
//   node tools/netem.mjs <listen-port> <target-host:port> [--base 12] [--sd 16] [--spike 0.07] [--spike-max 95] [--kbps N]
// Each direction delays every chunk by  base + |N(0, sd)| + (spike with probability p: U(20, spike-max))  ms,
// but never lets a chunk overtake an earlier one (TCP is in order, so one slow chunk delays the rest).
// Defaults reproduce the Mac on Wi-Fi + WARP measured against the live server: state lateness p50 ~13, p95 ~71, p99 ~97 ms (measured live: 10 / 79 / 108).
import net from "node:net";
const args = process.argv.slice(2);
const opt = (name, fallback) => { const i = args.indexOf(`--${name}`); return i >= 0 ? +args[i + 1] : fallback; };
const [listenPort, target] = [+args[0], args[1]];
const [host, port] = [target.split(":")[0], +target.split(":")[1]];
const BASE = opt("base", 12), SD = opt("sd", 16), SPIKE = opt("spike", 0.07), SPIKE_MAX = opt("spike-max", 95);
const KBPS = opt("kbps", 0); // optional bandwidth cap per direction (0 = none)
const gauss = () => Math.sqrt(-2 * Math.log(1 - Math.random())) * Math.cos(2 * Math.PI * Math.random());
const delay = () => BASE + Math.abs(gauss()) * SD + (Math.random() < SPIKE ? 20 + Math.random() * (SPIKE_MAX - 20) : 0);
function pipe(from, to) {
  let last = 0;
  from.on("data", (chunk) => {
    // A capped link sends one chunk after another: each waits for the one before it, then takes bytes*8/kbps ms.
    const at = Math.max(last, performance.now() + delay()) + (KBPS ? (chunk.length * 8) / KBPS : 0);
    last = at;
    setTimeout(() => { if (!to.destroyed) to.write(chunk); }, Math.max(0, at - performance.now()));
  });
  from.on("end", () => setTimeout(() => to.end(), Math.max(0, last - performance.now())));
  from.on("error", () => to.destroy());
}
net.createServer((client) => {
  client.setNoDelay(true);
  const server = net.connect(port, host);
  server.setNoDelay(true);
  pipe(client, server); pipe(server, client);
  client.on("close", () => server.destroy()); server.on("close", () => client.destroy());
  server.on("error", () => client.destroy());
}).listen(listenPort, "127.0.0.1", () => console.log(`netem :${listenPort} -> ${target} base=${BASE} sd=${SD} spike=${SPIKE}@${SPIKE_MAX}`));

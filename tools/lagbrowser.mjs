// Press-to-visible latency in a real (headless Chrome) client.
//   node tools/lagbrowser.mjs <ws-url-or-host:port> <seconds> [query]    e.g.  ... 127.0.0.1:18081 60 predict=1
// Serves web/dist itself, joins as "browser", presses a clockwise turn every 550-850 ms (random phase against
// the 100 ms tick) and finds the first rendered frame whose head moves in the new direction. Needs a second
// player (e.g. `node tools/lagbot.mjs ws://... 1 90`) so a round runs. Reports p50/p95 press -> visible,
// own-head position snaps (a frame jump over 0.6 cell) and stalls (frames that move under 40% of nominal speed).
// Chrome path: CHROME env var or the macOS default. Run `npm install` in tools/ once.
import http from "node:http";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import puppeteer from "puppeteer-core";

const [server, secs = "60", query = ""] = process.argv.slice(2);
const dist = path.join(path.dirname(fileURLToPath(import.meta.url)), "..", "web", "dist");
const types = { ".html": "text/html", ".js": "text/javascript", ".css": "text/css" };
const web = http.createServer((req, res) => {
  const file = path.join(dist, req.url.split("?")[0] === "/" ? "index.html" : req.url.split("?")[0]);
  fs.readFile(file, (err, data) => {
    if (err) { res.writeHead(404); res.end(); return; }
    res.writeHead(200, { "content-type": types[path.extname(file)] ?? "application/octet-stream" }); res.end(data);
  });
}).listen(0, "127.0.0.1");
await new Promise((r) => web.once("listening", r));
const origin = `http://127.0.0.1:${web.address().port}`;

const browser = await puppeteer.launch({
  executablePath: process.env.CHROME ?? "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
  headless: "new",
  args: ["--no-first-run", "--disable-background-timer-throttling", "--disable-renderer-backgrounding", "--disable-backgrounding-occluded-windows"],
});
const page = await browser.newPage();
await page.setViewport({ width: 1400, height: 900 });
page.on("pageerror", (e) => console.log("pageerror:", e.message));
await page.goto(`${origin}/?debug&${query}`, { waitUntil: "load" });
await page.type("#name-input", "browser");
await page.$eval("#lobby-ip-input", (el) => { el.value = ""; });
await page.type("#lobby-ip-input", server);
await page.click("#join-form button");
await new Promise((r) => setTimeout(r, 800));

await page.evaluate(() => {
  const dbg = window.snakeDebug; window.__presses = [];
  const KEY = { up: "ArrowUp", down: "ArrowDown", left: "ArrowLeft", right: "ArrowRight" };
  const VEC = { up: [0, -1], down: [0, 1], left: [-1, 0], right: [1, 0] };
  const SIDES = { up: ["left", "right"], down: ["left", "right"], left: ["up", "down"], right: ["up", "down"] };
  const heading = () => {
    const f = dbg.frames; for (let i = f.length - 1; i > 0; i--) {
      const a = f[i - 1].head, b = f[i].head; if (!a || !b) return null;
      const dx = b[0] - a[0], dy = b[1] - a[1];
      if (Math.hypot(dx, dy) > 0.01) return { dir: Math.abs(dx) > Math.abs(dy) ? (dx > 0 ? "right" : "left") : (dy > 0 ? "down" : "up"), head: b };
    } return null;
  };
  // Steer like a player: turn every ~0.55-0.85 s toward the side with more room, and turn at once near a wall.
  const room = (d, [x, y], s) => { const [vx, vy] = VEC[d]; const w = s.width, h = s.height;
    return vx > 0 ? w - 1 - x : vx < 0 ? x : vy > 0 ? h - 1 - y : y; };
  const press = (d) => { window.__presses.push({ t: performance.now(), dir: d });
    window.dispatchEvent(new KeyboardEvent("keydown", { key: KEY[d], bubbles: true })); };
  let lastPress = 0;
  const turn = (force) => {
    const h = heading(); const s = dbg.getState();
    if (!h || !s.snakes.length) return;
    const [a, b] = SIDES[h.dir]; const ra = room(a, h.head, s), rb = room(b, h.head, s);
    press(ra === rb ? (Math.random() < 0.5 ? a : b) : ra > rb ? a : b);
    lastPress = performance.now();
  };
  setInterval(() => { const h = heading(); const s = dbg.getState(); if (!h || !s.snakes.length) return;
    if (room(h.dir, h.head, s) <= 3 && performance.now() - lastPress > 250) turn(true); }, 60);
  const tick = () => { turn(false); setTimeout(tick, 550 + Math.random() * 300); };
  setTimeout(tick, 1000);
  setInterval(() => { const b = document.getElementById("ready-button"); if (b && b.offsetParent && b.textContent.trim() === "Ready") b.click(); }, 500);
});
await new Promise((r) => setTimeout(r, +secs * 1000));
const result = await page.evaluate(() => {
  const f = window.snakeDebug.frames, P = window.__presses;
  const lat = [], misses = [];
  const liveAt = (t) => { let k = null; for (const fr of f) { if (fr.now > t) break; k = fr; } return !!k?.live; };
  for (const p of P) {
    if (!liveAt(p.t)) continue;
    let found = null;
    for (let i = 1; i < f.length; i++) {
      if (f[i].now < p.t) continue;
      if (f[i].now - p.t > 1000) break;
      const a = f[i - 1].head, b = f[i].head; if (!a || !b) continue;
      const v = { up: [0, -1], down: [0, 1], left: [-1, 0], right: [1, 0] }[p.dir];
      const dx = b[0] - a[0], dy = b[1] - a[1], m = Math.hypot(dx, dy);
      if (m > 0.02 && m < 0.6 && (dx * v[0] + dy * v[1]) / m > 0.9) { found = f[i].now - p.t; break; }
    }
    if (found === null) misses.push(p.t); else lat.push(found);
  }
  let snaps = 0, stalls = 0, moving = 0;
  for (let i = 1; i < f.length; i++) {
    const a = f[i - 1].head, b = f[i].head, dt = f[i].now - f[i - 1].now; if (!a || !b || dt > 40 || !f[i].live || !f[i - 1].live) continue;
    const m = Math.hypot(b[0] - a[0], b[1] - a[1]);
    if (m > 0.6) snaps++;
    else { moving++; if (m < 0.4 * dt / 100) stalls++; }
  }
  const dbg = window.snakeDebug;
  return { lat, misses: misses.length, presses: P.length, snaps, stalls, moving, frames: f.length,
    late: dbg.predictor?.lateTurns, corrections: dbg.predictor?.corrections, lead: dbg.clock?.lead, oneWay: dbg.clock?.oneWay, jitter: dbg.clock?.jitter };
});
const q = (a, x) => { const s = [...a].sort((p, r) => p - r); return s[Math.min(s.length - 1, Math.floor(s.length * x))]; };
const l = result.lat;
console.log(`query "${query}": presses while live ${result.lat.length + result.misses}, visible ${l.length}, never ${result.misses}`);
console.log(`  press -> visible turn ms: p50 ${q(l, .5).toFixed(0)}  p95 ${q(l, .95).toFixed(0)}  mean ${(l.reduce((a, b) => a + b, 0) / l.length).toFixed(0)}  min ${Math.min(...l).toFixed(0)}  max ${Math.max(...l).toFixed(0)}`);
console.log(`  own head: snaps ${result.snaps} (${(100 * result.snaps / result.frames).toFixed(2)}% of frames), stalled frames ${(100 * result.stalls / Math.max(1, result.moving)).toFixed(1)}%`);
if (result.late !== undefined) console.log(`  prediction: late turns ${result.late}, corrections ${result.corrections}, lead ${result.lead?.toFixed(0)} ms (one-way ${result.oneWay?.toFixed(0)}, jitter ${result.jitter?.toFixed(0)})`);
await browser.close(); web.close();

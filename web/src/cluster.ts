//! The `--PAXOS` cluster panel: a health meter (how many computers are left
//! versus how many Paxos needs), a ring of computers with animated peer
//! messages, one row per computer with a plain-language status and a Destroy
//! button for saboteurs, and the raw log slots behind a disclosure.
//! It only draws what the server reports; it holds no Paxos logic.
import type { ClusterState, MessageKind, NodeRole, NodeState } from "./protocol";

const $ = <T extends HTMLElement>(id: string) => document.getElementById(id) as T;

const panel = $<HTMLElement>("cluster-panel");
const health = $<HTMLDivElement>("health");
const healthTitle = $<HTMLParagraphElement>("health-title");
const healthDots = $<HTMLDivElement>("health-dots");
const healthDetail = $<HTMLParagraphElement>("health-detail");
const saboteurBanner = $<HTMLParagraphElement>("saboteur-banner");
const ring = $<HTMLDivElement>("cluster-ring");
const canvas = $<HTMLCanvasElement>("cluster-canvas");
const computerList = $<HTMLUListElement>("computer-list");
const logHead = $<HTMLParagraphElement>("cluster-log-head");
const logGrid = $<HTMLDivElement>("cluster-log");
const feed = $<HTMLUListElement>("cluster-feed");
const motionToggle = $<HTMLButtonElement>("motion-toggle");

/** How long a message takes to cross the ring on screen (slowed down for viewing). */
const PULSE_MS = 650;
/** Never spread one update's messages over more than this. */
const MAX_SPREAD_MS = 400;
const FEED_LENGTH = 8;
/** Give up on "Destroying…" if the server never confirms. */
const PENDING_MS = 1500;

const KIND_COLORS: Record<MessageKind, string> = {
  P1a: "#b388ff",
  P1b: "#b388ff",
  P2a: "#4fc3f7",
  P2b: "#4fc3f7",
  Decision: "#9ccc65",
  Preempted: "#ff5252",
  Heartbeat: "#ffffff",
  HeartbeatReply: "#ffffff",
  CatchUp: "#ffb74d",
  CatchUpReply: "#ffb74d",
};

const ROLE_LABELS: Record<NodeRole, string> = {
  leader: "Leader",
  recovering: "Taking over",
  candidate: "Running for leader",
  follower: "Follower",
  crashed: "Destroyed",
};

/** One symbol per role for the small ring chips, so color is not the only cue. */
const ROLE_SYMBOLS: Record<NodeRole, string> = {
  leader: "★",
  recovering: "↻",
  candidate: "?",
  follower: "",
  crashed: "✕",
};

interface Computer {
  chip: HTMLElement;
  chipRole: HTMLElement;
  row: HTMLLIElement;
  badge: HTMLElement;
  what: HTMLElement;
  shown: HTMLElement;
  destroy: HTMLButtonElement;
  logRow: HTMLElement;
}

interface Pulse {
  from: number;
  to: number;
  kind: MessageKind;
  start: number;
}

let computers = new Map<number, Computer>();
let positions = new Map<number, [number, number]>();
let pulses: Pulse[] = [];
let latest: ClusterState | null = null;
/** Simulated time of the previous update, to spread its messages over the gap. */
let latestTime: number | null = null;
let saboteur = false;
let destroyEnabled = false;
let destroyLabel = "Destroy";
/** Computers a Destroy was sent for, until the server shows them destroyed. */
let pending = new Map<number, number>();
let paused = false;
let frame = 0;
let lastLeader: number | null = null;
let onDestroy: (nodeId: number) => void = () => {};

const reducedMotion = window.matchMedia("(prefers-reduced-motion: reduce)");

motionToggle.addEventListener("click", () => {
  paused = !paused;
  motionToggle.textContent = paused ? "Play messages" : "Pause messages";
  motionToggle.setAttribute("aria-pressed", String(paused));
  pulses = [];
  draw();
});
motionToggle.setAttribute("aria-pressed", "false");
reducedMotion.addEventListener("change", () => draw());
window.addEventListener("resize", () => latest && layout(latest));

export function onDestroyRequest(handler: (nodeId: number) => void): void {
  onDestroy = handler;
}

/** Forget the previous round's cluster (or hide the panel in --NONE). */
export function resetCluster(visible: boolean): void {
  panel.hidden = !visible;
  document.body.classList.toggle("with-cluster", visible);
  latest = null;
  latestTime = null;
  lastLeader = null;
  pulses = [];
  pending = new Map();
  computers = new Map();
  ring.querySelectorAll(".chip").forEach((chip) => chip.remove());
  computerList.replaceChildren();
  logGrid.replaceChildren();
  feed.replaceChildren();
  healthDots.replaceChildren();
  healthTitle.textContent = "";
  healthDetail.textContent = "";
  health.dataset.level = "ok";
  setSaboteur(false);
  destroyEnabled = false;
}

export function setSaboteur(value: boolean): void {
  saboteur = value;
  updateSaboteurBanner();
  if (latest) updateComputers(latest);
}

/**
 * Destroy buttons only work while snakes are moving. `label` explains why
 * they are off, for example during the start countdown.
 */
export function setRoundActive(active: boolean, label = "Destroy"): void {
  destroyEnabled = active;
  destroyLabel = active ? "Destroy" : label;
  if (latest) updateComputers(latest);
}

export function addNotice(message: string): void {
  const item = document.createElement("li");
  item.textContent = message;
  feed.prepend(item);
  while (feed.children.length > FEED_LENGTH) feed.lastElementChild?.remove();
}

export function showCluster(cluster: ClusterState): void {
  if (panel.hidden) resetCluster(true);
  if (computers.size !== cluster.nodes.length) build(cluster);
  latest = cluster;
  const now = performance.now();
  // Updates arrive every few hundred ms; spread each one's messages over the
  // time it covers so they flow steadily instead of in bursts.
  const spread = Math.min(MAX_SPREAD_MS, Math.max(100, cluster.time_ms - (latestTime ?? cluster.time_ms - 100)));
  latestTime = cluster.time_ms;
  if (!paused && !reducedMotion.matches) {
    cluster.traffic.forEach((t, i) => {
      pulses.push({ ...t, start: now + (i / Math.max(1, cluster.traffic.length)) * spread });
    });
  }
  updateHealth(cluster);
  updateSaboteurBanner();
  updateComputers(cluster);
  updateLog(cluster);
  trackLeader(cluster);
  if (!frame) frame = requestAnimationFrame(animate);
}

function build(cluster: ClusterState): void {
  ring.querySelectorAll(".chip").forEach((chip) => chip.remove());
  computerList.replaceChildren();
  logGrid.replaceChildren();
  healthDots.replaceChildren();
  computers = new Map();
  for (const node of cluster.nodes) {
    // Ring chip: visual only (the whole ring is aria-hidden).
    const chip = document.createElement("div");
    chip.className = "chip";
    chip.innerHTML = `<span class="chip-id">${node.id}</span><span class="chip-role"></span>`;
    ring.append(chip);

    // List row: the accessible, clickable version.
    const row = document.createElement("li");
    row.className = "computer";
    row.innerHTML = `
      <span class="computer-icon" aria-hidden="true">${node.id}</span>
      <span class="computer-text">
        <span class="computer-name"><strong>Computer ${node.id}</strong> <span class="badge"></span><span class="shown" hidden>on the board</span></span>
        <span class="computer-what"></span>
      </span>
      <button class="destroy" type="button">Destroy</button>`;
    const destroy = row.querySelector<HTMLButtonElement>(".destroy")!;
    destroy.addEventListener("click", () => {
      if (!destroyEnabled || pending.has(node.id)) return;
      pending.set(node.id, performance.now());
      onDestroy(node.id);
      if (latest) updateComputers(latest);
      window.setTimeout(() => {
        pending.delete(node.id);
        if (latest) updateComputers(latest);
      }, PENDING_MS);
    });
    computerList.append(row);

    const dot = document.createElement("span");
    dot.className = "health-dot";
    healthDots.append(dot);

    const logRow = document.createElement("div");
    logRow.className = "log-row";
    const label = document.createElement("span");
    label.className = "log-label";
    label.textContent = String(node.id);
    logRow.append(label);
    for (let i = 0; i < node.log.length; i++) logRow.append(document.createElement("span"));
    logGrid.append(logRow);

    computers.set(node.id, {
      chip,
      chipRole: chip.querySelector(".chip-role")!,
      row,
      badge: row.querySelector(".badge")!,
      what: row.querySelector(".computer-what")!,
      shown: row.querySelector(".shown")!,
      destroy,
      logRow,
    });
  }
  layout(cluster);
}

/** Place chips evenly on a circle, starting at the top. */
function layout(cluster: ClusterState): void {
  const count = cluster.nodes.length;
  positions = new Map();
  cluster.nodes.forEach((node, i) => {
    const angle = -Math.PI / 2 + (i / count) * Math.PI * 2;
    // The ring is wider than tall; stay clear of the top and bottom edges.
    const x = 0.5 + (count === 1 ? 0 : 0.4) * Math.cos(angle);
    const y = 0.5 + (count === 1 ? 0 : 0.36) * Math.sin(angle);
    positions.set(node.id, [x, y]);
    const computer = computers.get(node.id);
    if (computer) {
      computer.chip.style.left = `${x * 100}%`;
      computer.chip.style.top = `${y * 100}%`;
    }
  });
  draw();
}

function aliveCount(cluster: ClusterState): number {
  return cluster.nodes.filter((n) => n.role !== "crashed").length;
}

function updateHealth(cluster: ClusterState): void {
  const total = cluster.nodes.length;
  const alive = aliveCount(cluster);
  const spare = alive - cluster.majority;
  const level = !cluster.has_quorum ? "frozen" : spare === 0 ? "risk" : "ok";
  health.dataset.level = level;
  if (level === "frozen") {
    healthTitle.textContent = `Game frozen: only ${alive} of ${total} computers working`;
    healthDetail.textContent = `Paxos needs ${cluster.majority} computers to agree on each move.`;
  } else {
    healthTitle.textContent = `${alive} of ${total} computers working`;
    healthDetail.textContent =
      level === "risk"
        ? `Needs ${cluster.majority}. One more down and the game freezes!`
        : `Needs ${cluster.majority} to keep playing · ${spare} more can go down`;
  }
  cluster.nodes.forEach((node, i) => {
    const dot = healthDots.children[i] as HTMLElement | undefined;
    if (dot) dot.dataset.role = node.role;
  });
}

function updateSaboteurBanner(): void {
  saboteurBanner.hidden = !saboteur;
  if (!saboteur) return;
  if (!latest) {
    saboteurBanner.textContent = "You're the saboteur! Destroy computers to freeze the game.";
    return;
  }
  const total = latest.nodes.length;
  const toFreeze = total - latest.majority + 1;
  saboteurBanner.textContent =
    `You're the saboteur! Destroy ${toFreeze} of the ${total} computers and Paxos ` +
    `can't agree on moves anymore, so the game freezes.`;
}

function updateComputers(cluster: ClusterState): void {
  const leader = cluster.nodes.find((n) => n.role === "leader");
  for (const node of cluster.nodes) {
    const computer = computers.get(node.id);
    if (!computer) continue;
    const down = node.role === "crashed";
    if (down) pending.delete(node.id);
    for (const el of [computer.chip, computer.row]) {
      el.dataset.role = node.role;
      el.classList.toggle("viewing", node.id === cluster.view_node);
    }
    computer.chipRole.textContent = ROLE_SYMBOLS[node.role];
    computer.badge.textContent = ROLE_LABELS[node.role];
    computer.shown.hidden = node.id !== cluster.view_node || down;
    computer.what.textContent = describe(node, leader);
    computer.row.title = technical(node);

    const button = computer.destroy;
    button.hidden = !saboteur;
    const busy = pending.has(node.id);
    button.disabled = down || busy || !destroyEnabled;
    button.textContent = down ? "Destroyed" : busy ? "Destroying…" : destroyLabel;
    button.setAttribute("aria-label", `${button.textContent} computer ${node.id}`);
  }
}

/** What this computer is doing, in words a player can follow. */
function describe(node: NodeState, leader: NodeState | undefined): string {
  if (node.error) return `Error: ${node.error}`;
  const votes = node.votes;
  switch (node.role) {
    case "crashed":
      return "Offline for the rest of the round";
    case "leader":
      return votes?.phase === 2
        ? `In charge · getting agreement ${votes.have}/${votes.need}`
        : "In charge: proposes every move";
    case "recovering":
      return "Becoming leader: finishing earlier moves first";
    case "candidate":
      return votes?.phase === 1
        ? `Asking for votes: ${votes.have}/${votes.need}`
        : "Asking the others to make it leader";
    case "follower": {
      const following = node.leader ?? leader?.id;
      if (following === undefined || following === null) return "Waiting for a leader";
      const behind = (leader?.executed_through ?? -1) - (node.executed_through ?? -1);
      const lag = behind > 0 ? ` · ${behind} move${behind === 1 ? "" : "s"} behind` : "";
      return `Following computer ${following}${lag}`;
    }
  }
}

/** The raw Paxos numbers, for anyone curious (hover the row). */
function technical(node: NodeState): string {
  const ballot = node.ballot ? `ballot ${node.ballot.counter}.${node.ballot.node_id}` : "no ballot";
  const executed = node.executed_through === null ? "–" : `#${node.executed_through}`;
  return `${ballot} · executed ${executed} · next tick ${node.next_tick} · ${node.accepted} accepted · sent ${node.sent} · received ${node.received}`;
}

function updateLog(cluster: ClusterState): void {
  const width = cluster.nodes[0]?.log.length ?? 0;
  logHead.textContent = `Log slots ${cluster.log_start}–${cluster.log_start + width - 1} (one slot per move)`;
  for (const node of cluster.nodes) {
    const row = computers.get(node.id)?.logRow;
    if (!row) continue;
    row.classList.toggle("crashed", node.role === "crashed");
    node.log.forEach((slot, i) => {
      const cell = row.children[i + 1] as HTMLElement | undefined;
      if (!cell) return;
      cell.className = `slot ${slot.status}${slot.noop ? " noop" : ""}`;
      const number = cluster.log_start + i;
      const ballot = slot.ballot === null ? "" : `, ballot ${slot.ballot}`;
      cell.title = `Slot ${number}: ${slot.status}${slot.noop ? " no-op" : ""}${ballot}`;
    });
  }
}

/** Leader changes are the interesting events; note them in the feed. */
function trackLeader(cluster: ClusterState): void {
  const leader = cluster.nodes.find((n) => n.role === "leader") ?? null;
  const id = leader?.id ?? null;
  if (id !== null && id !== lastLeader) {
    addNotice(
      lastLeader === null ? `Computer ${id} is the leader` : `Computer ${id} took over as leader`,
    );
  }
  if (id !== null) lastLeader = id;
}

function animate(now: number): void {
  pulses = pulses.filter((p) => now - p.start < PULSE_MS);
  draw(now);
  frame = pulses.length > 0 ? requestAnimationFrame(animate) : 0;
}

function draw(now = performance.now()): void {
  const ctx = canvas.getContext("2d");
  if (!ctx) return;
  const dpr = window.devicePixelRatio || 1;
  const { clientWidth: w, clientHeight: h } = canvas;
  // Resizing the backing store every frame is costly; only do it on a real change.
  if (canvas.width !== Math.round(w * dpr)) canvas.width = Math.round(w * dpr);
  if (canvas.height !== Math.round(h * dpr)) canvas.height = Math.round(h * dpr);
  ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
  ctx.clearRect(0, 0, w, h);
  if (!latest) return;

  const point = (id: number): [number, number] => {
    const [x, y] = positions.get(id) ?? [0.5, 0.5];
    return [x * w, y * h];
  };
  const alive = new Set(latest.nodes.filter((n) => n.role !== "crashed").map((n) => n.id));

  // Links: dashed when either end is destroyed.
  ctx.lineWidth = 1;
  for (const a of latest.nodes) {
    for (const b of latest.nodes) {
      if (a.id >= b.id) continue;
      const down = !alive.has(a.id) || !alive.has(b.id);
      ctx.strokeStyle = down ? "rgb(255 255 255 / 10%)" : "rgb(255 255 255 / 25%)";
      ctx.setLineDash(down ? [4, 6] : []);
      ctx.beginPath();
      ctx.moveTo(...point(a.id));
      ctx.lineTo(...point(b.id));
      ctx.stroke();
    }
  }
  ctx.setLineDash([]);

  if (paused || reducedMotion.matches) {
    // Static view: highlight the links that carried messages in the last update.
    ctx.lineWidth = 3;
    for (const t of latest.traffic) {
      if (t.kind === "Heartbeat" || t.kind === "HeartbeatReply") continue;
      ctx.strokeStyle = KIND_COLORS[t.kind];
      ctx.beginPath();
      ctx.moveTo(...point(t.from));
      ctx.lineTo(...point(t.to));
      ctx.stroke();
    }
    return;
  }

  for (const pulse of pulses) {
    const progress = (now - pulse.start) / PULSE_MS;
    if (progress < 0 || progress > 1) continue;
    const [x1, y1] = point(pulse.from);
    const [x2, y2] = point(pulse.to);
    const heartbeat = pulse.kind === "Heartbeat" || pulse.kind === "HeartbeatReply";
    ctx.globalAlpha = heartbeat ? 0.35 : 0.95;
    ctx.fillStyle = KIND_COLORS[pulse.kind];
    ctx.beginPath();
    ctx.arc(x1 + (x2 - x1) * progress, y1 + (y2 - y1) * progress, heartbeat ? 2.5 : 5, 0, Math.PI * 2);
    ctx.fill();
  }
  ctx.globalAlpha = 1;
}

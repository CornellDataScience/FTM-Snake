//! The `--PAXOS` cluster panel: one card per simulated computer arranged in a
//! ring, animated peer messages between them, and each computer's log slots.
//! It only draws what the server reports; it holds no Paxos logic.
import type { ClusterState, MessageKind, NodeRole, NodeState } from "./protocol";

const $ = <T extends HTMLElement>(id: string) => document.getElementById(id) as T;

const panel = $<HTMLElement>("cluster-panel");
const summary = $<HTMLParagraphElement>("cluster-summary");
const saboteurBanner = $<HTMLParagraphElement>("saboteur-banner");
const ring = $<HTMLDivElement>("cluster-ring");
const canvas = $<HTMLCanvasElement>("cluster-canvas");
const logHead = $<HTMLParagraphElement>("cluster-log-head");
const logGrid = $<HTMLDivElement>("cluster-log");
const feed = $<HTMLUListElement>("cluster-feed");
const motionToggle = $<HTMLButtonElement>("motion-toggle");

/** How long a message takes to cross the ring on screen (slowed down for viewing). */
const PULSE_MS = 650;
const FEED_LENGTH = 8;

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
  recovering: "Recovering",
  candidate: "Candidate",
  follower: "Follower",
  crashed: "Destroyed",
};

interface Card {
  root: HTMLElement;
  role: HTMLElement;
  ballot: HTMLElement;
  progress: HTMLElement;
  votes: HTMLElement;
  destroy: HTMLButtonElement;
  logRow: HTMLElement;
}

interface Pulse {
  from: number;
  to: number;
  kind: MessageKind;
  start: number;
}

let cards = new Map<number, Card>();
let positions = new Map<number, [number, number]>();
let pulses: Pulse[] = [];
let latest: ClusterState | null = null;
let saboteur = false;
let interactive = false;
let paused = false;
let frame = 0;
let lastLeader: number | null = null;
let onDestroy: (nodeId: number) => void = () => {};

const reducedMotion = window.matchMedia("(prefers-reduced-motion: reduce)");

motionToggle.addEventListener("click", () => {
  paused = !paused;
  motionToggle.textContent = paused ? "Play messages" : "Pause messages";
  pulses = [];
  draw();
});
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
  lastLeader = null;
  pulses = [];
  cards = new Map();
  ring.querySelectorAll(".node").forEach((node) => node.remove());
  logGrid.replaceChildren();
  feed.replaceChildren();
  setSaboteur(false);
  interactive = false;
}

export function setSaboteur(value: boolean): void {
  saboteur = value;
  saboteurBanner.hidden = !value;
  if (latest) updateCards(latest);
}

/** Destroy buttons only work while a round is running. */
export function setRoundActive(active: boolean): void {
  interactive = active;
  if (latest) updateCards(latest);
}

export function addNotice(message: string): void {
  const item = document.createElement("li");
  item.textContent = message;
  feed.prepend(item);
  while (feed.children.length > FEED_LENGTH) feed.lastElementChild?.remove();
}

export function showCluster(cluster: ClusterState): void {
  if (panel.hidden) resetCluster(true);
  if (cards.size !== cluster.nodes.length) buildCards(cluster);
  latest = cluster;
  const now = performance.now();
  if (!paused && !reducedMotion.matches) {
    // Spread one update's messages over its 100 ms window so they don't move in lockstep.
    cluster.traffic.forEach((t, i) => {
      pulses.push({ ...t, start: now + (i / Math.max(1, cluster.traffic.length)) * 100 });
    });
  }
  updateSummary(cluster);
  updateCards(cluster);
  updateLog(cluster);
  trackLeader(cluster);
  if (!frame) frame = requestAnimationFrame(animate);
}

function buildCards(cluster: ClusterState): void {
  ring.querySelectorAll(".node").forEach((node) => node.remove());
  logGrid.replaceChildren();
  cards = new Map();
  for (const node of cluster.nodes) {
    const root = document.createElement("article");
    root.className = "node";
    root.setAttribute("aria-label", `Computer ${node.id}`);
    root.innerHTML = `
      <div class="node-top"><span class="monitor" aria-hidden="true"></span><strong>Computer ${node.id}</strong></div>
      <span class="role"></span>
      <span class="node-line ballot"></span>
      <span class="node-line progress"></span>
      <span class="node-line votes"></span>
      <button class="destroy" type="button">Destroy</button>`;
    const destroy = root.querySelector<HTMLButtonElement>(".destroy")!;
    destroy.setAttribute("aria-label", `Destroy computer ${node.id}`);
    destroy.addEventListener("click", () => onDestroy(node.id));
    ring.append(root);

    const logRow = document.createElement("div");
    logRow.className = "log-row";
    const label = document.createElement("span");
    label.className = "log-label";
    label.textContent = String(node.id);
    logRow.append(label);
    for (let i = 0; i < node.log.length; i++) logRow.append(document.createElement("span"));
    logGrid.append(logRow);

    cards.set(node.id, {
      root,
      role: root.querySelector(".role")!,
      ballot: root.querySelector(".ballot")!,
      progress: root.querySelector(".progress")!,
      votes: root.querySelector(".votes")!,
      destroy,
      logRow,
    });
  }
  layout(cluster);
}

/** Place cards evenly on a circle, starting at the top. */
function layout(cluster: ClusterState): void {
  const count = cluster.nodes.length;
  positions = new Map();
  cluster.nodes.forEach((node, i) => {
    const angle = -Math.PI / 2 + (i / count) * Math.PI * 2;
    const radius = count === 1 ? 0 : 0.36;
    const x = 0.5 + radius * Math.cos(angle);
    const y = 0.5 + radius * Math.sin(angle);
    positions.set(node.id, [x, y]);
    const card = cards.get(node.id);
    if (card) {
      card.root.style.left = `${x * 100}%`;
      card.root.style.top = `${y * 100}%`;
    }
  });
  draw();
}

function updateSummary(cluster: ClusterState): void {
  const alive = cluster.nodes.filter((n) => n.role !== "crashed").length;
  const leader = cluster.nodes.find((n) => n.role === "leader");
  const parts = [
    `${alive}/${cluster.nodes.length} computers alive`,
    `majority ${cluster.majority}`,
    leader ? `leader: computer ${leader.id}` : "no leader",
    `board from computer ${cluster.view_node}`,
  ];
  summary.textContent = parts.join(" · ");
  summary.classList.toggle("warning", !cluster.has_quorum);
  if (!cluster.has_quorum) summary.textContent += " · No majority: the game is frozen";
}

function updateCards(cluster: ClusterState): void {
  for (const node of cluster.nodes) {
    const card = cards.get(node.id);
    if (!card) continue;
    card.root.dataset.role = node.role;
    card.root.classList.toggle("viewing", node.id === cluster.view_node);
    card.role.textContent = ROLE_LABELS[node.role];
    card.ballot.textContent = node.ballot
      ? `ballot ${node.ballot.counter}.${node.ballot.node_id}`
      : "no ballot";
    card.progress.textContent = `exec ${slotText(node.executed_through)} · tick ${node.next_tick}`;
    card.votes.textContent = votesText(node);
    card.root.title = `${node.accepted} accepted p-values · sent ${node.sent} · received ${node.received}${node.error ? ` · error: ${node.error}` : ""}`;
    card.destroy.hidden = !saboteur || node.role === "crashed";
    card.destroy.disabled = !interactive;
  }
}

function slotText(slot: number | null): string {
  return slot === null ? "–" : `#${slot}`;
}

function votesText(node: NodeState): string {
  if (node.error) return `error: ${node.error}`;
  const votes = node.votes;
  if (!votes) return node.role === "crashed" ? "offline" : " ";
  return votes.phase === 1
    ? `P1b ${votes.have}/${votes.need}`
    : `P2b ${votes.have}/${votes.need} · slot #${votes.slot}`;
}

function updateLog(cluster: ClusterState): void {
  const width = cluster.nodes[0]?.log.length ?? 0;
  logHead.textContent = `Log slots ${cluster.log_start}–${cluster.log_start + width - 1}`;
  for (const node of cluster.nodes) {
    const row = cards.get(node.id)?.logRow;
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
    const ballot = leader?.ballot;
    addNotice(
      `Computer ${id} is the leader${ballot ? ` (ballot ${ballot.counter}.${ballot.node_id})` : ""}`,
    );
  }
  lastLeader = id;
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
  canvas.width = w * dpr;
  canvas.height = h * dpr;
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
      ctx.strokeStyle = down ? "rgb(255 255 255 / 12%)" : "rgb(255 255 255 / 28%)";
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

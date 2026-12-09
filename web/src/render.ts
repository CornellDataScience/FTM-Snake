import type { Direction, GameState, Point, SnakeState } from "./protocol";

// Google Snake palette.
const LIGHT_TILE = "#aad751";
const DARK_TILE = "#a2d149";
const APPLE = "#e7471d";
const LEAF = "#4a752c";
const EYE = "#ffffff";
const PUPIL = "#1a1a1a";

/** Shown before the server sends its first state. */
export const EMPTY_BOARD: GameState = { tick: 0, width: 25, height: 25, snakes: [], apples: [] };

/** A stable color for any player ID, with no fixed palette limit. */
export function playerColor(id: string): string {
  // Numeric IDs step by the golden angle so consecutive players look distinct.
  let key = Number(id);
  if (!Number.isInteger(key)) {
    key = 0;
    for (const char of id) key = (key * 31 + char.charCodeAt(0)) >>> 0;
  }
  return `hsl(${(key * 137.508) % 360} 70% 45%)`;
}

export interface DrawOptions {
  /** Name tags over every head, and a ring around yours (the start countdown). */
  labels?: boolean;
  /** Where your snake's eyes look: a turn you pressed that the board does not show yet. */
  facing?: Direction | null;
  /** Your snake's path, already in cell units (prediction), instead of the interpolated server one. */
  ownPath?: Vec[] | null;
  /** Apples your predicted snake has already eaten. */
  hideApples?: Point[];
}

/** What to draw: snakes `t` of the way (0..1) from `from` to `to`. */
export interface BoardView {
  from: GameState;
  to: GameState;
  t: number;
}

type Vec = [x: number, y: number];

const OFFSETS: Record<Direction, Vec> = { up: [0, -1], down: [0, 1], left: [-1, 0], right: [1, 0] };

/** The direction a snake last moved: from its neck to its head. */
export function heading(segments: Point[]): Direction | null {
  if (segments.length < 2) return null;
  const [[hx, hy], [nx, ny]] = segments;
  if (hx !== nx) return hx > nx ? "right" : "left";
  if (hy !== ny) return hy > ny ? "down" : "up";
  return null;
}

/**
 * The cells to draw for one snake, head first, `t` of the way through its
 * move. The head and tail slide; the body in between is already in place.
 * Anything other than a one-cell step (a new snake, a skipped state, a dead
 * snake that stopped) snaps to `next`.
 */
export function snakePath(prev: Point[] | undefined, next: Point[], t: number): Vec[] {
  if (!prev || t <= 0 || !isOneStep(prev, next)) return next.map(([x, y]) => [x, y]);
  const tail = prev[prev.length - 1];
  return [lerp(prev[0], next[0], t), ...next.slice(1), lerp(tail, next[next.length - 1], t)];
}

/** `next` is `prev` moved one cell forward, possibly one longer from eating. */
function isOneStep(prev: Point[], next: Point[]): boolean {
  if (next.length !== prev.length && next.length !== prev.length + 1) return false;
  const [[px, py], [nx, ny]] = [prev[0], next[0]];
  if (Math.abs(px - nx) + Math.abs(py - ny) !== 1) return false;
  for (let i = 1; i < next.length; i++) {
    if (next[i][0] !== prev[i - 1][0] || next[i][1] !== prev[i - 1][1]) return false;
  }
  return true;
}

function lerp([ax, ay]: Point, [bx, by]: Point, t: number): Vec {
  return [ax + (bx - ax) * t, ay + (by - ay) * t];
}

/** Match the backing store to the element's size; only touches it when that changes. */
function fitCanvas(canvas: HTMLCanvasElement): { width: number; height: number; dpr: number } {
  const dpr = window.devicePixelRatio || 1;
  const { clientWidth: width, clientHeight: height } = canvas;
  const w = Math.round(width * dpr);
  const h = Math.round(height * dpr);
  if (canvas.width !== w) canvas.width = w;
  if (canvas.height !== h) canvas.height = h;
  return { width, height, dpr };
}

/** The checkerboard, cached until the canvas or board size changes. */
let tiles: { key: string; image: HTMLCanvasElement } | null = null;

function tileImage(width: number, height: number, dpr: number, state: GameState, cell: number, ox: number, oy: number): HTMLCanvasElement {
  const key = `${width}x${height}@${dpr}:${state.width}x${state.height}`;
  if (tiles?.key === key) return tiles.image;
  const image = document.createElement("canvas");
  image.width = Math.round(width * dpr);
  image.height = Math.round(height * dpr);
  const ctx = image.getContext("2d")!;
  ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
  for (let y = 0; y < state.height; y++) {
    for (let x = 0; x < state.width; x++) {
      ctx.fillStyle = (x + y) % 2 === 0 ? LIGHT_TILE : DARK_TILE;
      ctx.fillRect(ox + x * cell, oy + y * cell, cell, cell);
    }
  }
  tiles = { key, image };
  return image;
}

export function drawGame(
  canvas: HTMLCanvasElement,
  { from, to, t }: BoardView,
  playerId: string | null,
  { labels = false, facing = null, ownPath = null, hideApples = [] }: DrawOptions = {},
): void {
  const ctx = canvas.getContext("2d");
  if (!ctx) return;
  const { width, height, dpr } = fitCanvas(canvas);
  if (width === 0 || height === 0) return;
  ctx.setTransform(1, 0, 0, 1, 0, 0);
  ctx.clearRect(0, 0, canvas.width, canvas.height);

  const cell = Math.min(width / to.width, height / to.height);
  const ox = (width - cell * to.width) / 2;
  const oy = (height - cell * to.height) / 2;
  const center = ([x, y]: Vec): Vec => [ox + (x + 0.5) * cell, oy + (y + 0.5) * cell];

  ctx.drawImage(tileImage(width, height, dpr, to, cell, ox, oy), 0, 0);
  ctx.setTransform(dpr, 0, 0, dpr, 0, 0);

  // An apple stays until the head that eats it has arrived.
  const heads = to.snakes.map((snake) => snake.segments[0]).filter(Boolean);
  const eaten = t < 1 ? from.apples.filter(([x, y]) => heads.some((h) => h[0] === x && h[1] === y)) : [];
  const hidden = new Set(hideApples.map(([x, y]) => `${x},${y}`));
  for (const apple of [...to.apples, ...eaten].filter(([x, y]) => !hidden.has(`${x},${y}`))) {
    const [cx, cy] = center(apple);
    ctx.fillStyle = APPLE;
    ctx.beginPath();
    ctx.arc(cx, cy + cell * 0.05, cell * 0.38, 0, Math.PI * 2);
    ctx.fill();
    ctx.fillStyle = LEAF;
    ctx.beginPath();
    ctx.ellipse(cx + cell * 0.12, cy - cell * 0.32, cell * 0.14, cell * 0.07, -0.6, 0, Math.PI * 2);
    ctx.fill();
  }

  const drawn: { snake: SnakeState; head: Vec }[] = [];
  for (const snake of to.snakes) {
    if (snake.segments.length === 0) continue;
    const prev = from.snakes.find((s) => s.id === snake.id)?.segments;
    const mine = snake.id === playerId && snake.alive && ownPath;
    const path = (mine ? ownPath : snakePath(prev, snake.segments, t)).map(center);
    const color = playerColor(snake.id);
    ctx.globalAlpha = snake.alive ? 1 : 0.4;
    ctx.lineCap = "round";
    ctx.lineJoin = "round";
    ctx.beginPath();
    path.forEach(([x, y], i) => (i === 0 ? ctx.moveTo(x, y) : ctx.lineTo(x, y)));
    if (path.length === 1) ctx.lineTo(...path[0]);
    // Identify your snake independently of its color.
    if (snake.id === playerId) {
      ctx.strokeStyle = "#ffffff";
      ctx.lineWidth = cell * 0.9;
      ctx.stroke();
    }
    ctx.strokeStyle = color;
    ctx.lineWidth = cell * 0.7;
    ctx.stroke();
    const look = (snake.id === playerId && snake.alive && facing) || heading(snake.segments) || "right";
    drawEyes(ctx, path[0], OFFSETS[look], cell);
    ctx.globalAlpha = 1;
    drawn.push({ snake, head: path[0] });
  }

  if (labels) {
    // Draw tags last so no snake covers another player's name.
    for (const { snake, head: [hx, hy] } of drawn) {
      const mine = snake.id === playerId;
      if (mine) {
        ctx.strokeStyle = "#ffffff";
        ctx.lineWidth = Math.max(2, cell * 0.12);
        ctx.beginPath();
        ctx.arc(hx, hy, cell * 0.85, 0, Math.PI * 2);
        ctx.stroke();
      }
      drawTag(ctx, mine ? "You" : snake.name, hx, hy - cell * 1.1, cell, mine, playerColor(snake.id));
    }
  }
}

/** A rounded name tag centered above (x, y), kept inside the canvas. */
function drawTag(
  ctx: CanvasRenderingContext2D,
  text: string,
  x: number,
  y: number,
  cell: number,
  mine: boolean,
  color: string,
): void {
  const size = Math.max(11, cell * (mine ? 0.75 : 0.6));
  ctx.font = `${mine ? 700 : 500} ${size}px Roboto, Arial, sans-serif`;
  ctx.textAlign = "center";
  ctx.textBaseline = "middle";
  const padX = size * 0.5;
  const w = ctx.measureText(text).width + padX * 2;
  const h = size * 1.5;
  const { clientWidth, clientHeight } = ctx.canvas;
  const left = Math.min(Math.max(x - w / 2, 2), clientWidth - w - 2);
  const top = Math.min(Math.max(y - h / 2, 2), clientHeight - h - 2);
  ctx.fillStyle = mine ? "#ffffff" : "rgb(0 0 0 / 70%)";
  ctx.beginPath();
  ctx.roundRect(left, top, w, h, h / 2);
  ctx.fill();
  ctx.strokeStyle = color;
  ctx.lineWidth = 2;
  ctx.stroke();
  ctx.fillStyle = mine ? "#1a1a1a" : "#ffffff";
  ctx.fillText(text, left + w / 2, top + h / 2 + 1);
}

function drawEyes(ctx: CanvasRenderingContext2D, [hx, hy]: Vec, [fx, fy]: Vec, cell: number): void {
  for (const side of [-1, 1]) {
    const ex = hx + fx * cell * 0.12 + -fy * side * cell * 0.17;
    const ey = hy + fy * cell * 0.12 + fx * side * cell * 0.17;
    ctx.fillStyle = EYE;
    ctx.beginPath();
    ctx.arc(ex, ey, cell * 0.12, 0, Math.PI * 2);
    ctx.fill();
    ctx.fillStyle = PUPIL;
    ctx.beginPath();
    ctx.arc(ex + fx * cell * 0.04, ey + fy * cell * 0.04, cell * 0.06, 0, Math.PI * 2);
    ctx.fill();
  }
}

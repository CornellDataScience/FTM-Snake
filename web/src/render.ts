import type { GameState, Point } from "./protocol";

// Google Snake palette.
const LIGHT_TILE = "#aad751";
const DARK_TILE = "#a2d149";
const APPLE = "#e7471d";
const LEAF = "#4a752c";
const EYE = "#ffffff";
const PUPIL = "#1a1a1a";

/** Shown before the server sends its first state. */
export const EMPTY_BOARD: GameState = { width: 25, height: 25, snakes: [], apples: [] };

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
}

export function drawGame(
  canvas: HTMLCanvasElement,
  state: GameState,
  playerId: string | null,
  { labels = false }: DrawOptions = {},
): void {
  const ctx = canvas.getContext("2d");
  if (!ctx) return;
  const dpr = window.devicePixelRatio || 1;
  const { clientWidth, clientHeight } = canvas;
  canvas.width = clientWidth * dpr;
  canvas.height = clientHeight * dpr;
  ctx.setTransform(dpr, 0, 0, dpr, 0, 0);

  const cell = Math.min(clientWidth / state.width, clientHeight / state.height);
  const ox = (clientWidth - cell * state.width) / 2;
  const oy = (clientHeight - cell * state.height) / 2;
  const center = ([x, y]: Point): [number, number] => [ox + (x + 0.5) * cell, oy + (y + 0.5) * cell];

  for (let y = 0; y < state.height; y++) {
    for (let x = 0; x < state.width; x++) {
      ctx.fillStyle = (x + y) % 2 === 0 ? LIGHT_TILE : DARK_TILE;
      ctx.fillRect(ox + x * cell, oy + y * cell, cell, cell);
    }
  }

  for (const apple of state.apples) {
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

  for (const snake of state.snakes) {
    if (snake.segments.length === 0) continue;
    const color = playerColor(snake.id);
    ctx.globalAlpha = snake.alive ? 1 : 0.4;
    ctx.strokeStyle = color;
    ctx.lineWidth = cell * 0.7;
    ctx.lineCap = "round";
    ctx.lineJoin = "round";
    ctx.beginPath();
    for (const [i, segment] of snake.segments.entries()) {
      const [cx, cy] = center(segment);
      if (i === 0) ctx.moveTo(cx, cy);
      else ctx.lineTo(cx, cy);
    }
    if (snake.segments.length === 1) ctx.lineTo(...center(snake.segments[0]));
    // Identify your snake independently of its color.
    if (snake.id === playerId) {
      ctx.strokeStyle = "#ffffff";
      ctx.lineWidth = cell * 0.9;
      ctx.stroke();
      ctx.strokeStyle = color;
      ctx.lineWidth = cell * 0.7;
    }
    ctx.stroke();
    drawEyes(ctx, snake.segments, center, cell);
    ctx.globalAlpha = 1;
  }

  if (labels) {
    // Draw tags last so no snake covers another player's name.
    for (const snake of state.snakes) {
      if (snake.segments.length === 0) continue;
      const mine = snake.id === playerId;
      const [hx, hy] = center(snake.segments[0]);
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

function drawEyes(
  ctx: CanvasRenderingContext2D,
  segments: Point[],
  center: (p: Point) => [number, number],
  cell: number,
): void {
  const [hx, hy] = center(segments[0]);
  // Face away from the neck; default to facing right.
  const [nx, ny] = segments.length > 1 ? center(segments[1]) : [hx - cell, hy];
  const fx = Math.sign(hx - nx);
  const fy = Math.sign(hy - ny);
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

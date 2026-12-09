//! Own-snake prediction (opt-in with `?predict=1`).
//!
//! The server is still the only authority, but it now numbers every state with
//! its game tick and accepts turns aimed at a tick. That makes the game
//! deterministic enough to run your own snake ahead of the network: a turn is
//! drawn at the next cell boundary after the key press instead of after a round
//! trip, a tick wait and the playout delay, and your snake moves on a steady
//! local clock, so network jitter no longer makes it stutter. Other snakes keep
//! using the jitter buffer in `playout.ts`.
//!
//! How a turn stays in sync: the client picks the tick `N` the turn will be
//! applied on, draws it on that schedule, and sends `{direction, tick: N}`. The
//! server holds it until tick N is next, so it lands exactly where it was drawn
//! unless the packet is late. If it was late the next state shows it did not
//! happen, and the prediction re-aims the turn one tick later (one visible
//! correction). Every new state re-anchors the prediction, so errors never pile up.
import type { Direction, GameState, Point, SnakeState } from "./protocol";
import { heading, snakePath } from "./render";

export const STEP_MS = 100;
const OPPOSITE: Record<Direction, Direction> = { up: "down", down: "up", left: "right", right: "left" };
const OFFSET: Record<Direction, Point> = { up: [0, -1], down: [0, 1], left: [-1, 0], right: [1, 0] };
/** Server-side time between a batch closing and its state leaving (--PAXOS ~25 ms), plus slack. */
const SERVER_MARGIN_MS = 30;
/** Predict at most this many ticks past the newest state. */
const LOOKAHEAD = 10;
/** A turn is aimed at most this many ticks past the newest state. */
const MAX_TURN_AHEAD = 8;
const WINDOW = 40;
const PONG_WINDOW = 12;
/** The clock estimate and lead move at most this fast (ms per second), so a new sample never makes the snake jump. */
const MAX_SLEW_PER_SEC = 25;

/** Maps game ticks to the local clock, from state arrival times and pong round trips. */
export class ServerClock {
  private offsets: number[] = [];
  private rtts: number[] = [];
  private lastTick = -1;
  private used: number | null = null;
  private leadUsed: number | null = null;
  private lastNow = 0;

  reset(): void {
    this.offsets = [];
    this.lastTick = -1;
    this.used = null;
    this.leadUsed = null;
  }

  onState(tick: number, now: number): void {
    if (tick <= this.lastTick) this.reset();
    this.lastTick = tick;
    this.offsets.push(now - tick * STEP_MS);
    if (this.offsets.length > WINDOW) this.offsets.shift();
  }

  onPong(rtt: number): void {
    this.rtts.push(rtt);
    if (this.rtts.length > PONG_WINDOW) this.rtts.shift();
  }

  get ready(): boolean {
    return this.offsets.length >= 3;
  }

  /** Least-delayed one-way trip, from the smallest recent round trip. */
  get oneWay(): number {
    return this.rtts.length ? Math.min(...this.rtts) / 2 : 15;
  }

  /** How late the slowest ~5% of states ran, a stand-in for jitter either way. */
  get jitter(): number {
    if (this.offsets.length < 5) return 30;
    const base = Math.min(...this.offsets);
    const late = this.offsets.map((o) => o - base).sort((a, b) => a - b);
    return late[Math.floor(late.length * 0.95)];
  }

  /**
   * How far past the server's clock to draw. A turn drawn at the next cell
   * boundary has `STEP_MS + lead` before the server must have it; the trip
   * and jitter must fit in that. Not eased: see `leadUsed`.
   */
  get lead(): number {
    return Math.max(0, Math.min(150, this.oneWay + this.jitter + SERVER_MARGIN_MS - STEP_MS));
  }

  /** Your snake's position on the tick timeline at local time `now`. */
  position(now: number): number {
    const slew = (MAX_SLEW_PER_SEC * Math.min(100, Math.max(0, now - this.lastNow))) / 1000;
    this.lastNow = now;
    // Both estimates are eased, because any step in either one would move the snake.
    const epochTarget = Math.min(...this.offsets) - this.oneWay;
    this.used = ease(this.used, epochTarget, slew);
    this.leadUsed = ease(this.leadUsed, this.lead, slew);
    return (now + this.leadUsed - this.used) / STEP_MS;
  }
}

function ease(current: number | null, target: number, slew: number): number {
  if (current === null) return target;
  return current + Math.max(-slew, Math.min(slew, target - current));
}

interface Turn {
  tick: number;
  direction: Direction;
  /** Times it was re-aimed because it arrived late. */
  retries?: number;
}

/** Your own snake's frames: `frames[i]` is its body after tick `anchor + i`. */
export class Predictor {
  anchor = -1;
  private snake: SnakeState | null = null;
  private apples: Point[] = [];
  private width = 0;
  private height = 0;
  private turns: Turn[] = [];
  private frames: Point[][] = [];
  private eaten: Point[][] = [];
  /** Turns the server applied later than aimed, for debugging. */
  lateTurns = 0;
  /** New states whose own snake differed from the prediction, for debugging. */
  corrections = 0;

  get active(): boolean {
    return this.snake !== null && this.snake.alive && this.frames.length > 0;
  }

  clear(): void {
    this.snake = null;
    this.turns = [];
    this.frames = [];
    this.anchor = -1;
  }

  /** Re-anchors on the newest server state. */
  onState(state: GameState, playerId: string | null): void {
    const me = state.snakes.find((s) => s.id === playerId);
    if (!me || !me.alive || me.segments.length < 2) return this.clear();
    // Did the server show what we predicted for this tick?
    const expected = this.frameAt(state.tick);
    if (expected && !sameSegments(expected, me.segments)) this.corrections++;
    this.anchor = state.tick;
    this.snake = me;
    this.apples = state.apples;
    this.width = state.width;
    this.height = state.height;
    const current = heading(me.segments);
    const applied = this.turns.filter((t) => t.tick <= state.tick);
    this.turns = this.turns.filter((t) => t.tick > state.tick);
    // A turn aimed at a tick that has passed without showing up arrived late:
    // the server applies it on the next tick it can.
    const last = applied[applied.length - 1];
    if (last && last.direction !== current && (last.retries ?? 0) < 2) {
      this.lateTurns++;
      this.turns.push({ ...last, tick: state.tick + 1, retries: (last.retries ?? 0) + 1 });
      this.turns.sort((a, b) => a.tick - b.tick);
    }
    this.simulate();
  }

  /** The direction the snake will be heading once every scheduled turn has happened. */
  directionAfterTurns(): Direction | null {
    if (!this.snake) return null;
    const sorted = [...this.turns].sort((a, b) => a.tick - b.tick);
    return sorted.length ? sorted[sorted.length - 1].direction : heading(this.snake.segments);
  }

  lastTurnTick(): number {
    return this.turns.reduce((tick, turn) => Math.max(tick, turn.tick), this.anchor);
  }

  /** Schedules a turn for `tick`. Returns false when too far ahead. */
  addTurn(direction: Direction, tick: number): boolean {
    if (!this.active || tick - this.anchor > MAX_TURN_AHEAD) return false;
    this.turns.push({ tick, direction });
    this.simulate();
    return true;
  }

  /** Where to draw your snake at timeline position `position`, plus apples it has already eaten. */
  pose(position: number): { path: [number, number][]; facing: Direction; eaten: Point[] } | null {
    if (!this.active) return null;
    const last = this.frames.length - 1;
    const rel = Math.max(0, Math.min(last, position - this.anchor));
    const i = Math.min(Math.floor(rel), last - 1);
    const from = this.frames[Math.max(0, i)];
    const to = this.frames[Math.min(last, i + 1)];
    const t = i < 0 ? 0 : rel - i;
    const path = snakePath(from, to, t);
    const eaten = this.eaten.slice(0, Math.min(last, i + 1) + 1).flat();
    return { path, facing: heading(to) ?? heading(from) ?? "right", eaten };
  }

  private frameAt(tick: number): Point[] | null {
    const i = tick - this.anchor;
    return this.frames.length && i >= 0 && i < this.frames.length ? this.frames[i] : null;
  }

  private simulate(): void {
    if (!this.snake) return;
    let body = this.snake.segments.map(([x, y]) => [x, y] as Point);
    let direction = heading(body) ?? "right";
    const apples = new Set(this.apples.map(([x, y]) => `${x},${y}`));
    this.frames = [body];
    this.eaten = [[]];
    for (let step = 1; step <= LOOKAHEAD; step++) {
      const turn = this.turns.find((t) => t.tick === this.anchor + step);
      if (turn && turn.direction !== direction && turn.direction !== OPPOSITE[direction]) direction = turn.direction;
      const [dx, dy] = OFFSET[direction];
      const head = body[0];
      const next: Point = [head[0] + dx, head[1] + dy];
      const key = `${next[0]},${next[1]}`;
      const grow = apples.has(key);
      const tail = grow ? body : body.slice(0, -1);
      const blocked =
        next[0] < 0 || next[1] < 0 || next[0] >= this.width || next[1] >= this.height ||
        tail.some(([x, y]) => x === next[0] && y === next[1]);
      if (blocked) {
        // Stop at the wall or our own body: the server will say what happened.
        this.frames.push(body);
        this.eaten.push([]);
        continue;
      }
      if (grow) apples.delete(key);
      body = [next, ...tail];
      this.frames.push(body);
      this.eaten.push(grow ? [next] : []);
    }
  }
}

function sameSegments(a: Point[], b: Point[]): boolean {
  return a.length === b.length && a.every(([x, y], i) => x === b[i][0] && y === b[i][1]);
}

/** The first tick whose turn can still be drawn at the next cell boundary after `position`. */
export function turnTick(position: number, anchor: number, lastTurnTick: number): number {
  // The head moves into the turned direction during the step ending at tick N.
  const boundary = Math.ceil(position - 1e-9);
  return Math.max(boundary + 1, anchor + 1, lastTurnTick + 1);
}

//! Jitter buffer: plays server states out at the server's own step cadence.
//!
//! States leave the server every 100 ms, but the network delivers them
//! unevenly (late, then bunched). Drawing each one the moment it arrives makes
//! snakes stutter. Instead every state gets a slot on a timeline (one step
//! apart) and is shown a small delay after its estimated send time. The delay
//! follows recent jitter: a few tens of ms on a clean network, more on a bumpy
//! one. The playback clock speeds up or slows down a little to absorb changes,
//! so it never jumps or runs backwards.
import type { GameState } from "./protocol";

/** One game tick, in both server modes. */
export const STEP_MS = 100;
/** Recent arrivals used to estimate jitter. */
const WINDOW = 30;
const MIN_DELAY_MS = 20;
const MAX_DELAY_MS = 180;
const DELAY_MARGIN_MS = 15;
/** A pause this long (countdown, a frozen cluster) starts a new timeline. */
const REBASE_GAP_MS = 4 * STEP_MS;
/** How hard the playback clock steers towards its target, and the most it may stretch time. */
const CATCH_UP_GAIN = 0.5;
const MAX_STRETCH = 0.15;
/** Further behind than this (steps), skip ahead instead of catching up. */
const SNAP_STEPS = 3;

interface Frame {
  /** Position on the timeline, one step apart. */
  index: number;
  state: GameState;
  /** Runs once, when playback reaches this frame. */
  onShow?: () => void;
}

/** What to draw now: slide from `from` to `to`, `t` of the way (0..1). */
export interface View {
  from: GameState;
  to: GameState;
  t: number;
}

export class Playout {
  private frames: Frame[] = [];
  /** Arrival time minus `index * STEP_MS` for recent frames. */
  private offsets: number[] = [];
  private lastArrival = -Infinity;
  private delay = STEP_MS;
  /** Playback position on the timeline, in steps. */
  private position = 0;
  private lastNow: number | null = null;
  private holds = 0;

  constructor(initial: GameState) {
    this.reset(initial);
  }

  /** Show `state` immediately with nothing to animate (round start, leaving). */
  reset(state: GameState, now = -Infinity): void {
    this.frames = [{ index: 0, state }];
    this.offsets = [];
    this.lastArrival = now;
    this.position = 0;
  }

  /** Queues a state that just arrived. */
  push(state: GameState, now: number, onShow?: () => void): void {
    const last = this.frames[this.frames.length - 1];
    const index = last.index + 1;
    if (this.offsets.length === 0 || now - this.lastArrival > REBASE_GAP_MS) {
      // After a pause the old timing says nothing about the new stream: start
      // over, holding the last frame and sliding to this one a step from now.
      this.offsets = [];
      this.position = Math.max(this.position, last.index);
      this.delay = STEP_MS;
    }
    this.lastArrival = now;
    this.offsets.push(now - index * STEP_MS);
    if (this.offsets.length > WINDOW) this.offsets.shift();
    this.frames.push({ index, state, onShow });
    this.delay = this.targetDelay();
  }

  /** Advances playback to `now` and returns what to draw. */
  frame(now: number): View {
    const dt = this.lastNow === null ? 0 : Math.min(now - this.lastNow, 250);
    this.lastNow = now;
    const lastIndex = this.frames[this.frames.length - 1].index;

    if (this.offsets.length > 0) {
      const base = Math.min(...this.offsets);
      const target = (now - base - this.delay) / STEP_MS;
      const behind = target - this.position;
      if (behind > SNAP_STEPS) {
        this.position = target;
      } else {
        const stretch = Math.max(-MAX_STRETCH, Math.min(MAX_STRETCH, behind * CATCH_UP_GAIN));
        this.position += (dt / STEP_MS) * (1 + stretch);
      }
    }
    if (this.position >= lastIndex) {
      // Nothing newer has arrived yet: wait on the newest cell.
      if (this.position > lastIndex && this.frames.length > 1) this.holds++;
      this.position = lastIndex;
    }

    const step = Math.floor(this.position);
    for (const frame of this.frames) {
      if (frame.index > this.position) break;
      const show = frame.onShow;
      frame.onShow = undefined;
      show?.();
    }
    while (this.frames.length > 1 && this.frames[0].index < step) this.frames.shift();

    const from = this.frames[0];
    const to = this.frames.find((frame) => frame.index === step + 1);
    if (!to) return { from: from.state, to: from.state, t: 0 };
    return { from: from.state, to: to.state, t: this.position - step };
  }

  /** Current playout delay, queued steps and wait count, for debugging. */
  stats(): { delayMs: number; queued: number; holds: number } {
    const lastIndex = this.frames[this.frames.length - 1].index;
    return { delayMs: Math.round(this.delay), queued: +(lastIndex - this.position).toFixed(2), holds: this.holds };
  }

  /** Enough delay to cover most recent lateness, within sane bounds. */
  private targetDelay(): number {
    if (this.offsets.length < 5) return STEP_MS;
    const base = Math.min(...this.offsets);
    const lateness = this.offsets.map((offset) => offset - base).sort((a, b) => a - b);
    const p95 = lateness[Math.floor(lateness.length * 0.95)];
    return Math.max(MIN_DELAY_MS, Math.min(MAX_DELAY_MS, p95 + DELAY_MARGIN_MS));
  }
}

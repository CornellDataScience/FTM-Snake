import { DEFAULT_SERVER_URL, resolveServerUrl, ServerConnection } from "./connection";
import type { ClusterState, Direction, GameState, LobbyPlayer, QuorumLoss, ServerMessage } from "./protocol";
import { Playout } from "./playout";
import { Predictor, ServerClock, turnTick } from "./predict";
import { EMPTY_BOARD, drawGame, heading, playerColor, snakePath } from "./render";
import {
  addNotice,
  onDestroyRequest,
  resetCluster,
  setRoundActive,
  setSaboteur,
  showCluster,
} from "./cluster";

const $ = <T extends HTMLElement>(id: string) => document.getElementById(id) as T;

const joinView = $<HTMLElement>("join-view");
const joinForm = $<HTMLFormElement>("join-form");
const nameInput = $<HTMLInputElement>("name-input");
const lobbyIpInput = $<HTMLInputElement>("lobby-ip-input");
const gameView = $<HTMLElement>("game-view");
const canvas = $<HTMLCanvasElement>("board");
const score = $<HTMLSpanElement>("score");
const playerName = $<HTMLSpanElement>("player-name");
const matchStatus = $<HTMLParagraphElement>("match-status");
const overlay = $<HTMLDivElement>("overlay");
const overlayText = $<HTMLParagraphElement>("overlay-text");
const overlayDetail = $<HTMLParagraphElement>("overlay-detail");
const countdown = $<HTMLDivElement>("countdown");
const countdownNumber = $<HTMLSpanElement>("countdown-number");
const frozen = $<HTMLDivElement>("frozen");
const frozenText = $<HTMLParagraphElement>("frozen-text");
const frozenTimer = $<HTMLParagraphElement>("frozen-timer");
const lobby = $<HTMLDivElement>("lobby");
const lobbyList = $<HTMLUListElement>("lobby-list");
const lobbySummary = $<HTMLParagraphElement>("lobby-summary");
const readyButton = $<HTMLButtonElement>("ready-button");
const leaveButton = $<HTMLButtonElement>("leave-button");

const KEY_DIRECTIONS: Record<string, Direction> = {
  ArrowUp: "up",
  ArrowDown: "down",
  ArrowLeft: "left",
  ArrowRight: "right",
  w: "up",
  s: "down",
  a: "left",
  d: "right",
};

const OPPOSITE: Record<Direction, Direction> = { up: "down", down: "up", left: "right", right: "left" };
/** Turns pressed ahead of the server: at most this many wait their turn. */
const MAX_QUEUED_TURNS = 2;
/** Give up on a turn the server never applied (it may have been refused). */
const TURN_CONFIRM_STATES = 3;
const FACING_HINT_MS = 1000;

/**
 * `?predict=1`: draw your own snake ahead of the network (see predict.ts).
 * Needs a server that numbers states with `tick` and accepts turns aimed at one.
 */
const PREDICT = new URLSearchParams(window.location.search).get("predict") === "1";
const clock = new ServerClock();
const predictor = new Predictor();

let connection: ServerConnection | null = null;
let playerId: string | null = null;
/** The newest state from the server; the board shows `playout`, a little behind it. */
let state: GameState = EMPTY_BOARD;
const playout = new Playout(EMPTY_BOARD);
/** Something other than the playout changed (labels, size); draw the next frame. */
let dirty = true;
/**
 * The server accepts one turn per tick, so pressed turns queue here and go out
 * one at a time, each after the server shows the previous one.
 */
let queuedTurns: Direction[] = [];
let sentTurn: { direction: Direction; states: number } | null = null;
/** Turns pressed but not yet on the board: your snake's eyes look the first one's way. */
let facingHints: { direction: Direction; at: number }[] = [];
/** Whether the server lists this player as ready. */
let ready = false;
let inRound = false;
/** Between round start and "go": the board shows everyone's start, nothing moves. */
let countingDown = false;
/** How long "GO!" stays on screen after the countdown. */
const GO_MS = 700;
let goTimer = 0;

lobbyIpInput.value = DEFAULT_SERVER_URL;
lobbyIpInput.addEventListener("input", () => lobbyIpInput.setCustomValidity(""));

joinForm.addEventListener("submit", (event) => {
  event.preventDefault();
  const name = nameInput.value.trim();
  if (!name) return;
  let current: ServerConnection;
  try {
    const serverUrl = resolveServerUrl(lobbyIpInput.value);
    current = new ServerConnection(serverUrl, {
      onOpen: () => connection === current && current.send({ type: "join", name }),
      onRtt: (rtt) => clock.onPong(rtt),
      // Ignore events from a connection the player already left.
      onMessage: (message) => connection === current && handleMessage(message),
      onClose: () => connection === current && showOverlay("Disconnected from the game server"),
    });
  } catch (error) {
    lobbyIpInput.setCustomValidity(
      error instanceof Error ? error.message : "Enter a valid lobby address.",
    );
    lobbyIpInput.reportValidity();
    return;
  }
  connection = current;
  playerName.textContent = name;
  showGame(true);
  showOverlay("Connecting…");
});

onDestroyRequest((nodeId) => connection?.send({ type: "destroy_node", node_id: nodeId }));

readyButton.addEventListener("click", () => connection?.send({ type: "set_ready", ready: !ready }));

leaveButton.addEventListener("click", () => {
  connection?.close();
  connection = null;
  showGame(false);
});

window.addEventListener("keydown", (event) => {
  const direction = KEY_DIRECTIONS[event.key];
  if (!connection || !direction || !inRound) return;
  event.preventDefault();
  pressTurn(direction);
});

window.addEventListener("resize", () => redraw());

/** Queues a turn, judged against the last turn already pressed (no reversing). */
function pressTurn(direction: Direction): void {
  const me = state.snakes.find((snake) => snake.id === playerId);
  if (!me?.alive) return;
  if (PREDICT && predictor.active && clock.ready) return pressPredictedTurn(direction);
  const before = queuedTurns.at(-1) ?? sentTurn?.direction ?? heading(me.segments);
  if (before && (direction === before || direction === OPPOSITE[before])) return;
  if (queuedTurns.length >= MAX_QUEUED_TURNS) return;
  queuedTurns.push(direction);
  facingHints.push({ direction, at: performance.now() });
  sendNextTurn();
}

/** Draws the turn at the next cell boundary and tells the server which tick it is for. */
function pressPredictedTurn(direction: Direction): void {
  const before = predictor.directionAfterTurns();
  if (before && (direction === before || direction === OPPOSITE[before])) return;
  const tick = turnTick(clock.position(performance.now()), predictor.anchor, predictor.lastTurnTick());
  if (!predictor.addTurn(direction, tick)) return;
  connection?.send({ type: "direction", direction, tick });
}

function sendNextTurn(): void {
  if (sentTurn || !connection) return;
  const direction = queuedTurns.shift();
  if (!direction) return;
  connection.send({ type: "direction", direction });
  sentTurn = { direction, states: 0 };
}

/** A new state shows whether the sent turn was applied; then the next one may go. */
function confirmTurn(next: GameState): void {
  if (!sentTurn) return;
  const me = next.snakes.find((snake) => snake.id === playerId);
  if (!me?.alive) return clearTurns();
  if (heading(me.segments) === sentTurn.direction || ++sentTurn.states >= TURN_CONFIRM_STATES) {
    sentTurn = null;
    sendNextTurn();
  }
}

function clearTurns(): void {
  queuedTurns = [];
  sentTurn = null;
  facingHints = [];
}

/** Your next pressed turn, until the board catches up with it. */
function facing(shown: GameState, now: number): Direction | null {
  const me = shown.snakes.find((snake) => snake.id === playerId);
  const moving = me ? heading(me.segments) : null;
  while (facingHints.length > 0 && (facingHints[0].direction === moving || now - facingHints[0].at > FACING_HINT_MS)) {
    facingHints.shift();
  }
  return facingHints[0]?.direction ?? null;
}

function handleMessage(message: ServerMessage): void {
  switch (message.type) {
    case "welcome":
      playerId = message.player_id;
      showOverlay("Waiting for players", true);
      break;
    case "lobby":
      showLobby(message.players);
      break;
    case "state": {
      // The first state of a round is its starting board: show it at once.
      const starting = !inRound;
      if (!inRound && !countingDown) setRoundActive(true);
      inRound = true;
      receiveState(message.state, starting);
      // Eliminated players can watch until the whole round finishes.
      overlay.hidden = true;
      break;
    }
    case "countdown":
      showCountdown(message.seconds);
      break;
    case "game_over": {
      inRound = false;
      predictor.clear();
      endCountdown();
      frozen.hidden = true;
      setRoundActive(false);
      clearTurns();
      state = message.state;
      const { quorum_lost: quorumLost, winner_id: winnerId } = message;
      const final = message.state;
      // Announce the result when the board reaches the final move, not before.
      playout.push(final, performance.now(), () => {
        showScore(final);
        if (quorumLost) {
          setStatus("Round stopped: too many computers went down");
          showOverlay("Round stopped", true, quorumLostText(quorumLost));
          return;
        }
        const winner = final.snakes.find((snake) => snake.id === winnerId);
        const result = !winner ? "Draw!" : winner.id === playerId ? "You win!" : `${winner.name} wins!`;
        setStatus(result);
        showOverlay(result, true);
      });
      break;
    }
    case "error":
      showOverlay(message.message);
      break;
    case "cluster":
      showCluster(message.cluster);
      showFrozen(message.cluster);
      break;
    case "role":
      // Sent once at the start of every --PAXOS round, before its countdown.
      resetCluster(true);
      setRoundActive(false, "Wait for GO");
      setSaboteur(message.saboteur);
      addNotice(message.saboteur ? "You are a saboteur this round" : "New round: Paxos cluster started");
      break;
    case "notice":
      addNotice(message.message);
      break;
    case "input_applied":
      break;
  }
}

function receiveState(next: GameState, starting: boolean): void {
  state = next;
  if (PREDICT) {
    if (starting) {
      clock.reset();
      predictor.clear();
    }
    // The starting board is sent at once, not on the tick clock.
    if (next.tick > 0) clock.onState(next.tick, performance.now());
    predictor.onState(next, playerId);
  } else {
    confirmTurn(next);
  }
  if (starting) {
    playout.reset(next, performance.now());
    showScore(next);
    redraw();
  } else {
    // Score and status change when the board shows this move.
    playout.push(next, performance.now(), () => showScore(next));
  }
}

function showScore(shown: GameState): void {
  const me = shown.snakes.find((snake) => snake.id === playerId);
  const alive = shown.snakes.filter((snake) => snake.alive).length;
  score.textContent = String(me?.score ?? 0);
  if (!countingDown) {
    const status = `${alive}/${shown.snakes.length} alive · ${shown.width} × ${shown.height} board`;
    setStatus(me && !me.alive ? `${status} · Eliminated — watching` : status);
  }
}

function redraw(): void {
  dirty = true;
}

/** Opt-in (`?debug`): your head's drawn position every frame, for measuring smoothness. */
const debugFrames: { now: number; head: [number, number] | null; delayMs: number; queued: number; live: boolean }[] | null =
  new URLSearchParams(window.location.search).has("debug") ? [] : null;
if (debugFrames) Object.assign(window, { snakeDebug: { frames: debugFrames, playout, predictor, clock, predicting: PREDICT, getState: () => state } });

let drawn: { from: GameState; to: GameState; t: number; facing: Direction | null } | null = null;

/** Every display frame: advance the playout and draw only when something moved. */
function animate(now: number): void {
  requestAnimationFrame(animate);
  if (gameView.hidden) return;
  const view = playout.frame(now);
  let ownPath: [number, number][] | null = null;
  let hideApples: [number, number][] = [];
  let look = facing(view.to, now);
  if (PREDICT && inRound && clock.ready) {
    const pose = predictor.pose(clock.position(now));
    if (pose) {
      ownPath = pose.path;
      hideApples = pose.eaten;
      look = pose.facing;
    }
  }
  if (debugFrames) {
    const me = view.to.snakes.find((snake) => snake.id === playerId);
    const prev = view.from.snakes.find((snake) => snake.id === playerId);
    const head = ownPath ? ownPath[0] : me?.alive ? snakePath(prev?.segments, me.segments, view.t)[0] : null;
    const { delayMs, queued } = playout.stats();
    debugFrames.push({ now, head, delayMs, queued, live: inRound && !countingDown });
    if (debugFrames.length > 4000) debugFrames.shift();
  }
  const same = !ownPath && drawn && drawn.from === view.from && drawn.to === view.to && drawn.t === view.t && drawn.facing === look;
  if (same && !dirty) return;
  drawGame(canvas, view, playerId, { labels: countingDown, facing: look, ownPath, hideApples });
  drawn = { ...view, facing: look };
  dirty = false;
}
requestAnimationFrame(animate);

/**
 * The status line is a polite live region. Only touch it when the text
 * changes, or screen readers re-announce it on every tick.
 */
function setStatus(text: string): void {
  if (matchStatus.textContent !== text) matchStatus.textContent = text;
}

/** `seconds` > 0 counts down over the starting board; 0 is "go". */
function showCountdown(seconds: number): void {
  window.clearTimeout(goTimer);
  if (seconds > 0) {
    if (!countingDown) {
      // Announce once; the big number itself is visual only.
      setStatus(`Round starts in ${seconds} seconds. Your snake is the one marked "You".`);
      setRoundActive(false, "Wait for GO");
    }
    countingDown = true;
    countdown.hidden = false;
    countdown.classList.remove("go");
    countdownNumber.textContent = String(seconds);
    pop();
    redraw();
    return;
  }
  countingDown = false;
  setStatus("Go!");
  setRoundActive(true);
  countdown.classList.add("go");
  countdownNumber.textContent = "GO!";
  pop();
  redraw();
  goTimer = window.setTimeout(endCountdown, GO_MS);
}

const reducedMotion = window.matchMedia("(prefers-reduced-motion: reduce)");

/** A short scale-in for each new countdown number, skipped for reduced motion. */
function pop(): void {
  if (reducedMotion.matches) return;
  countdownNumber.animate(
    [
      { transform: "scale(1.8)", opacity: 0 },
      { transform: "scale(1)", opacity: 1 },
    ],
    { duration: 280, easing: "ease-out" },
  );
}

function endCountdown(): void {
  window.clearTimeout(goTimer);
  countingDown = false;
  countdown.hidden = true;
  countdown.classList.remove("go");
}

/** While a --PAXOS round has no majority, say so over the frozen board. */
function showFrozen(cluster: ClusterState): void {
  if (!inRound || cluster.has_quorum) {
    frozen.hidden = true;
    return;
  }
  const alive = cluster.nodes.filter((n) => n.role !== "crashed").length;
  const text =
    `Too many computers are down! Only ${alive} of ${cluster.nodes.length} are left, ` +
    `and Paxos needs ${cluster.majority} to agree on a move. The game is frozen.`;
  // role="alert": set the text once so it is announced once, not every 100 ms.
  if (frozenText.textContent !== text) frozenText.textContent = text;
  const seconds = Math.ceil((cluster.stop_in_ms ?? 0) / 1000);
  frozenTimer.textContent = seconds > 0 ? `Round ends in ${seconds} s` : "Ending the round…";
  frozen.hidden = false;
}

function quorumLostText(loss: QuorumLoss): string {
  return (
    `Too many computers went down: only ${loss.alive} of ${loss.total} were left, ` +
    `and Paxos needs ${loss.majority} to agree on each move. Nobody wins this round.`
  );
}

function showLobby(players: LobbyPlayer[]): void {
  const readyCount = players.filter((player) => player.ready).length;
  lobbySummary.textContent = `${players.length} players · ${readyCount} ready. Starts when everyone is ready (minimum 2).`;
  lobbyList.replaceChildren(
    ...players.map((player) => {
      const item = document.createElement("li");
      item.textContent = `${player.name}${player.id === playerId ? " (you)" : ""}${player.ready ? " ✓" : ""}`;
      item.classList.toggle("disconnected", player.disconnected);
      item.style.borderInlineStartColor = playerColor(player.id);
      return item;
    }),
  );
  ready = players.find((player) => player.id === playerId)?.ready ?? false;
  readyButton.textContent = ready ? "Not ready" : "Ready";
}

/** Shows `text` over the board, with the lobby beneath it between games. */
function showOverlay(text: string, withLobby = false, detail = ""): void {
  overlayText.textContent = text;
  overlayText.hidden = !text;
  overlayDetail.textContent = detail;
  overlayDetail.hidden = !detail;
  lobby.hidden = !withLobby;
  overlay.hidden = false;
}

function showGame(inGame: boolean): void {
  joinView.hidden = inGame;
  gameView.hidden = !inGame;
  playerId = null;
  state = EMPTY_BOARD;
  playout.reset(EMPTY_BOARD);
  clearTurns();
  predictor.clear();
  clock.reset();
  inRound = false;
  ready = false;
  endCountdown();
  frozen.hidden = true;
  resetCluster(false);
  setStatus("Join the lobby, then get ready. Your snake has a white outline.");
  score.textContent = "0";
  if (inGame) redraw();
  else nameInput.focus();
}

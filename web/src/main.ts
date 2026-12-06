import { DEFAULT_SERVER_URL, resolveServerUrl, ServerConnection } from "./connection";
import type { ClusterState, Direction, GameState, LobbyPlayer, QuorumLoss, ServerMessage } from "./protocol";
import { EMPTY_BOARD, drawGame, playerColor } from "./render";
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

let connection: ServerConnection | null = null;
let playerId: string | null = null;
let state: GameState = EMPTY_BOARD;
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
  connection.send({ type: "direction", direction });
});

window.addEventListener("resize", () => redraw());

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
      if (!inRound && !countingDown) setRoundActive(true);
      inRound = true;
      showState(message.state);
      // Eliminated players can watch until the whole round finishes.
      overlay.hidden = true;
      break;
    }
    case "countdown":
      showCountdown(message.seconds);
      break;
    case "game_over": {
      inRound = false;
      endCountdown();
      frozen.hidden = true;
      setRoundActive(false);
      showState(message.state);
      if (message.quorum_lost) {
        setStatus("Round stopped: too many computers went down");
        showOverlay("Round stopped", true, quorumLostText(message.quorum_lost));
        break;
      }
      const winner = state.snakes.find((snake) => snake.id === message.winner_id);
      const result = !winner ? "Draw!" : winner.id === playerId ? "You win!" : `${winner.name} wins!`;
      setStatus(result);
      showOverlay(result, true);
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

function showState(next: GameState): void {
  state = next;
  const me = state.snakes.find((snake) => snake.id === playerId);
  const alive = state.snakes.filter((snake) => snake.alive).length;
  score.textContent = String(me?.score ?? 0);
  if (!countingDown) {
    const status = `${alive}/${state.snakes.length} alive · ${state.width} × ${state.height} board`;
    setStatus(me && !me.alive ? `${status} · Eliminated — watching` : status);
  }
  redraw();
}

function redraw(): void {
  drawGame(canvas, state, playerId, { labels: countingDown });
}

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

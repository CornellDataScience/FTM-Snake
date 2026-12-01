import type { ClientMessage, ServerMessage } from "./protocol";

// Vite forwards /ws to Rust, so local, LAN, and tunnel clients share one origin.
export const DEFAULT_SERVER_URL =
  (import.meta.env.VITE_SERVER_URL as string | undefined) ??
  `${window.location.protocol === "https:" ? "wss:" : "ws:"}//${window.location.host}/ws`;

/** Accept a host, host:port, or a full WebSocket URL. */
export function resolveServerUrl(address: string): string {
  const value = address.trim();
  if (!value) throw new Error("Enter a lobby IP or hostname.");

  const hasScheme = value.includes("://");
  const protocol = window.location.protocol === "https:" ? "wss:" : "ws:";
  const url = new URL(hasScheme ? value : `${protocol}//${value}`);
  if (url.protocol !== "ws:" && url.protocol !== "wss:") {
    throw new Error("Use an IP, hostname, or a ws:// or wss:// URL.");
  }
  if (url.username || url.password || url.hash || value.includes("#")) {
    throw new Error("Lobby addresses cannot include credentials or fragments.");
  }
  const hasPort = /:\d+$/.test(value.split(/[/?]/, 1)[0]);
  if (!hasScheme && !hasPort) url.port = "8080";
  return url.href;
}

const HEARTBEAT_INTERVAL_MS = 25;
const VIEW_LOOKUP_TIMEOUT_MS = 2000;

interface ViewReply {
  type?: string;
  url?: string;
  message?: string;
}

/** Asks the view server who the primary is, reads one reply, and closes. */
export function lookupPrimary(viewUrl: string): Promise<string> {
  return new Promise((resolve, reject) => {
    const socket = new WebSocket(viewUrl);
    let settled = false;
    const timer = window.setTimeout(() => {
      finish(() => reject(new Error("The view server did not answer.")));
    }, VIEW_LOOKUP_TIMEOUT_MS);

    const finish = (settle: () => void) => {
      if (settled) return;
      settled = true;
      window.clearTimeout(timer);
      socket.close();
      settle();
    };

    socket.addEventListener("open", () => {
      socket.send(JSON.stringify({ type: "primary" }));
    });
    socket.addEventListener("message", (event) => {
      let reply: ViewReply;
      try {
        reply = JSON.parse(String(event.data)) as ViewReply;
      } catch {
        finish(() => reject(new Error("The view server sent an unreadable reply.")));
        return;
      }
      if (reply.type === "contact" && reply.url) {
        const url = reply.url;
        finish(() => resolve(url));
      } else if (reply.type === "error") {
        finish(() => reject(new Error(reply.message || "no primary")));
      } else {
        finish(() => reject(new Error("The view server sent an unexpected reply.")));
      }
    });
    socket.addEventListener("error", () => {
      finish(() => reject(new Error("Could not reach the view server.")));
    });
    socket.addEventListener("close", () => {
      finish(() => reject(new Error("The view server closed before answering.")));
    });
  });
}

export interface ConnectionHandlers {
  onOpen(): void;
  onMessage(message: ServerMessage): void;
  onClose(): void;
}

/** Thin WebSocket wrapper: the server owns all game state and rules. */
export class ServerConnection {
  private socket: WebSocket;
  private heartbeatTimer: ReturnType<typeof setInterval> | null = null;
  private nextSequence = 0;

  constructor(serverUrl: string, handlers: ConnectionHandlers) {
    this.socket = new WebSocket(serverUrl);
    this.socket.addEventListener("open", () => {
      this.startHeartbeat();
      handlers.onOpen();
    });
    this.socket.addEventListener("message", (event) => {
      // TODO: validate messages once the server protocol settles.
      handlers.onMessage(JSON.parse(event.data as string) as ServerMessage);
    });
    this.socket.addEventListener("close", () => {
      this.stopHeartbeat();
      handlers.onClose();
    });
  }

  /** Sends a protocol message if the socket is still open. */
  send(message: ClientMessage): void {
    if (this.socket.readyState === WebSocket.OPEN) {
      if (message.type === "direction") {
        const sequence = message.sequence ?? this.nextSequence;
        this.nextSequence = Math.max(this.nextSequence, sequence + 1);
        message = { ...message, sequence };
      }
      this.socket.send(JSON.stringify(message));
    }
  }

  /** Stops heartbeats and closes the WebSocket. */
  close(): void {
    this.stopHeartbeat();
    this.socket.close();
  }

  /** Starts sending heartbeats every HEARTBEAT_INTERVAL_MS. */
  private startHeartbeat(): void {
    this.stopHeartbeat();
    this.heartbeatTimer = setInterval(() => {
      this.send({ type: "heartbeat" });
    }, HEARTBEAT_INTERVAL_MS);
  }

  /** Clears the heartbeat interval if one is running. */
  private stopHeartbeat(): void {
    if (this.heartbeatTimer !== null) {
      clearInterval(this.heartbeatTimer);
      this.heartbeatTimer = null;
    }
  }
}

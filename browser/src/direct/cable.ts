// The socket to Chat with Work, when the extension connects without
// Chat with Work Desktop: one WebSocket to the server's /desktop, speaking
// Action Cable's own subprotocol as the daemon does (src/tunnel/framing.rs).
// It subscribes to Desktop::Channel and nothing else; each JSON-RPC message
// arrives as a channel message and leaves as a `message` command's `data`.
//
// A browser can't set headers on a WebSocket's upgrade, so the access token
// (base64url) and its DPoP proof go as two more offered subprotocols after
// actioncable-v1-json, which the server picks. Never in the URL.
//
// Keeping the service worker alive: Chrome (116 and later) keeps an
// extension's service worker running while its WebSocket has traffic within
// each 30 seconds. Action Cable's server pings every 3 seconds, and this
// socket also sends a JSON-RPC ping every 20 seconds, as the daemon does,
// which the channel answers. With no frame from the server for 60 seconds
// the socket counts as dead and closes.

import { base64urlText } from "./dpop.js";

export const SUBPROTOCOL = "actioncable-v1-json";
export const IDENTIFIER = JSON.stringify({ channel: "Desktop::Channel" });
export const PING_EVERY_MS = 20_000;
export const IDLE_TIMEOUT_MS = 60_000;
// The server's close codes (PROTOCOL.md): sign in again, or revoked.
export const CLOSE_REAUTHENTICATE = 4001;
export const CLOSE_REVOKED = 4003;

export interface Credentials {
  accessToken: string;
  proof: string;
  version: string;
}

export function offeredProtocols(credentials: Credentials): string[] {
  return [
    SUBPROTOCOL,
    `cww.token.${base64urlText(credentials.accessToken)}`,
    `cww.dpop.${credentials.proof}`,
    `cww.version.${credentials.version}`,
  ];
}

export function socketUrl(server: string): string {
  const url = new URL("/desktop", server);
  url.protocol = url.protocol === "http:" ? "ws:" : "wss:";
  return url.toString();
}

export type Ended =
  | { kind: "closed"; code: number; reason: string }
  | { kind: "unauthorized"; reason: string }
  | { kind: "rejected" }
  | { kind: "idle" };

export interface CableHandlers {
  onMessage(message: unknown): void;
  onReady(): void;
  onEnd(ended: Ended): void;
}

type SocketLike = Pick<WebSocket, "send" | "close" | "readyState" | "protocol"> & {
  onopen: ((event: Event) => void) | null;
  onmessage: ((event: MessageEvent) => void) | null;
  onclose: ((event: CloseEvent) => void) | null;
  onerror: ((event: Event) => void) | null;
};

export class Cable {
  private socket: SocketLike;
  private lastSeen = Date.now();
  private pinger: ReturnType<typeof setInterval> | undefined;
  private pingId = 0;
  private ended = false;

  constructor(
    url: string,
    credentials: Credentials,
    private readonly handlers: CableHandlers,
    open: (url: string, protocols: string[]) => SocketLike = (u, p) => new WebSocket(u, p),
  ) {
    this.socket = open(url, offeredProtocols(credentials));
    this.socket.onopen = () => {
      this.lastSeen = Date.now();
      this.pinger = setInterval(() => this.tick(), PING_EVERY_MS);
    };
    this.socket.onmessage = (event) => this.receive(event.data);
    this.socket.onclose = (event) => this.end(
      event.code === CLOSE_REVOKED || event.code === CLOSE_REAUTHENTICATE
        ? { kind: "unauthorized", reason: event.reason }
        : { kind: "closed", code: event.code, reason: event.reason },
    );
    this.socket.onerror = () => {
      // A close follows, which says how it ended.
    };
  }

  // Sends one JSON-RPC message to the server.
  send(message: unknown): void {
    if (this.ended || this.socket.readyState !== 1) return;
    this.socket.send(JSON.stringify({ command: "message", identifier: IDENTIFIER, data: JSON.stringify(message) }));
  }

  close(): void {
    this.end({ kind: "closed", code: 1000, reason: "closed here" });
    try {
      this.socket.close(1000, "closed");
    } catch {
      // Already closing.
    }
  }

  private tick(): void {
    if (Date.now() - this.lastSeen > IDLE_TIMEOUT_MS) {
      this.end({ kind: "idle" });
      try {
        this.socket.close(4000, "no traffic from the server");
      } catch {
        // Already closing.
      }
      return;
    }
    this.send({ jsonrpc: "2.0", id: `ping-${++this.pingId}`, method: "ping" });
  }

  private receive(data: unknown): void {
    this.lastSeen = Date.now();
    if (typeof data !== "string") return;
    let frame: Record<string, unknown>;
    try {
      frame = JSON.parse(data) as Record<string, unknown>;
    } catch {
      return;
    }
    if (!frame || typeof frame !== "object") return;
    switch (frame.type) {
      case "welcome":
        this.socket.send(JSON.stringify({ command: "subscribe", identifier: IDENTIFIER }));
        return;
      case "ping":
        return;
      case "confirm_subscription":
        if (frame.identifier === IDENTIFIER) this.handlers.onReady();
        return;
      case "reject_subscription":
        this.end({ kind: "rejected" });
        this.socket.close(1000, "rejected");
        return;
      case "disconnect":
        // The close frame that follows carries the code.
        return;
    }
    if (frame.identifier !== IDENTIFIER || !("message" in frame)) return;
    const message = frame.message as Record<string, unknown> | null;
    // The channel's answers to our own pings.
    if (message && typeof message === "object" && typeof message.id === "string" && message.id.startsWith("ping-") && !("method" in message)) return;
    this.handlers.onMessage(message);
  }

  private end(ended: Ended): void {
    if (this.ended) return;
    this.ended = true;
    clearInterval(this.pinger);
    this.handlers.onEnd(ended);
  }
}

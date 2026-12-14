// Stands in for Chat with Work's server when the extension connects on its
// own, as the Rails app does it (app/controllers/desktop/*, Desktop::Proof,
// Desktop::Connection): the device flow with DPoP proofs and a nonce, and
// /desktop as an Action Cable socket whose credentials come as subprotocols.
// Every proof is checked as the server checks it, so a proof that wouldn't
// pass there fails here.

import { createHash, createPublicKey, randomBytes, verify } from "node:crypto";
import { createServer, type IncomingMessage, type Server, type ServerResponse } from "node:http";
import type { Socket } from "node:net";

const IDENTIFIER = JSON.stringify({ channel: "Desktop::Channel" });

function b64url(data: Buffer | string): string {
  return Buffer.from(data).toString("base64url");
}

export interface Checked {
  publicKey: string;
  claims: Record<string, any>;
}

// A DPoP proof as Desktop::Proof checks it.
export function checkProof(jwt: string, method: string, url: string, options: { accessToken?: string; nonce?: string } = {}): Checked {
  const [head, body, signature] = jwt.split(".");
  const header = JSON.parse(Buffer.from(head, "base64url").toString());
  const claims = JSON.parse(Buffer.from(body, "base64url").toString());
  if (header.typ !== "dpop+jwt" || header.alg !== "EdDSA" || header.jwk?.kty !== "OKP" || header.jwk?.crv !== "Ed25519" || "d" in header.jwk) throw new Error("bad header");
  const key = createPublicKey({ key: { kty: "OKP", crv: "Ed25519", x: header.jwk.x }, format: "jwk" });
  if (!verify(null, Buffer.from(`${head}.${body}`), key, Buffer.from(signature, "base64url"))) throw new Error("bad signature");
  // The whole address without its query or fragment (RFC 9449, 4.3): a
  // proof for another scheme, host, port or path is for another request.
  const target = new URL(url);
  const claimed = new URL(claims.htu);
  const bare = (address: URL) => `${address.protocol}//${address.host}${address.pathname}`;
  if (claims.htm !== method || claimed.search || claimed.hash || bare(claimed) !== bare(target)) throw new Error("other request");
  if (Math.abs(Date.now() / 1000 - claims.iat) > 300 || !claims.jti) throw new Error("stale");
  if (options.accessToken && claims.ath !== b64url(createHash("sha256").update(options.accessToken).digest())) throw new Error("other token");
  if (options.nonce !== undefined && claims.nonce !== options.nonce) throw new Error("nonce");
  return { publicKey: header.jwk.x, claims };
}

export class FakeServer {
  readonly server: Server;
  origin = "";
  nonce = b64url(randomBytes(8));
  publicKey = "";
  approved = false;
  deviceCode = "";
  accessToken = "";
  refreshToken = b64url(randomBytes(16));
  pairing: Record<string, any> | null = null;
  approvalPageSeen = false;
  socket: Socket | null = null;
  offered: string[] = [];
  connected = 0;
  subscribed = false;
  received: any[] = [];
  transfers = new Map<string, Buffer>();
  // Awaited before a chat's file is handed out, to answer it late.
  transferHold: (() => Promise<void>) | null = null;
  uploads: { transfer: string; body: Buffer; sha256: string }[] = [];
  // Keeps a file sent into the chat, then drops the connection unanswered.
  dropUploadAnswer = false;
  private buffer = Buffer.alloc(0);
  private waiting = new Map<number, (message: any) => void>();
  private nextId = 1;
  private pinger: ReturnType<typeof setInterval> | undefined;

  constructor() {
    this.server = createServer((request, response) => void this.http(request, response));
    this.server.on("upgrade", (request, socket) => this.upgrade(request, socket as Socket));
  }

  listen(): Promise<void> {
    return new Promise((done) => this.server.listen(0, "127.0.0.1", () => {
      const address = this.server.address();
      this.origin = `http://127.0.0.1:${typeof address === "object" && address ? address.port : 0}`;
      done();
    }));
  }

  close(): Promise<void> {
    clearInterval(this.pinger);
    this.socket?.destroy();
    return new Promise((done) => this.server.close(() => done()));
  }

  private async body(request: IncomingMessage): Promise<Buffer> {
    const chunks: Buffer[] = [];
    for await (const chunk of request) chunks.push(chunk as Buffer);
    return Buffer.concat(chunks);
  }

  private json(response: ServerResponse, status: number, value: unknown, headers: Record<string, string> = {}): void {
    response.writeHead(status, { "content-type": "application/json", "dpop-nonce": this.nonce, ...headers }).end(JSON.stringify(value));
  }

  private asDevice(request: IncomingMessage): void {
    const [scheme, token] = String(request.headers.authorization ?? "").split(" ");
    if (scheme !== "DPoP" || token !== this.accessToken) throw new Error("no token");
    const { publicKey } = checkProof(String(request.headers.dpop), request.method!, `${this.origin}${request.url}`, { accessToken: token });
    if (publicKey !== this.publicKey) throw new Error("other key");
  }

  log: string[] = [];

  private async http(request: IncomingMessage, response: ServerResponse): Promise<void> {
    const url = new URL(request.url!, this.origin);
    this.log.push(`${request.method} ${url.pathname}`);
    try {
      if (request.method === "POST" && url.pathname === "/desktop/device_authorizations") {
        const params = JSON.parse((await this.body(request)).toString());
        const { publicKey } = checkProof(String(request.headers.dpop), "POST", `${this.origin}${url.pathname}`);
        if (publicKey !== params.public_key || params.platform !== "browser" || params.scope !== "desktop:serve") return this.json(response, 400, { error: "invalid_request" });
        this.publicKey = publicKey;
        this.pairing = params;
        this.deviceCode = b64url(randomBytes(16));
        return this.json(response, 200, {
          device_code: this.deviceCode, user_code: "BCDF-GHJK", verification_uri: `${this.origin}/device`,
          verification_uri_complete: `${this.origin}/device?user_code=BCDF-GHJK`, expires_in: 900, interval: 1,
        });
      }
      if (request.method === "GET" && url.pathname === "/device") {
        this.approvalPageSeen = true;
        response.writeHead(200, { "content-type": "text/html" }).end("<h1>Connect your browser</h1>");
        return;
      }
      if (request.method === "POST" && url.pathname === "/desktop/token") {
        const params = JSON.parse((await this.body(request)).toString());
        let proof: Checked;
        try {
          proof = checkProof(String(request.headers.dpop), "POST", `${this.origin}${url.pathname}`, { nonce: this.nonce });
        } catch {
          return this.json(response, 400, { error: "use_dpop_nonce" });
        }
        if (proof.publicKey !== this.publicKey) return this.json(response, 400, { error: "invalid_grant" });
        if (params.grant_type === "refresh_token" ? params.refresh_token !== this.refreshToken : params.device_code !== this.deviceCode) {
          return this.json(response, 400, { error: "invalid_grant" });
        }
        if (!this.approved) return this.json(response, 400, { error: "authorization_pending" });
        this.accessToken = `token+/=${b64url(randomBytes(12))}--abc`;
        return this.json(response, 200, {
          access_token: this.accessToken, token_type: "DPoP", expires_in: 600, scope: "desktop:serve",
          ...(params.grant_type === "refresh_token" ? {} : { refresh_token: this.refreshToken }), device_id: "7",
          account: { id: "123456789", name: "Plenty", role: "owner" },
        });
      }
      const transfer = /^\/desktop\/chat_file_transfers\/(.+)$/.exec(url.pathname);
      if (request.method === "GET" && transfer) {
        this.asDevice(request);
        const bytes = this.transfers.get(decodeURIComponent(transfer[1]));
        if (!bytes) return this.json(response, 404, { error: "not_found" });
        await this.transferHold?.();
        response.writeHead(200, { "content-type": "application/octet-stream", "content-length": String(bytes.length) }).end(bytes);
        return;
      }
      const upload = /^\/desktop\/chat_file_uploads\/(.+)$/.exec(url.pathname);
      if (request.method === "POST" && upload) {
        this.asDevice(request);
        const body = await this.body(request);
        const sha256 = createHash("sha256").update(body).digest("hex");
        if (sha256 !== request.headers["x-content-sha256"]) return this.json(response, 422, { error: "conflict" });
        this.uploads.push({ transfer: decodeURIComponent(upload[1]), body, sha256 });
        if (this.dropUploadAnswer) {
          request.socket.destroy();
          return;
        }
        return this.json(response, 201, { path: "saved.txt", size: body.length, content_type: "text/plain" });
      }
      response.writeHead(404).end();
    } catch (error) {
      this.json(response, 401, { error: "invalid_token", error_description: String((error as Error).message) });
    }
  }

  // /desktop: the credentials offered as subprotocols, checked as
  // Desktop::Connection checks them, then Action Cable.
  private upgrade(request: IncomingMessage, socket: Socket): void {
    const offered = String(request.headers["sec-websocket-protocol"] ?? "").split(",").map((p) => p.trim());
    this.offered = offered;
    const token = offered.find((p) => p.startsWith("cww.token."))?.slice("cww.token.".length) ?? "";
    const proof = offered.find((p) => p.startsWith("cww.dpop."))?.slice("cww.dpop.".length) ?? "";
    try {
      const accessToken = Buffer.from(token, "base64url").toString();
      if (accessToken !== this.accessToken || !offered.includes("actioncable-v1-json") || request.url !== "/desktop") throw new Error("token");
      const { publicKey } = checkProof(proof, "GET", `${this.origin}/desktop`, { accessToken });
      if (publicKey !== this.publicKey) throw new Error("key");
    } catch {
      socket.end("HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n");
      return;
    }
    const accept = createHash("sha1").update(`${request.headers["sec-websocket-key"]}258EAFA5-E914-47DA-95CA-C5AB0DC85B11`).digest("base64");
    socket.write(`HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: ${accept}\r\nSec-WebSocket-Protocol: actioncable-v1-json\r\n\r\n`);
    this.socket = socket;
    this.connected++;
    this.subscribed = false;
    this.buffer = Buffer.alloc(0);
    socket.on("data", (chunk: Buffer) => this.frames(chunk));
    socket.on("close", () => { if (this.socket === socket) this.socket = null; });
    this.send({ type: "welcome" });
    clearInterval(this.pinger);
    this.pinger = setInterval(() => this.send({ type: "ping", message: Math.floor(Date.now() / 1000) }), 3_000);
  }

  private frames(chunk: Buffer): void {
    this.buffer = Buffer.concat([this.buffer, chunk]);
    for (;;) {
      if (this.buffer.length < 2) return;
      const opcode = this.buffer[0] & 0x0f;
      let length = this.buffer[1] & 0x7f;
      // A frame can arrive in pieces: its extended length is read only
      // once all of it is here.
      const at = length === 126 ? 4 : length === 127 ? 10 : 2;
      if (this.buffer.length < at) return;
      if (length === 126) length = this.buffer.readUInt16BE(2);
      else if (length === 127) length = Number(this.buffer.readBigUInt64BE(2));
      if (this.buffer.length < at + 4 + length) return;
      const mask = this.buffer.subarray(at, at + 4);
      const payload = Buffer.from(this.buffer.subarray(at + 4, at + 4 + length));
      for (let i = 0; i < payload.length; i++) payload[i] ^= mask[i % 4];
      this.buffer = this.buffer.subarray(at + 4 + length);
      if (opcode === 0x8) { this.socket?.end(); return; }
      if (opcode === 0x1) this.command(JSON.parse(payload.toString()));
    }
  }

  private command(frame: any): void {
    if (frame.command === "subscribe" && frame.identifier === IDENTIFIER) {
      this.subscribed = true;
      this.send({ identifier: IDENTIFIER, type: "confirm_subscription" });
      return;
    }
    if (frame.command !== "message" || frame.identifier !== IDENTIFIER) return;
    const message = JSON.parse(frame.data);
    this.received.push(message);
    if (message.method === "ping" && message.id !== undefined) {
      this.send({ identifier: IDENTIFIER, message: { jsonrpc: "2.0", id: message.id, result: {} } });
      return;
    }
    if (typeof message.id === "number" && this.waiting.has(message.id)) {
      this.waiting.get(message.id)!(message);
      this.waiting.delete(message.id);
    }
  }

  send(value: unknown): void {
    if (!this.socket) return;
    const payload = Buffer.from(JSON.stringify(value));
    const head = payload.length < 126 ? Buffer.from([0x81, payload.length])
      : payload.length < 65536 ? Buffer.from([0x81, 126, payload.length >> 8, payload.length & 0xff])
      : Buffer.concat([Buffer.from([0x81, 127]), (() => { const b = Buffer.alloc(8); b.writeBigUInt64BE(BigInt(payload.length)); return b; })()]);
    this.socket.write(Buffer.concat([head, payload]));
  }

  // One JSON-RPC request to the extension, as Desktop::Channel broadcasts it.
  request(method: string, params: Record<string, unknown> = {}): Promise<any> {
    const id = this.nextId++;
    return new Promise((done, fail) => {
      const timer = setTimeout(() => fail(new Error(`${method} got no answer`)), 25_000);
      this.waiting.set(id, (message) => { clearTimeout(timer); done(message); });
      this.send({ identifier: IDENTIFIER, message: { jsonrpc: "2.0", id, method, params: { ...params, _meta: { "io.modelcontextprotocol/protocolVersion": "2026-07-28", ...(params._meta as object ?? {}) } } } });
    });
  }

  async call(name: string, args: Record<string, unknown> = {}, meta: Record<string, unknown> = {}): Promise<any> {
    const reply = await this.request("tools/call", { name, arguments: args, _meta: { "com.chatwithwork/chatId": "42", ...meta } });
    return reply.result;
  }
}

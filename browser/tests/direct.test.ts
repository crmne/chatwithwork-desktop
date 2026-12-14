// The direct connection's own parts, without a browser: DPoP proofs, the
// Action Cable framing, the token client's nonce round trip, the MCP
// answers, and the checks around each tool call.

import assert from "node:assert/strict";
import { createPublicKey, verify } from "node:crypto";
import { test } from "node:test";
import { Cable, IDENTIFIER, offeredProtocols, socketUrl } from "../src/direct/cable.js";
import { browserName, OAuthError, ServerClient } from "../src/direct/client.js";
import { generatePair, keyFromPair, proof } from "../src/direct/dpop.js";
import { Limiter } from "../src/direct/limits.js";
import { callerFrom, handle, result, toolList } from "../src/direct/mcp.js";
import { DEFAULTS, normalize, siteEntry, type Settings } from "../src/direct/settings.js";
import { callTool, tabsAnswer, type Environment } from "../src/direct/tools.js";
import { clean } from "../src/direct/audit.js";
import { ToolError } from "../src/errors.js";

function decode(part: string): Record<string, unknown> {
  return JSON.parse(Buffer.from(part, "base64url").toString("utf8"));
}

test("a proof is an EdDSA dpop+jwt the server can verify with the key in its header, bound to the token", async () => {
  const key = await keyFromPair(await generatePair());
  const jwt = await proof(key, "get", "wss://chatwithwork.com/desktop?x=1", { nonce: "n1", accessToken: "token" });
  const [header, claims, signature] = jwt.split(".");
  const head = decode(header);
  assert.deepEqual(head, { typ: "dpop+jwt", alg: "EdDSA", jwk: { kty: "OKP", crv: "Ed25519", x: key.publicKey } });
  const body = decode(claims);
  assert.equal(body.htm, "GET");
  assert.equal(body.htu, "wss://chatwithwork.com/desktop", "no query");
  assert.equal(body.nonce, "n1");
  assert.equal(body.ath, Buffer.from(await crypto.subtle.digest("SHA-256", new TextEncoder().encode("token"))).toString("base64url"));
  const publicKey = createPublicKey({ key: { kty: "OKP", crv: "Ed25519", x: key.publicKey }, format: "jwk" });
  assert.ok(verify(null, Buffer.from(`${header}.${claims}`), publicKey, Buffer.from(signature, "base64url")));
});

test("the private key can't be exported", async () => {
  const pair = await generatePair();
  await assert.rejects(crypto.subtle.exportKey("pkcs8", pair.privateKey));
});

test("the token and proof go as subprotocols after Action Cable's, never in the URL", () => {
  const offered = offeredProtocols({ accessToken: "eyJ+abc/def==--0123", proof: "a.b.c", version: "0.2.0" });
  assert.equal(offered[0], "actioncable-v1-json");
  assert.equal(offered[1], `cww.token.${Buffer.from("eyJ+abc/def==--0123").toString("base64url")}`);
  assert.ok(offered.every((protocol) => /^[!#$%&'*+\-.^_`|~0-9A-Za-z]+$/.test(protocol)), "every one a valid token");
  assert.equal(socketUrl("https://chatwithwork.com"), "wss://chatwithwork.com/desktop");
  assert.equal(socketUrl("http://localhost:3000"), "ws://localhost:3000/desktop");
});

class FakeSocket {
  sent: string[] = [];
  readyState = 1 as const;
  protocol = "actioncable-v1-json";
  onopen: ((event: Event) => void) | null = null;
  onmessage: ((event: MessageEvent) => void) | null = null;
  onclose: ((event: CloseEvent) => void) | null = null;
  onerror: ((event: Event) => void) | null = null;
  send(data: string) { this.sent.push(data); }
  close() {}
  hear(frame: unknown) { this.onmessage?.({ data: JSON.stringify(frame) } as MessageEvent); }
}

test("the socket subscribes to Desktop::Channel only, hands on its JSON-RPC, and wraps what it sends", () => {
  const socket = new FakeSocket();
  const heard: unknown[] = [];
  let ready = false;
  const ends: unknown[] = [];
  const cable = new Cable("wss://x/desktop", { accessToken: "t", proof: "p", version: "0.2.0" },
    { onMessage: (m) => heard.push(m), onReady: () => { ready = true; }, onEnd: (e) => ends.push(e) }, () => socket);
  socket.hear({ type: "welcome" });
  assert.deepEqual(JSON.parse(socket.sent[0]), { command: "subscribe", identifier: IDENTIFIER });
  socket.hear({ type: "confirm_subscription", identifier: IDENTIFIER });
  assert.ok(ready);
  socket.hear({ type: "ping", message: 1 });
  socket.hear({ identifier: IDENTIFIER, message: { jsonrpc: "2.0", id: 7, method: "tools/list" } });
  socket.hear({ identifier: JSON.stringify({ channel: "Other" }), message: { id: 8, method: "tools/list" } });
  socket.hear({ identifier: IDENTIFIER, message: { jsonrpc: "2.0", id: "ping-1", result: {} } });
  assert.deepEqual(heard, [{ jsonrpc: "2.0", id: 7, method: "tools/list" }]);
  cable.send({ jsonrpc: "2.0", id: 7, result: {} });
  assert.deepEqual(JSON.parse(socket.sent[1]), { command: "message", identifier: IDENTIFIER, data: JSON.stringify({ jsonrpc: "2.0", id: 7, result: {} }) });
  socket.onclose?.({ code: 4003, reason: "revoked" } as CloseEvent);
  assert.deepEqual(ends, [{ kind: "unauthorized", reason: "revoked" }]);
  cable.close();
});

test("the token client signs over the server's nonce, retrying once when asked, and says OAuth errors by code", async () => {
  const key = await keyFromPair(await generatePair());
  const proofs: Record<string, unknown>[] = [];
  let calls = 0;
  const fake = (async (_url: string, init: RequestInit) => {
    calls++;
    const headers = init.headers as Record<string, string>;
    proofs.push(decode(headers.DPoP.split(".")[1]));
    assert.equal(init.credentials, "omit");
    if (calls === 1) return new Response(JSON.stringify({ error: "use_dpop_nonce" }), { status: 400, headers: { "DPoP-Nonce": "n1" } });
    if (calls === 2) return new Response(JSON.stringify({ access_token: "a", expires_in: 600, device_id: "9" }), { status: 200, headers: { "DPoP-Nonce": "n2" } });
    return new Response(JSON.stringify({ error: "invalid_grant", error_description: "Unknown or revoked refresh token", reason: "revoked" }), { status: 400 });
  }) as typeof fetch;
  const client = new ServerClient("https://chatwithwork.com", key, fake);
  const tokens = await client.refresh("r");
  assert.equal(tokens.access_token, "a");
  assert.equal(proofs[0].nonce, undefined);
  assert.equal(proofs[1].nonce, "n1");
  await assert.rejects(client.refresh("r"), (error: unknown) => error instanceof OAuthError && error.code === "invalid_grant" && error.reason === "revoked");
  assert.equal(proofs[2].nonce, "n2");
});

test("the device is named for its browser and system, so two tell apart", () => {
  assert.equal(browserName([{ brand: "Chromium" }, { brand: "Google Chrome" }, { brand: "Not=A?Brand" }], "Linux"), "Chrome on Linux");
  assert.equal(browserName([{ brand: "Chromium" }, { brand: "Microsoft Edge" }], "Windows"), "Edge on Windows");
  assert.equal(browserName([{ brand: "Chromium" }], "macOS"), "Chromium on macOS");
  assert.equal(browserName(undefined), "Browser on this computer");
});

test("settings start closed, keep only what they know, and sites are hosts or origins", () => {
  assert.deepEqual(normalize(undefined), DEFAULTS);
  assert.equal(DEFAULTS.changes, false);
  assert.equal(DEFAULTS.ask, true);
  assert.equal(DEFAULTS.bots, false);
  assert.deepEqual(normalize({ sites: ["github.com", 3], extra: true, ask: "no" }).sites, ["github.com"]);
  assert.equal(siteEntry(" GitHub.com/ "), "github.com");
  assert.equal(siteEntry("http://localhost:3000"), "http://localhost:3000");
  assert.equal(siteEntry("https://github.com/crmne"), null);
  assert.equal(siteEntry("*.github.com"), null);
  assert.equal(siteEntry("https://user:pw@github.com"), null);
  assert.equal(siteEntry("file:///etc"), null);
});

// An environment whose extension answers with `answer`.
function environment(overrides: Partial<Settings> = {}, answer: (method: string, params: Record<string, unknown>) => unknown = () => ({})) {
  const calls: { method: string; params: Record<string, unknown> }[] = [];
  let settings: Settings = { ...DEFAULTS, sites: ["github.com"], changes: true, ...overrides };
  let stopped = false;
  const env: Environment = {
    settings: () => settings,
    stopped: () => stopped,
    limiter: new Limiter(),
    method: async (method, params) => {
      calls.push({ method, params });
      return answer(method, params);
    },
  };
  return { env, calls, set: (next: Partial<Settings>) => { settings = { ...settings, ...next }; }, stop: () => { stopped = true; } };
}

const person = { chat: "42", automatic: false };

test("the tools offered follow the menu: nothing while off, reads only until actions are allowed", () => {
  const { env, set } = environment({ changes: false });
  const names = () => toolList(env).map((tool) => (tool as { name: string }).name);
  assert.deepEqual(names(), ["browser_tabs", "browser_read", "browser_screenshot", "browser_scroll", "browser_wait", "browser_hover"]);
  set({ changes: true });
  assert.ok(names().includes("browser_click"));
  assert.ok(!names().includes("browser_script"), "scripts are Desktop's");
  const click = toolList(env).find((tool) => (tool as { name: string }).name === "browser_click") as Record<string, unknown>;
  assert.deepEqual(click._meta, { "com.chatwithwork/writeWhen": { submits: false } });
  assert.deepEqual(click.annotations, { readOnlyHint: false, destructiveHint: true, idempotentHint: false, openWorldHint: true });
  set({ ask: false });
  const automatic = toolList(env).find((tool) => (tool as { name: string }).name === "browser_open") as Record<string, unknown>;
  assert.deepEqual(automatic._meta, { "com.chatwithwork/browserAutoApprove": true });
  set({ enabled: false });
  assert.deepEqual(names(), []);
});

test("an answer from a site that isn't allowed carries nothing of the page", async () => {
  const { env } = environment({}, () => ({ tab: 1, url: "https://mail.google.com/", text: "Re: salary" }));
  await assert.rejects(callTool("browser_read", {}, person, env), (error: unknown) =>
    error instanceof ToolError && error.code === "site_not_allowed" && !error.message.includes("salary"));
});

test("tabs on other sites show only their site", () => {
  const answer = tabsAnswer({ tabs: [
    { tab: 1, title: "crmne", url: "https://github.com/crmne", loading: false },
    { tab: 2, title: "Re: salary", url: "https://mail.google.com/mail/u/0" },
  ] }, { ...DEFAULTS, sites: ["github.com"] });
  assert.deepEqual((answer.tabs as unknown[])[1], { tab: 2, site: "mail.google.com", allowed: false });
  assert.ok(!JSON.stringify(answer).includes("salary"));
});

test("Stop, actions off, unknown arguments, and bots the person didn't let in are refused before the extension", async () => {
  const { env, calls, set, stop } = environment();
  await assert.rejects(callTool("browser_read", { script: "x" }, person, env), /unknown argument/);
  await assert.rejects(callTool("browser_tabs", {}, { chat: "1", bot: "7", automatic: false }, env), (e: unknown) => e instanceof ToolError && e.code === "not_lent");
  set({ changes: false });
  await assert.rejects(callTool("browser_click", { ref: "e1" }, person, env), (e: unknown) => e instanceof ToolError && e.code === "not_writable");
  stop();
  await assert.rejects(callTool("browser_tabs", {}, person, env), (e: unknown) => e instanceof ToolError && e.code === "browser_stopped");
  assert.equal(calls.length, 0);
});

test("an automatic action runs its own dry run first, never pays, and never for a bot", async () => {
  const pays = environment({ ask: false, bots: true }, (_, params) => ({ url: "https://github.com/", dry_run: params.dry_run === true, purchase: true }));
  await assert.rejects(callTool("browser_click", { ref: "e1" }, { chat: "1", automatic: true }, pays.env), (e: unknown) => e instanceof ToolError && e.code === "needs_approval");
  assert.deepEqual(pays.calls.map((call) => call.params.dry_run), [true], "nothing pressed");
  await assert.rejects(callTool("browser_click", { ref: "e1" }, { chat: "1", bot: "7", automatic: true }, pays.env), /Bots keep their own/);

  const asks = environment({ ask: true }, () => ({ url: "https://github.com/" }));
  await assert.rejects(callTool("browser_open", { url: "https://github.com/" }, { chat: "1", automatic: true }, asks.env), (e: unknown) => e instanceof ToolError && e.code === "needs_approval");

  const runs = environment({ ask: false }, (_, params) => ({ url: "https://github.com/", dry_run: params.dry_run === true }));
  await callTool("browser_click", { ref: "e1" }, { chat: "1", automatic: true }, runs.env);
  assert.deepEqual(runs.calls.map((call) => [call.params.dry_run, call.params.unless_pays]), [[true, undefined], [undefined, true]]);
});

test("a read takes no more than the read budget allows, and a screenshot's picture goes apart", async () => {
  const { env, calls } = environment({}, (method) => method === "look"
    ? { tab: 1, url: "https://github.com/", capture: "c1", image: { mime_type: "image/jpeg", data: "/9j/" } }
    : { tab: 1, url: "https://github.com/", text: "x".repeat(50) });
  env.limiter.limits = { calls_per_minute: 0, changes_per_minute: 0, read_chars_per_chat_hour: 120 };
  await callTool("browser_read", { max_chars: 100 }, person, env);
  await callTool("browser_read", {}, person, env);
  assert.deepEqual(calls.map((call) => call.params.max_chars), [100, 70]);
  const shot = await callTool("browser_screenshot", {}, person, env);
  assert.equal(calls[2].method, "look");
  assert.deepEqual(shot.images, [{ mime_type: "image/jpeg", data: "/9j/" }]);
  assert.equal(shot.value.image, undefined);
});

test("MCP answers discover, lists, calls and refuses the rest, and the caller comes from _meta", async () => {
  const { env } = environment({}, () => ({ tabs: [] }));
  const server = { environment: env, version: "0.2.0", audit: async () => {} };
  const discover = await handle(server, { jsonrpc: "2.0", id: 1, method: "server/discover" });
  assert.deepEqual((discover?.result as Record<string, unknown>).supportedVersions, ["2026-07-28"]);
  assert.equal(await handle(server, { jsonrpc: "2.0", method: "notifications/cancelled" }), null);
  assert.deepEqual((await handle(server, { jsonrpc: "2.0", id: 2, method: "prompts/list" }))?.error, { code: -32601, message: "Method not found" });
  const called = await handle(server, { jsonrpc: "2.0", id: 3, method: "tools/call", params: { name: "browser_tabs", arguments: {}, _meta: { "com.chatwithwork/chatId": "42" } } });
  const answer = called?.result as Record<string, unknown>;
  assert.equal(answer.isError, false);
  assert.deepEqual((answer.structuredContent as Record<string, unknown>).sites, ["github.com"]);
  const refused = await handle(server, { jsonrpc: "2.0", id: 4, method: "tools/call", params: { name: "browser_nope", arguments: {} } });
  assert.equal((refused?.result as Record<string, unknown>).isError, true);
  assert.deepEqual(callerFrom({ "com.chatwithwork/chatId": 42, "com.chatwithwork/botId": "7", "com.chatwithwork/browserAutoApprove": true }), { chat: "42", bot: "7", automatic: true });
  assert.equal(callerFrom({ "com.chatwithwork/browserAutoApprove": "true" }).automatic, false, "only the literal true");
});

test("a page too big for one message is halved, with where the rest starts", () => {
  const big = result({ value: { text: "y".repeat(10_000), offset: 0 }, images: [] }, 4_000);
  const value = big.structuredContent as Record<string, unknown>;
  assert.ok(JSON.stringify(big).length <= 4_000);
  assert.equal(value.next_offset, (value.text as string).length);
});

test("the local audit keeps no page text, whatever it's handed", () => {
  const entry = clean({ at: "t", tool: "browser_read", outcome: "allowed", site: "github.com", duration_ms: 1.4, ...({ text: "secret" } as object) } as never);
  assert.ok(!JSON.stringify(entry).includes("secret"));
  assert.equal(entry.duration_ms, 1);
});

// The chat's files, through a fake Chat with Work and a fake extension.
import { chatFiles, sha256Hex } from "../src/direct/files.js";

test("an upload fetches each approved file as the device, keeps it only if it's the one shown, and never runs unasked", async () => {
  const bytes = new TextEncoder().encode("the report");
  const sha = await sha256Hex(bytes);
  const asked: string[] = [];
  const device = {
    asDevice: async (method: string, path: string) => {
      asked.push(`${method} ${path}`);
      return new Response(path.endsWith("t2") ? new TextEncoder().encode("another file") : bytes, { status: 200 });
    },
  };
  const { env, calls } = environment({}, (_, params) => ({ url: "https://github.com/upload", dry_run: params.dry_run === true, chosen: [{ name: "report.pdf", size: bytes.length }] }));
  env.files = chatFiles(device);
  const file = { name: "report.pdf", size: bytes.length, mime_type: "application/pdf", sha256: sha };

  const checked = await callTool("browser_upload", { ref: "e3", files: ["report.pdf"], dry_run: true, chat_files: [file] }, person, env);
  assert.equal(checked.value.dry_run, true);
  assert.equal(asked.length, 0, "a dry run fetches nothing");

  await assert.rejects(callTool("browser_upload", { ref: "e3", files: ["report.pdf"], chat_files: [{ ...file, transfer: "t1" }] }, { chat: "1", automatic: true }, env),
    (e: unknown) => e instanceof ToolError && e.code === "needs_approval");

  const done = await callTool("browser_upload", { ref: "e3", files: ["report.pdf"], chat_files: [{ ...file, transfer: "t1" }] }, person, env);
  assert.deepEqual(asked, ["GET /desktop/chat_file_transfers/t1"]);
  assert.deepEqual(done.value.files, [{ name: "report.pdf", size: bytes.length, mime_type: "application/pdf" }]);
  const sent = calls.at(-1)!;
  assert.equal(sent.method, "upload_bytes");
  assert.deepEqual((sent.params.files as { bytes: Uint8Array }[])[0].bytes, bytes);

  await assert.rejects(callTool("browser_upload", { ref: "e3", files: ["report.pdf"], chat_files: [{ ...file, transfer: "t2" }] }, person, env),
    (e: unknown) => e instanceof ToolError && e.code === "conflict");
});

test("a download goes into the chat's files under its grant, with its SHA-256, from an allowed site only", async () => {
  const posted: { path: string; init?: RequestInit }[] = [];
  const device = {
    asDevice: async (_method: string, path: string, init?: RequestInit) => {
      posted.push({ path, init });
      return new Response(JSON.stringify({ path: "report.pdf", size: 3, content_type: "application/pdf" }), { status: 201 });
    },
  };
  const { env } = environment({}, (_, params) => params.dry_run
    ? { dry_run: true, url: "https://github.com/a.pdf", name: "a.pdf" }
    : { url: "https://github.com/a.pdf", name: "a.pdf", mime_type: "application/pdf", size: 3, data: btoa("abc") });
  env.files = chatFiles(device);

  const checked = await callTool("browser_download", { url: "https://github.com/a.pdf", name: "report.pdf", dry_run: true }, person, env);
  assert.equal(checked.value.path, "report.pdf");
  await assert.rejects(callTool("browser_download", { url: "https://github.com/a.pdf", name: "report.pdf" }, person, env), /didn't hand over/);
  const saved = await callTool("browser_download", { url: "https://github.com/a.pdf", name: "report.pdf", transfer: "g1" }, person, env);
  assert.equal(saved.value.path, "report.pdf");
  assert.equal(posted[0].path, "/desktop/chat_file_uploads/g1");
  assert.equal((posted[0].init!.headers as Record<string, string>)["X-Content-SHA256"], await sha256Hex(new TextEncoder().encode("abc")));

  const elsewhere = environment({}, () => ({ dry_run: true, url: "https://evil.example/a.pdf" }));
  elsewhere.env.files = chatFiles(device);
  await assert.rejects(callTool("browser_download", { url: "https://evil.example/a.pdf", name: "x.pdf", dry_run: true }, person, elsewhere.env),
    (e: unknown) => e instanceof ToolError && e.code === "site_not_allowed");
});

import { DEFAULT_SERVER, HOSTED_ALLOWED } from "../src/direct/build-info.js";
import { validServer } from "../src/direct/connection.js";

test("a development or test build never defaults to, or accepts, the hosted service", () => {
  assert.equal(HOSTED_ALLOWED, false);
  assert.equal(new URL(DEFAULT_SERVER).hostname, "localhost");
  for (const hosted of ["https://chatwithwork.com", "https://staging.chatwithwork.com", "https://www.chatwithwork.com"]) {
    assert.equal(validServer(hosted), null, hosted);
  }
  assert.equal(validServer("https://chatwithwork.example.com"), "https://chatwithwork.example.com");
  assert.equal(validServer("http://localhost:3000"), "http://localhost:3000");
});

test("a name ending in the DNS root's dot is the same host, refused just the same", () => {
  for (const hosted of ["https://chatwithwork.com.", "https://staging.chatwithwork.com.", "https://www.chatwithwork.com.", "https://chatwithwork.com.:443"]) {
    assert.equal(validServer(hosted), null, hosted);
  }
  assert.equal(validServer("https://chatwithwork.example.com."), "https://chatwithwork.example.com.");
  assert.equal(validServer("http://localhost.:3000"), "http://localhost.:3000");
});

test("a success that isn't the server's JSON, or lacks what's needed, is refused before anything is kept", async () => {
  const key = await keyFromPair(await generatePair());
  const answering = (status: number, body: string) => new ServerClient("https://chatwithwork.example.com", key, (async () => new Response(body, { status })) as typeof fetch);
  const invalid = (error: unknown) => error instanceof OAuthError && error.code === "invalid_response";
  await assert.rejects(answering(200, "<html>Sign in to the Wi-Fi</html>").refresh("r"), invalid);
  await assert.rejects(answering(200, "{}").refresh("r"), invalid);
  await assert.rejects(answering(200, "[]").refresh("r"), invalid);
  await assert.rejects(answering(200, JSON.stringify({ access_token: "a", expires_in: "soon" })).refresh("r"), invalid);
  await assert.rejects(answering(200, JSON.stringify({ access_token: "a", expires_in: 600, device_id: "9" })).redeem("d"), invalid, "a new device needs its refresh token");
  await assert.rejects(answering(200, JSON.stringify({ device_code: "d", user_code: "u" })).startPairing("Chrome on Linux", "0.2.0"), invalid);
  const tokens = await answering(200, JSON.stringify({ access_token: "a", expires_in: 600, device_id: 42, refresh_token: "r2" })).redeem("d");
  assert.equal(tokens.device_id, "42", "a number, as the daemon takes it");
  const refreshed = await answering(200, JSON.stringify({ access_token: "a", expires_in: 600 })).refresh("r");
  assert.equal(refreshed.access_token, "a");
});

// The connection itself, in a fake browser: its storage, IndexedDB, fetch
// and WebSocket.
import { DirectConnection } from "../src/direct/connection.js";
import { newKey, storedKey } from "../src/direct/keystore.js";
import { applyChange } from "../src/direct/settings.js";

function install(name: string, value: unknown): void {
  Object.defineProperty(globalThis, name, { value, configurable: true, writable: true });
}

// A minimal IndexedDB: one store, each request answered after a turn, and
// the transaction completing (or aborting, as a full disk does) after that.
// A key write waits for what `holdPut` returns, as a slow disk makes it.
function fakeIndexedDB(abortWrites = false, holdPut?: () => Promise<void> | undefined) {
  const data = new Map<string, unknown>();
  const later = (work: () => void) => setImmediate(work);
  const database = {
    close() {},
    transaction() {
      const transaction: Record<string, unknown> & { error: unknown; oncomplete?: () => void; onabort?: () => void } = { error: null };
      const request = (run: () => unknown, write: boolean, hold?: Promise<void>) => {
        const answer: { result?: unknown; onsuccess?: () => void; onerror?: () => void } = {};
        void (hold ?? Promise.resolve()).then(() => later(() => {
          answer.result = run();
          answer.onsuccess?.();
          later(() => {
            if (write && abortWrites) {
              transaction.error = new Error("QuotaExceededError");
              transaction.onabort?.();
            } else transaction.oncomplete?.();
          });
        }));
        return answer;
      };
      transaction.objectStore = () => ({
        get: (id: string) => request(() => data.get(id), false),
        put: (value: unknown, id: string) => request(() => abortWrites ? undefined : data.set(id, value) && id, true, holdPut?.()),
        delete: (id: string) => request(() => { data.delete(id); }, true),
      });
      return transaction;
    },
  };
  return {
    data,
    open() {
      const request: { result?: unknown; onsuccess?: () => void } = {};
      later(() => {
        request.result = database;
        request.onsuccess?.();
      });
      return request;
    },
  };
}

function held<T>() {
  let release!: (value: T) => void;
  const promise = new Promise<T>((resolve) => { release = resolve; });
  return { promise, release };
}

const json = (body: unknown, status = 200) => new Response(JSON.stringify(body), { status });

// What a test holds back: a storage write or removal waits for what `storage`
// returns for it, and a key write for what `keyWrite` returns, so each lands
// when the test says, whatever was asked after it.
interface Holds {
  storage?: (operation: "get" | "set" | "remove", keys: string[]) => Promise<void> | undefined;
  keyWrite?: () => Promise<void> | undefined;
}

// A fake browser whose server answers with `respond`, by path and grant.
function browser(respond: (path: string, grant: string | undefined) => Response | Promise<Response>, holds: Holds = {}) {
  const storage: Record<string, unknown> = {};
  const requests: string[] = [];
  // The public key each request's DPoP proof was signed with.
  const signedWith: string[] = [];
  const sockets: { url: string; close(): void }[] = [];
  install("chrome", {
    storage: {
      local: {
        get: async (key: string) => {
          await holds.storage?.("get", [key]);
          return key in storage ? { [key]: structuredClone(storage[key]) } : {};
        },
        set: async (items: Record<string, unknown>) => {
          const copy = structuredClone(items);
          await holds.storage?.("set", Object.keys(items));
          Object.assign(storage, copy);
        },
        remove: async (keys: string | string[]) => {
          await holds.storage?.("remove", [keys].flat());
          for (const key of [keys].flat()) delete storage[key];
        },
      },
      managed: { get: async () => { throw new Error("no managed storage"); } },
    },
    tabs: { create: async () => ({}) },
  });
  const idb = fakeIndexedDB(false, holds.keyWrite);
  install("indexedDB", idb);
  install("fetch", async (input: string, init: RequestInit) => {
    const path = new URL(input).pathname;
    const dpop = (init.headers as Record<string, string>).DPoP;
    if (dpop) signedWith.push((decode(dpop.split(".")[0]).jwk as { x: string }).x);
    const grant = init.body ? (JSON.parse(String(init.body)) as { grant_type?: string }).grant_type : undefined;
    requests.push(grant ? `${path} ${grant}` : path);
    return respond(path, grant);
  });
  install("WebSocket", class {
    readyState = 0;
    protocol = "";
    onopen = null; onmessage = null; onclose = null; onerror = null;
    constructor(readonly url: string) { sockets.push(this); }
    send() {}
    close() {}
  });
  const connection = new DirectConnection(environment().env, "0.2.0", () => {});
  return { connection, storage, requests, signedWith, sockets, idb };
}

// By real time, not turns: a pairing makes real Ed25519 keys, slower on a
// busy runner, and a check that gave up early let that pairing's request
// land in the next test's world.
async function settle(check: () => boolean): Promise<void> {
  const until = performance.now() + 5_000;
  while (!check() && performance.now() < until) await new Promise((resolve) => setImmediate(resolve));
  assert.ok(check(), "never happened");
}

async function quiet(): Promise<void> {
  for (let turn = 0; turn < 100; turn++) await new Promise((resolve) => setImmediate(resolve));
}

const TOKENS = { access_token: "a", expires_in: 600, device_id: "9", refresh_token: "r2", account: { id: "1", name: "Plenty", role: "owner" } };

// Signed in already: an account on the local server and its key.
async function signedIn(world: ReturnType<typeof browser>, server = "http://localhost:3000"): Promise<void> {
  world.storage.directAccount = { server, device_id: "9", refresh_token: "r1" };
  await newKey();
}

test("a key is kept only once its write commits, never when the transaction aborts", async () => {
  install("indexedDB", fakeIndexedDB(true));
  await assert.rejects(newKey(), /QuotaExceeded/);
});

test("Cancel drops a redemption already on its way: the cancelled pairing never signs in", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const answer = held<Response>();
  const world = browser((path) => path === "/desktop/device_authorizations"
    ? json({ device_code: "d", user_code: "BCDF-GHJK", verification_uri: "http://localhost:3000/a", verification_uri_complete: "http://localhost:3000/a?c=1", expires_in: 600, interval: 5 })
    : answer.promise);
  await world.connection.start();
  await world.connection.signIn();
  await settle(() => world.connection.snapshot().status === "pairing");
  t.mock.timers.tick(5_000);
  await settle(() => world.requests.length === 2);
  await world.connection.cancelPairing();
  answer.release(json(TOKENS));
  await quiet();
  assert.equal(world.storage.directAccount, undefined);
  assert.equal(world.sockets.length, 0);
  assert.equal(world.connection.snapshot().status, "signed_out");
  world.connection.stop();
});

test("signing out while a refresh is on its way never brings the account back", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const answer = held<Response>();
  const world = browser(() => answer.promise);
  await signedIn(world);
  void world.connection.start();
  await settle(() => world.requests.length === 1);
  await world.connection.signOut();
  answer.release(json(TOKENS));
  await quiet();
  assert.equal(world.storage.directAccount, undefined);
  assert.equal(world.sockets.length, 0);
  assert.equal(world.connection.snapshot().status, "signed_out");
});

test("once Desktop takes over, a connection still on its way opens no socket", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const answer = held<Response>();
  const world = browser(() => answer.promise);
  await signedIn(world);
  void world.connection.start();
  await settle(() => world.requests.length === 1);
  world.connection.stop();
  answer.release(json(TOKENS));
  await quiet();
  assert.equal(world.sockets.length, 0);
});

test("a wake during a slow refresh joins it: one refresh, one socket", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const answer = held<Response>();
  const world = browser(() => answer.promise);
  await signedIn(world);
  void world.connection.start();
  await settle(() => world.requests.length === 1);
  void world.connection.wake();
  void world.connection.wake();
  answer.release(json(TOKENS));
  await settle(() => world.sockets.length === 1);
  await quiet();
  assert.equal(world.requests.length, 1);
  assert.equal(world.sockets.length, 1);
  world.connection.stop();
});

test("after the organization turned browsers off, the alarm waits out the five minutes", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const world = browser(() => json({ error: "temporarily_unavailable", error_description: "Browsers are turned off." }, 503));
  await signedIn(world);
  await world.connection.start();
  assert.equal(world.connection.snapshot().status, "unavailable");
  await world.connection.wake();
  await quiet();
  assert.equal(world.requests.length, 1);
  world.connection.stop();
});

test("an account kept for the hosted service counts as signed out in a development build", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const world = browser(() => json(TOKENS));
  await signedIn(world, "https://chatwithwork.com");
  await world.connection.start();
  await world.connection.wake();
  await quiet();
  assert.deepEqual(world.requests, []);
  assert.equal(world.sockets.length, 0);
  assert.equal(world.connection.snapshot().status, "signed_out");
  world.connection.stop();
});

test("a menu change applies to the settings as they are, so two presses close together both count", () => {
  const start: Settings = { ...DEFAULTS, sites: ["github.com"] };
  const off = applyChange(start, { enabled: false });
  const both = applyChange(off, { changes: true, add: { sites: "Example.com" } });
  assert.equal(both.enabled, false, "the second press doesn't undo the first");
  assert.equal(both.changes, true);
  assert.deepEqual(both.sites, ["github.com", "example.com"]);
  assert.deepEqual(applyChange(both, { remove: { sites: "github.com" } }).sites, ["example.com"]);
  assert.deepEqual(applyChange(both, { add: { sites: "github.com" } }).sites, ["github.com", "example.com"], "an add of a listed site, which the menu sends anyway, changes nothing");
  assert.deepEqual(applyChange(both, { add: { sites: "*.evil" }, enabled: "yes", sites: [] }), both, "nothing else, and nothing malformed");
  assert.deepEqual(start.sites, ["github.com"], "the settings it started from are left alone");
});

const PAIRING = { device_code: "d", user_code: "BCDF-GHJK", verification_uri: "http://localhost:3000/a", verification_uri_complete: "http://localhost:3000/a?c=1", expires_in: 600, interval: 5 };

// Holds the first storage operation `matches` picks until `release`.
function holdFirst(matches: (operation: "get" | "set" | "remove", keys: string[]) => boolean) {
  const gate = held<void>();
  let holding = false;
  return {
    get holding() { return holding; },
    release: () => gate.release(),
    storage: (operation: "get" | "set" | "remove", keys: string[]) => {
      if (holding || !matches(operation, keys)) return undefined;
      holding = true;
      return gate.promise;
    },
  };
}

test("two Sign in presses close together: the newer pairing's key is the one kept, and the one it signs with", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const firstWrite = held<void>();
  let puts = 0;
  const world = browser(() => json(PAIRING), { keyWrite: () => (++puts === 1 ? firstWrite.promise : undefined) });
  await world.connection.start();
  await world.connection.signIn();
  await settle(() => puts === 1);
  await world.connection.signIn();
  await quiet();
  firstWrite.release();
  await settle(() => world.connection.snapshot().status === "pairing");
  await quiet();
  assert.equal(world.requests.length, 1, "the older pairing asks for nothing");
  assert.equal((await storedKey())?.publicKey, world.signedWith[0]);
  world.connection.stop();
});

test("signing out while a refreshed account is being written removes it after the write, never before", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const write = holdFirst((operation, keys) => operation === "set" && keys.includes("directAccount"));
  const world = browser(() => json(TOKENS), write);
  await signedIn(world);
  void world.connection.start();
  await settle(() => write.holding);
  const out = world.connection.signOut();
  await quiet();
  write.release();
  await out;
  await quiet();
  assert.equal(world.storage.directAccount, undefined);
  assert.equal(world.sockets.length, 0);
  assert.equal(world.connection.snapshot().status, "signed_out");
});

// Signs in up to the redemption, which the server answers with tokens.
async function redeeming(t: { mock: { timers: { enable(options: { apis: "setTimeout"[] }): void; tick(ms: number): void } } }, holds: Holds) {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const world = browser((path) => path === "/desktop/device_authorizations" ? json(PAIRING) : json(TOKENS), holds);
  await world.connection.start();
  await world.connection.signIn();
  await settle(() => world.connection.snapshot().status === "pairing");
  t.mock.timers.tick(5_000);
  return world;
}

test("Cancel while the new account is being written takes it back once the write lands", async (t) => {
  const write = holdFirst((operation, keys) => operation === "set" && keys.includes("directAccount"));
  const world = await redeeming(t, write);
  await settle(() => write.holding);
  await world.connection.cancelPairing();
  write.release();
  await quiet();
  assert.equal(world.storage.directAccount, undefined);
  assert.equal(world.sockets.length, 0);
  assert.equal(world.connection.snapshot().status, "signed_out");
  world.connection.stop();
});

test("Cancel while the finished pairing is being removed connects nothing and keeps no account", async (t) => {
  let world: ReturnType<typeof browser> | undefined;
  const removal = holdFirst((operation, keys) => operation === "remove" && keys.includes("directPairing") && world?.storage.directAccount !== undefined);
  world = await redeeming(t, removal);
  await settle(() => removal.holding);
  await world.connection.cancelPairing();
  removal.release();
  await quiet();
  assert.equal(world.storage.directAccount, undefined);
  assert.equal(world.sockets.length, 0);
  assert.equal(world.connection.snapshot().status, "signed_out");
  world.connection.stop();
});

test("a worker that restarts during the five-minute wait waits out the rest of it", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout", "Date"], now: 1_000_000 });
  const world = browser(() => json({ error: "temporarily_unavailable", error_description: "Browsers are turned off." }, 503));
  await signedIn(world);
  await world.connection.start();
  const { message } = world.connection.snapshot();
  world.connection.stop();
  t.mock.timers.tick(60_000);

  const restarted = new DirectConnection(environment().env, "0.2.0", () => {});
  await restarted.start();
  await restarted.wake();
  await quiet();
  assert.equal(world.requests.length, 1, "nothing asked before the five minutes are up");
  assert.deepEqual([restarted.snapshot().status, restarted.snapshot().message], ["unavailable", message]);

  t.mock.timers.tick(4 * 60_000);
  await settle(() => world.requests.length === 2);
  restarted.stop();
});

test("a read's hour starts when it returns its characters, and it holds them while it runs", () => {
  let now = 0;
  const limiter = new Limiter({ calls_per_minute: 0, changes_per_minute: 0, read_chars_per_chat_hour: 10 }, () => now);
  const read = limiter.reserveRead("1");
  assert.equal(read.allowance, 10);
  const used = (error: unknown) => error instanceof ToolError && error.code === "rate_limited";
  assert.throws(() => limiter.readAllowance("1"), used, "held while it runs");
  now = 17_000;
  read.settle(10);
  now = 3_600_001;
  assert.throws(() => limiter.readAllowance("1"), used, "still within the hour since it returned");
  now = 17_000 + 3_600_001;
  assert.equal(limiter.readAllowance("1"), 10);
});

test("a pairing left from before the key was replaced is never resumed with the new key; one with its own key is", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const world = browser(() => json({ error: "authorization_pending" }, 400));
  const older = await newKey();
  const pairing = { server: "http://localhost:3000", device_code: "d", user_code: "BCDF-GHJK", url: "http://localhost:3000/a?c=1", interval: 5, expires_at: Date.now() + 600_000, public_key: older!.publicKey };
  world.storage.directPairing = pairing;
  // A Sign in made a new key, then couldn't start its own pairing.
  await newKey();
  await world.connection.start();
  t.mock.timers.tick(5_000);
  await quiet();
  assert.notEqual(world.connection.snapshot().status, "pairing");
  assert.deepEqual(world.requests, [], "the older device code is never redeemed");
  world.connection.stop();

  const resumed = browser(() => json({ error: "authorization_pending" }, 400));
  const own = await newKey();
  resumed.storage.directPairing = { ...pairing, public_key: own!.publicKey };
  await resumed.connection.start();
  assert.equal(resumed.connection.snapshot().status, "pairing");
  t.mock.timers.tick(5_000);
  await settle(() => resumed.requests.length === 1);
  assert.deepEqual(resumed.signedWith, [own!.publicKey]);
  resumed.connection.stop();
});

test("an alarm during sign-out never reads the old account back; signed out, it can connect again", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const removal = holdFirst((operation, keys) => operation === "remove" && keys.includes("directAccount"));
  const world = browser(() => json(TOKENS), removal);
  await signedIn(world);
  await world.connection.start();
  await settle(() => world.sockets.length === 1);
  const out = world.connection.signOut();
  await settle(() => removal.holding);
  const woke = world.connection.wake();
  await quiet();
  removal.release();
  await Promise.all([out, woke]);
  await quiet();
  assert.equal(world.storage.directAccount, undefined);
  assert.equal(world.sockets.length, 1, "no socket with the old account");
  assert.equal(world.requests.length, 1, "no refresh with the old account");
  assert.equal(world.connection.snapshot().status, "signed_out");

  await signedIn(world);
  await world.connection.wake();
  await settle(() => world.sockets.length === 2);
  world.connection.stop();
});

test("sign-out while Desktop takes over leaves the direct connection off", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const removal = holdFirst((operation, keys) => operation === "remove" && keys.includes("directAccount"));
  const world = browser(() => json(TOKENS), removal);
  await signedIn(world);
  await world.connection.start();
  await settle(() => world.sockets.length === 1);
  const out = world.connection.signOut();
  await settle(() => removal.holding);
  world.connection.stop();
  removal.release();
  await out;
  await signedIn(world);
  await world.connection.wake();
  await quiet();
  assert.equal(world.sockets.length, 1);
});

test("Desktop taking over while a start reads the sign-out marker keeps it off", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const read = holdFirst((operation, keys) => operation === "get" && keys.includes("directLeaving"));
  const world = browser(() => json(TOKENS), read);
  await signedIn(world);
  const starting = world.connection.start();
  await settle(() => read.holding);
  world.connection.stop();
  read.release();
  await starting;
  await world.connection.wake();
  await quiet();
  assert.equal(world.sockets.length, 0, "no socket after Desktop took over");
  assert.equal(world.requests.length, 0, "no refresh either");
});

test("an alarm after Cancel, while the finished pairing is still being removed, opens no socket with its account", async (t) => {
  let world: ReturnType<typeof browser> | undefined;
  const removal = holdFirst((operation, keys) => operation === "remove" && keys.includes("directPairing") && world?.storage.directAccount !== undefined);
  world = await redeeming(t, removal);
  await settle(() => removal.holding);
  await world.connection.cancelPairing();
  const woke = world.connection.wake();
  await quiet();
  removal.release();
  await woke;
  await quiet();
  assert.equal(world.storage.directAccount, undefined);
  assert.equal(world.sockets.length, 0);
  assert.equal(world.connection.snapshot().status, "signed_out");
  world.connection.stop();
});

test("a file request never goes once Desktop took over while it was getting ready", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const world = browser((path) => path === "/desktop/token" ? json(TOKENS) : json({}, 201));
  await signedIn(world);
  await world.connection.start();
  await settle(() => world.sockets.length === 1);
  const request = world.connection.asDevice("POST", "/desktop/chat_file_uploads/g1", { body: "{}" });
  world.connection.stop();
  await assert.rejects(request);
  await quiet();
  assert.deepEqual(world.requests, ["/desktop/token refresh_token"]);
});

test("file calls and the socket share one refresh: a rotated refresh token is never spent twice", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  // Access tokens that are always due, so every caller needs a refresh.
  let gate = held<void>();
  const world = browser(async (path) => {
    if (path !== "/desktop/token") return json({}, 201);
    await gate.promise;
    return json({ ...TOKENS, expires_in: 1 });
  });
  await signedIn(world);
  const refreshes = () => world.requests.filter((request) => request.startsWith("/desktop/token ")).length;

  // The socket's own refresh, and two file calls while it's on its way.
  void world.connection.start();
  await settle(() => refreshes() === 1);
  const first = [world.connection.asDevice("POST", "/desktop/chat_file_uploads/g1", { body: "{}" }), world.connection.asDevice("POST", "/desktop/chat_file_uploads/g2", { body: "{}" })];
  await quiet();
  gate.release();
  await Promise.all(first);
  await settle(() => world.sockets.length === 1);
  assert.equal(refreshes(), 1);

  // Two file calls at once, with the socket up.
  gate = held<void>();
  const second = [world.connection.asDevice("POST", "/desktop/chat_file_uploads/g3", { body: "{}" }), world.connection.asDevice("POST", "/desktop/chat_file_uploads/g4", { body: "{}" })];
  await settle(() => refreshes() === 2);
  await quiet();
  gate.release();
  await Promise.all(second);
  assert.equal(refreshes(), 2);
  assert.equal(world.requests.filter((request) => request.startsWith("/desktop/chat_file_uploads/")).length, 4);
  world.connection.stop();
});

test("a sign-out whose removal fails stays off and says so: no alarm connects the account, and Sign out again finishes it", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  let failures = 1;
  const world = browser(() => json(TOKENS), {
    storage: (operation, keys) => operation === "remove" && keys.includes("directAccount") && failures-- > 0 ? Promise.reject(new Error("disk full")) : undefined,
  });
  await signedIn(world);
  await world.connection.start();
  await settle(() => world.sockets.length === 1);
  await world.connection.signOut();
  assert.ok(world.storage.directAccount, "the account is still stored");
  assert.equal(world.connection.snapshot().status, "offline", "Sign out is still offered");
  assert.match(world.connection.snapshot().message, /Couldn't sign out .*Sign out again/);
  await world.connection.wake();
  await quiet();
  assert.equal(world.sockets.length, 1, "no socket with the account the person signed out of");
  assert.equal(world.requests.length, 1, "no refresh with it either");

  await world.connection.signOut();
  assert.equal(world.storage.directAccount, undefined);
  assert.equal(world.connection.snapshot().status, "signed_out");
  // On again, as it was before signing out began.
  await signedIn(world);
  await world.connection.wake();
  await settle(() => world.sockets.length === 2);
  world.connection.stop();
});

test("a worker that restarts after a sign-out failed to remove the account finishes signing out, never connects it", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  let failures = 2;
  const world = browser(() => json(TOKENS), {
    storage: (operation, keys) => operation === "remove" && keys.includes("directAccount") && failures-- > 0 ? Promise.reject(new Error("disk full")) : undefined,
  });
  await signedIn(world);
  await world.connection.start();
  await settle(() => world.sockets.length === 1);
  await world.connection.signOut();
  assert.ok(world.storage.directAccount, "the account is still stored");
  world.connection.stop();
  // The worker restarts; its first try to finish fails again.
  const restarted = new DirectConnection(environment().env, "0.2.0", () => {});
  await restarted.start();
  await restarted.wake();
  await quiet();
  assert.equal(world.sockets.length, 1, "no socket with the account the person signed out of");
  assert.equal(world.requests.length, 1, "no refresh with it either");
  assert.match(restarted.snapshot().message, /Couldn't sign out .*Sign out again/);
  // The next restart finishes it.
  const again = new DirectConnection(environment().env, "0.2.0", () => {});
  await again.start();
  assert.equal(world.storage.directAccount, undefined);
  assert.equal(world.storage.directLeaving, undefined);
  assert.equal(again.snapshot().status, "signed_out");
  again.stop();
  restarted.stop();
});

test("a worker whose unfinished sign-out fails again still shows the server it signs in to", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const world = browser(() => json(TOKENS), {
    storage: (operation, keys) => operation === "remove" && keys.includes("directAccount") ? Promise.reject(new Error("disk full")) : undefined,
  });
  await signedIn(world, "http://localhost:4000");
  world.storage.directServer = "http://localhost:4000";
  world.storage.directLeaving = true;
  await world.connection.start();
  assert.match(world.connection.snapshot().message, /Couldn't sign out/);
  assert.equal(world.connection.snapshot().server, "http://localhost:4000");
  await quiet();
  assert.equal(world.sockets.length, 0, "still off");
  world.connection.stop();
});

test("Sign in while a start reads the sign-out marker waits for it, then pairs and polls", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const read = holdFirst((operation, keys) => operation === "get" && keys.includes("directLeaving"));
  const world = browser((path) => path === "/desktop/device_authorizations" ? json(PAIRING) : json({ error: "authorization_pending" }, 400), read);
  const starting = world.connection.start();
  await settle(() => read.holding);
  const signingIn = world.connection.signIn();
  await quiet();
  read.release();
  await Promise.all([starting, signingIn]);
  await settle(() => world.connection.snapshot().status === "pairing");
  t.mock.timers.tick(5_000);
  await settle(() => world.requests.some((request) => request.startsWith("/desktop/token ")));
  world.connection.stop();
});

test("Sign in waiting for a start whose unfinished sign-out fails again pairs nothing and keeps Sign out again, which then lets it pair", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const read = holdFirst((operation, keys) => operation === "get" && keys.includes("directLeaving"));
  let failures = 1;
  const world = browser((path) => path === "/desktop/device_authorizations" ? json(PAIRING) : json({ error: "authorization_pending" }, 400), {
    storage: (operation, keys) => {
      if (operation === "remove" && keys.includes("directAccount") && failures-- > 0) return Promise.reject(new Error("disk full"));
      return read.storage(operation, keys);
    },
  });
  await signedIn(world);
  world.storage.directLeaving = true;
  const starting = world.connection.start();
  await settle(() => read.holding);
  const signingIn = world.connection.signIn();
  await quiet();
  read.release();
  await Promise.all([starting, signingIn]);
  await quiet();
  assert.deepEqual(world.requests, [], "no pairing while the account is still stored");
  assert.match(world.connection.snapshot().message, /Couldn't sign out .*Sign out again/);
  assert.equal(world.connection.snapshot().status, "offline", "Sign out is still offered");
  // Nor does a browser without Ed25519 replace that error with its own.
  const subtle = globalThis.crypto.subtle;
  const generateKey = subtle.generateKey;
  subtle.generateKey = (async () => { throw new Error("Ed25519 not supported"); }) as typeof subtle.generateKey;
  try {
    await world.connection.signIn();
  } finally {
    subtle.generateKey = generateKey;
  }
  assert.equal(world.connection.snapshot().status, "offline", "Sign out is still offered on a browser that can't sign in");
  assert.match(world.connection.snapshot().message, /Couldn't sign out .*Sign out again/);

  await world.connection.signOut();
  assert.equal(world.storage.directAccount, undefined);
  await world.connection.signIn();
  await settle(() => world.connection.snapshot().status === "pairing");
  t.mock.timers.tick(5_000);
  await settle(() => world.requests.some((request) => request.startsWith("/desktop/token ")));
  world.connection.stop();
});

test("Sign in waiting for a start that Desktop then takes over pairs nothing", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const read = holdFirst((operation, keys) => operation === "get" && keys.includes("directLeaving"));
  const world = browser(() => json(PAIRING), read);
  const starting = world.connection.start();
  await settle(() => read.holding);
  const signingIn = world.connection.signIn();
  world.connection.stop();
  read.release();
  await Promise.all([starting, signingIn]);
  await quiet();
  assert.deepEqual(world.requests, []);
  assert.equal(world.connection.snapshot().status, "signed_out");
});

test("a pairing cancelled while it opened its approval tab never takes over the newer pairing's poll", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const world = browser((path) => path === "/desktop/device_authorizations" ? json(PAIRING) : json({ error: "authorization_pending" }, 400));
  const firstTab = held<void>();
  let tabs = 0;
  (globalThis as unknown as { chrome: { tabs: { create: () => Promise<unknown> } } }).chrome.tabs.create = async () => {
    if (++tabs === 1) await firstTab.promise;
    return {};
  };
  await world.connection.start();
  await world.connection.signIn();
  await settle(() => tabs === 1);
  await world.connection.cancelPairing();
  await world.connection.signIn();
  await settle(() => tabs === 2);
  await quiet();
  firstTab.release();
  await quiet();
  t.mock.timers.tick(5_000);
  await settle(() => world.requests.some((request) => request.startsWith("/desktop/token ")));
  assert.equal(world.connection.snapshot().status, "pairing");
  world.connection.stop();
});

test("an upload a signed-out connection accepted never hands the page its files, even once signed in again", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const bytes = new TextEncoder().encode("the report");
  const file = { name: "report.pdf", size: bytes.length, mime_type: "application/pdf", sha256: await sha256Hex(bytes), transfer: "t1" };
  const world = browser((path) => path === "/desktop/token" ? json(TOKENS) : new Response(bytes, { status: 200 }));
  const handing = held<void>();
  let handOver = false;
  const handed: boolean[] = [];
  const { env } = environment({}, () => ({}));
  // The upload's last look before the page gets the files, as uploads.ts's.
  env.method = async (method, _params, policy) => {
    if (method === "upload_bytes") {
      handOver = true;
      await handing.promise;
      handed.push(!policy.stopped);
    }
    return { url: "https://github.com/upload", chosen: [{ name: "report.pdf", size: bytes.length }] };
  };
  const connection = new DirectConnection(env, "0.2.0", () => {});
  env.files = chatFiles(connection);
  await signedIn(world);
  await connection.start();
  await settle(() => world.sockets.length === 1);
  const socket = world.sockets[0] as unknown as { onmessage(event: { data: string }): void };
  const hear = (frame: unknown) => socket.onmessage({ data: JSON.stringify(frame) });
  hear({ type: "welcome" });
  hear({ type: "confirm_subscription", identifier: IDENTIFIER });
  hear({ identifier: IDENTIFIER, message: { jsonrpc: "2.0", id: 1, method: "tools/call", params: { name: "browser_upload", arguments: { ref: "e3", files: ["report.pdf"], chat_files: [file] } } } });
  await settle(() => handOver);
  await connection.signOut();
  await signedIn(world);
  await connection.wake();
  await settle(() => world.sockets.length === 2);
  handing.release();
  await settle(() => handed.length === 1);
  assert.deepEqual(handed, [false], "the old connection's call finds itself stopped");
  connection.stop();
});

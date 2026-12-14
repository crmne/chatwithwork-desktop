// The checks around the direct connection's tool calls that the review of
// the standalone extension asked for: the read budget held while a read
// runs, presses that pay, answers too big for one message, and the chat's
// files within one deadline and Stop.

import assert from "node:assert/strict";
import { test } from "node:test";
import type { AuditEntry } from "../src/direct/audit.js";
import { chatFiles, sha256Hex } from "../src/direct/files.js";
import { Limiter, NO_LIMITS } from "../src/direct/limits.js";
import { handle, MAX_MESSAGE_BYTES, messageBytes, result } from "../src/direct/mcp.js";
import { DEFAULTS, type Policy, type Settings } from "../src/direct/settings.js";
import { CALL_TIMEOUT_MS, CallDeadline, callTool, type Environment } from "../src/direct/tools.js";
import { ToolError } from "../src/errors.js";

function environment(overrides: Partial<Settings> = {}, answer: (method: string, params: Record<string, unknown>) => unknown = () => ({}), limiter = new Limiter()) {
  const calls: { method: string; params: Record<string, unknown>; policy: Policy }[] = [];
  const settings: Settings = { ...DEFAULTS, sites: ["github.com"], changes: true, ...overrides };
  let stopped = false;
  const env: Environment = {
    settings: () => settings,
    stopped: () => stopped,
    limiter,
    method: async (method, params, policy) => {
      calls.push({ method, params, policy });
      return answer(method, params);
    },
  };
  return { env, calls, stop: () => { stopped = true; } };
}

const person = { chat: "42", automatic: false };
const automatic = { chat: "42", automatic: true };
const tick = (ms = 0) => new Promise((resolve) => setTimeout(resolve, ms));
const code = (expected: string) => (error: unknown) => error instanceof ToolError && error.code === expected;

test("two reads in one chat at once can't both spend what's left of the hour", async () => {
  const limiter = new Limiter({ ...NO_LIMITS, read_chars_per_chat_hour: 10 });
  const { env } = environment({}, async (_, params) => {
    await tick(10);
    return { tab: 1, url: "https://github.com/", text: "x".repeat(params.max_chars as number) };
  }, limiter);
  const reads = await Promise.allSettled([callTool("browser_read", {}, person, env), callTool("browser_read", {}, person, env)]);
  assert.equal(reads.filter((read) => read.status === "fulfilled").length, 1);
  const refused = reads.find((read) => read.status === "rejected") as PromiseRejectedResult;
  assert.ok(code("rate_limited")(refused.reason));
  // Another chat has its own hour.
  assert.equal(limiter.readAllowance("7"), 10);
});

test("a read gives back what it didn't return, and what failed costs nothing", async () => {
  const limiter = new Limiter({ ...NO_LIMITS, read_chars_per_chat_hour: 10 });
  let text = "abcd";
  const { env } = environment({}, () => ({ tab: 1, url: "https://github.com/", text }), limiter);
  await callTool("browser_read", {}, person, env);
  assert.equal(limiter.readAllowance("42"), 6);
  text = "secret";
  const elsewhere = environment({}, () => ({ tab: 1, url: "https://mail.google.com/", text }), limiter);
  await assert.rejects(callTool("browser_read", {}, person, elsewhere.env), code("site_not_allowed"));
  assert.equal(limiter.readAllowance("42"), 6);
});

test("a read counts characters as it pages them: an emoji is one", async () => {
  const limiter = new Limiter({ ...NO_LIMITS, read_chars_per_chat_hour: 10 });
  const { env } = environment({}, () => ({ tab: 1, url: "https://github.com/", text: "😀😀" }), limiter);
  await callTool("browser_read", {}, person, env);
  assert.equal(limiter.readAllowance("42"), 8);
});

test("an automatic Enter on what pays is refused after its dry run, and checked again right before the key", async () => {
  const { env, calls } = environment({ ask: false }, (_, params) => params.dry_run ? { dry_run: true, tab: 1, url: "https://github.com/", purchase: true, amount: "€10" } : { tab: 1, url: "https://github.com/" });
  await assert.rejects(callTool("browser_press", { tab: 1, key: "Enter" }, automatic, env), code("needs_approval"));
  assert.equal(calls.length, 1);
  assert.equal(calls[0].params.preflight, true);

  const quiet = environment({ ask: false }, (_, params) => ({ dry_run: params.dry_run === true, tab: 1, url: "https://github.com/" }));
  const asked = Date.now();
  await callTool("browser_press", { tab: 1, key: "Enter" }, automatic, quiet.env);
  assert.equal(quiet.calls.at(-1)!.params.unless_pays, true);
  // With the call's own deadline, so a key that waits its turn never goes
  // after the call ended.
  const deadline = quiet.calls.at(-1)!.params.deadline as number;
  assert.ok(deadline >= asked + CALL_TIMEOUT_MS && deadline <= Date.now() + CALL_TIMEOUT_MS);
  // The person's own approved press carries no such flag: they saw the card.
  await callTool("browser_press", { tab: 1, key: "Enter" }, person, quiet.env);
  assert.equal(quiet.calls.at(-1)!.params.unless_pays, undefined);
});

test("a page of text is cut by its UTF-8 size, in characters", () => {
  const answer = { value: { tab: 1, offset: 0, text: "€".repeat(300) }, images: [] };
  assert.ok(JSON.stringify(result(answer, Infinity)).length < 1_000, "small by UTF-16 length");
  const fitted = result(answer, 1_000);
  assert.ok(messageBytes(fitted) <= 1_000);
  const value = fitted.structuredContent as { text: string; next_offset: number };
  assert.equal(value.next_offset, Array.from(value.text).length);

  const emoji = result({ value: { tab: 1, offset: 4, text: "😀".repeat(400) }, images: [] }, 2_000).structuredContent as { text: string; next_offset: number };
  assert.equal(emoji.next_offset, 4 + Array.from(emoji.text).length);
});

test("an answer with no text to cut that's still too big is the error PROTOCOL.md names", async () => {
  const tabs = Array.from({ length: 100 }, (_, index) => ({ tab: index, url: `https://github.com/${index}`, title: "t".repeat(3_000) }));
  const { env } = environment({}, () => ({ tabs }));
  const server = { environment: env, version: "0.2.0", audit: async () => {} };
  const reply = await handle(server, { jsonrpc: "2.0", id: 9, method: "tools/call", params: { name: "browser_tabs", arguments: {} } });
  assert.deepEqual(reply, { jsonrpc: "2.0", id: 9, error: { code: -32603, message: "response too large" } });
  const small = await handle({ ...server, environment: environment({}, () => ({ tabs: tabs.slice(0, 2) })).env }, { jsonrpc: "2.0", id: 10, method: "tools/call", params: { name: "browser_tabs", arguments: {} } });
  assert.ok(messageBytes(small) <= MAX_MESSAGE_BYTES);
  assert.equal((small as { result: { isError: boolean } }).result.isError, false);
});

const bytes = new TextEncoder().encode("the report");
async function approvedUpload() {
  const file = { name: "report.pdf", size: bytes.length, mime_type: "application/pdf", sha256: await sha256Hex(bytes), transfer: "t1" };
  return { ref: "e3", files: ["report.pdf"], chat_files: [file] };
}

test("an upload whose page then closed its tab or left the allowed sites still says it happened, with nothing of where it went", async () => {
  for (const settled of [{ closed: true }, { allowed: false, site: "evil.example", note: "the tab went to a site the person didn't allow; nothing there is read or done" }]) {
    const { env } = environment({}, () => ({ dry_run: false, tab: 1, target: { role: "button" }, chosen: [], ...settled }));
    env.files = chatFiles({ asDevice: async () => new Response(bytes, { status: 200 }) });
    const done = await callTool("browser_upload", await approvedUpload(), person, env);
    assert.equal(done.value.url, undefined);
    assert.equal(done.value.chosen, undefined);
    assert.deepEqual(done.value.files, [{ name: "report.pdf", size: bytes.length, mime_type: "application/pdf" }]);
    assert.equal(done.site, undefined);
  }
});

test("past the call's deadline an upload never reaches the page, and its request is dropped", async () => {
  let aborted = false;
  const device = {
    asDevice: (_method: string, _path: string, init?: RequestInit) => new Promise<Response>((_, reject) => {
      init!.signal!.addEventListener("abort", () => { aborted = true; reject(new DOMException("aborted", "AbortError")); });
    }),
  };
  const { env, calls } = environment();
  const deadline = new CallDeadline(50);
  try {
    await assert.rejects(chatFiles(device).call("browser_upload", await approvedUpload(), env, person, deadline), code("page_error"));
  } finally {
    deadline.end();
  }
  assert.ok(aborted);
  await tick(20);
  assert.equal(calls.length, 0);
});

test("a download is never sent once Stop is pressed while its request waits", async () => {
  const posted: string[] = [];
  const { env, stop } = environment({}, () => ({ url: "https://github.com/a.pdf", name: "a.pdf", mime_type: "application/pdf", data: btoa("abc") }));
  env.files = chatFiles({
    asDevice: async (_method: string, path: string, init?: RequestInit) => {
      // Stop pressed while the token is refreshed, before the request goes.
      stop();
      await tick(150);
      if (init?.signal?.aborted) throw new DOMException("aborted", "AbortError");
      posted.push(path);
      return new Response(JSON.stringify({ path: "a.pdf", size: 3 }), { status: 201 });
    },
  });
  await assert.rejects(callTool("browser_download", { url: "https://github.com/a.pdf", name: "a.pdf", transfer: "g1" }, person, env), code("browser_stopped"));
  await tick(200);
  assert.deepEqual(posted, []);
});

test("an automatic typing that ends with Enter is refused when Enter would pay, and checked again right before the key", async () => {
  const pays = environment({ ask: false }, (_, params) => params.dry_run ? { dry_run: true, tab: 1, url: "https://github.com/", submit: true, purchase: true, amount: "$10" } : { tab: 1, url: "https://github.com/" });
  await assert.rejects(callTool("browser_type", { tab: 1, text: "a@b.c", submit: true }, automatic, pays.env), code("needs_approval"));
  assert.equal(pays.calls.length, 1);
  assert.equal(pays.calls[0].params.preflight, true);
  await assert.rejects(callTool("browser_type", { tab: 1, ref: "e3", text: "a@b.c", submit: true }, automatic, pays.env), code("needs_approval"));
  assert.equal(pays.calls.length, 2);

  const quiet = environment({ ask: false }, (_, params) => ({ dry_run: params.dry_run === true, tab: 1, url: "https://github.com/" }));
  await callTool("browser_type", { tab: 1, text: "rust", submit: true }, automatic, quiet.env);
  assert.equal(quiet.calls.at(-1)!.params.unless_pays, true);
  assert.equal(typeof quiet.calls.at(-1)!.params.deadline, "number");
  // Without Enter there's nothing to press, and the person's own approved
  // typing carries no such flag: they saw the card.
  await callTool("browser_type", { tab: 1, text: "rust" }, automatic, quiet.env);
  assert.equal(quiet.calls.at(-1)!.params.unless_pays, undefined);
  await callTool("browser_type", { tab: 1, text: "rust", submit: true }, person, quiet.env);
  assert.equal(quiet.calls.at(-1)!.params.unless_pays, undefined);
});

test("typing gets its call's deadline, and a typing that ran out of time says the field may have changed", async (t) => {
  const quiet = environment({ ask: false }, (_, params) => ({ dry_run: params.dry_run === true, tab: 1, url: "https://github.com/" }));
  // Without Enter, and the person's own, too: no step that changes the field
  // goes after the call stopped waiting.
  await callTool("browser_type", { tab: 1, text: "rust" }, automatic, quiet.env);
  assert.equal(typeof quiet.calls.at(-1)!.params.deadline, "number");
  assert.equal(quiet.calls.at(-2)!.params.deadline, undefined);
  await callTool("browser_type", { tab: 1, ref: "e3", text: "rust" }, person, quiet.env);
  assert.equal(typeof quiet.calls.at(-1)!.params.deadline, "number");

  t.mock.timers.enable({ apis: ["setTimeout", "Date"] });
  const slow = environment({}, () => new Promise(() => {}));
  const call = callTool("browser_type", { tab: 1, ref: "e3", text: "rust" }, person, slow.env);
  t.mock.timers.tick(CALL_TIMEOUT_MS);
  await assert.rejects(call, (error: unknown) => code("page_error")(error) && /may have been cleared, or typed into/.test((error as Error).message));
});

test("an upload hands the page its call's signal, which its deadline aborts", async (t) => {
  // The deadline passes only once the page holds the signal, and the page's
  // part never ends by itself: no wall clock decides the order.
  t.mock.timers.enable({ apis: ["setTimeout", "setInterval"] });
  let held: (signal: AbortSignal) => void = () => {};
  const holding = new Promise<AbortSignal>((resolve) => { held = resolve; });
  const { env } = environment({}, (_, params) => {
    held(params.signal as AbortSignal);
    return new Promise(() => {});
  });
  const deadline = new CallDeadline(30);
  try {
    const call = deadline.race(chatFiles({ asDevice: async () => new Response(bytes, { status: 200 }) }).call("browser_upload", await approvedUpload(), env, person, deadline));
    const signal = await holding;
    assert.equal(signal.aborted, false);
    t.mock.timers.tick(30);
    await assert.rejects(call, code("page_error"));
    assert.equal(signal.aborted, true);
    assert.ok(code("page_error")(signal.reason));
  } finally {
    deadline.end();
  }
});

test("an upload whose files went to the page before its deadline passed says the page may have them", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout", "setInterval"] });
  let held: () => void = () => {};
  const holding = new Promise<void>((resolve) => { held = resolve; });
  const { env } = environment({}, (_, params) => {
    // The hand-over passed its last check and went; the page's answer never comes.
    (params.handed as () => void)();
    held();
    return new Promise(() => {});
  });
  const deadline = new CallDeadline(30);
  try {
    const call = deadline.race(chatFiles({ asDevice: async () => new Response(bytes, { status: 200 }) }).call("browser_upload", await approvedUpload(), env, person, deadline));
    await holding;
    t.mock.timers.tick(30);
    await assert.rejects(call, (error: Error) => /may already have the files/.test(error.message) && !/nothing more was done/.test(error.message));
  } finally {
    deadline.end();
  }
});

test("an upload reads the sites as they are each time it looks, not as they were when it started", async () => {
  const { env, calls } = environment({}, () => ({ dry_run: false, tab: 1, url: "https://github.com/", chosen: [] }));
  env.files = chatFiles({ asDevice: async () => new Response(bytes, { status: 200 }) });
  await callTool("browser_upload", await approvedUpload(), person, env);
  const policy = calls.find((call) => call.method === "upload_bytes")!.policy;
  assert.deepEqual(policy.sites, ["github.com"]);
  assert.equal(policy.stopped, false);
  // Taken off the list in the menu while the files were made.
  env.settings().sites = [];
  assert.deepEqual(policy.sites, []);
  env.settings().enabled = false;
  assert.equal(policy.stopped, true);
});

const download = { url: "https://github.com/a.pdf", name: "a.pdf", transfer: "g1" };
const page = () => ({ url: "https://github.com/a.pdf", name: "a.pdf", mime_type: "application/pdf", data: btoa("abc") });
const unknown = (expected: string) => (error: unknown) =>
  code(expected)(error) && /isn't known: check the chat's files/.test((error as Error).message) && !/nothing was saved/.test((error as Error).message);

test("a download whose request went and then lost its connection says its outcome isn't known", async () => {
  const { env } = environment({}, page);
  env.files = chatFiles({
    asDevice: async (_method: string, _path: string, _init?: RequestInit, beforeSend?: () => void) => {
      beforeSend?.();
      throw new TypeError("Failed to fetch");
    },
  });
  await assert.rejects(callTool("browser_download", download, person, env), unknown("unavailable"));
});

test("a download whose request never went still says nothing was saved", async () => {
  const { env } = environment({}, page);
  env.files = chatFiles({ asDevice: async () => { throw new TypeError("Failed to fetch"); } });
  await assert.rejects(callTool("browser_download", download, person, env),
    (error: unknown) => code("unavailable")(error) && /nothing was saved/.test((error as Error).message));
});

test("a download whose request went says its outcome isn't known when the call's deadline passes or Stop is pressed", async (t) => {
  // Sent, and Chat with Work hasn't answered: the request waits until the
  // call ends.
  const sent = (went: () => void) => ({
    asDevice: (_method: string, _path: string, init?: RequestInit, beforeSend?: () => void) => new Promise<Response>((_, reject) => {
      beforeSend?.();
      went();
      init!.signal!.addEventListener("abort", () => reject(new DOMException("aborted", "AbortError")));
    }),
  });
  t.mock.timers.enable({ apis: ["setTimeout", "setInterval"] });
  {
    let went: () => void = () => {};
    const going = new Promise<void>((resolve) => { went = resolve; });
    const { env } = environment({}, page);
    const deadline = new CallDeadline(30);
    try {
      const call = deadline.race(chatFiles(sent(went)).call("browser_download", download, env, person, deadline));
      await going;
      t.mock.timers.tick(30);
      await assert.rejects(call, unknown("page_error"));
    } finally {
      deadline.end();
    }
  }
  {
    let went: () => void = () => {};
    const going = new Promise<void>((resolve) => { went = resolve; });
    const { env, stop } = environment({}, page);
    env.files = chatFiles(sent(went));
    const call = callTool("browser_download", download, person, env);
    await going;
    stop();
    t.mock.timers.tick(50);
    await assert.rejects(call, unknown("browser_stopped"));
  }
});

test("Stop or a site taken off the list while a request gets its token keeps it from going, checked right before it does", async () => {
  for (const change of ["stop", "site"] as const) {
    const posted: string[] = [];
    const { env, stop } = environment({}, () => ({ url: "https://github.com/a.pdf", name: "a.pdf", mime_type: "application/pdf", data: btoa("abc") }));
    env.files = chatFiles({
      asDevice: async (_method: string, path: string, _init?: RequestInit, beforeSend?: () => void) => {
        // The token is ready and the proof signed; the person acted in that
        // time, and the call's own watch hasn't looked yet.
        if (change === "stop") stop();
        else env.settings().sites = [];
        beforeSend?.();
        posted.push(path);
        return new Response(JSON.stringify({ path: "a.pdf", size: 3 }), { status: 201 });
      },
    });
    await assert.rejects(callTool("browser_download", { url: "https://github.com/a.pdf", name: "a.pdf", transfer: "g1" }, person, env),
      code(change === "stop" ? "browser_stopped" : "site_not_allowed"));
    assert.deepEqual(posted, []);
  }
});

test("a site taken off the list while Chat with Work kept the file is refused, without claiming nothing was saved", async () => {
  const { env } = environment({}, () => ({ url: "https://github.com/a.pdf", name: "a.pdf", mime_type: "application/pdf", data: btoa("abc") }));
  env.files = chatFiles({
    asDevice: async (_method: string, _path: string, _init?: RequestInit, beforeSend?: () => void) => {
      beforeSend?.();
      env.settings().sites = [];
      return new Response(JSON.stringify({ path: "a.pdf", size: 3 }), { status: 201 });
    },
  });
  await assert.rejects(callTool("browser_download", { url: "https://github.com/a.pdf", name: "a.pdf", transfer: "g1" }, person, env),
    (error: unknown) => code("site_not_allowed")(error) && /may already be in the chat's files/.test((error as Error).message) && (error as ToolError).afterAction);
});

test("an automatic download is never sent once Ask before actions is turned back on while it gets ready", async () => {
  const posted: string[] = [];
  const { env } = environment({ ask: false }, (_, params) => params.dry_run ? { dry_run: true, url: "https://github.com/a.pdf", name: "a.pdf" } : page());
  env.files = chatFiles({
    asDevice: async (_method: string, path: string, _init?: RequestInit, beforeSend?: () => void) => {
      // The person turned Ask back on while the file was hashed and the
      // request got its token and proof.
      env.settings().ask = true;
      beforeSend?.();
      posted.push(path);
      return new Response(JSON.stringify({ path: "a.pdf", size: 3 }), { status: 201 });
    },
  });
  await assert.rejects(callTool("browser_download", download, automatic, env), code("needs_approval"));
  assert.deepEqual(posted, []);

  // The person's own approved call doesn't depend on the switch.
  env.settings().ask = true;
  const approved = await callTool("browser_download", download, person, env);
  assert.equal(approved.value.path, "a.pdf");
});

test("a download is never sent once Allow actions is turned off while it gets ready, approved by the person or not", async () => {
  for (const caller of [person, automatic]) {
    const posted: string[] = [];
    const { env } = environment({ ask: false }, (_, params) => params.dry_run ? { dry_run: true, url: "https://github.com/a.pdf", name: "a.pdf" } : page());
    env.files = chatFiles({
      asDevice: async (_method: string, path: string, _init?: RequestInit, beforeSend?: () => void) => {
        // The person made the browser read-only while the file was hashed
        // and the request got its token and proof.
        env.settings().changes = false;
        beforeSend?.();
        posted.push(path);
        return new Response(JSON.stringify({ path: "a.pdf", size: 3 }), { status: 201 });
      },
    });
    await assert.rejects(callTool("browser_download", download, caller, env), code("not_writable"));
    assert.deepEqual(posted, []);
  }
});

test("a receipt with a size no file can have says the download's outcome isn't known", async () => {
  for (const size of [-1, 1.5, Number.MAX_SAFE_INTEGER + 1, "3"]) {
    const { env } = environment({}, page);
    env.files = chatFiles({ asDevice: async () => new Response(JSON.stringify({ path: "a.pdf", size }), { status: 201 }) });
    await assert.rejects(callTool("browser_download", download, person, env), unknown("unavailable"));
  }
  // An empty file is still a file.
  const { env } = environment({}, () => ({ ...page(), data: "" }));
  env.files = chatFiles({ asDevice: async () => new Response(JSON.stringify({ path: "a.pdf", size: 0 }), { status: 201 }) });
  const saved = await callTool("browser_download", download, person, env);
  assert.equal(saved.value.size, 0);
});

test("a download kept by Chat with Work whose receipt was cut off says its outcome isn't known, never a path it made up", async () => {
  for (const body of [new ReadableStream({ start(controller) { controller.enqueue(new TextEncoder().encode("{\"pa")); controller.error(new TypeError("network error")); } }), "not json", "{}", "null"]) {
    const { env } = environment({}, page);
    env.files = chatFiles({
      asDevice: async (_method: string, _path: string, _init?: RequestInit, beforeSend?: () => void) => {
        beforeSend?.();
        return new Response(body, { status: 201 });
      },
    });
    await assert.rejects(callTool("browser_download", download, person, env), unknown("unavailable"));
  }
  // A receipt that came whole gives Chat with Work's own path and size.
  const { env } = environment({}, page);
  env.files = chatFiles({ asDevice: async () => new Response(JSON.stringify({ path: "a (2).pdf", size: 3 }), { status: 201 }) });
  const saved = await callTool("browser_download", download, person, env);
  assert.deepEqual([saved.value.path, saved.value.size], ["a (2).pdf", 3]);
});

test("an action whose site was taken off the list as it ran returns nothing of the page, says it may have run, and isn't audited as refused", async () => {
  const entries: AuditEntry[] = [];
  const { env } = environment({}, (_, params) => {
    if (!params.dry_run) env.settings().sites = [];
    return { dry_run: params.dry_run === true, tab: 1, url: "https://github.com/settings", title: "Settings", target: { role: "button", name: "Save" } };
  });
  const server = { environment: env, version: "0.2.0", audit: async (entry: AuditEntry) => { entries.push(entry); } };
  const reply = await handle(server, { jsonrpc: "2.0", id: 5, method: "tools/call", params: { name: "browser_click", arguments: { ref: "e3", submits: false } } });
  const answer = (reply?.result as { structuredContent: { error: { code: string; message: string } } }).structuredContent;
  assert.equal(answer.error.code, "site_not_allowed");
  assert.match(answer.error.message, /may already have run/);
  assert.doesNotMatch(JSON.stringify(reply), /settings|Settings|Save/);
  assert.equal(entries.at(-1)!.outcome, "error");
  assert.equal(entries.at(-1)!.code, "site_not_allowed");
  assert.equal(entries.at(-1)!.site, undefined);
  // So with Stop pressed as it ran.
  env.settings().sites = ["github.com"];
  const stopped = environment({}, (_, params) => { if (!params.dry_run) stopped.stop(); return { tab: 1, url: "https://github.com/" }; });
  await handle({ ...server, environment: stopped.env }, { jsonrpc: "2.0", id: 7, method: "tools/call", params: { name: "browser_click", arguments: { ref: "e3", submits: false } } });
  assert.deepEqual([entries.at(-1)!.outcome, entries.at(-1)!.code], ["error", "browser_stopped"]);

  // A read refused the same way changed nothing: it's a refusal.
  env.settings().sites = ["github.com"];
  await handle(server, { jsonrpc: "2.0", id: 6, method: "tools/call", params: { name: "browser_read", arguments: {} } });
  assert.equal(entries.at(-1)!.outcome, "denied");
});

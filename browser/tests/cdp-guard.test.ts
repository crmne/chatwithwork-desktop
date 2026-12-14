// The debugger's guard (cdp.ts's SendOptions.guard): asked right before a
// command goes, after every wait on the way (the attachment, a retry once
// another extension's frame is out), so a call's deadline, Stop, or a page
// that changed during the wait refuses the command, which never reaches the
// page. Run against a stand-in for Chrome's debugger.

import assert from "node:assert/strict";
import { test } from "node:test";
import { ToolError } from "../src/errors.js";

interface Sent { tabId: number; method: string }
const sent: Sent[] = [];
let attachGate: Promise<void> = Promise.resolve();
// What the next command answers: a value, or an error to throw.
let answers: (() => unknown)[] = [];
let framesRemoved: () => Promise<number> = async () => 1;

const listener = () => ({ addListener: () => {} });
(globalThis as unknown as { chrome: unknown }).chrome = {
  runtime: { id: "ours" },
  tabs: { onRemoved: listener(), onCreated: listener(), get: async (tabId: number) => ({ id: tabId, groupId: 1 }), query: async () => [] },
  tabGroups: { query: async () => [] },
  downloads: { onCreated: listener() },
  scripting: { executeScript: async () => [{ result: await framesRemoved() }] },
  dom: {},
  debugger: {
    attach: async () => { await attachGate; },
    detach: async () => {},
    getTargets: async () => [],
    onEvent: listener(),
    onDetach: listener(),
    sendCommand: async (target: { tabId: number }, method: string) => {
      // The attachment's own commands aren't the ones under test.
      if (method === "Page.enable" || method === "Emulation.setFocusEmulationEnabled") return {};
      sent.push({ tabId: target.tabId, method });
      const next = answers.shift();
      return next ? next() : {};
    },
  },
};

const { send, refusedBeforeSending, detach } = await import("../src/cdp.js");

function reset(): void {
  sent.length = 0;
  answers = [];
  attachGate = Promise.resolve();
  framesRemoved = async () => 1;
}

const deadlinePassed = () => new ToolError("page_error", "the browser didn't finish in time; nothing more was done");

test("a guard that fails while the debugger attaches keeps the command from the page", async () => {
  reset();
  let open!: () => void;
  attachGate = new Promise((resolve) => { open = resolve; });
  let passed = false;
  const going = send(11, "Runtime.callFunctionOn", {}, { guard: () => { if (passed) throw deadlinePassed(); } });
  // The call's time runs out while Chrome attaches.
  passed = true;
  open();
  await assert.rejects(going, (error: unknown) => error instanceof ToolError && error.code === "page_error" && refusedBeforeSending(error));
  assert.deepEqual(sent, []);
  await detach(11);
});

test("a guard is asked again before the command is retried, once another extension's frame is out", async () => {
  reset();
  await send(12, "Runtime.evaluate");
  sent.length = 0;
  let stopped = false;
  answers = [() => { throw new Error("Cannot access a chrome-extension:// URL of different extension"); }];
  // The person stops the call while the frame is taken out.
  framesRemoved = async () => { stopped = true; return 1; };
  const going = send(12, "Runtime.callFunctionOn", {}, { guard: () => { if (stopped) throw new ToolError("browser_stopped", "stopped"); } });
  await assert.rejects(going, (error: unknown) => error instanceof ToolError && error.code === "browser_stopped" && refusedBeforeSending(error));
  // The first try went and was refused by Chrome; the retry never went.
  assert.deepEqual(sent.map((s) => s.method), ["Runtime.callFunctionOn"]);
  await detach(12);
});

test("an asynchronous guard runs after the waits, and the command goes right after it passes", async () => {
  reset();
  const order: string[] = [];
  let open!: () => void;
  attachGate = new Promise((resolve) => { open = resolve; });
  const going = send(13, "Input.dispatchKeyEvent", { type: "keyDown" }, {
    guard: async () => {
      order.push("guard");
      await Promise.resolve();
      order.push("judged");
    },
  });
  order.push("waiting");
  open();
  await going;
  assert.deepEqual(order, ["waiting", "guard", "judged"]);
  assert.deepEqual(sent.map((s) => s.method), ["Input.dispatchKeyEvent"]);
  await detach(13);
});

test("what a command sent is recorded as it goes, never for one its guard refused", async () => {
  reset();
  const order: string[] = [];
  let open!: () => void;
  attachGate = new Promise((resolve) => { open = resolve; });
  // A release that waits for the debugger while the operation is cancelled:
  // its guard refuses it, and nothing says it went.
  let cancelled = false;
  const refused = send(15, "Input.dispatchMouseEvent", { type: "mouseReleased" }, {
    guard: () => { if (cancelled) throw new ToolError("browser_stopped", "stopped"); },
    onSent: () => order.push("refused one went"),
  });
  cancelled = true;
  open();
  await assert.rejects(refused, (error: unknown) => refusedBeforeSending(error));
  assert.equal(order.length, 0);
  assert.deepEqual(sent, []);
  // One that goes is recorded once its guard passed, before the page answers.
  answers = [() => { order.push("page got it"); return {}; }];
  await send(15, "Input.dispatchMouseEvent", { type: "mouseReleased" }, {
    guard: () => { order.push("guard"); },
    onSent: () => order.push("went"),
  });
  assert.deepEqual(order, ["guard", "went", "page got it"]);
  await detach(15);
});

test("a release still goes to a tab that just stopped answering", async () => {
  reset();
  answers = [() => { throw new ToolError("timeout", "the page didn't answer in time"); }];
  await assert.rejects(send(16, "Input.dispatchMouseEvent", { type: "mousePressed" }), (error: unknown) => error instanceof ToolError && error.code === "timeout");
  // Anything else fails at once now; a release doesn't.
  await assert.rejects(send(16, "Runtime.evaluate"), (error: unknown) => error instanceof ToolError && error.code === "timeout");
  await send(16, "Input.dispatchMouseEvent", { type: "mouseReleased" }, { cleanup: true, existingOnly: true, evenIfStalled: true });
  assert.deepEqual(sent.map((s) => s.method), ["Input.dispatchMouseEvent", "Input.dispatchMouseEvent"]);
  await detach(16);
});

test("an error from the page after the command went isn't a refusal", async () => {
  reset();
  answers = [() => { throw new Error("Node not found"); }];
  await assert.rejects(send(14, "DOM.resolveNode", {}, { guard: () => {} }), (error: unknown) => error instanceof ToolError && !refusedBeforeSending(error));
  assert.equal(sent.length, 1);
  await detach(14);
});

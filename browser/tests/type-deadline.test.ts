// Typing (changes.ts's fillField) against a stand-in for Chrome's debugger,
// with its call's deadline: a step that would change the field never goes
// once the caller stopped waiting, a Delete that went is always released,
// and the refusal says what the field was left with.

import assert from "node:assert/strict";
import { after, test } from "node:test";

const TAB = 41;
const sent: { method: string; params: Record<string, unknown> }[] = [];
// How long the page takes to answer each method, in ms.
let slow: Record<string, number> = {};
// Whether a key's press times out after it reached the page.
let timesOut = false;

const listener = () => ({ addListener: () => {} });
(globalThis as unknown as { chrome: unknown }).chrome = {
  runtime: { id: "ours", onConnect: listener() },
  tabs: { onRemoved: listener(), onCreated: listener(), onUpdated: listener() },
  tabGroups: { onUpdated: listener(), query: async () => [] },
  downloads: { onCreated: listener() },
  debugger: {
    attach: async () => {},
    detach: async () => {},
    getTargets: async () => [],
    onEvent: listener(),
    onDetach: listener(),
    sendCommand: async (_target: { tabId: number }, method: string, params: Record<string, unknown> = {}) => {
      if (method === "Page.enable" || method === "Emulation.setFocusEmulationEnabled") return {};
      const name = method === "Input.dispatchKeyEvent" ? `${method}.${params.type}` : method;
      sent.push({ method: name, params });
      if (slow[name]) await new Promise((done) => setTimeout(done, slow[name]));
      if (timesOut && name === "Input.dispatchKeyEvent.keyDown") throw new ToolError("timeout", "the page didn't answer Input.dispatchKeyEvent in time");
      if (method === "Page.getFrameTree") return { frameTree: { frame: { id: "F", loaderId: "L" } } };
      if (method === "Page.createIsolatedWorld") return { executionContextId: 7 };
      if (method === "DOM.resolveNode") return { object: { objectId: "o" } };
      return { result: { value: null } };
    },
  },
};

const { fillField } = await import("../src/changes.js");
const { ToolError } = await import("../src/errors.js");
const { detachAll } = await import("../src/cdp.js");

after(() => detachAll());

const editor = { tabId: TAB, backendNodeId: 5, facts: { tag: "div", attrs: {}, role: "textbox", name: "Note" } };
const input = { ...editor, facts: { tag: "input", attrs: {}, role: "textbox", name: "Search" } };
const changes = () => sent.map((s) => s.method).filter((m) => m.startsWith("Input."));
const late = (pattern: RegExp) => (error: unknown) => error instanceof ToolError && error.code === "page_error" && pattern.test(error.message);

test("in time, typing clears and types", async () => {
  sent.length = 0;
  slow = {};
  await fillField(editor, "hello", true, Date.now() + 1_000);
  assert.deepEqual(changes(), ["Input.dispatchKeyEvent.keyDown", "Input.dispatchKeyEvent.keyUp", "Input.insertText"]);
});

test("a field whose selection took past the deadline is left as it was", async () => {
  sent.length = 0;
  slow = { "Runtime.callFunctionOn": 40 };
  await assert.rejects(fillField(editor, "hello", true, Date.now() + 20), late(/nothing was typed and the field wasn't changed/));
  assert.deepEqual(changes(), []);
  sent.length = 0;
  await assert.rejects(fillField(input, "hello", true, Date.now() + 20), late(/the field wasn't changed/));
  assert.deepEqual(changes(), []);
});

test("a Delete that went past the deadline is released, and the text isn't typed into the cleared field", async () => {
  sent.length = 0;
  slow = { "Input.dispatchKeyEvent.keyDown": 40 };
  await assert.rejects(fillField(editor, "hello", true, Date.now() + 20), late(/may now be empty/));
  assert.deepEqual(changes(), ["Input.dispatchKeyEvent.keyDown", "Input.dispatchKeyEvent.keyUp"]);
});

test("a key refused as it goes is never pressed, and one whose answer timed out is still released", async () => {
  const { keystroke } = await import("../src/changes.js");
  const enter = { key: "Enter", code: "Enter", windowsVirtualKeyCode: 13 };
  sent.length = 0;
  slow = {};
  await assert.rejects(keystroke(TAB, enter, { text: "\r" }, () => { throw new ToolError("page_error", "late"); }), late(/late/));
  assert.deepEqual(changes(), []);
  timesOut = true;
  try {
    await assert.rejects(keystroke(TAB, enter, { text: "\r" }), (error: unknown) => error instanceof ToolError && error.code === "timeout");
  } finally {
    timesOut = false;
  }
  await new Promise((done) => setTimeout(done, 20));
  assert.deepEqual(changes(), ["Input.dispatchKeyEvent.keyDown", "Input.dispatchKeyEvent.keyUp"]);
});

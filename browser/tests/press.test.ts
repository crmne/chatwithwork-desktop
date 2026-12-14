// A press by the click tool's guarded path (changes.ts's pressAt), run
// against a stand-in for Chrome's debugger: a press that may have reached
// the page is released, and a press refused right before it goes never
// goes.

import assert from "node:assert/strict";
import { test } from "node:test";
import { ToolError } from "../src/errors.js";

const TAB = 21;
const sent: { method: string; params: Record<string, unknown> }[] = [];
// The page's answer to a press: a value, or an error to throw.
let pressed: () => unknown = () => ({});
const removed: ((tabId: number) => void)[] = [];

const listener = () => ({ addListener: () => {} });
(globalThis as unknown as { chrome: unknown }).chrome = {
  runtime: { id: "ours" },
  tabs: {
    onRemoved: { addListener: (fn: (tabId: number) => void) => removed.push(fn) },
    onCreated: listener(), onUpdated: listener(),
    get: async (tabId: number) => ({ id: tabId, groupId: 1, url: "https://shop.example/" }),
    query: async () => [{ id: TAB, groupId: 1, url: "https://shop.example/" }],
  },
  tabGroups: { query: async () => [{ id: 1, title: "Chat with Work" }] },
  downloads: { onCreated: listener() },
  scripting: { executeScript: async () => [{ result: 0 }] },
  dom: {},
  debugger: {
    attach: async () => {},
    detach: async () => {},
    getTargets: async () => [],
    onEvent: listener(),
    onDetach: listener(),
    sendCommand: async (_target: { tabId: number }, method: string, params: Record<string, unknown> = {}) => {
      if (method === "Page.enable" || method === "Emulation.setFocusEmulationEnabled") return {};
      sent.push({ method, params });
      if (method === "Page.getFrameTree") return { frameTree: { frame: { id: "F", loaderId: "L" } } };
      if (method === "Page.createIsolatedWorld") return { executionContextId: 7 };
      if (method === "DOM.resolveNode") return { object: { objectId: "o" } };
      if (method === "Runtime.callFunctionOn") {
        return { result: { value: params.functionDeclaration === POINTER_STATE ? {} : null } };
      }
      if (method === "Input.dispatchMouseEvent" && params.type === "mousePressed") return pressed();
      return { result: { value: null } };
    },
  },
};

const { POINTER_STATE } = await import("../src/pointer.js");
const { pressAt } = await import("../src/changes.js");
const { detach } = await import("../src/cdp.js");

const policy = () => ({ sites: ["shop.example"], all_sites: false, blocked_sites: [], stopped: false, changes: true });
const t = { tabId: TAB, backendNodeId: 5, facts: { tag: "button", attrs: {}, role: "button", name: "Choose file" } };
const mouse = () => sent.filter((s) => s.method === "Input.dispatchMouseEvent").map((s) => s.params.type);

async function settled(): Promise<void> {
  await new Promise((resolve) => setTimeout(resolve, 20));
}

// A test that failed midway leaves nothing behind for the next.
async function forget(): Promise<void> {
  await detach(TAB);
  for (const fn of removed) fn(TAB);
}

test("a press that timed out after it may have reached the page is still released", async () => {
  await forget();
  sent.length = 0;
  pressed = () => { throw new ToolError("timeout", "the page didn't answer Input.dispatchMouseEvent in time"); };
  await assert.rejects(pressAt(t, policy(), 5, { x: 10, y: 10 }), (error: unknown) => error instanceof ToolError && error.code === "timeout");
  await settled();
  // The tab now counts as not answering; the release goes all the same.
  assert.deepEqual(mouse(), ["mouseMoved", "mousePressed", "mouseReleased"]);
  await forget();
});

test("a press its last check refuses never goes, and nothing is released", async () => {
  await forget();
  sent.length = 0;
  pressed = () => ({});
  await assert.rejects(
    pressAt(t, policy(), 5, { x: 10, y: 10 }, 1, undefined, () => { throw new ToolError("browser_stopped", "stopped"); }),
    (error: unknown) => error instanceof ToolError && error.code === "browser_stopped",
  );
  await settled();
  assert.deepEqual(mouse(), ["mouseMoved"]);
  await forget();
});

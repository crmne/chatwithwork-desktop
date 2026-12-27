// Bound keys (changes.ts's bindKey) against a stand-in for Chrome's
// debugger: a binding judges the first such key to reach the page, so a
// second call in the same tab waits to bind its key until the first is done,
// and its key is never the one the first binding judged.

import assert from "node:assert/strict";
import { after, test } from "node:test";

const TAB = 31;
const installs: string[] = [];
let armed: unknown = true;
// Whether reading a binding's outcome fails, as a tab that stalled makes it.
let resultFails = false;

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
      if (method === "Page.getFrameTree") return { frameTree: { frame: { id: "F", loaderId: "L" } } };
      if (method === "Page.createIsolatedWorld") return { executionContextId: 7 };
      if (method === "DOM.resolveNode") return { object: { objectId: "o" } };
      if (method === "Runtime.callFunctionOn") {
        installs.push(String((params.arguments as { value: unknown }[])[0].value));
        return { result: { value: null } };
      }
      if (method === "Runtime.evaluate" && String(params.expression).includes(".arm()")) return { result: { value: armed } };
      if (method === "Runtime.evaluate" && resultFails && String(params.expression).includes(".result()")) return { exceptionDetails: { text: "stalled" } };
      return { result: { value: null } };
    },
  },
};

const { bindKey, KEY_UNREAD } = await import("../src/changes.js");
const { ToolError } = await import("../src/errors.js");
const { detachAll } = await import("../src/cdp.js");

after(() => detachAll());

test("a second bound key in a tab waits until the first binding is done", async () => {
  installs.length = 0;
  const first = await bindKey(TAB, 5, "Enter", "moved");
  let secondBound = false;
  const second = bindKey(TAB, 5, "Enter", "moved").then((binding) => { secondBound = true; return binding; });
  await new Promise((done) => setTimeout(done, 50));
  assert.equal(secondBound, false);
  assert.equal(installs.length, 1);
  await first.stop();
  const binding = await second;
  assert.equal(installs.length, 2);
  assert.notEqual(installs[0], installs[1]);
  await binding.stop();
  // Another tab never waits.
  await (await bindKey(TAB + 1, 5, " ", "moved")).stop();
});

test("a binding that expired before the key went refuses the key", async () => {
  const binding = await bindKey(TAB, 5, "Enter", "moved");
  try {
    armed = null;
    await assert.rejects(binding.arm(), (error: unknown) => error instanceof ToolError && /took too long/.test(error.message));
    armed = true;
    await binding.arm();
  } finally {
    armed = true;
    await binding.stop();
  }
});

test("a binding whose outcome can't be read never says the key went unrefused", async () => {
  const binding = await bindKey(TAB, 5, "Enter", "moved");
  try {
    resultFails = true;
    assert.equal(await binding.held(), KEY_UNREAD);
  } finally {
    resultFails = false;
    await binding.stop();
  }
});

test("a key whose call ran out of time waiting its turn gives the turn up, and the next key never waits on it", async () => {
  installs.length = 0;
  const first = await bindKey(TAB, 5, "Enter", "moved");
  const late = bindKey(TAB, 5, "Enter", "moved", Date.now() + 30);
  let nextBound = false;
  const next = bindKey(TAB, 5, "Enter", "moved").then((binding) => { nextBound = true; return binding; });
  await assert.rejects(late, (error: unknown) => error instanceof ToolError && /time ran out/.test(error.message));
  assert.equal(installs.length, 1);
  assert.equal(nextBound, false);
  await first.stop();
  const binding = await next;
  assert.equal(installs.length, 2);
  await binding.stop();
});

test("a key is refused right before it goes once its call's deadline passed, binding or not", async () => {
  const binding = await bindKey(TAB, 5, "Enter", "moved", Date.now() + 20);
  try {
    await new Promise((done) => setTimeout(done, 30));
    await assert.rejects(binding.arm(), (error: unknown) => error instanceof ToolError && /time ran out/.test(error.message));
  } finally {
    await binding.stop();
  }
});

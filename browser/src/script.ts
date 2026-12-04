// The relay for browser_script (docs/browser-scripts.md): a script the
// person approved on the server drives the Chat with Work tab group with
// real Playwright, in the bundled helper, through these daemon methods.
// They are never model tools.
//
// The helper sees a browser that has only the group's tabs on allowed
// sites. Every command passes the filter below: nothing reaches the
// browser's own settings, other sites' storage or cookies, extensions,
// service workers, the debugger, outgoing requests or file inputs, and
// every press is judged before it's sent, as a click by reference is: one
// that pays ends the script, which asks the person on its own card.
//
// The target emulation (one flattened session per tab, answered from the
// group alone) follows Playwriter's relay, cdp-relay.ts and
// extension/src/background.ts, MIT, Copyright (c) 2026 Tommy D. Rossi,
// https://github.com/remorses/playwriter at 530eebc.

import { allowedTab, blurredWhile, only, type Method, type Params, type Policy } from "./actions.js";
import { allowedChanges, described, PAYMENT_FORM, PAYS, purchaseOf, surfaceFacts, type Target } from "./changes.js";
import { callOn, hold, isHalted, send } from "./cdp.js";
import { CLASSIFY_IN_PAGE, isSensitiveField } from "./classify.js";
import { ToolError } from "./errors.js";
import { addToGroup, groupTabs, ourGroupIds, resolveTab } from "./group.js";
import { siteAllowed } from "./sites.js";

interface FrameTree { frame: { id: string }; childFrames?: FrameTree[] }
interface Command { id: number; method: string; params?: Record<string, any>; sessionId?: string }
interface Run {
  lease: string;
  policy: Policy;
  // The tabs the helper sees, by the session id it knows each by.
  tabs: Map<number, string>;
  // The guard's script on each tab, removed when the run ends.
  guards: Map<number, string>;
  // The guard's world in each tab, to turn it off at the end.
  worlds: Map<number, Set<number>>;
  world: string;
  binding: string;
  autoAttach: boolean;
  // Sessions a script opened itself (context.newCDPSession), each on a tab.
  aliases: Map<string, number>;
  // Input goes out in the order it came: Playwright sends a click's press
  // and release together, and the press waits for its checks.
  inputs: Promise<unknown>;
  ended?: { code: string; message: string; purchase?: object };
  deadline: number;
  timer: ReturnType<typeof setTimeout>;
  commands: number;
  // Whether the helper was ever told about a tab it hasn't seen yet.
  opened: Set<number>;
}

const MAX_COMMANDS = 50_000;
const MAX_TIMEOUT_MS = 125_000;
let running: Run | undefined;
let emit: (event: unknown) => void = () => {};
export function scriptEvents(callback: (event: unknown) => void): void { emit = callback; }

const sessionOf = (tabId: number) => `cww-script-tab-${tabId}`;
// Chrome's own target ids, which Playwright needs (a page's main frame id
// is its target id).
const targetIds = new Map<number, string>();
const targetIdOf = (tabId: number) => targetIds.get(tabId) ?? `cww-tab-${tabId}`;
const tabOfTarget = (targetId: unknown) => [...targetIds].find(([, id]) => id === targetId)?.[0] ?? NaN;
async function learnTarget(tabId: number): Promise<void> {
  const { targetInfo } = await send<{ targetInfo: { targetId: string } }>(tabId, "Target.getTargetInfo");
  targetIds.set(tabId, targetInfo.targetId);
}

function message(run: Run, method: string, params: object): void {
  emit({ event: "engine", lease: run.lease, message: { method, params } });
}

function allowed(run: Run, url: string): boolean {
  return url === "about:blank" || siteAllowed(url, run.policy.sites, run.policy.all_sites, run.policy.blocked_sites);
}

async function targetInfo(tabId: number): Promise<object> {
  const tab = await chrome.tabs.get(tabId);
  return {
    targetId: targetIdOf(tabId), type: "page", title: tab.title ?? "", url: tab.url ?? tab.pendingUrl ?? "",
    attached: true, canAccessOpener: false, browserContextId: "cww-group",
    ...(tab.openerTabId !== undefined && running?.tabs.has(tab.openerTabId) ? { openerId: targetIdOf(tab.openerTabId) } : {}),
  };
}

// The in-page half of the purchase rule, for what a script does without
// input: a click() or requestSubmit() it calls from page code. Untrusted
// events on a control that pays, or a submit of a form that asks for card
// details, are stopped and reported. Trusted input is judged before it's
// sent (`judgePress`); a page's own form.submit() or fetch() can't be seen
// here, which the card's warning says.
function guardSource(binding: string, until: number): string {
  return `(() => {
  if (globalThis.__cwwScriptGuardOn) return;
  globalThis.__cwwScriptGuardOn = true;
  const classify = ${CLASSIFY_IN_PAGE};
  const paymentForm = function () { return (${PAYMENT_FORM}).call(this); };
  const until = ${until};
  const facts = (el) => {
    const attrs = Object.fromEntries(Array.from(el.attributes, (a) => [a.name, a.value]));
    const form = el.form || el.closest("form");
    return { tag: el.localName, attrs, role: attrs.role || (el.localName === "a" && el.hasAttribute("href") ? "link" : el.localName === "button" ? "button" : ""),
      name: attrs["aria-label"] || Array.from(el.labels || [], (l) => l.textContent || "").join(" ") || el.textContent || "",
      text: el.textContent || "", form: form ? { method: form.getAttribute("method") || "get" } : null };
  };
  const stop = (event, el, why) => {
    event.preventDefault(); event.stopImmediatePropagation();
    const detail = { why, name: String(el && (el.getAttribute("aria-label") || el.textContent) || "").replace(/\\s+/g, " ").trim().slice(0, 80) };
    globalThis.__cwwScriptStopped = detail;
    try { globalThis[${JSON.stringify(binding)}](JSON.stringify({ why, name: String(el && (el.getAttribute("aria-label") || el.textContent) || "").replace(/\\s+/g, " ").trim().slice(0, 80) })); } catch {}
  };
  const CONTROL = "button, a, input, [role=button], [role=link], [role=menuitem], summary";
  addEventListener("click", (event) => {
    if (event.isTrusted || Date.now() > until || globalThis.__cwwScriptGuardOff) return;
    const el = event.target instanceof Element ? event.target.closest(CONTROL) || event.target : null;
    if (!el) return;
    const f = facts(el);
    const verdict = classify(f);
    if (verdict.purchase || (verdict.submits && paymentForm.call(el))) stop(event, el, "click");
  }, true);
  addEventListener("submit", (event) => {
    if (Date.now() > until || globalThis.__cwwScriptGuardOff) return;
    const form = event.target;
    const submitter = event.submitter;
    if (event.isTrusted && !submitter) return;
    if ((submitter && classify(facts(submitter)).purchase) || (form instanceof HTMLFormElement && paymentForm.call(form.elements[0] || form))) stop(event, submitter || form, "submit");
  }, true);
})()`;
}

async function guard(run: Run, tabId: number): Promise<void> {
  if (run.guards.has(tabId)) return;
  await send(tabId, "Runtime.addBinding", { name: run.binding, executionContextName: run.world });
  const source = guardSource(run.binding, run.deadline + 5_000);
  const { identifier } = await send<{ identifier: string }>(tabId, "Page.addScriptToEvaluateOnNewDocument", {
    source, worldName: run.world, runImmediately: true,
  });
  run.guards.set(tabId, identifier);
  // The documents already open get it now, in each of their frames.
  const { frameTree } = await send<{ frameTree: FrameTree }>(tabId, "Page.getFrameTree");
  const frames: string[] = [];
  const walk = (tree: FrameTree) => { frames.push(tree.frame.id); for (const child of tree.childFrames ?? []) walk(child); };
  walk(frameTree);
  for (const frameId of frames.slice(0, 50)) {
    const world = await send<{ executionContextId: number }>(tabId, "Page.createIsolatedWorld", { frameId, worldName: run.world }).catch(() => undefined);
    if (!world) continue;
    const set = run.worlds.get(tabId) ?? new Set<number>();
    set.add(world.executionContextId);
    run.worlds.set(tabId, set);
    const done = await send<{ exceptionDetails?: { exception?: { description?: string } } }>(tabId, "Runtime.evaluate", { expression: source, contextId: world.executionContextId }).catch(() => undefined);
    if (done?.exceptionDetails) throw new ToolError("page_error", "the page refused the purchase guard, so the script can't use this tab");
  }
}

async function adopt(run: Run, tabId: number): Promise<void> {
  if (run.tabs.has(tabId)) return;
  const tab = await resolveTab(tabId);
  allowedTab(tab, run.policy);
  hold(tabId, true);
  run.tabs.set(tabId, sessionOf(tabId));
  try { await learnTarget(tabId); await guard(run, tabId); } catch (error) { run.tabs.delete(tabId); hold(tabId, false); throw error; }
  if (run.autoAttach) void announce(run, tabId);
}

// Announced one at a time, in order: the helper takes the first page as
// the tab the call named.
let announcing: Promise<void> = Promise.resolve();
function announce(run: Run, tabId: number): Promise<void> {
  if (run.opened.has(tabId)) return announcing;
  run.opened.add(tabId);
  return announcing = announcing.then(() => targetInfo(tabId)).then((info) => {
    if (running === run && run.tabs.has(tabId)) message(run, "Target.attachedToTarget", { sessionId: sessionOf(tabId), targetInfo: info, waitingForDebugger: false });
  }).catch(() => {});
}

function end(run: Run, code: string, text: string, purchase?: object): void {
  if (run.ended) return;
  run.ended = { code, message: text, ...(purchase ? { purchase } : {}) };
  message(run, "Cww.scriptEnded", { code, message: text });
}

// Whether a press or Enter at what it lands on pays: then the run ends
// before it's sent.
async function stopIfPays(run: Run, tabId: number, backendNodeId: number | undefined): Promise<void> {
  if (backendNodeId === undefined) return;
  // The control the press activates: the node itself, or the closest
  // button, link or labelled control around it.
  const resolved = await send<{ object: { objectId: string } }>(tabId, "DOM.resolveNode", { backendNodeId });
  const { result } = await send<{ result: { objectId?: string } }>(tabId, "Runtime.callFunctionOn", {
    objectId: resolved.object.objectId,
    functionDeclaration: `function () { const el = this.nodeType === 1 ? this : this.parentElement; return el && (el.closest("button, a[href], input, select, summary, label, [role=button], [role=link], [role=menuitem], [role=option], [role=tab], [onclick]") || el); }`,
    returnByValue: false,
  });
  if (!result.objectId) return;
  const { node } = await send<{ node: { backendNodeId: number } }>(tabId, "DOM.describeNode", { objectId: result.objectId });
  const facts = await surfaceFacts(tabId, node.backendNodeId);
  // A payment provider's own frame is where card details go.
  if (["iframe", "frame"].includes(facts.tag) && /stripe|adyen|braintree|paypal|checkout|payment|klarna/i.test(`${facts.attrs.src ?? ""} ${facts.attrs.title ?? ""} ${facts.attrs.name ?? ""}`)) {
    end(run, "needs_approval", PAYS, { target: described(facts) });
    throw new ToolError("needs_approval", PAYS);
  }
  const t: Target = { tabId, backendNodeId: node.backendNodeId, facts };
  const pays = await purchaseOf(tabId, t);
  if (pays.purchase) {
    end(run, "needs_approval", PAYS, { target: described(facts), ...(pays.amount ? { amount: pays.amount } : {}) });
    throw new ToolError("needs_approval", PAYS);
  }
}

async function focusedNode(tabId: number): Promise<number | undefined> {
  const { result } = await send<{ result: { objectId?: string; subtype?: string } }>(tabId, "Runtime.evaluate", {
    expression: `(() => { let el = document.activeElement; while (el && el.shadowRoot && el.shadowRoot.activeElement) el = el.shadowRoot.activeElement; return el; })()`,
    returnByValue: false,
  });
  if (!result.objectId || result.subtype !== "node") return undefined;
  const { node } = await send<{ node: { backendNodeId: number } }>(tabId, "DOM.describeNode", { objectId: result.objectId });
  return node.backendNodeId;
}

async function judgeKeys(run: Run, tabId: number, method: string, params: Record<string, any>): Promise<void> {
  const typing = method === "Input.insertText" || method === "Input.imeSetComposition"
    || (method === "Input.dispatchKeyEvent" && typeof params.text === "string" && params.text !== "" && params.text !== "\r");
  const enter = method === "Input.dispatchKeyEvent" && ["keyDown", "rawKeyDown", "char"].includes(params.type)
    && (params.key === "Enter" || params.code === "Enter" || params.text === "\r" || params.key === " " || params.code === "Space");
  if (!typing && !enter) return;
  const focused = await focusedNode(tabId);
  if (focused === undefined) return;
  const facts = await surfaceFacts(tabId, focused);
  if (typing && (isSensitiveField(facts) || ["iframe", "frame"].includes(facts.tag))) {
    end(run, "sensitive_field", "Chat with Work never types into password, payment or one-time code fields; the person fills those in themselves");
    throw new ToolError("sensitive_field", "Chat with Work never types into password, payment or one-time code fields; the person fills those in themselves");
  }
  if (!enter) return;
  // Enter in a field of a form that asks for card details sends it.
  if (facts.tag === "input" && (params.key === "Enter" || params.code === "Enter" || params.text === "\r")
    && await callOn<boolean>(tabId, focused, PAYMENT_FORM).catch(() => false)) {
    end(run, "needs_approval", PAYS, { target: described(facts) });
    throw new ToolError("needs_approval", PAYS);
  }
  await stopIfPays(run, tabId, focused);
}

// The filter (docs/browser-scripts.md, "What a script can reach").
const DOMAINS = new Set(["Runtime", "DOM", "CSS", "Accessibility", "Overlay", "Log", "Inspector", "LayerTree", "DOMSnapshot", "Animation", "Audits", "Performance", "PerformanceTimeline", "IO", "Console", "Page", "Network", "Emulation", "Input"]);
const REFUSED = new Set([
  "DOM.setFileInputFiles", "Page.setDownloadBehavior", "Page.setBypassCSP", "Page.close", "Page.crash", "Page.setWebLifecycleState",
  "Page.resetNavigationHistory", "Page.setPrerenderingAllowed", "Page.generateTestReport", "Page.setSPCTransactionMode", "Page.setRPHRegistrationMode",
  "Runtime.setMaxCallStackSizeToCapture", "Runtime.terminateExecution",
]);
const NETWORK = new Set(["Network.enable", "Network.disable", "Network.getResponseBody", "Network.getRequestPostData", "Network.setCacheDisabled", "Network.searchInResponseBody", "Network.setAttachDebugStack", "Network.getSecurityIsolationStatus"]);
const EMULATION = new Set(["Emulation.setFocusEmulationEnabled", "Emulation.setEmulatedMedia", "Emulation.setAutoDarkModeOverride"]);
const INPUT = new Set(["Input.dispatchMouseEvent", "Input.dispatchKeyEvent", "Input.insertText", "Input.imeSetComposition", "Input.dispatchTouchEvent"]);

function refused(why: string): never {
  throw new ToolError("operation_refused", why);
}

async function sessionCommand(run: Run, tabId: number, method: string, params: Record<string, any>): Promise<unknown> {
  // Children (frames in other processes, workers) aren't attached: the
  // page's own frames still work through it.
  if (method === "Target.setAutoAttach" || method === "Runtime.runIfWaitingForDebugger" || method === "Target.setDiscoverTargets") return {};
  if (method === "Page.setInterceptFileChooserDialog") {
    if (params.enabled === true) refused("scripts never choose files; use browser_upload, which asks the person");
    return {};
  }
  const domain = method.split(".")[0];
  if (!DOMAINS.has(domain) || REFUSED.has(method)) refused(`${method} isn't available to scripts`);
  if (domain === "Network" && !NETWORK.has(method)) refused(`${method} isn't available to scripts: they read the page's requests, never change them or reach cookies`);
  if (domain === "Emulation" && !EMULATION.has(method)) refused(`${method} isn't available to scripts`);
  if (domain === "Input" && !INPUT.has(method)) refused(`${method} isn't available to scripts`);
  if (method === "Page.navigate" && !allowed(run, String(params.url ?? ""))) {
    refused("that site isn't on the sites the person allowed for Chat with Work on this computer");
  }
  if (method === "Input.dispatchMouseEvent" && params.type === "mousePressed") {
    const hit = await send<{ backendNodeId?: number }>(tabId, "DOM.getNodeForLocation", {
      x: Math.round(params.x), y: Math.round(params.y), includeUserAgentShadowDOM: false, ignorePointerEventsNone: false,
    }).catch(() => ({ backendNodeId: undefined }));
    await stopIfPays(run, tabId, hit.backendNodeId);
  }
  if (method === "Input.dispatchTouchEvent" && params.type === "touchStart") {
    for (const point of (params.touchPoints ?? []).slice(0, 5)) {
      const hit = await send<{ backendNodeId?: number }>(tabId, "DOM.getNodeForLocation", { x: Math.round(point.x), y: Math.round(point.y) }).catch(() => ({ backendNodeId: undefined }));
      await stopIfPays(run, tabId, hit.backendNodeId);
    }
  }
  if (domain === "Input") { await guardStopped(run); await judgeKeys(run, tabId, method, params); }
  if (run.ended) throw new ToolError(run.ended.code, run.ended.message);
  // Screenshots never show what's in password and payment fields.
  if (method === "Page.captureScreenshot") return blurredWhile(tabId, () => send(tabId, method, params));
  return send(tabId, method, params);
}

async function browserCommand(run: Run, method: string, params: Record<string, any>): Promise<unknown> {
  switch (method) {
    case "Browser.getVersion":
      return { protocolVersion: "1.3", product: `Chrome/${navigator.userAgent.match(/(?:Headless)?Chrome\/([\d.]+)/)?.[1] || "0"}`, revision: "", userAgent: navigator.userAgent, jsVersion: "" };
    case "Browser.setDownloadBehavior": case "Target.setDiscoverTargets": case "Target.activateTarget":
      return {};
    case "Target.getBrowserContexts":
      return { browserContextIds: [] };
    // Chrome announces the targets it attaches to before it answers, and
    // Playwright counts on it: the tabs are announced first.
    case "Target.setAutoAttach":
      run.autoAttach = true;
      for (const tabId of run.tabs.keys()) await announce(run, tabId);
      return {};
    case "Target.attachToTarget": {
      const tabId = tabOfTarget(params.targetId);
      if (!run.tabs.has(tabId) || run.aliases.size >= 16) refused("that tab isn't one the script can use");
      const sessionId = `cww-script-cdp-${tabId}-${crypto.randomUUID().slice(0, 8)}`;
      run.aliases.set(sessionId, tabId);
      return { sessionId };
    }
    case "Target.detachFromTarget":
      run.aliases.delete(String(params.sessionId));
      return {};
    case "Target.getTargets":
      return { targetInfos: await Promise.all([...run.tabs.keys()].map(targetInfo)) };
    case "Target.getTargetInfo":
      if (params.targetId === undefined) return { targetInfo: { targetId: "cww-browser", type: "browser", title: "", url: "", attached: true, canAccessOpener: false } };
      if (!run.tabs.has(tabOfTarget(params.targetId))) refused("that tab isn't one the script can use");
      return { targetInfo: await targetInfo(tabOfTarget(params.targetId)) };
    case "Target.createTarget": {
      const url = String(params.url ?? "about:blank");
      if (!allowed(run, url)) refused("that site isn't on the sites the person allowed for Chat with Work on this computer");
      const groups = [...await ourGroupIds()];
      const first = (await groupTabs())[0];
      const tab = await chrome.tabs.create({ url: "about:blank", active: false, ...(first ? { windowId: first.windowId } : {}) });
      try {
        await addToGroup(tab.id!, groups[0]);
        run.tabs.set(tab.id!, sessionOf(tab.id!));
        hold(tab.id!, true);
        await learnTarget(tab.id!);
        await guard(run, tab.id!);
        if (url !== "about:blank") await chrome.tabs.update(tab.id!, { url });
      } catch (error) {
        run.tabs.delete(tab.id!);
        hold(tab.id!, false);
        await chrome.tabs.remove(tab.id!).catch(() => {});
        throw error;
      }
      // Chrome announces a new target before answering createTarget.
      await announce(run, tab.id!);
      return { targetId: targetIdOf(tab.id!) };
    }
    case "Target.closeTarget": {
      const tabId = tabOfTarget(params.targetId);
      if (!run.tabs.has(tabId)) refused("that tab isn't one the script can use");
      await chrome.tabs.remove(tabId);
      return { success: true };
    }
    default:
      return refused(`${method} isn't available to scripts`);
  }
}

const begin: Method = async (params: Params, policy: Policy) => {
  only(params, ["tab", "timeout_ms"]);
  allowedChanges(policy);
  if (running) throw new ToolError("busy", "another script is running in the browser; wait for it to end");
  if (isHalted() || policy.stopped) throw new ToolError("browser_stopped", "the person stopped Chat with Work from using the browser");
  const timeout = Number(params.timeout_ms);
  if (!Number.isSafeInteger(timeout) || timeout < 1_000 || timeout > MAX_TIMEOUT_MS) throw new ToolError("invalid_argument", "timeout_ms is out of range");
  const tab = await resolveTab(params.tab);
  allowedTab(tab, policy);
  const lease = crypto.randomUUID().replace(/-/g, "");
  const run: Run = {
    lease, policy, tabs: new Map(), guards: new Map(), worlds: new Map(), world: `cww-script-${lease.slice(0, 12)}`, binding: `cwwScript_${lease.slice(0, 12)}`,
    autoAttach: false, aliases: new Map(), inputs: Promise.resolve(), deadline: Date.now() + timeout, commands: 0, opened: new Set(),
    timer: setTimeout(() => { if (running === run) void finishRun(run, "timed_out"); }, timeout + 2_000),
  };
  running = run;
  try {
    await adopt(run, tab.id!);
    // The other tabs of the group on allowed sites are the script's too.
    for (const other of await groupTabs()) {
      if (other.id === tab.id || !allowed(run, other.url ?? "")) continue;
      await adopt(run, other.id!).catch(() => {});
    }
  } catch (error) {
    await finishRun(run, "failed");
    throw error;
  }
  const now = await chrome.tabs.get(tab.id!);
  return { lease, tab: tab.id, target_id: targetIdOf(tab.id!), url: now.url ?? "", title: now.title ?? "", timeout_ms: timeout };
};

const command: Method = async (params: Params, policy: Policy) => {
  only(params, ["lease", "command"]);
  const run = running;
  const cmd = params.command as Command;
  if (!run || run.lease !== params.lease || !cmd || typeof cmd.method !== "string") throw new ToolError("not_found", "the script ended");
  run.policy = policy;
  try {
    if (run.ended) throw new ToolError(run.ended.code, run.ended.message);
    if (isHalted() || policy.stopped) { end(run, "browser_stopped", "the person stopped Chat with Work from using the browser"); throw new ToolError("browser_stopped", "the person stopped Chat with Work from using the browser"); }
    allowedChanges(policy);
    if (Date.now() > run.deadline + 2_000) throw new ToolError("timeout", "the script's time ran out");
    if (++run.commands > MAX_COMMANDS) throw new ToolError("too_large", "the script sent too many commands");
    const args = cmd.params ?? {};
    if (!cmd.sessionId) return { result: await browserCommand(run, cmd.method, args) };
    const sessionId = cmd.sessionId;
    const checked = async () => {
      const tabId = [...run.tabs].find(([, session]) => session === sessionId)?.[0] ?? run.aliases.get(sessionId);
      if (tabId === undefined) throw new ToolError("not_found", "that tab isn't one the script can use");
      // The tab must still be in the group and on an allowed site.
      const tab = await chrome.tabs.get(tabId).catch(() => undefined);
      const groups = await ourGroupIds();
      if (!tab || !groups.has(tab.groupId) || !allowed(run, tab.url ?? "")) throw new ToolError("site_not_allowed", "that tab left the group or the sites the person allowed");
      return sessionCommand(run, tabId, cmd.method, args);
    };
    // Input takes its turn before any check waits, so a release never
    // overtakes its press.
    if (cmd.method.startsWith("Input.")) {
      const turn = run.inputs.then(checked);
      run.inputs = turn.catch(() => {});
      return { result: await turn };
    }
    return { result: await checked() };
  } catch (error) {
    const code = error instanceof ToolError ? error.code : "page_error";
    const text = error instanceof ToolError ? error.message : String((error as Error)?.message ?? error).slice(0, 500);
    return { error: { code, message: text } };
  }
};

// Whether the in-page guard stopped a click or submit that pays, should
// its report not have arrived.
async function guardStopped(run: Run): Promise<void> {
  for (const [tabId, contexts] of run.worlds) {
    for (const contextId of contexts) {
      const answer = await send<{ result?: { value?: { name?: string } } }>(tabId, "Runtime.evaluate", { expression: "globalThis.__cwwScriptStopped ?? null", contextId, returnByValue: true }, { existingOnly: true }).catch(() => undefined);
      const stopped = answer?.result?.value;
      if (stopped) { end(run, "needs_approval", PAYS, { target: { name: String(stopped.name ?? "").slice(0, 80) } }); return; }
    }
  }
}

async function finishRun(run: Run, why: string): Promise<{ ended?: object }> {
  if (running !== run) return {};
  if (!run.ended) await guardStopped(run);
  running = undefined;
  clearTimeout(run.timer);
  if (!run.ended && why !== "finished") end(run, why === "timed_out" ? "timeout" : "browser_stopped", why);
  for (const [tabId, identifier] of run.guards) {
    await send(tabId, "Page.removeScriptToEvaluateOnNewDocument", { identifier }, { existingOnly: true, cleanup: true }).catch(() => {});
    for (const context of run.worlds.get(tabId) ?? []) {
      await send(tabId, "Runtime.evaluate", { expression: "globalThis.__cwwScriptGuardOff = true", contextId: context }, { existingOnly: true, cleanup: true }).catch(() => {});
    }
    await send(tabId, "Runtime.removeBinding", { name: run.binding }, { existingOnly: true, cleanup: true }).catch(() => {});
  }
  // What the script turned on goes off again: Chrome announces a tab's
  // execution contexts only when Runtime is turned on, so the next script
  // on the tab learns them afresh, and stops collecting its requests.
  for (const tabId of run.tabs.keys()) {
    for (const method of ["Runtime.disable", "Network.disable"]) await send(tabId, method, {}, { existingOnly: true, cleanup: true }).catch(() => {});
    hold(tabId, false);
  }
  return run.ended ? { ended: run.ended } : {};
}

const finish: Method = async (params: Params) => {
  only(params, ["lease"]);
  const run = running;
  if (!run || run.lease !== params.lease) throw new ToolError("not_found", "the script ended");
  const tabs = [...run.tabs.keys()];
  const result = await finishRun(run, "finished");
  const pages = [];
  for (const tabId of tabs) {
    const tab = await chrome.tabs.get(tabId).catch(() => undefined);
    if (tab && allowed(run, tab.url ?? "")) pages.push({ tab: tabId, url: tab.url ?? "", title: tab.title ?? "" });
  }
  return { ...result, tabs: pages };
};

export async function cancelScript(): Promise<void> {
  if (running) await finishRun(running, "stopped");
}

export const scriptMethods: Record<string, Method> = { script_begin: begin, script_command: command, script_finish: finish, script_cancel: async (params) => {
  only(params, ["lease"]);
  const run = running;
  if (run && run.lease === params.lease) await finishRun(run, "stopped");
  return {};
} };

chrome.debugger.onEvent.addListener((source, method, params: any) => {
  const run = running;
  if (!run || source.tabId === undefined || source.sessionId || !run.tabs.has(source.tabId)) return;
  const tabId = source.tabId;
  if (method === "Runtime.bindingCalled" && params?.name === run.binding) {
    let detail: { name?: string } = {};
    try { detail = JSON.parse(String(params.payload)); } catch {}
    end(run, "needs_approval", PAYS, { target: { name: String(detail.name ?? "").slice(0, 80) } });
    return;
  }
  if (method === "Runtime.executionContextCreated" && params?.context?.name === run.world) {
    const set = run.worlds.get(tabId) ?? new Set<number>();
    set.add(params.context.id);
    run.worlds.set(tabId, set);
    return;
  }
  // The script never sees its own guard's world.
  if (method === "Runtime.executionContextCreated" && params?.context?.name?.startsWith?.("cww-")) return;
  // Leaving the allowed sites ends the script before anything of the new
  // site reaches it.
  if (method === "Page.frameNavigated" && !params?.frame?.parentId && !allowed(run, String(params?.frame?.url ?? ""))) {
    end(run, "site_not_allowed", "the page went to a site the person didn't allow for Chat with Work, so the script was stopped");
    return;
  }
  if (run.ended || !run.opened.has(tabId)) return;
  emit({ event: "engine", lease: run.lease, message: { method, params, sessionId: sessionOf(tabId) } });
  for (const [alias, aliasTab] of run.aliases) if (aliasTab === tabId) emit({ event: "engine", lease: run.lease, message: { method, params, sessionId: alias } });
});

chrome.debugger.onDetach.addListener((source) => {
  const run = running;
  if (!run || source.tabId === undefined || !run.tabs.has(source.tabId)) return;
  if (run.opened.has(source.tabId)) message(run, "Target.detachedFromTarget", { sessionId: sessionOf(source.tabId), targetId: targetIdOf(source.tabId) });
  run.tabs.delete(source.tabId);
  run.guards.delete(source.tabId);
});

// A tab the script's tabs open (a popup, target=_blank) joins the group
// (group.ts) and the script, once it shows an allowed site.
chrome.tabs.onUpdated.addListener((tabId, change, tab) => {
  const run = running;
  if (!run || run.tabs.has(tabId) || tab.openerTabId === undefined || !run.tabs.has(tab.openerTabId)) return;
  if (!change.url && change.status !== "complete") return;
  if (!allowed(run, tab.url ?? "") || tab.url === "about:blank") return;
  void ourGroupIds().then((groups) => groups.has(tab.groupId) ? adopt(run, tabId) : undefined).catch(() => {});
});
chrome.tabs.onRemoved.addListener((tabId) => {
  const run = running;
  if (!run || !run.tabs.has(tabId)) return;
  if (run.opened.has(tabId)) message(run, "Target.detachedFromTarget", { sessionId: sessionOf(tabId), targetId: targetIdOf(tabId) });
  run.tabs.delete(tabId);
  run.guards.delete(tabId);
  hold(tabId, false);
});

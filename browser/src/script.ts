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
import { callOn, hold, isHalted, isolatedContext, relatedNode, send } from "./cdp.js";
import { CLASSIFY_IN_PAGE, isSensitiveField } from "./classify.js";
import { ToolError } from "./errors.js";
import { addToGroup, groupTabs, ourGroupIds, resolveTab } from "./group.js";
import { siteAllowed } from "./sites.js";
import { inUse } from "./presence.js";

// Whether a context announced to the script may be its: a page's own world
// or one the script made, on an allowed site or an opaque origin (no site's
// data), and never the extension's or another extension's world.
function contextAllowed(run: Run, context: { name?: unknown; origin?: unknown; auxData?: { type?: unknown } } | undefined): boolean {
  if (!context || ownWorld(context.name)) return false;
  const mine = context.auxData?.type === "default" || (typeof context.name === "string" && run.scriptWorlds.has(context.name));
  const origin = String(context.origin ?? "");
  return mine && (origin === "" || origin === "null" || origin === "://" || allowed(run, origin));
}

// The worlds the extension judges in: its own single actions' (cdp.ts) and
// each run's guard. A script never sees, names or reaches them.
const OWN_WORLD = "Chat with Work";
const ownWorld = (name: unknown) => typeof name === "string" && (name === OWN_WORLD || name.toLowerCase().startsWith("cww-"));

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
  // The binding the guard reports this run's verdicts through.
  binding: string;
  // Tabs being adopted, so two notices of one popup share one adoption.
  adopting: Map<number, Promise<void>>;
  // Commands not yet answered: finishing waits for them.
  inflight: Set<Promise<unknown>>;
  // Set once the run started to finish: its lease stays taken, refusing
  // commands and new starts, until its cleanup is done.
  closing?: Promise<{ ended?: object }>;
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
  // The execution contexts the script may use, by tab: the pages' own
  // worlds on allowed sites and the worlds it made itself, never the
  // extension's or another extension's.
  contexts: Map<number, Set<number>>;
  uniqueContexts: Set<string>;
  // The isolated worlds the script named itself (Playwright's utility world).
  scriptWorlds: Set<string>;
  // Its init scripts, removed when it ends.
  initScripts: Map<number, Set<string>>;
  // Where each request went, so only an allowed site's bodies are read.
  requests: Map<string, string>;
  // The points of the touch in progress, judged again when it ends.
  touches: Map<number, { x: number; y: number }[]>;
  // Set while a press is judged: other commands wait for it.
  judging?: Promise<void>;
}

const MAX_COMMANDS = 50_000;
const MAX_TIMEOUT_MS = 125_000;
let running: Run | undefined;
// A start in progress, before its run exists: cancelled when the daemon
// goes away or the person stops, so it never takes the tabs afterwards.
let starting: { cancelled: boolean } | undefined;

// Whether `run` is still the running script: a start or adoption that
// waited past a cancellation stops before it holds a tab or installs a guard.
function owned(run: Run): void {
  if (running !== run || run.closing || run.ended?.code === "browser_stopped") throw new ToolError("browser_stopped", "the script ended");
}

// A tab the script may still reach right now: in the group and on an
// allowed site, never only because the run once adopted it.
async function liveTab(run: Run, tabId: number): Promise<chrome.tabs.Tab> {
  const tab = run.tabs.has(tabId) ? await chrome.tabs.get(tabId).catch(() => undefined) : undefined;
  const groups = await ourGroupIds();
  if (!tab || !groups.has(tab.groupId) || !allowed(run, tab.url ?? "")) refused("that tab isn't one the script can use");
  return tab;
}
let emit: (event: unknown) => void = () => {};
export function scriptEvents(callback: (event: unknown) => void): void { emit = callback; }

const sessionOf = (tabId: number) => `cww-script-tab-${tabId}`;
const BROWSER_SESSION = "cww-script-browser";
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
// events on a control that pays, and any submit of a form that asks for
// card details or by a control that pays, are stopped and reported.
// Trusted input is judged before it's sent (`stopIfPays`); a page's own
// form.submit() or fetch() can't be seen here, which the card's warning
// says. Untrusted clicks and submits stay guarded for the document's life,
// since timers the script left in the page can fire after it ended; the
// person's own presses are judged only while the script runs.
// One guard per document, in one world for every run (GUARD_WORLD): a
// guard left by an earlier run would stop an event before a later run's
// own could see it, so each run only points the one guard's report at
// itself (`__cwwScriptReport`), and a verdict goes to the run going on.
const GUARD_WORLD = "cww-script-guard";
function guardSource(binding: string, until: number): string {
  return `(() => {
  globalThis.__cwwScriptReport = { binding: ${JSON.stringify(binding)}, until: ${until}, over: false, stopped: null };
  if (globalThis.__cwwScriptGuardOn) return;
  globalThis.__cwwScriptGuardOn = true;
  const classify = ${CLASSIFY_IN_PAGE};
  const paymentForm = function () { return (${PAYMENT_FORM}).call(this); };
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
    if (!running()) return;
    const report = globalThis.__cwwScriptReport;
    report.stopped = detail;
    try { globalThis[report.binding](JSON.stringify(detail)); } catch {}
  };
  const CONTROL = "button, a, input, [role=button], [role=link], [role=menuitem], summary";
  const running = () => { const report = globalThis.__cwwScriptReport; return !!report && Date.now() <= report.until && !report.over; };
  addEventListener("click", (event) => {
    if (event.isTrusted) return;
    const el = event.target instanceof Element ? event.target.closest(CONTROL) || event.target : null;
    if (!el) return;
    const f = facts(el);
    const verdict = classify(f);
    if (verdict.purchase || (verdict.submits && paymentForm.call(el))) stop(event, el, "click");
  }, true);
  addEventListener("submit", (event) => {
    if (event.isTrusted && !running()) return;
    const form = event.target;
    const submitter = event.submitter;
    if ((submitter && classify(facts(submitter)).purchase) || (form instanceof HTMLFormElement && paymentForm.call(form.elements[0] || form))) stop(event, submitter || form, "submit");
  }, true);
})()`;
}

async function guard(run: Run, tabId: number): Promise<void> {
  if (run.guards.has(tabId)) return;
  await send(tabId, "Runtime.addBinding", { name: run.binding, executionContextName: GUARD_WORLD });
  const source = guardSource(run.binding, run.deadline + 5_000);
  const { identifier } = await send<{ identifier: string }>(tabId, "Page.addScriptToEvaluateOnNewDocument", {
    source, worldName: GUARD_WORLD, runImmediately: true,
  });
  run.guards.set(tabId, identifier);
  // The documents already open get it now, in each of their frames.
  const { frameTree } = await send<{ frameTree: FrameTree }>(tabId, "Page.getFrameTree");
  const frames: string[] = [];
  const walk = (tree: FrameTree) => { frames.push(tree.frame.id); for (const child of tree.childFrames ?? []) walk(child); };
  walk(frameTree);
  for (const frameId of frames.slice(0, 50)) {
    const world = await send<{ executionContextId: number }>(tabId, "Page.createIsolatedWorld", { frameId, worldName: GUARD_WORLD }).catch(() => undefined);
    if (!world) continue;
    const set = run.worlds.get(tabId) ?? new Set<number>();
    set.add(world.executionContextId);
    run.worlds.set(tabId, set);
    const done = await send<{ exceptionDetails?: { exception?: { description?: string } } }>(tabId, "Runtime.evaluate", { expression: source, contextId: world.executionContextId }).catch(() => undefined);
    if (done?.exceptionDetails) throw new ToolError("page_error", "the page refused the purchase guard, so the script can't use this tab");
  }
}

// One adoption per tab at a time; a failed one can be tried again.
function adopt(run: Run, tabId: number): Promise<void> {
  if (run.tabs.has(tabId)) return Promise.resolve();
  const pending = run.adopting.get(tabId);
  if (pending) return pending;
  const adoption = adopting(run, tabId).finally(() => run.adopting.delete(tabId));
  run.adopting.set(tabId, adoption);
  return adoption;
}

async function adopting(run: Run, tabId: number): Promise<void> {
  owned(run);
  const tab = await resolveTab(tabId);
  owned(run);
  allowedTab(tab, run.policy);
  hold(tabId, true);
  run.tabs.set(tabId, sessionOf(tabId));
  try { await learnTarget(tabId); owned(run); await guard(run, tabId); owned(run); } catch (error) {
    // A run that ended meanwhile, or a step that failed, leaves nothing
    // behind on the tab: its guard for new documents and its binding go.
    run.tabs.delete(tabId);
    const identifier = run.guards.get(tabId);
    run.guards.delete(tabId);
    if (identifier) await send(tabId, "Page.removeScriptToEvaluateOnNewDocument", { identifier }, { existingOnly: true, cleanup: true }).catch(() => {});
    await send(tabId, "Runtime.removeBinding", { name: run.binding }, { existingOnly: true, cleanup: true }).catch(() => {});
    hold(tabId, false);
    throw error;
  }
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

// A press the relay can't judge isn't sent.
function unjudged(why: string): never {
  throw new ToolError("operation_refused", `${why}, so scripts can't press there; nothing was pressed`);
}

// The control a press activates: the node itself, or the closest button,
// link or labelled control around it. Run in the extension's world, where
// the page's own scripts can't change what closest() answers.
const CONTROL = `function () { const el = this.nodeType === 1 ? this : this.parentElement; return el && (el.closest("button, a[href], input, select, summary, label, [role=button], [role=link], [role=menuitem], [role=option], [role=tab], [onclick]") || el); }`;

// What a press at (x, y) of the tab's main frame lands on, or a refusal:
// nothing there, a frame (another process, or a document whose world the
// relay doesn't judge in) or a node it can't resolve.
async function pressedAt(tabId: number, x: unknown, y: unknown): Promise<number> {
  if (typeof x !== "number" || typeof y !== "number" || !Number.isFinite(x) || !Number.isFinite(y)) unjudged("that press has no position");
  const hit = await send<{ backendNodeId?: number; frameId?: string }>(tabId, "DOM.getNodeForLocation", {
    x: Math.round(x), y: Math.round(y), includeUserAgentShadowDOM: false, ignorePointerEventsNone: false,
  }).catch(() => unjudged("nothing of the page could be found at that point"));
  if (hit.backendNodeId === undefined) unjudged("nothing of the page is at that point");
  if (hit.frameId && hit.frameId !== targetIds.get(tabId)) unjudged("that point is inside a frame");
  return hit.backendNodeId;
}

// Whether a press on `backendNodeId`, or Enter or Space with it focused,
// pays: then the run ends before it's sent. Everything is judged in the
// extension's own world, and what can't be judged is refused.
async function stopIfPays(run: Run, tabId: number, backendNodeId: number): Promise<void> {
  const control = await relatedNode(tabId, backendNodeId, CONTROL).catch(() => unjudged("what that press lands on couldn't be checked"));
  const facts = await surfaceFacts(tabId, control ?? backendNodeId);
  // What a frame shows can't be judged from here; a payment provider's own
  // frame is where card details go.
  if (["iframe", "frame", "object", "embed", "portal", "fencedframe"].includes(facts.tag)) {
    if (/stripe|adyen|braintree|paypal|checkout|payment|klarna/i.test(`${facts.attrs.src ?? ""} ${facts.attrs.title ?? ""} ${facts.attrs.name ?? ""}`)) {
      end(run, "needs_approval", PAYS, { target: described(facts) });
      throw new ToolError("needs_approval", PAYS);
    }
    unjudged("that press lands in a frame");
  }
  const t: Target = { tabId, backendNodeId: control ?? backendNodeId, facts };
  const pays = await purchaseOf(tabId, t);
  if (pays.purchase) {
    end(run, "needs_approval", PAYS, { target: described(facts), ...(pays.amount ? { amount: pays.amount } : {}) });
    throw new ToolError("needs_approval", PAYS);
  }
}

// The focused element, through open shadow roots, read in the extension's
// world, where the page can't change what activeElement answers.
async function focusedNode(tabId: number): Promise<number> {
  const contextId = await isolatedContext(tabId).catch(() => unjudged("the focused element couldn't be checked"));
  const { result } = await send<{ result: { objectId?: string; subtype?: string } }>(tabId, "Runtime.evaluate", {
    expression: `(() => { let el = document.activeElement || document.body || document.documentElement; while (el && el.shadowRoot && el.shadowRoot.activeElement) el = el.shadowRoot.activeElement; return el; })()`,
    contextId, returnByValue: false,
  }).catch(() => unjudged("the focused element couldn't be checked"));
  if (!result.objectId || result.subtype !== "node") unjudged("the focused element couldn't be checked");
  try {
    const { node } = await send<{ node: { backendNodeId: number } }>(tabId, "DOM.describeNode", { objectId: result.objectId });
    return node.backendNodeId;
  } finally {
    await send(tabId, "Runtime.releaseObject", { objectId: result.objectId }).catch(() => {});
  }
}

// Whether a key event is Enter, however it's spelled, which submits a
// field's form and activates a button.
function enterKey(params: Record<string, any>): boolean {
  const text = `${params.text ?? ""}${params.unmodifiedText ?? ""}`;
  return params.key === "Enter" || params.code === "Enter" || params.code === "NumpadEnter" || /[\r\n]/.test(text)
    || params.windowsVirtualKeyCode === 13 || params.nativeVirtualKeyCode === 13
    || (Array.isArray(params.commands) && params.commands.some((c: unknown) => /^insert(newline|linebreak|paragraph)/i.test(String(c))));
}

// Whether it's Enter or Space, which activate what's focused. Every event
// of the key is judged: Space clicks a button when it's released.
function pressKey(params: Record<string, any>): boolean {
  const text = `${params.text ?? ""}${params.unmodifiedText ?? ""}`;
  return enterKey(params) || params.key === " " || params.key === "Spacebar" || params.code === "Space" || text.includes(" ")
    || params.windowsVirtualKeyCode === 32 || params.nativeVirtualKeyCode === 32;
}

async function judgeKeys(run: Run, tabId: number, method: string, params: Record<string, any>): Promise<void> {
  const typing = method === "Input.insertText" || method === "Input.imeSetComposition"
    || (method === "Input.dispatchKeyEvent" && typeof params.text === "string" && params.text.replace(/[\r\n]/g, "") !== "");
  const press = method === "Input.dispatchKeyEvent" && pressKey(params);
  if (!typing && !press) return;
  const focused = await focusedNode(tabId);
  const facts = await surfaceFacts(tabId, focused);
  if (typing && (isSensitiveField(facts) || ["iframe", "frame"].includes(facts.tag))) {
    end(run, "sensitive_field", "Chat with Work never types into password, payment or one-time code fields; the person fills those in themselves");
    throw new ToolError("sensitive_field", "Chat with Work never types into password, payment or one-time code fields; the person fills those in themselves");
  }
  if (!press) return;
  // Enter in a field of a form that asks for card details sends it.
  if (facts.tag === "input" && enterKey(params) && await callOn<boolean>(tabId, focused, PAYMENT_FORM).catch(() => unjudged("the focused field's form couldn't be checked"))) {
    end(run, "needs_approval", PAYS, { target: described(facts) });
    throw new ToolError("needs_approval", PAYS);
  }
  await stopIfPays(run, tabId, focused);
}

// Every press is judged where it lands: the mouse when it's pressed and
// again when it's released (a page can change what's under it in between),
// a touch when it starts, moves and ends.
async function judgeInput(run: Run, tabId: number, method: string, params: Record<string, any>): Promise<void> {
  if (method === "Input.dispatchMouseEvent" && (params.type === "mousePressed" || params.type === "mouseReleased")) {
    await stopIfPays(run, tabId, await pressedAt(tabId, params.x, params.y));
  }
  if (method === "Input.dispatchTouchEvent") {
    const points: { x: number; y: number }[] = params.type === "touchEnd" ? run.touches.get(tabId) ?? [] : (params.touchPoints ?? []);
    if (points.length > 5) unjudged("that touch has too many points");
    if (params.type === "touchStart" || params.type === "touchMove") run.touches.set(tabId, points.map((p) => ({ x: p.x, y: p.y })));
    if (params.type === "touchEnd" || params.type === "touchCancel") run.touches.delete(tabId);
    if (params.type !== "touchCancel") for (const point of points) await stopIfPays(run, tabId, await pressedAt(tabId, point.x, point.y));
  }
  await guardStopped(run);
  await judgeKeys(run, tabId, method, params);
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

// Every execution context and remote object a command names must be one
// the script was shown: never the extension's worlds, another extension's,
// or a frame of a site the person didn't allow. Object ids carry their
// context as V8 writes them, "<isolate>.<context>.<object>".
function checkContexts(run: Run, tabId: number, params: unknown, depth = 0): void {
  if (!params || typeof params !== "object" || depth > 4) return;
  const known = run.contexts.get(tabId) ?? new Set<number>();
  for (const [key, value] of Object.entries(params as Record<string, unknown>)) {
    if (key === "contextId" || key === "executionContextId") {
      if (typeof value !== "number" || !known.has(value)) refused("that execution context isn't one the script can use");
    } else if (key === "uniqueContextId") {
      if (typeof value !== "string" || !run.uniqueContexts.has(value)) refused("that execution context isn't one the script can use");
    } else if (/objectid$/i.test(key)) {
      const context = typeof value === "string" ? /^-?\d+\.(\d+)\.\d+$/.exec(value)?.[1] : undefined;
      if (context === undefined || !known.has(Number(context))) refused("that object isn't one the script can use");
    } else if (value && typeof value === "object") {
      checkContexts(run, tabId, value, depth + 1);
    }
  }
}

function allowContext(run: Run, tabId: number, id: unknown, unique?: unknown): void {
  if (typeof id !== "number") return;
  const set = run.contexts.get(tabId) ?? new Set<number>();
  set.add(id);
  run.contexts.set(tabId, set);
  if (typeof unique === "string") run.uniqueContexts.add(unique);
}

// What a body read names must come from an allowed site: the page can't
// read another site's opaque responses, nor may the script.
function bodyAllowed(run: Run, method: string, params: Record<string, any>): void {
  if (method === "Page.getResourceContent") {
    if (!allowed(run, String(params.url ?? ""))) refused("that resource isn't from a site the person allowed");
    return;
  }
  if (["Network.getResponseBody", "Network.getRequestPostData", "Network.searchInResponseBody", "Audits.getEncodedResponse"].includes(method)) {
    const url = run.requests.get(String(params.requestId ?? ""));
    if (url === undefined || !allowed(run, url)) refused("that request didn't go to a site the person allowed");
  }
}

async function sessionCommand(run: Run, tabId: number, method: string, params: Record<string, any>, judged: () => void = () => {}): Promise<unknown> {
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
  checkContexts(run, tabId, params);
  bodyAllowed(run, method, params);
  // Code that runs on later documents would run on whatever site they show,
  // and outlive the script: only Playwright's empty marker of its own world
  // is taken, and removed when the script ends.
  if (method === "Page.addScriptToEvaluateOnNewDocument" && params.source !== "") refused("scripts can't add code that runs on later pages (addInitScript, exposeFunction)");
  if (method === "Page.reload" && params.scriptToEvaluateOnLoad !== undefined) refused("scripts can't add code that runs on later pages");
  if (method === "Page.addScriptToEvaluateOnNewDocument" || method === "Page.createIsolatedWorld" || method === "Runtime.addBinding") {
    const name = method === "Runtime.addBinding" ? params.executionContextName : params.worldName;
    if (ownWorld(name)) refused("that world is Chat with Work's own");
    if (typeof name === "string" && name !== "") run.scriptWorlds.add(name);
  }
  if (domain === "Input") await judgeInput(run, tabId, method, params);
  judged();
  if (run.ended) throw new ToolError(run.ended.code, run.ended.message);
  // Checked again where the command goes out: after its checks and any
  // input queued before it, the run may have ended, and the person may
  // have stopped Chat with Work or allowed it only to read.
  owned(run);
  if (isHalted() || run.policy.stopped) throw new ToolError("browser_stopped", "the person stopped Chat with Work from using the browser");
  allowedChanges(run.policy);
  // Screenshots never show what's in password and payment fields.
  if (method === "Page.captureScreenshot") return blurredWhile(tabId, () => send(tabId, method, params));
  // A world of the script's own never gets universal access to other
  // sites. Its context is the script's once Chrome announces it, on an
  // allowed site (the event listener below).
  if (method === "Page.createIsolatedWorld") return send(tabId, method, { ...params, grantUniveralAccess: false });
  const result = await send(tabId, method, params);
  if (method === "Page.addScriptToEvaluateOnNewDocument" && typeof (result as { identifier?: unknown })?.identifier === "string") {
    const set = run.initScripts.get(tabId) ?? new Set<string>();
    set.add((result as { identifier: string }).identifier);
    run.initScripts.set(tabId, set);
  }
  return result;
}

async function browserCommand(run: Run, method: string, params: Record<string, any>): Promise<unknown> {
  switch (method) {
    case "Browser.getVersion":
      return { protocolVersion: "1.3", product: `Chrome/${navigator.userAgent.match(/(?:Headless)?Chrome\/([\d.]+)/)?.[1] || "0"}`, revision: "", userAgent: navigator.userAgent, jsVersion: "" };
    case "Browser.setDownloadBehavior": case "Target.setDiscoverTargets": case "Target.activateTarget":
      return {};
    case "Target.getBrowserContexts":
      return { browserContextIds: [] };
    // context.newCDPSession: the browser's session is this one, answered
    // from the group alone.
    case "Target.attachToBrowserTarget":
      return { sessionId: BROWSER_SESSION };
    // Chrome announces the targets it attaches to before it answers, and
    // Playwright counts on it: the tabs are announced first.
    case "Target.setAutoAttach":
      run.autoAttach = true;
      for (const tabId of run.tabs.keys()) await announce(run, tabId);
      return {};
    case "Target.attachToTarget": {
      const tabId = tabOfTarget(params.targetId);
      await liveTab(run, tabId);
      if (run.aliases.size >= 16) refused("that tab isn't one the script can use");
      const sessionId = `cww-script-cdp-${tabId}-${crypto.randomUUID().slice(0, 8)}`;
      run.aliases.set(sessionId, tabId);
      return { sessionId };
    }
    case "Target.detachFromTarget":
      run.aliases.delete(String(params.sessionId));
      return {};
    case "Target.getTargets":
      return { targetInfos: (await Promise.all([...run.tabs.keys()].map((tabId) => liveTab(run, tabId).then(() => targetInfo(tabId), () => undefined)))).filter(Boolean) };
    case "Target.getTargetInfo":
      if (params.targetId === undefined) return { targetInfo: { targetId: "cww-browser", type: "browser", title: "", url: "", attached: true, canAccessOpener: false } };
      await liveTab(run, tabOfTarget(params.targetId));
      return { targetInfo: await targetInfo(tabOfTarget(params.targetId)) };
    case "Target.createTarget": {
      const url = String(params.url ?? "about:blank");
      if (!allowed(run, url)) refused("that site isn't on the sites the person allowed for Chat with Work on this computer");
      const groups = [...await ourGroupIds()];
      const first = (await groupTabs())[0];
      const tab = await chrome.tabs.create({ url: "about:blank", active: false, ...(first ? { windowId: first.windowId } : {}) });
      try {
        // The run may have ended while the tab was made: a tab it no
        // longer owns is closed, never recorded, held or guarded.
        owned(run);
        await addToGroup(tab.id!, groups[0]);
        owned(run);
        run.tabs.set(tab.id!, sessionOf(tab.id!));
        hold(tab.id!, true);
        await learnTarget(tab.id!);
        owned(run);
        await guard(run, tab.id!);
        owned(run);
        if (url !== "about:blank") await chrome.tabs.update(tab.id!, { url });
      } catch (error) {
        run.tabs.delete(tab.id!);
        const identifier = run.guards.get(tab.id!);
        run.guards.delete(tab.id!);
        if (identifier) await send(tab.id!, "Page.removeScriptToEvaluateOnNewDocument", { identifier }, { existingOnly: true, cleanup: true }).catch(() => {});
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
      await liveTab(run, tabId);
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
  if (running || starting) throw new ToolError("busy", "another script is running in the browser, or still ending; wait for it to end");
  if (isHalted() || policy.stopped) throw new ToolError("browser_stopped", "the person stopped Chat with Work from using the browser");
  const timeout = Number(params.timeout_ms);
  if (!Number.isSafeInteger(timeout) || timeout < 1_000 || timeout > MAX_TIMEOUT_MS) throw new ToolError("invalid_argument", "timeout_ms is out of range");
  // Reserved before the first wait, so a cancellation meanwhile (the daemon
  // gone, Stop) is seen when it returns.
  const start = { cancelled: false };
  starting = start;
  let tab: chrome.tabs.Tab;
  try {
    tab = await resolveTab(params.tab);
    if (start.cancelled || isHalted() || policy.stopped) throw new ToolError("browser_stopped", "the script was cancelled before it started");
    allowedTab(tab, policy);
    allowedChanges(policy);
  } finally {
    if (starting === start) starting = undefined;
  }
  const lease = crypto.randomUUID().replace(/-/g, "");
  const run: Run = {
    lease, policy, tabs: new Map(), guards: new Map(), worlds: new Map(), binding: `cwwScript_${lease.slice(0, 12)}`, adopting: new Map(), inflight: new Set(),
    autoAttach: false, aliases: new Map(), inputs: Promise.resolve(), deadline: Date.now() + timeout, commands: 0, opened: new Set(),
    contexts: new Map(), uniqueContexts: new Set(), scriptWorlds: new Set(), initScripts: new Map(), requests: new Map(), touches: new Map(),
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
    // In the try: a tab closed by now ends the run rather than leaving its
    // lease taken with no one told it.
    const now = await chrome.tabs.get(tab.id!);
    owned(run);
    return { lease, tab: tab.id, target_id: targetIdOf(tab.id!), url: now.url ?? "", title: now.title ?? "", timeout_ms: timeout };
  } catch (error) {
    await finishRun(run, "failed");
    throw error;
  }
};

const command: Method = async (params: Params, policy: Policy) => {
  only(params, ["lease", "command"]);
  const run = running;
  const cmd = params.command as Command;
  if (!run || run.lease !== params.lease || run.closing || !cmd || typeof cmd.method !== "string") throw new ToolError("not_found", "the script ended");
  run.policy = policy;
  for (const tabId of run.tabs.keys()) inUse(tabId);
  const answer = answerCommand(run, cmd, policy);
  run.inflight.add(answer);
  try { return await answer; } finally { run.inflight.delete(answer); }
};

async function answerCommand(run: Run, cmd: Command, policy: Policy): Promise<object> {
  try {
    if (run.ended) throw new ToolError(run.ended.code, run.ended.message);
    if (isHalted() || policy.stopped) { end(run, "browser_stopped", "the person stopped Chat with Work from using the browser"); throw new ToolError("browser_stopped", "the person stopped Chat with Work from using the browser"); }
    allowedChanges(policy);
    if (Date.now() > run.deadline + 2_000) throw new ToolError("timeout", "the script's time ran out");
    if (++run.commands > MAX_COMMANDS) throw new ToolError("too_large", "the script sent too many commands");
    const args = cmd.params ?? {};
    if (!cmd.sessionId || cmd.sessionId === BROWSER_SESSION) return { result: await browserCommand(run, cmd.method, args) };
    const sessionId = cmd.sessionId;
    const checked = async () => {
      const tabId = [...run.tabs].find(([, session]) => session === sessionId)?.[0] ?? run.aliases.get(sessionId);
      if (tabId === undefined) throw new ToolError("not_found", "that tab isn't one the script can use");
      // The tab must still be in the group and on an allowed site.
      const tab = await chrome.tabs.get(tabId).catch(() => undefined);
      const groups = await ourGroupIds();
      if (!tab || !groups.has(tab.groupId) || !allowed(run, tab.url ?? "")) throw new ToolError("site_not_allowed", "that tab left the group or the sites the person allowed");
      return sessionCommand(run, tabId, cmd.method, args, judged);
    };
    let judged = () => {};
    // Input takes its turn before any check waits, so a release never
    // overtakes its press, and nothing else goes out while a press is
    // judged, so the page can't be changed between the verdict and the
    // press. The press itself isn't waited for: a dialog it opens is
    // answered by a command of its own.
    if (cmd.method.startsWith("Input.")) {
      const judging = new Promise<void>((done) => { judged = done; });
      const turn = run.inputs.then(() => { run.judging = judging; return checked(); }).finally(() => judged());
      run.inputs = turn.catch(() => {});
      return { result: await turn };
    }
    await run.judging;
    return { result: await checked() };
  } catch (error) {
    const code = error instanceof ToolError ? error.code : "page_error";
    const text = error instanceof ToolError ? error.message : String((error as Error)?.message ?? error).slice(0, 500);
    return { error: { code, message: text } };
  }
}

// Whether the in-page guard stopped a click or submit that pays, should
// its report not have arrived.
async function guardStopped(run: Run): Promise<void> {
  for (const [tabId, contexts] of run.worlds) {
    for (const contextId of contexts) {
      const answer = await send<{ result?: { value?: { name?: string } } }>(tabId, "Runtime.evaluate", { expression: `globalThis.__cwwScriptReport?.binding === ${JSON.stringify(run.binding)} ? globalThis.__cwwScriptReport.stopped : null`, contextId, returnByValue: true }, { existingOnly: true }).catch(() => undefined);
      const stopped = answer?.result?.value;
      if (stopped) { end(run, "needs_approval", PAYS, { target: { name: String(stopped.name ?? "").slice(0, 80) } }); return; }
    }
  }
}

// The run's lease stays taken while it closes (`closing`): commands and
// new starts are refused, and a second call waits for the first's cleanup
// rather than running its own, so no finalizer clears a later run's lease
// or turns off what a later run turned on.
function finishRun(run: Run, why: string): Promise<{ ended?: object }> {
  if (running !== run) return Promise.resolve({});
  run.closing ??= closeRun(run, why).finally(() => { if (running === run) running = undefined; });
  return run.closing;
}

const SETTLE_MS = 5_000;

async function closeRun(run: Run, why: string): Promise<{ ended?: object }> {
  clearTimeout(run.timer);
  // Commands sent before the script returned are answered or refused
  // (owned() refuses them from now on) before the verdict: one still
  // judging a press can't land after the tab is released.
  if (run.inflight.size) {
    let timer: ReturnType<typeof setTimeout> | undefined;
    await Promise.race([Promise.allSettled([...run.inflight]), new Promise((done) => { timer = setTimeout(done, SETTLE_MS); })]);
    clearTimeout(timer);
  }
  await Promise.allSettled([...run.adopting.values()]);
  if (!run.ended) await guardStopped(run);
  if (!run.ended && why !== "finished") end(run, why === "timed_out" ? "timeout" : "browser_stopped", why);
  for (const [tabId, identifiers] of run.initScripts) {
    for (const identifier of identifiers) await send(tabId, "Page.removeScriptToEvaluateOnNewDocument", { identifier }, { existingOnly: true, cleanup: true }).catch(() => {});
  }
  // The guard stays in the documents it's in, for untrusted clicks and
  // submits the script's timers may still fire; new documents don't get it.
  for (const [tabId, identifier] of run.guards) {
    await send(tabId, "Page.removeScriptToEvaluateOnNewDocument", { identifier }, { existingOnly: true, cleanup: true }).catch(() => {});
    for (const context of run.worlds.get(tabId) ?? []) {
      await send(tabId, "Runtime.evaluate", { expression: `if (globalThis.__cwwScriptReport?.binding === ${JSON.stringify(run.binding)}) globalThis.__cwwScriptReport.over = true`, contextId: context }, { existingOnly: true, cleanup: true }).catch(() => {});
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
  if (starting) starting.cancelled = true;
  if (running) await finishRun(running, "stopped");
}

export const scriptMethods: Record<string, Method> = { script_begin: begin, script_command: command, script_finish: finish, script_cancel: async (params) => {
  only(params, ["lease"]);
  const run = running;
  if (run && run.lease === params.lease) await finishRun(run, "stopped");
  return {};
} };

chrome.debugger.onEvent.addListener((source, method, received: any) => {
  let params = received;
  const run = running;
  if (!run || source.tabId === undefined || source.sessionId || !run.tabs.has(source.tabId)) return;
  const tabId = source.tabId;
  if (method === "Runtime.bindingCalled" && params?.name === run.binding) {
    let detail: { name?: string } = {};
    try { detail = JSON.parse(String(params.payload)); } catch {}
    end(run, "needs_approval", PAYS, { target: { name: String(detail.name ?? "").slice(0, 80) } });
    return;
  }
  if (method === "Runtime.executionContextCreated" && params?.context?.name === GUARD_WORLD) {
    const set = run.worlds.get(tabId) ?? new Set<number>();
    set.add(params.context.id);
    run.worlds.set(tabId, set);
    return;
  }
  // Leaving the allowed sites ends the script before anything of the new
  // site reaches it.
  if (method === "Page.frameNavigated" && !params?.frame?.parentId && !allowed(run, String(params?.frame?.url ?? ""))) {
    end(run, "site_not_allowed", "the page went to a site the person didn't allow for Chat with Work, so the script was stopped");
    return;
  }
  // The script sees only its own and the pages' worlds (contextAllowed),
  // and never anything about another one.
  if (method === "Runtime.executionContextCreated") {
    if (!contextAllowed(run, params?.context)) return;
    allowContext(run, tabId, params.context.id, params.context.uniqueId);
  } else {
    const context = params?.executionContextId ?? params?.exceptionDetails?.executionContextId;
    if (context !== undefined && !run.contexts.get(tabId)?.has(context)) return;
  }
  if (method.startsWith("Network.") || method.startsWith("Audits.")) {
    const shown = networkEvent(run, method, params);
    if (!shown) return;
    params = shown;
  }
  if (run.ended || !run.opened.has(tabId)) return;
  emit({ event: "engine", lease: run.lease, message: { method, params, sessionId: sessionOf(tabId) } });
  for (const [alias, aliasTab] of run.aliases) if (aliasTab === tabId) emit({ event: "engine", lease: run.lease, message: { method, params, sessionId: alias } });
});

// The request headers that carry the person's sign-in, never shown to a
// script, HttpOnly cookies included.
const SECRET_HEADERS = new Set(["cookie", "set-cookie", "set-cookie2", "authorization", "proxy-authorization"]);
const MAX_REQUESTS = 5_000;

function withoutSecrets(value: unknown, depth = 0): unknown {
  if (!value || typeof value !== "object" || depth > 4) return value;
  if (Array.isArray(value)) return value.map((item) => withoutSecrets(item, depth + 1));
  const out: Record<string, unknown> = {};
  for (const [key, item] of Object.entries(value as Record<string, unknown>)) {
    // Raw header text carries them too.
    if (key === "headersText" || key === "requestHeadersText") continue;
    if ((key === "headers" || key === "requestHeaders") && item && typeof item === "object" && !Array.isArray(item)) {
      out[key] = Object.fromEntries(Object.entries(item as Record<string, unknown>).filter(([name]) => !SECRET_HEADERS.has(name.toLowerCase())));
      continue;
    }
    // Cookies Chrome lists apart from the headers.
    if (key === "associatedCookies" || key === "blockedCookies" || key === "cookiePartitionKey" || key === "exemptedCookies") continue;
    out[key] = withoutSecrets(item, depth + 1);
  }
  return out;
}

// A network event as a script sees it: where each request went is noted
// (bodyAllowed), the extra-info events, which carry the raw headers with
// cookies, aren't shown, and Playwright is told not to wait for them.
function networkEvent(run: Run, method: string, params: any): object | undefined {
  if (method.endsWith("ExtraInfo") || method === "Audits.issueAdded") return undefined;
  const url = params?.response?.url ?? params?.request?.url;
  if (typeof params?.requestId === "string" && typeof url === "string") {
    if (run.requests.size >= MAX_REQUESTS && !run.requests.has(params.requestId)) run.requests.delete(run.requests.keys().next().value!);
    run.requests.set(params.requestId, url);
  }
  const shown = withoutSecrets(params) as Record<string, any>;
  if (shown && "hasExtraInfo" in shown) shown.hasExtraInfo = false;
  if (shown && "redirectHasExtraInfo" in shown) shown.redirectHasExtraInfo = false;
  if (shown?.response && "hasExtraInfo" in shown.response) shown.response = { ...shown.response, hasExtraInfo: false };
  if (shown?.redirectResponse && "hasExtraInfo" in shown.redirectResponse) shown.redirectResponse = { ...shown.redirectResponse, hasExtraInfo: false };
  return shown;
}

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
  if (run.closing) return;
  // adopt() checks again after each wait that the run is still going, and
  // undoes what it did if not.
  void ourGroupIds().then((groups) => groups.has(tab.groupId) && running === run && !run.closing ? adopt(run, tabId) : undefined).catch(() => {});
});
chrome.tabs.onRemoved.addListener((tabId) => {
  const run = running;
  if (!run || !run.tabs.has(tabId)) return;
  if (run.opened.has(tabId)) message(run, "Target.detachedFromTarget", { sessionId: sessionOf(tabId), targetId: targetIdOf(tabId) });
  run.tabs.delete(tabId);
  run.guards.delete(tabId);
  hold(tabId, false);
});

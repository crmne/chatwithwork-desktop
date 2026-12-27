// Private transport for the bundled, pinned engine. These are daemon methods,
// never model tools. All browser authority still originates on this computer.
import { about, integer, only, still, type Method, type Params, type Policy } from "./actions.js";
import { allowedChanges, CHOOSE, clearOfOverlays, described, dryRun, editable, flag, PAYS, pressPays, preview, purchaseOf, settle, surfaceFacts, target, VALUE_MATCHES, whyNotClickable, wouldSubmit, type Target } from "./changes.js";
import { callOn, evaluate, isAttached, isHalted, refusedBeforeSending, relatedNode, send, type SendOptions } from "./cdp.js";
import { isSensitiveField, submitReason, type ElementFacts } from "./classify.js";
import { documentIdentity, requireRef, sameDocument, type DocumentIdentity } from "./engine-refs.js";
import { INSTALL_ENGINE_GUARD } from "./engine-guard.js";
import { activates, guardStatus, INDEPENDENT_CONTROL, LABEL_AT, LABEL_COUNT, LABEL_DESCENDANT_AT_POINT } from "./pointer.js";
import { focused } from "./positional.js";
import { ToolError } from "./errors.js";
import { sentFacts } from "./outcome.js";
import { siteAllowed } from "./sites.js";
import { inUse } from "./presence.js";

interface Command { id: number; method: string; params?: Record<string, any>; sessionId?: string }
interface Operation {
  lease: string; tab: number; session: string; action: string; params: Params; policy: Policy;
  target: Target; document: DocumentIdentity; targetInfo: any; labels: number[];
  timer: ReturnType<typeof setTimeout>; started: number; surface: number; phase: boolean; trial: boolean;
  dispatched: boolean; moved: boolean; released: boolean; dialog: boolean; pressed: boolean; written: boolean; submitSent: boolean; navigated: boolean; cancelled: boolean; guard: string;
  // The field typing went into when the page moved focus from the target to
  // a field of its own on focusing it (an airport search box).
  typedInto?: number;
  // What the click is part of and whether it pays, read before any input,
  // from the document the operation owns, and kept for its answer.
  surfaceOwn?: ElementFacts | null;
  pays?: { purchase?: true; amount?: string };
  // That judgment as it stood when the press or the Enter that submits went:
  // every later input judges the page again, which may by then show its
  // next step ("Continue" sent, "Pay now" in its place).
  sentPays?: { purchase?: true; amount?: string };
  inputQueue: Promise<unknown>; deadline: number; interceptors: Set<string>; commands: number; bytes: number;
}
let active: Operation | undefined;
let acquiring = false;

// How an operation that ended without success ended, from what the extension
// itself recorded and can check: whether the action's input left for the page
// (set as the first such event goes, once its guard let it) and whether all of it did, or
// only a pointer move; then either why nothing was sent, or what the page
// looks like afterwards. Fixed fields and the extension's own sentences only,
// never engine text or page content.
interface Outcome {
  dispatched: boolean;
  moved?: boolean;
  complete?: boolean;
  reason?: string;
  observed?: { responding: boolean; closed?: boolean; navigated?: boolean; address_changed?: boolean; dialog?: boolean; element_present?: boolean; value_matches?: boolean };
}
// Set before the cancellation is announced, so a daemon's engine_cancel that
// follows the announcement always finds it.
let ended: { lease: string; outcome: Promise<Outcome> } | undefined;
const OUTCOME_CHECK_MS = 400, OUTCOME_TOTAL_MS = 1_000;

function within<T>(promise: Promise<T>, ms: number): Promise<T | undefined> {
  return Promise.race([promise.catch(() => undefined), new Promise<undefined>((resolve) => setTimeout(() => resolve(undefined), ms))]);
}

async function outcomeOf(op: Operation): Promise<Outcome> {
  const sent = sentFacts(op);
  // Asked before every read of the page: nothing more touches it after Stop,
  // with changes off, or once its site isn't allowed (or the tab is gone).
  // The deadline also stops checks the caller stopped waiting for. `guard` is
  // asked just before every command the checks send (cdp.ts), with the policy
  // as it is that moment; `allowed` adds the tab's own address.
  const until = Date.now() + OUTCOME_TOTAL_MS;
  const siteStillAllowed = () => siteAllowed(op.targetInfo.url ?? "", op.policy.sites, op.policy.all_sites, op.policy.blocked_sites);
  const guard = () => Date.now() < until && !isHalted() && !op.policy.stopped && op.policy.changes && siteStillAllowed();
  // Every check sends only its own command, in the attachment the action
  // used, never retried, and refused the moment `guard` says no.
  const options: SendOptions = { existingOnly: true, noProbe: true, guard: () => {
    if (!guard()) throw new ToolError("browser_stopped", "the check stopped: access changed or its time ran out");
  } };
  const allowed = async () => guard()
    && await within(still(op.tab, op.policy).then(() => true, () => false), OUTCOME_CHECK_MS) === true
    && guard();
  const revoked = () => isHalted() || op.policy.stopped ? "the browser was stopped"
    : !op.policy.changes ? "changes were turned off before anything was sent"
    : !siteStillAllowed() ? "the site was no longer allowed before anything was sent"
    : undefined;
  if (isHalted() || op.policy.stopped) return op.dispatched ? sent : { ...sent, reason: "the browser was stopped" };
  if (!op.dispatched) {
    if (op.navigated) return { ...sent, reason: "the page changed before anything was sent" };
    if (!await allowed()) return { ...sent, reason: revoked() ?? "the tab changed before anything was sent" };
    const reason = await within(whyNotClickable(op.target, allowed, options), OUTCOME_CHECK_MS * 2);
    // Revoked meanwhile: say that, not what the page showed.
    const gone = revoked();
    if (gone) return { ...sent, reason: gone };
    return { ...sent, reason: reason
      ? `the element didn't become ready in time (${reason.slice(0, 200)})`
      : "the element didn't become ready in time (it may still have been moving or loading)" };
  }
  const before = await chrome.tabs.get(op.tab).catch(() => undefined);
  if (!before) return { ...sent, observed: { responding: true, closed: true } };
  const dialog = op.dialog ? { dialog: true } : {};
  // Without access, only the tab list's own facts.
  if (!await allowed()) return { ...sent, observed: { responding: true, address_changed: (before.url ?? "") !== op.targetInfo.url, ...dialog } };
  // Only no answer in time is a page that stopped answering. Refused (access
  // went, the time ran out) or failed (the attachment ended): only the tab
  // list's own facts.
  const read = await within(send<{ frameTree: { frame: { loaderId: string } } }>(op.tab, "Page.getFrameTree", {}, options)
    .then((answer) => ({ answer }), (error: unknown) => ({ error })), OUTCOME_CHECK_MS);
  const tabFacts = { ...sent, observed: { responding: true, address_changed: (before.url ?? "") !== op.targetInfo.url, ...dialog } };
  if (!read) return guard() ? { ...sent, observed: { responding: false } } : tabFacts;
  if ("error" in read) {
    const timedOut = read.error instanceof ToolError && read.error.code === "timeout";
    return timedOut && guard() ? { ...sent, observed: { responding: false } } : tabFacts;
  }
  const frame = read.answer;
  const after = await chrome.tabs.get(op.tab).catch(() => undefined);
  if (!after) return { ...sent, observed: { responding: true, closed: true } };
  // Only a new loader means the document was replaced; a fragment or
  // history.pushState changes the address alone, which address_changed says.
  // An address that moved while the frame tree was read may belong to another
  // document than the loader read: then whether it was replaced, and whether
  // the element is there, stay unknown.
  const settled = (before.url ?? "") === (after.url ?? "");
  const navigated = settled ? frame.frameTree.frame.loaderId !== op.document.loader : undefined;
  // Only an observed isConnected says whether the element is there; a lookup
  // that failed leaves it unknown.
  const present = navigated !== false || !await allowed() ? undefined
    : await within(callOn<boolean>(op.tab, op.target.backendNodeId, "function(){ return this.isConnected; }", [], [], options).then((value) => value === true, () => undefined), OUTCOME_CHECK_MS);
  // Typing is checked by reading the field back: whether it holds the text,
  // never what it holds.
  const matches = op.action !== "type" || navigated !== false || present !== true || !await allowed() ? undefined
    : await within(callOn<boolean>(op.tab, op.typedInto ?? op.target.backendNodeId, VALUE_MATCHES, [op.params.text, flag(op.params, "clear", true)], [], options).then((value) => value === true, () => undefined), OUTCOME_CHECK_MS);
  return { ...sent, observed: {
    responding: true, ...(navigated === undefined ? {} : { navigated }), ...(matches === undefined ? {} : { value_matches: matches }),
    address_changed: (after.url ?? "") !== op.targetInfo.url,
    ...dialog,
    ...(navigated === true ? { element_present: false } : present === undefined ? {} : { element_present: present }),
  } };
}
let generation = 0;
let emit: (event: unknown) => void = () => {};
export function engineEvents(callback: (event: unknown) => void): void { emit = callback; }
const fail = (code: string, message = "The browser operation stopped. Read the page again before another action."): never => { throw new ToolError(code, message); };
const errorEnvelope = (error: unknown) => ({ error: { code: error instanceof ToolError ? error.code : "page_error", message: "The browser operation did not complete." } });
const SESSION_METHODS = new Set([
  "DOM.enable", "DOM.getDocument", "DOM.getFlattenedDocument", "DOM.describeNode", "DOM.resolveNode", "DOM.getContentQuads", "DOM.getBoxModel", "DOM.scrollIntoViewIfNeeded",
  "Runtime.enable", "Runtime.evaluate", "Runtime.callFunctionOn", "Runtime.releaseObject", "Runtime.releaseObjectGroup", "Runtime.runIfWaitingForDebugger",
  "Page.enable", "Page.getFrameTree", "Page.getLayoutMetrics", "Page.createIsolatedWorld", "Page.addScriptToEvaluateOnNewDocument", "Page.removeScriptToEvaluateOnNewDocument", "Page.setLifecycleEventsEnabled",
  "Network.enable", "Log.enable", "Emulation.setFocusEmulationEnabled",
  "Input.dispatchMouseEvent", "Input.dispatchKeyEvent", "Input.insertText",
]);
const OVERLAY_WAIT_MS = 4_000;
const NOOP = new Set(["Page.bringToFront", "Page.setFontFamilies", "Emulation.setEmulatedMedia", "Target.setAutoAttach"]);

async function semantic(op: Operation): Promise<Target> {
  const current = await target({ ...op.params, tab: op.tab }, op.policy);
  if (current.tabId !== op.tab || current.backendNodeId !== op.target.backendNodeId) fail("not_found");
  if (op.action === "click") {
    const surface = op.surface !== current.backendNodeId ? await surfaceFacts(op.tab, op.surface) : null;
    const reason = submitReason(current.facts) ?? (surface ? submitReason(surface) : null);
    if (reason && !flag(op.params, "submits", true)) wouldSubmit(reason);
    op.surfaceOwn = surface;
    op.pays = await purchaseOf(op.tab, current, surface, surface ? op.surface : undefined);
    // An automatic click never pays: checked again before every input, as the
    // page can rename a button between the dry run and the press.
    if (op.pays.purchase && op.params.unless_pays === true) fail("needs_approval", PAYS);
  }
  // Enter after the text presses the form's default button: one that pays
  // makes the typing a purchase, judged again before every input.
  if (op.action === "type" && op.params.submit === true) {
    op.pays = await pressPays(op.tab, "Enter", current);
    if (op.pays.purchase && op.params.unless_pays === true) fail("needs_approval", "Enter in this field would press a button that pays or buys, so it needs the person's approval on its own card, whatever the automatic-actions choice.");
  }
  if (op.action === "type" && isSensitiveField(current.facts)) fail("sensitive_field", "Chat with Work never types into password, payment or one-time code fields; the person fills those in themselves");
  if (op.action === "type" && !editable(current.facts)) fail("invalid_argument", "that element isn't a field to type in; read the page for the field itself");
  if (op.action === "select") {
    const result = await callOn<any>(op.tab, current.backendNodeId, CHOOSE, [op.params.values, false]);
    // A list the page drew itself (a combobox or listbox) is chosen in by the
    // extension's own clicks; the daemon sends it there before anything left.
    if (result.error === "not_select") fail("unsupported", "not a native list");
    if (result.error === "single") fail("invalid_argument", "that list takes one choice");
    if (result.missing !== undefined) fail("invalid_argument", `“${String(result.missing).slice(0, 100)}” isn't one of its options: ${result.options.join(", ").slice(0, 1000)}`);
    if (result.disabled !== undefined) fail("invalid_argument", "that option can't be chosen");
  }
  return current;
}
async function current(op: Operation): Promise<void> {
  if (active !== op || op.cancelled || isHalted() || op.policy.stopped || Date.now() >= op.deadline) fail("browser_stopped");
  allowedChanges(op.policy);
  if (op.navigated) fail(op.dispatched ? "navigation_started" : "not_found");
  try { await still(op.tab, op.policy); }
  catch (error) {
    const tab = await chrome.tabs.get(op.tab).catch(() => undefined);
    if (op.dispatched && (!tab || (tab.url && tab.url !== op.targetInfo.url))) {
      navigation(op); fail("navigation_started");
    }
    throw error;
  }
  if (!sameDocument(op.document, await documentIdentity(op.tab))) {
    navigation(op); fail(op.dispatched ? "navigation_started" : "not_found");
  }
}
function navigation(op: Operation): void {
  if (active !== op || op.navigated) return;
  op.navigated = true;
  emit({ event: "engine", lease: op.lease, message: { method: op.dispatched ? "Cww.navigationStarted" : "Cww.operationCancelled", params: { completed: op.action === "click" || op.submitSent } } });
}
async function cleanup(op: Operation): Promise<void> {
  clearTimeout(op.timer);
  if (!isAttached(op.tab)) return;
  const options = { cleanup: true, existingOnly: true };
  const work = Promise.all([
    ...Array.from(op.interceptors, objectId => send(op.tab, "Runtime.callFunctionOn", { objectId, functionDeclaration: "function(){ return this.stop(); }", returnByValue: true }, options).catch(() => {})),
    evaluate(op.tab, guardStatus(op.guard, true), options).catch(() => {}),
  ]);
  let timer: ReturnType<typeof setTimeout> | undefined;
  try { await Promise.race([work, new Promise(resolve => { timer = setTimeout(resolve, 250); })]); }
  finally { clearTimeout(timer); }
}
export async function cancelEngine(): Promise<void> {
  generation++;
  const op = active;
  if (!op) return;
  active = undefined; op.cancelled = true;
  const outcome = within(outcomeOf(op), OUTCOME_TOTAL_MS).then((value) => value ?? sentFacts(op));
  ended = { lease: op.lease, outcome };
  emit({ event: "engine", lease: op.lease, message: { method: "Cww.operationCancelled", params: {} } });
  await outcome;
  await cleanup(op);
}
function operation(params: Params): Operation {
  if (!active || typeof params.lease !== "string" || params.lease !== active.lease) fail("not_found");
  return active!;
}
const begin: Method = async (params, policy) => {
  only(params, ["action", "params", "timeout_ms"]);
  if (active || acquiring) fail("busy", "Another browser operation is still running.");
  acquiring = true;
  const admitted = generation;
  try {
    const timeout = integer(params.timeout_ms, "timeout_ms", 1, 14_000, 14_000);
    const started = Date.now(), deadline = started + timeout;
    const action = params.action;
    if (typeof action !== "string" || !["click", "type", "select"].includes(action)) fail("invalid_argument");
    const args = params.params;
    if (!args || typeof args !== "object" || Array.isArray(args)) fail("invalid_argument");
    const input = args as Params;
    only(input, action === "click" ? ["tab", "ref", "dry_run", "submits", "unless_pays"] : action === "type" ? ["tab", "ref", "dry_run", "text", "clear", "submit", "unless_pays"] : ["tab", "ref", "dry_run", "values"]);
    allowedChanges(policy); dryRun(input);
    if (action === "click" || action === "type") flag(input, "unless_pays", false);
    if (action === "type") {
      flag(input, "clear", true); flag(input, "submit", false);
      if (typeof input.text !== "string" || [...input.text].length > 10_000) fail("invalid_argument");
    }
    if (action === "select" && (!Array.isArray(input.values) || !input.values.length || input.values.length > 50 || input.values.some(v => typeof v !== "string"))) fail("invalid_argument");
    const t = await target(input, policy);
    const document = await requireRef(t.tabId, t.backendNodeId);
    const labels: number[] = [];
    if (action === "click") {
      const count = await callOn<number>(t.tabId, t.backendNodeId, LABEL_COUNT);
      for (let i = 0; i < count; i++) { const id = await relatedNode(t.tabId, t.backendNodeId, LABEL_AT, [i]); if (id) labels.push(id); }
    }
    const { targetInfo } = await send(t.tabId, "Target.getTargetInfo");
    if (Date.now() >= deadline) fail("timeout");
    const lease = crypto.randomUUID();
    const op: Operation = { lease, tab: t.tabId, session: `cww-engine-${lease}`, action: action as string, params: input, policy, target: t, document, targetInfo, labels,
      timer: setTimeout(() => { if (active?.lease === lease) void cancelEngine(); }, Math.max(1, deadline - Date.now())), inputQueue: Promise.resolve(), deadline, started, surface: t.backendNodeId, phase: false, trial: false,
      dispatched: false, moved: false, released: false, dialog: false, pressed: false, written: false, submitSent: false, navigated: false, cancelled: false, guard: `__cwwEngine_${lease}`, interceptors: new Set(), commands: 0, bytes: 0 };
    if (generation !== admitted || isHalted() || policy.stopped) { clearTimeout(op.timer); fail("browser_stopped"); }
    active = op;
    // Where to press a surface whose centre something else covers.
    let positions: Record<number, { x: number; y: number }> = {};
    try {
      await current(op); await semantic(op);
      // A field is focused before the engine starts: focusing one can make
      // another extension put its frame in the page (a password manager's
      // menu), and the browser then lets go of the tab. Here that costs only
      // attaching again (cdp.ts); in the middle of the engine's typing it
      // ended the operation.
      if (action === "type" && !dryRun(input)) {
        const here = await callOn<boolean>(t.tabId, t.backendNodeId, "function(){return this.getRootNode().activeElement === this;}");
        if (!here) {
          await send(t.tabId, "DOM.focus", { backendNodeId: t.backendNodeId }).catch(() => {});
          await new Promise((resolve) => setTimeout(resolve, 250));
          await current(op);
        }
      }
      // A covered click is refused here, certainly and by name, before the
      // engine starts; otherwise its retries end in an uncertain timeout.
      if (action === "click") {
        const surfaces = [t.backendNodeId, ...labels];
        positions = await clearOfOverlays(t, policy, surfaces, Date.now() + Math.min(OVERLAY_WAIT_MS, Math.max(0, (deadline - Date.now()) / 2)));
        // A card the control is part of, found by the overlay check.
        for (const surface of surfaces.slice(1)) if (!labels.includes(surface) && labels.length < 8) labels.push(surface);
      }
      await current(op);
    }
    catch (error) { await cancelEngine(); throw error; }
    return { lease, timeout_ms: Math.max(1, op.deadline - Date.now()), tab: op.tab, session: op.session, action, params: input, document, targetInfo, backendNodeId: t.backendNodeId, labelBackendNodeIds: labels, facts: t.facts, positions };
  } finally { acquiring = false; }
};

async function surfaceSafe(op: Operation, x?: number, y?: number): Promise<void> {
  if (op.surface === op.target.backendNodeId) return;
  const valid = await callOn<boolean>(op.tab, op.target.backendNodeId, `function(surface) {
    return surface.isConnected && (${activates.toString()})(surface, this);
  }`, [], [op.surface]);
  if (!valid) fail("not_found");
  if (x === undefined || y === undefined) return;
  const hit = await relatedNode(op.tab, op.surface, LABEL_DESCENDANT_AT_POINT, [{ x, y }]);
  if (hit) {
    const { node } = await send(op.tab, "DOM.describeNode", { backendNodeId: hit, depth: 0, pierce: true });
    const independent = await callOn<boolean>(op.tab, hit, `function(label) {
      for (let node=this; node && node !== label; node=node.assignedSlot ?? node.parentElement ?? node.getRootNode().host ?? null) {
        if(node.matches(${JSON.stringify(INDEPENDENT_CONTROL)})) return true;
      }
      return false;
    }`, [], [op.surface]);
    if (independent) fail("page_error", "Another interactive control is drawn where the click would land. Read the page again.");
    if (node.shadowRoots?.length) fail("page_error", "Another component is drawn where the click would land. Read the page again.");
  }
}
// Focusing the field made the page move focus to a field of its own, as an
// airport or city picker opens its search box: the text goes there, as it
// would for a person typing, only if that field takes text and isn't a
// password, payment or one-time code field. The answer names it.
async function movedFocus(op: Operation): Promise<void> {
  const now = await focused(op.tab, op.policy).catch(() => null);
  if (!now || !editable(now.facts)) fail("page_error", "the page moved focus away from the field when it was focused, to something that doesn't take text; read the page again");
  if (isSensitiveField(now!.facts)) fail("sensitive_field", "the page moved focus to a password, payment or one-time code field, which Chat with Work never types into");
  if (op.typedInto !== undefined && op.typedInto !== now!.backendNodeId) fail("page_error", "focus moved again while typing; read the page again");
  op.typedInto = now!.backendNodeId;
}
async function commandResult(op: Operation, command: Command): Promise<unknown> {
  await current(op);
  const { method, params = {}, sessionId } = command;
  if (!sessionId) {
    switch (method) {
      case "Browser.getVersion": return { protocolVersion: "1.3", product: `Chrome/${navigator.userAgent.match(/(?:Headless)?Chrome\/([\d.]+)/)?.[1] || "0"}`, revision: "", userAgent: navigator.userAgent, jsVersion: "" };
      case "Target.setAutoAttach":
        emit({ event: "engine", lease: op.lease, message: { method: "Target.attachedToTarget", params: { sessionId: op.session, targetInfo: { ...op.targetInfo, attached: true }, waitingForDebugger: false } } });
        return {};
      case "Target.getTargetInfo":
        if (params.targetId && params.targetId !== op.targetInfo.targetId) fail("not_found");
        return { targetInfo: op.targetInfo };
      case "Target.getTargets": return { targetInfos: [op.targetInfo] };
      case "Target.getBrowserContexts": return { browserContextIds: [] };
      case "Target.setDiscoverTargets": case "Browser.setDownloadBehavior": return {};
      default: return fail("invalid_argument");
    }
  }
  if (sessionId !== op.session) fail("not_found");
  if (method === "Cww.typeWritten") {
    if (op.action !== "type" || !op.phase || op.trial || dryRun(op.params)) fail("invalid_argument");
    op.written = true; return {};
  }
  if (method === "Cww.actionPhase" || method === "Cww.trialPhase") {
    const surface = params.surfaceBackendNodeId;
    if (!Number.isSafeInteger(surface) || (surface !== op.target.backendNodeId && !op.labels.includes(surface))) fail("not_found");
    op.surface = surface;
    await semantic(op); await surfaceSafe(op);
    await evaluate(op.tab, guardStatus(op.guard, true));
    await callOn(op.tab, op.target.backendNodeId, INSTALL_ENGINE_GUARD, [op.guard, op.action, flag(op.params, "submits", true)], [surface]);
    op.phase = true; op.trial = method === "Cww.trialPhase";
    return {};
  }
  // Upstream scrolls with DOM.scrollIntoViewIfNeeded, which follows a page's
  // `scroll-behavior: smooth`: an animation a background tab may never run,
  // so the element stayed out of view until the click timed out. Scroll the
  // same element at once instead.
  if (method === "DOM.scrollIntoViewIfNeeded" && (typeof params.objectId === "string" || Number.isSafeInteger(params.backendNodeId))) {
    let objectId = params.objectId as string | undefined;
    if (!objectId) objectId = (await send(op.tab, "DOM.resolveNode", { backendNodeId: params.backendNodeId })).object.objectId;
    await send(op.tab, "Runtime.callFunctionOn", { objectId, functionDeclaration: `function () { if (this.nodeType === 1) this.scrollIntoView({ block: "nearest", inline: "nearest", behavior: "instant" }); }`, returnByValue: true });
    return {};
  }
  // This lease never follows navigation. Do not leave engine code that can
  // initialize automatically in a future, possibly disallowed document.
  if (method === "Page.addScriptToEvaluateOnNewDocument") return { identifier: "cww-current-document-only" };
  if (method === "Page.removeScriptToEvaluateOnNewDocument") return {};
  if (NOOP.has(method)) return {};
  if (!SESSION_METHODS.has(method)) fail("invalid_argument");
  // Never create an all-origin/OOPIF world: subframe actions remain outside
  // the released fixed-tool contract. Main-frame shadow DOM stays supported.
  if (method === "Page.createIsolatedWorld" && params.frameId !== op.document.frame) fail("not_found");
  const expression = method === "Runtime.callFunctionOn" ? params.arguments?.[3]?.value : undefined;
  const interceptor = typeof expression === "string" && expression.includes(".setupHitTargetInterceptor(");
  const scriptInput = typeof expression === "string" && /\.fill\(|\.selectOptions\(/.test(expression);
  const input = method.startsWith("Input.");
  // Upstream trial normally dispatches events behind its own interceptor.
  // A page listener installed earlier can still observe those events. Keep
  // upstream geometry/actionability, but never deliver trial input or hover.
  if (input && op.trial) {
    await semantic(op);
    await surfaceSafe(op, typeof params.x === "number" ? params.x : undefined, typeof params.y === "number" ? params.y : undefined);
    return {};
  }
  if (input || scriptInput) {
    await semantic(op);
    if (op.phase) await surfaceSafe(op, typeof params.x === "number" ? params.x : undefined, typeof params.y === "number" ? params.y : undefined);
  }
  const dispatch = scriptInput || (input && !(method === "Input.dispatchMouseEvent" && params.type === "mouseMoved"));
  if (dispatch && !op.phase) fail("invalid_argument");
  if (dispatch && !op.trial && dryRun(op.params)) fail("invalid_argument");
  if (op.action === "type" && (method === "Input.insertText" || method === "Input.dispatchKeyEvent")) {
    // Once the text went into a field the page moved focus to, every later
    // key goes there too, never back to the first field or anywhere else.
    const destination = op.typedInto ?? op.target.backendNodeId;
    const here = await callOn<boolean>(op.tab, destination, "function(){return this.getRootNode().activeElement === this;}");
    if (!here && op.typedInto !== undefined) fail("page_error", "focus moved again while typing; read the page again");
    if (!here) await movedFocus(op);
    // The first key or text that goes in pins its field, the requested one
    // too: focus the page moves after that is never followed.
    if (op.typedInto === undefined) op.typedInto = destination;
  }
  // A policy update while the asynchronous checks ran wins before input,
  // and again right before it goes, after any wait for the debugger.
  const live = () => {
    if (active !== op || op.cancelled || isHalted() || op.policy.stopped || Date.now() >= op.deadline) fail("browser_stopped");
    allowedChanges(op.policy);
  };
  live();
  const pressing = method === "Input.dispatchMouseEvent" && params.type === "mousePressed";
  if (pressing) {
    if (op.pressed) fail("action_already_dispatched", "A press was already sent. Read the page before another action.");
    op.pressed = true;
  }
  if (method === "Input.dispatchMouseEvent" && params.type === "mouseReleased" && !op.pressed) fail("invalid_argument");
  // What went to the page is recorded as the command goes, once its guard
  // let it, never before: a cancellation while it waited reads nothing that
  // never went. Not after it's answered either: one that timed out may
  // still have reached the page.
  const went = () => {
    if (op.action === "type" && op.written && op.params.submit === true && method === "Input.dispatchKeyEvent" && params.type === "keyDown" && params.key === "Enter") { op.submitSent = true; op.sentPays ??= op.pays; }
    if (pressing && !op.trial) op.sentPays ??= op.pays;
    if (dispatch && !op.trial) op.dispatched = true;
    // A real pointer move reaches the page (hover) without counting as the action.
    if (input && !op.trial && method === "Input.dispatchMouseEvent" && params.type === "mouseMoved") op.moved = true;
    if (dispatch && !op.trial && method === "Input.dispatchMouseEvent" && params.type === "mouseReleased") op.released = true;
  };
  let result: any;
  try {
    // A hover reaches the page too, so it's held to the same last check,
    // without counting as the action.
    result = await send(op.tab, method, params, dispatch || input ? { guard: live, onSent: went } : { onSent: went });
  } catch (error) {
    // A press refused before it went leaves nothing to release.
    if (pressing && refusedBeforeSending(error)) op.pressed = false;
    throw error;
  }
  if (method === "Runtime.releaseObject") op.interceptors.delete(params.objectId);
  if (interceptor && typeof result?.result?.objectId === "string") {
    const objectId = result.result.objectId;
    op.interceptors.add(objectId);
    // A lost transport must not leave an upstream capture listener forever.
    // Install this bounded lifetime before handing its handle to the engine.
    await send(op.tab, "Runtime.callFunctionOn", { objectId, functionDeclaration: "function(ms){ setTimeout(() => this.stop(), ms); }", arguments: [{ value: Math.max(1, op.deadline - Date.now()) }], returnByValue: true }, { cleanup: true, existingOnly: true });
  }
  if (op.cancelled) { await cleanup(op); fail("browser_stopped"); }
  if (op.navigated) fail(op.dispatched ? "navigation_started" : "not_found");
  if (method === "Page.getFrameTree") return { frameTree: { frame: result.frameTree.frame } };
  return result;
}
const command: Method = async (params) => {
  only(params, ["lease", "command"]);
  try {
    const op = operation(params);
    inUse(op.tab);
    const value = params.command as Command;
    if (!value || typeof value !== "object" || !Number.isSafeInteger(value.id) || typeof value.method !== "string") fail("invalid_argument");
    only(value as unknown as Params, ["id", "method", "params", "sessionId"]);
    if (value.params !== undefined && (!value.params || typeof value.params !== "object" || Array.isArray(value.params))) fail("invalid_argument");
    const bytes = new TextEncoder().encode(JSON.stringify(value)).byteLength;
    op.bytes += bytes;
    if (++op.commands > 512 || bytes > 2 * 1024 * 1024 || op.bytes > 16 * 1024 * 1024) fail("too_large");
    if (value.method.startsWith("Input.")) {
      // Playwright sends a mouse sequence concurrently. Preserve wire order
      // through our asynchronous policy checks, while events/Stop stay live.
      const result = op.inputQueue.then(() => commandResult(op, value));
      op.inputQueue = result.catch(() => {});
      return { result: await result };
    }
    return { result: await commandResult(op, value) };
  } catch (error) { return errorEnvelope(error); }
};
const finish: Method = async (params) => {
  only(params, ["lease", "surfaceBackendNodeId"]);
  const op = operation(params);
  try {
    if (params.surfaceBackendNodeId !== op.surface || !op.phase) fail("invalid_argument");
    // Before anything was sent (a dry run, a trial), the target is judged
    // again as it now stands. Once input went, the page answers to it: a
    // "Continue" that now reads "Pay now" is the next step, not what was
    // pressed, so the judgment as the press or Enter went (`op.sentPays`)
    // is the one reported, and the guard's own answer says whether the press landed.
    if (!op.navigated) { await current(op); if (!op.dispatched) { await semantic(op); await surfaceSafe(op); } }
    else if (!op.dispatched || (op.action !== "click" && !op.submitSent)) fail("action_incomplete");
    const blocked = op.navigated ? null : await evaluate<string | null>(op.tab, guardStatus(op.guard, false));
    if (blocked) fail("page_error", blocked);
    const t = op.target;
    const pays = op.sentPays ?? op.pays ?? {};
    // Read before the press, from the document the operation owned: after a
    // navigation the old nodes mean nothing in the new page.
    const surface = op.surfaceOwn ?? null;
    const reason = op.action === "click" ? submitReason(t.facts) ?? (surface ? submitReason(surface) : null) : null;
    const typedInto = op.typedInto !== undefined && op.typedInto !== t.backendNodeId ? await surfaceFacts(op.tab, op.typedInto).catch(() => null) : null;
    const verified = op.action === "type" && !dryRun(op.params) && !op.navigated
      ? await callOn<boolean>(op.tab, op.typedInto ?? t.backendNodeId, VALUE_MATCHES, [op.params.text, flag(op.params, "clear", true)]).then((v) => v === true, () => undefined)
      : undefined;
    const what = { target: described(t.facts),
      ...(surface ? { activation_surface: surface.tag === "label" ? "associated label" : `the ${surface.role || surface.tag} it's part of` } : {}),
      ...(op.action === "click" ? { submits: flag(op.params, "submits", true) || reason !== null, ...(reason ? { reason } : {}), ...pays } : {}),
      ...(typedInto ? { typed_into: described(typedInto) } : {}),
      ...(verified !== undefined ? { verified } : {}),
      ...(op.action === "type" ? { submit: flag(op.params, "submit", false), ...pays } : {}) };
    if (dryRun(op.params)) {
      const shot = await preview({ ...t, backendNodeId: op.surface }, false);
      await current(op);
      return { dry_run: true, ...about(await still(op.tab, op.policy)), ...what, ...shot,
        ...(op.action === "type" ? { text: op.params.text, clear: flag(op.params, "clear", true) } : {}),
        ...(op.action === "select" ? { chosen: op.params.values } : {}) };
    }
    return { dry_run: false, ...what, ...(await settle(op.tab, op.policy, op.started)) };
  } finally { if (active === op) active = undefined; await cleanup(op); }
};
// The daemon cancels an operation the engine couldn't finish, and gets how it
// ended, even when the extension had already cancelled it itself (its timer,
// a navigation).
const cancel: Method = async (params) => {
  only(params, ["lease"]);
  if (active?.lease === params.lease) await cancelEngine();
  const last = ended;
  return last && last.lease === params.lease ? { outcome: await last.outcome } : {};
};
export const engineMethods: Record<string, Method> = { engine_begin: begin, engine_command: command, engine_finish: finish, engine_cancel: cancel };

const EVENTS = new Set(["Runtime.executionContextCreated", "Runtime.executionContextDestroyed", "Runtime.executionContextsCleared", "Page.frameAttached", "Page.frameDetached", "Page.frameNavigated", "Page.frameStartedLoading", "Page.frameStoppedLoading", "Page.lifecycleEvent", "Page.navigatedWithinDocument", "DOM.documentUpdated", "Inspector.detached"]);
chrome.debugger.onEvent.addListener((source, method, params: any) => {
  const op = active;
  if (!op || source.tabId !== op.tab || source.sessionId) return;
  // cdp.ts dismisses every page dialog; an operation only notes that one
  // opened after its input left, for how it ended.
  if (method === "Page.javascriptDialogOpening") { if (op.dispatched) op.dialog = true; return; }
  if (!EVENTS.has(method)) return;
  // Navigation is a terminal boundary. No destination DOM, execution context,
  // network payload or event is passed to the old operation, even if allowed.
  if (method === "Page.frameNavigated" && !params.frame?.parentId && params.frame?.loaderId !== op.document.loader) { navigation(op); return; }
  if (op.navigated || op.cancelled || isHalted() || op.policy.stopped || !op.policy.changes) return;
  if (method === "Runtime.executionContextCreated" && params.context?.auxData?.frameId !== op.document.frame) return;
  if (method.startsWith("Page.frame") && (params.frame?.parentId || (params.frameId && params.frameId !== op.document.frame))) return;
  void still(op.tab, op.policy).then(() => {
    if (active === op && !op.navigated && !op.cancelled && !isHalted() && !op.policy.stopped && op.policy.changes) {
      emit({ event: "engine", lease: op.lease, message: { method, params, sessionId: op.session } });
    }
  }).catch(async () => {
    if (active !== op || op.navigated) return;
    const tab = await chrome.tabs.get(op.tab).catch(() => undefined);
    if (op.dispatched && (!tab || (tab.url && tab.url !== op.targetInfo.url))) navigation(op);
    else if (active === op && !op.navigated) void cancelEngine();
  });
});
chrome.tabs.onRemoved.addListener(tab => { if (active?.tab === tab) navigation(active); });

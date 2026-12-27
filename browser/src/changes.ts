// What the extension does to pages, only while the person allowed actions
// on the computer: open, go back, close, click, type, choose, and fetch a
// file for the daemon to save. Each takes `dry_run`, which checks the call
// and describes it (with a screenshot, the target outlined, for the
// approval card) without doing it.

import {
  about,
  capture,
  elementFacts,
  only,
  refId,
  still,
  tabFor,
  withDialog,
  type Method,
  type Params,
  type Policy,
} from "./actions.js";
import { callOn, cleanUp, evaluateInContext, isolatedContext, relatedNode, send, type SendOptions } from "./cdp.js";
import { isSensitiveField, plainClickable, purchaseReason, submitReason, type ElementFacts } from "./classify.js";
import { ToolError } from "./errors.js";
import { openInGroup, resolveTab } from "./group.js";
import { indicate } from "./presence.js";
import { ACTIVATION_SURFACE, candidatePoints, guardStatus, HIT_TARGET, INSTALL_POINTER_GUARD, LABEL_AT, LABEL_COUNT, LABEL_DESCENDANT_AT_POINT, OVERLAY_CONTROL_AT, POINTER_STATE, SCROLL_TARGET, visiblePoint, type Point, type PointerState } from "./pointer.js";
import { rememberRef } from "./engine-refs.js";
import { fileName, hostOfUrl, siteAllowed } from "./sites.js";
import { after, focused, sameAsShown, showed } from "./positional.js";

const PREVIEW_MAX_BYTES = 120_000;
const TYPE_MAX_CHARS = 10_000;
const DOWNLOAD_MAX_BYTES = 10 * 1024 * 1024;
const LOAD_TIMEOUT_MS = 10_000;

export function allowedChanges(policy: Policy): void {
  if (!policy.changes) {
    throw new ToolError(
      "not_writable",
      "the person allowed Chat with Work only to read in the browser; they can allow actions on their computer",
    );
  }
}

export function dryRun(params: Params): boolean {
  if (params.dry_run !== undefined && typeof params.dry_run !== "boolean") {
    throw new ToolError("invalid_argument", "dry_run must be true or false");
  }
  return params.dry_run === true;
}

export function flag(params: Params, name: string, fallback: boolean): boolean {
  const value = params[name];
  if (value === undefined) return fallback;
  if (typeof value !== "boolean") throw new ToolError("invalid_argument", `${name} must be true or false`);
  return value;
}

function checkUrl(value: unknown, policy: Policy): string {
  if (typeof value !== "string" || value.length > 4096) {
    throw new ToolError("invalid_argument", "url must be an address of up to 4096 characters");
  }
  let url: URL;
  try {
    url = new URL(value);
  } catch {
    throw new ToolError("invalid_argument", "url must be a full address, like https://github.com/");
  }
  if (!siteAllowed(url.href, policy.sites, policy.all_sites, policy.blocked_sites)) {
    throw new ToolError(
      "site_not_allowed",
      `${url.host || url.protocol} isn't on the sites the person allowed for Chat with Work on this computer`,
    );
  }
  return url.href;
}

// Wait for a navigation the call may have started, then answer with where
// the tab is: on an allowed site, its address and title; elsewhere, only
// the site, and nothing from the page.
export async function settle(tabId: number, policy: Policy, started = Date.now()): Promise<object> {
  await new Promise((r) => setTimeout(r, 400));
  while (Date.now() - started < LOAD_TIMEOUT_MS) {
    const tab = await chrome.tabs.get(tabId).catch(() => undefined);
    if (!tab || tab.status === "complete") break;
    await new Promise((r) => setTimeout(r, 150));
  }
  const tab = await chrome.tabs.get(tabId).catch(() => undefined);
  if (!tab) return { tab: tabId, closed: true };
  const url = tab.url ?? tab.pendingUrl ?? "";
  if (!siteAllowed(url, policy.sites, policy.all_sites, policy.blocked_sites)) {
    return {
      tab: tabId,
      allowed: false,
      site: hostOfUrl(url),
      note: "the tab went to a site the person didn't allow; nothing there is read or done",
    };
  }
  return withDialog(tabId, { ...about(tab), loading: tab.status !== "complete" });
}

export interface Target {
  tabId: number;
  backendNodeId: number;
  facts: ElementFacts;
}

// For the functions below that look at a form. A form's named controls
// shadow its own properties (an input named `querySelector` hides the
// method, and `form.querySelector(…)` throws), so a form is only ever asked
// through the prototypes; and never by `instanceof`, which a node of a
// same-origin frame fails. `ownerOf` is a control's form owner (`form="…"`
// included), else the form around an element.
const FORM_HELPERS = `
  const nodeName = (n) => String(Object.getOwnPropertyDescriptor(Node.prototype, "nodeName").get.call(n)).toUpperCase();
  const isForm = (n) => !!n && typeof n === "object" && nodeName(n) === "FORM";
  const ownerOf = (el) => {
    if (!isForm(el) && isForm(el.form)) return el.form;
    return Element.prototype.closest.call(el, "form");
  };
  const all = (scope, selector) => {
    const type = Object.getOwnPropertyDescriptor(Node.prototype, "nodeType").get.call(scope);
    return Array.from((type === 9 ? Document : type === 11 ? DocumentFragment : Element).prototype.querySelectorAll.call(scope, selector));
  };
`;

const FORM_OF = `function () {
  ${FORM_HELPERS}
  const form = ownerOf(this);
  return form ? { method: String(Element.prototype.getAttribute.call(form, "method") || "get").toLowerCase() } : null;
}`;

const SHOWN_TEXT = `function () {
  return String(this.innerText ?? this.textContent ?? "").replace(/\\s+/g, " ").trim().slice(0, 100000);
}`;

// The element a call names, with what the extension needs to judge it.
export async function target(params: Params, policy: Policy): Promise<Target> {
  const backendNodeId = refId(params.ref);
  const tab = await tabFor(params, policy);
  const tabId = tab.id!;
  return { tabId, backendNodeId, facts: await surfaceFacts(tabId, backendNodeId) };
}

// What the extension judges an element by: its tag and attributes, its
// accessible role and name, its form, and, for a control the page drew
// without a role, the text it shows.
export async function surfaceFacts(tabId: number, backendNodeId: number): Promise<ElementFacts> {
  const ax = await send<{ nodes: { backendDOMNodeId?: number; ignored?: boolean; role?: { value?: unknown }; name?: { value?: unknown } }[] }>(
    tabId,
    "Accessibility.getPartialAXTree",
    { backendNodeId, fetchRelatives: false },
  ).catch(() => ({ nodes: [] }));
  const node = ax.nodes.find((n) => n.backendDOMNodeId === backendNodeId) ?? ax.nodes[0];
  const facts = await elementFacts(tabId, backendNodeId, String(node?.role?.value ?? ""), String(node?.name?.value ?? ""));
  facts.form = await callOn<{ method: string } | null>(tabId, backendNodeId, FORM_OF).catch(() => null);
  // A control the page drew without a role has no accessible name of its
  // own; its text is what the reader showed, and what the checks judge, in
  // full (only what's shown back is shortened).
  if (!facts.name.trim() && plainClickable(facts)) {
    facts.name = await callOn<string>(tabId, backendNodeId, SHOWN_TEXT).catch(() => "");
  }
  return facts;
}

// A click said not to submit that would: refused, saying how to ask for it.
export function wouldSubmit(reason: string): never {
  throw new ToolError(
    "would_submit",
    `this click may send, buy, post or delete something (${reason}), so it wasn't made. If that's what the person asked for, call browser_click again with submits: true: they approve it on a card with a screenshot first, unless they allow everything in this chat`,
  );
}

// Whether a click pays or buys, and the amount the page shows for it: on
// the control (or the card it lands on), else a total in its form or near
// it. A payment is always asked about on its own card, naming the amount.
const AMOUNT_NEAR = `function () {
  const AMOUNT = /(?:[€$£¥₹]|\\b(?:EUR|USD|GBP|CHF|SEK|NOK|DKK|PLN|CZK)\\b)\\s?\\d[\\d.,\\u00a0\\u202f ]*\\d|\\d[\\d.,\\u00a0\\u202f ]*\\d?\\s?(?:€|£|\\b(?:EUR|USD|GBP|CHF|SEK|NOK|DKK|PLN|CZK|zł|kr|Kč)\\b)/;
  const TOTAL = /(total|gesamt|summe|totale|importo|montant|importe|amount|to pay|zu zahlen|da pagare|à payer|a pagar|grand)/i;
  const clean = (text) => String(text || "").replace(/[\\s\\u00a0\\u202f]+/g, " ").trim();
  ${FORM_HELPERS}
  const own = clean(this.innerText || this.value || Element.prototype.getAttribute.call(this, "aria-label") || "").match(AMOUNT);
  if (own) return clean(own[0]);
  const scope = ownerOf(this) || Element.prototype.closest.call(this, "[role=dialog], dialog, main, section, aside") || document.body;
  const totals = all(scope, "*").filter((e) => e.children.length <= 3 && TOTAL.test(e.textContent || "") && AMOUNT.test(e.textContent || ""));
  const shown = totals.filter((e) => { const b = e.getBoundingClientRect(); return b.width > 0 && b.height > 0; });
  const best = shown[shown.length - 1];
  const found = best && clean(best.textContent).match(AMOUNT);
  return found ? clean(found[0]) : null;
}`;

export const PAYS = "this click pays or buys something, so it needs the person's approval on its own card, whatever the automatic-actions choice. Nothing was clicked";

// The submit button an element sits inside, if it isn't that button itself.
const SUBMITTER = `function () {
  const parent = this.parentElement;
  const button = parent && Element.prototype.closest.call(parent, "button, input[type=submit], input[type=image]");
  return button && button.form && (button.type === "submit" || button.type === "image") ? button : null;
}`;

// Whether the element's form asks for card details: in the form, or a
// control outside it that names it (`form="…"`).
export const PAYMENT_FORM = `function () {
  ${FORM_HELPERS}
  const CARD = '[autocomplete^="cc-"], [autocomplete*=" cc-"], input[name*="card" i], iframe[src*="stripe" i], iframe[src*="adyen" i], iframe[src*="braintree" i], iframe[title*="payment" i]';
  const form = ownerOf(this);
  if (!form) return false;
  if (Element.prototype.querySelector.call(form, CARD)) return true;
  const controls = Object.getOwnPropertyDescriptor(HTMLFormElement.prototype, "elements").get.call(form);
  return Array.from(controls).some((control) => Element.prototype.matches.call(control, CARD));
}`;

// The button Enter in an input presses (HTML's implicit submission): the
// first submit button in tree order whose form owner is the input's form,
// inside it or outside it with form="…".
const DEFAULT_BUTTON = `function () {
  ${FORM_HELPERS}
  const form = this.form;
  if (!isForm(form)) return null;
  const root = Node.prototype.getRootNode.call(form);
  return all(root, "button, input").find((el) => el.form === form && (nodeName(el) === "BUTTON" ? el.type === "submit" : el.type === "submit" || el.type === "image")) || null;
}`;

export async function purchaseOf(tabId: number, t: Target, surface: ElementFacts | null = null, surfaceId?: number): Promise<{ purchase?: true; amount?: string }> {
  let pays: boolean;
  try {
    pays = await paysOrBuys(tabId, t, surface, surfaceId);
  } catch {
    // A check that failed can't say the press doesn't pay: it counts as
    // one that does, which the person approves on its own card.
    pays = true;
  }
  if (!pays) return {};
  const amount = await callOn<string | null>(tabId, surfaceId ?? t.backendNodeId, AMOUNT_NEAR).catch(() => null);
  return { purchase: true, ...(amount ? { amount: amount.slice(0, 40) } : {}) };
}

async function paysOrBuys(tabId: number, t: Target, surface: ElementFacts | null, surfaceId?: number): Promise<boolean> {
  if (purchaseReason(t.facts) || (surface && purchaseReason(surface))) return true;
  if (submitReason(t.facts) && await callOn<boolean>(tabId, t.backendNodeId, PAYMENT_FORM)) return true;
  // The surface the press lands on counts as much as the element: a radio
  // inside a submit button sends the button's form.
  if (surface && surfaceId !== undefined && submitReason(surface) && await callOn<boolean>(tabId, surfaceId, PAYMENT_FORM)) return true;
  // A press on something inside a submit button (a span with its own click
  // handler) still sends the button's form.
  const submitterId = await relatedNode(tabId, t.backendNodeId, SUBMITTER);
  if (submitterId === undefined || submitterId === surfaceId) return false;
  const submitter = await surfaceFacts(tabId, submitterId);
  return !!purchaseReason(submitter) || (!!submitReason(submitter) && await callOn<boolean>(tabId, submitterId, PAYMENT_FORM));
}

// Whether Enter or Space on what has focus pays or buys, by the same rule
// as a click on it. Enter in an input sends its form as the form's default
// button would, so that button is judged too; only in an input: Enter in a
// textarea or an editor makes a new line. A default button that couldn't
// be looked up may pay, which the person decides. A form without one is
// still sent by Enter (with one field to fill, or by the page's own script),
// so a payment form without a button pays too: one that asks for card
// details, in it or naming it with form="…", even hidden ones.
export async function pressPays(tabId: number, key: string, focus: Target | null): Promise<{ purchase?: true; amount?: string }> {
  if (!focus || (key !== "Enter" && key !== "Space")) return {};
  const own = await purchaseOf(tabId, focus);
  if (own.purchase || key !== "Enter" || focus.facts.tag !== "input") return own;
  let submitter: Target | null;
  try {
    const id = await relatedNode(tabId, focus.backendNodeId, DEFAULT_BUTTON);
    submitter = id === undefined ? null : { tabId, backendNodeId: id, facts: await surfaceFacts(tabId, id) };
  } catch {
    return { purchase: true };
  }
  if (submitter) return purchaseOf(tabId, submitter);
  // A check that failed counts as one that pays.
  const payment = await callOn<boolean>(tabId, focus.backendNodeId, PAYMENT_FORM).catch(() => true);
  if (!payment) return own;
  const amount = await callOn<string | null>(tabId, focus.backendNodeId, AMOUNT_NEAR).catch(() => null);
  return { purchase: true, ...(amount ? { amount: amount.slice(0, 40) } : {}) };
}

// Whether a field holds the text typed (all of it, or ending with it when
// added to). Answers only yes or no, never what the field holds.
export const VALUE_MATCHES = `function (text, clear) {
  const norm = (v) => String(v ?? "").replace(/\\r\\n?/g, "\\n").replace(/[\\u00a0\\u202f]/g, " ");
  const value = norm("value" in this && typeof this.value === "string" ? this.value : this.innerText);
  const want = norm(text);
  return clear ? value === want || value.trim() === want.trim() : value.endsWith(want) || value.trimEnd().endsWith(want.trimEnd());
}`;

export function described(facts: ElementFacts): object {
  return {
    role: facts.role || facts.tag,
    name: facts.name.slice(0, 200),
    tag: facts.tag,
    ...(facts.form ? { in_form: true } : {}),
  };
}

const OUTLINE = `function (on) {
  if (on) {
    this.setAttribute("data-chat-with-work-target", "");
    this.style.setProperty("outline", "3px solid #f97316", "important");
    this.style.setProperty("outline-offset", "2px", "important");
  } else if (this.hasAttribute("data-chat-with-work-target")) {
    this.removeAttribute("data-chat-with-work-target");
    this.style.removeProperty("outline");
    this.style.removeProperty("outline-offset");
  }
}`;

// Bring an element into view at once: never DOM.scrollIntoViewIfNeeded,
// which follows a page's `scroll-behavior: smooth`, an animation a
// background tab may never run (pointer.ts, SCROLL_TARGET).
export async function scrollInstantly(tabId: number, backendNodeId: number, alignment: string | null = null): Promise<void> {
  await callOn(tabId, backendNodeId, SCROLL_TARGET, [alignment]).catch(() => {});
}

// A screenshot with the target outlined, for the approval card.
export async function preview(t: Target, scroll = true): Promise<object> {
  if (scroll) await scrollInstantly(t.tabId, t.backendNodeId);
  await callOn(t.tabId, t.backendNodeId, OUTLINE, [true]).catch(() => {});
  try {
    return await capture(t.tabId, PREVIEW_MAX_BYTES);
  } finally {
    // Take the outline off even if Stop was pressed meanwhile.
    await cleanUp(t.tabId, async (options) => {
      await callOn(t.tabId, t.backendNodeId, OUTLINE, [false], [], options).catch(() => {});
    });
  }
}

// Check the logical target and, only for alternate labels, refuse a painted
// descendant shadow host. Its closed root can hide a different interactive
// control from DOM hit testing; CDP exposes root metadata without page code.
async function surfaceObstruction(t: Target, surface: number, location: Point, options: SendOptions = {}): Promise<string | null> {
  const obstruction = await callOn<string | null>(t.tabId, t.backendNodeId, HIT_TARGET, [location], [surface], options);
  if (obstruction || surface === t.backendNodeId) return obstruction;
  const hit = await relatedNode(t.tabId, surface, LABEL_DESCENDANT_AT_POINT, [location]);
  if (!hit) return null;
  const { node } = await send<{ node: { shadowRoots?: unknown[] } }>(t.tabId, "DOM.describeNode", {
    backendNodeId: hit, depth: 0,
  }, options);
  return node.shadowRoots?.length
    ? "shadow content is drawn over that control's label or card; read the page again and target the control directly"
    : null;
}

// A point inside `surface` where a click reaches it: its centre, or, when
// something else is drawn over the centre (a dock's own handle over its
// links), another visible part of it. Answers why not when no point works,
// with the centre's reason, which names what covers it.
async function uncoveredPoint(t: Target, surface: number, quads: number[][], width: number, height: number, allowed?: () => Promise<boolean>, options: SendOptions = {}): Promise<{ point?: Point; centre?: boolean; reason?: string; stopped?: boolean }> {
  let reason: string | undefined;
  const points = candidatePoints(quads, width, height).slice(0, 40);
  for (const [index, candidate] of points.entries()) {
    if (allowed && !await allowed()) return { stopped: true };
    const obstruction = await surfaceObstruction(t, surface, candidate, options);
    if (!obstruction) return { point: candidate, centre: index === 0 };
    reason ??= obstruction;
  }
  return { reason: reason ?? "that element isn't visible in the viewport" };
}

const CLOSE_WORDS = /(close|dismiss|accept|agree|reject|decline|deny|necessary|essential|got it|ok\b|continue|no thanks|not now|schlie|akzept|ablehn|zustimm|chiudi|accett|rifiut|fermer|accepter|refuser|cerrar|aceptar|rechazar|^×$|^x$|^✕$)/i;

// The controls of what covers `point` (a cookie banner, a dialog): its close,
// accept and reject buttons first, at most three, each with a ref the next
// call can use. Named as the reader names them; never the page's markup.
async function overlayControls(t: Target, point: Point): Promise<string> {
  const found: string[] = [];
  const named: { line: string; close: boolean }[] = [];
  for (let index = 0; index < 12 && named.length < 12; index++) {
    const id = await relatedNode(t.tabId, t.backendNodeId, OVERLAY_CONTROL_AT, [point, index]).catch(() => undefined);
    if (!id) break;
    const ax = await send<{ nodes: { backendDOMNodeId?: number; role?: { value?: unknown }; name?: { value?: unknown } }[] }>(
      t.tabId, "Accessibility.getPartialAXTree", { backendNodeId: id, fetchRelatives: false },
    ).catch(() => ({ nodes: [] }));
    const node = ax.nodes.find((n) => n.backendDOMNodeId === id) ?? ax.nodes[0];
    const role = String(node?.role?.value ?? "button");
    const name = String(node?.name?.value ?? "").replace(/\s+/g, " ").trim().slice(0, 60);
    if (!name) continue;
    await rememberRef(t.tabId, id);
    named.push({ line: `${role} ${JSON.stringify(name)} [ref=e${id}]`, close: CLOSE_WORDS.test(name) });
  }
  for (const item of [...named.filter((n) => n.close), ...named.filter((n) => !n.close)].slice(0, 3)) found.push(item.line);
  return found.length ? ` Its controls: ${found.join(", ")}.` : "";
}

// The element a click on `t` should land on when the control itself can't
// be reached: the clickable card or option it's part of, whose own parts
// cover it (a duration drawn over a flight's card), or around a control that
// has no size of its own (a hidden radio in a styled option). Pointer.ts's
// `activates` says what counts.
// A card whose own parts cover the control (`at` set) counts only when a
// click on it does what a click on the control would (`sameAction`); a
// control with no visible part (`at` null) has no surface of its own to
// press, so the card around it is the only way, as a label is.
async function activationSurfaceOf(t: Target, at: Point | null): Promise<number | undefined> {
  const surface = await relatedNode(t.tabId, t.backendNodeId, ACTIVATION_SURFACE, [at]).catch(() => undefined);
  if (!surface || !at || surface === t.backendNodeId) return surface;
  return await sameAction(t, surface).catch(() => false) ? surface : undefined;
}

// The elements from the control up to, not including, the card, then the
// card. Self-contained, serialized into the extension's world.
const PATH_TO_SURFACE = `function (surface) {
  const path = [];
  for (let element = this; element && path.length < 32; element = element.assignedSlot ?? element.parentElement ?? element.getRootNode().host ?? null) {
    path.push(element);
    if (element === surface) return path;
  }
  return null;
}`;
// What a press on an element does by itself: follow a link, submit or reset
// its form, toggle, focus a field, open a picker or a summary's details.
const OWN_ACTION = `function () {
  if (this instanceof HTMLButtonElement) return !!this.form && this.type !== "button";
  return this.matches('a[href], area[href], input:not([type="hidden"]), select, textarea, summary, label, details, [contenteditable]:not([contenteditable="false"])');
}`;
const PRESS_EVENTS = new Set(["click", "auxclick", "dblclick", "mousedown", "mouseup", "pointerdown", "pointerup", "touchstart", "touchend"]);

// Whether a click on `surface`, the card around the control, does the
// control's action: the control and everything between it and the card
// have no press listener and no action of their own (so a click on the
// control would only reach the card's), and the card has a press listener
// of its own. A flight's card that selects the flight, with a plain
// "Select" button inside, qualifies; a card that opens details while its
// button selects the item does not, nor one whose listener we can't see (a
// page that handles every click from its root), which is refused as covered.
async function sameAction(t: Target, surface: number): Promise<boolean> {
  const contextId = await isolatedContext(t.tabId);
  const { object } = await send<{ object: { objectId: string } }>(t.tabId, "DOM.resolveNode", { backendNodeId: t.backendNodeId, executionContextId: contextId });
  const { object: card } = await send<{ object: { objectId: string } }>(t.tabId, "DOM.resolveNode", { backendNodeId: surface, executionContextId: contextId });
  const held = [object.objectId, card.objectId];
  try {
    // A native label that names this radio or checkbox is its own surface.
    const label = await send<{ result: { value?: boolean } }>(t.tabId, "Runtime.callFunctionOn", {
      objectId: object.objectId, functionDeclaration: "function (surface) { return surface instanceof HTMLLabelElement && surface.control === this; }",
      arguments: [{ objectId: card.objectId }], returnByValue: true,
    });
    if (label.result.value === true) return true;
    const path = await send<{ result: { objectId?: string; subtype?: string } }>(t.tabId, "Runtime.callFunctionOn", {
      objectId: object.objectId, functionDeclaration: PATH_TO_SURFACE, arguments: [{ objectId: card.objectId }], returnByValue: false,
    });
    if (!path.result.objectId || path.result.subtype !== "array") return false;
    held.push(path.result.objectId);
    const { result } = await send<{ result: { name: string; value?: { objectId?: string } }[] }>(t.tabId, "Runtime.getProperties", {
      objectId: path.result.objectId, ownProperties: true,
    });
    const elements = result.filter((p) => /^\d+$/.test(p.name)).sort((a, b) => Number(a.name) - Number(b.name)).map((p) => p.value?.objectId);
    if (elements.length < 2 || elements.some((id) => !id)) return false;
    held.push(...elements as string[]);
    // The page's listeners are read on the page's own handle of the
    // element: Chrome lists only those of the world a handle belongs to.
    // Reading them runs no page code.
    const listens = async (objectId: string) => {
      const { node } = await send<{ node: { backendNodeId: number } }>(t.tabId, "DOM.describeNode", { objectId });
      const { object: page } = await send<{ object: { objectId: string } }>(t.tabId, "DOM.resolveNode", { backendNodeId: node.backendNodeId });
      held.push(page.objectId);
      const { listeners } = await send<{ listeners: { type: string }[] }>(t.tabId, "DOMDebugger.getEventListeners", { objectId: page.objectId, depth: 0 });
      return listeners.some((listener) => PRESS_EVENTS.has(listener.type));
    };
    for (const objectId of elements.slice(0, -1) as string[]) {
      if (await listens(objectId)) return false;
      const own = await send<{ result: { value?: boolean } }>(t.tabId, "Runtime.callFunctionOn", { objectId, functionDeclaration: OWN_ACTION, returnByValue: true });
      if (own.result.value !== false) return false;
    }
    return await listens(elements[elements.length - 1]!);
  } finally {
    for (const objectId of held) await send(t.tabId, "Runtime.releaseObject", { objectId }).catch(() => {});
  }
}

// Why a click wouldn't reach `t` right now, in the extension's own words, or
// null when it would or can't be told: the element's state (hidden, disabled,
// inert, gone), then whether anything is drawn over all of it. `allowed` is
// asked before each read, every hit test included, and again before a reason
// read from the page is returned, so a revocation or the caller's deadline
// meanwhile stops it and nothing it found leaves. For saying
// certainly why an action that sent nothing didn't happen; never Playwright's
// text.
export async function whyNotClickable(t: Target, allowed: () => Promise<boolean>, options: SendOptions = {}): Promise<string | null> {
  if (!await allowed()) return null;
  const state = await callOn<PointerState>(t.tabId, t.backendNodeId, POINTER_STATE, [], [t.backendNodeId], options);
  if (state.reason) return await allowed() ? state.reason : null;
  if (!await allowed()) return null;
  const quads = await send<{ quads: number[][] }>(t.tabId, "DOM.getContentQuads", { backendNodeId: t.backendNodeId }, options)
    .then((answer) => answer.quads, () => null);
  if (!quads) return null;
  if (!visiblePoint(quads, state.width, state.height)) {
    const sized = quads.some((quad) => quad.length === 8 && visiblePoint([quad], Number.MAX_SAFE_INTEGER, Number.MAX_SAFE_INTEGER) !== undefined && Math.abs((quad[4] - quad[0]) * (quad[5] - quad[1])) > 0.99);
    const why = sized
      ? "that element is outside the window even after scrolling, perhaps in a closed panel or a carousel; look with browser_screenshot"
      : "that element has no size on the page: it's hidden, or the page draws it with something else; click what shows instead";
    return await allowed() ? why : null;
  }
  const covered = await uncoveredPoint(t, t.backendNodeId, quads, state.width, state.height, allowed, options);
  if (covered.stopped || !covered.reason) return null;
  return await allowed() ? covered.reason : null;
}

// Adapt Playwright's finite actionability retry and alternating scroll
// alignments (sticky headers), using timer samples instead of rAF, which
// background tabs can suspend. Never retry after dispatching a press.
export async function point(t: Target, policy: Policy): Promise<Point & { surface: number }> {
  const deadline = Date.now() + 4_000;
  const alignments = [null, "center", "end", "start"];
  let reason = "that element isn't visible on the page";
  const surfaces = [t.backendNodeId];
  const labelCount = await callOn<number>(t.tabId, t.backendNodeId, LABEL_COUNT);
  for (let index = 0; index < labelCount; index++) {
    const label = await relatedNode(t.tabId, t.backendNodeId, LABEL_AT, [index]);
    if (label) surfaces.push(label);
  }
  // Where on an alternate surface (a card the control is part of) to press:
  // over the control itself when it shows, so the click lands where a person
  // would put it.
  const over = new Map<number, number[][]>();
  for (let attempt = 0; Date.now() < deadline; attempt++) {
    allowedChanges(policy);
    await still(t.tabId, policy);
    for (let i = 0; i < surfaces.length; i++) {
      const surface = surfaces[i];
      allowedChanges(policy);
      await still(t.tabId, policy);
      const state = await callOn<PointerState>(t.tabId, t.backendNodeId, POINTER_STATE, [], [surface]);
      if (state.reason) {
        reason = state.reason;
        if (surface === t.backendNodeId) await addSurface(t, null, surfaces, over, null);
        continue;
      }
      const alignment = alignments[attempt % alignments.length];
      await scrollInstantly(t.tabId, surface, alignment);
      const quads = async () => (await send<{ quads: number[][] }>(t.tabId, "DOM.getContentQuads", {
        backendNodeId: surface,
      })).quads;
      const before = await quads();
      await new Promise((resolve) => setTimeout(resolve, 50));
      const after = await quads();
      const candidate = visiblePoint(after, state.width, state.height);
      if (!candidate) {
        reason = "that element isn't visible in the viewport";
        if (surface === t.backendNodeId) await addSurface(t, null, surfaces, over, null);
      } else if (JSON.stringify(before) !== JSON.stringify(after)) reason = "that element is still moving";
      else {
        const found = await uncoveredPoint(t, surface, over.get(surface) ?? after, state.width, state.height);
        if (found.point) {
          allowedChanges(policy);
          await still(t.tabId, policy);
          return { ...found.point, surface };
        }
        reason = found.reason!;
        if (surface === t.backendNodeId && !await addSurface(t, candidate, surfaces, over, after)) {
          reason += await overlayControls(t, candidate);
        }
      }
    }
    await new Promise((resolve) => setTimeout(resolve, attempt < 2 ? 100 : 250));
  }
  throw new ToolError("page_error", `Nothing was clicked. ${reason}`);
}

// Add the clickable element `t` is part of as a surface to try, when there
// is one and it's new. `at` is where the control is covered (null: it has no
// visible part); `quads` the control's own, pressed through the surface.
async function addSurface(t: Target, at: Point | null, surfaces: number[], over: Map<number, number[][]>, quads: number[][] | null): Promise<boolean> {
  const surface = await activationSurfaceOf(t, at);
  if (!surface) return false;
  if (!surfaces.includes(surface)) {
    if (surfaces.length >= 9) return false;
    surfaces.push(surface);
  }
  if (quads) over.set(surface, quads);
  return true;
}

// Before the bundled engine clicks: scroll the control, or one of its
// labels, to where a click would actually reach it, clear of fixed and
// sticky layers (a banner along the bottom of the window can cover a form's
// last button), trying the middle of the window too. A control still
// covered when `until` comes is refused here, before anything is sent, so
// the answer is certain and names what covers it and that layer's own
// controls; the engine's own retries would only end in an uncertain
// timeout. A control covered by a part of the clickable card it belongs to,
// or with no visible part inside one, gets that card as another surface
// (added to `surfaces`), pressed over the control. A control that isn't
// ready for another reason (disabled, moving) is left to the engine's waits.
export async function clearOfOverlays(t: Target, policy: Policy, surfaces: number[], until: number): Promise<Record<number, Point>> {
  const alignments = [null, "center", "end", "start"];
  const over = new Map<number, number[][]>();
  let covered: string | null = null;
  // At least one full check runs, however short the budget.
  for (let attempt = 0; attempt === 0 || Date.now() < until; attempt++) {
    let ready = false;
    for (let i = 0; i < surfaces.length; i++) {
      const surface = surfaces[i];
      allowedChanges(policy);
      await still(t.tabId, policy);
      const state = await callOn<PointerState>(t.tabId, t.backendNodeId, POINTER_STATE, [], [surface]);
      if (state.reason) {
        if (surface === t.backendNodeId) await addSurface(t, null, surfaces, over, null);
        continue;
      }
      const alignment = alignments[attempt % alignments.length];
      await scrollInstantly(t.tabId, surface, alignment);
      const quads = await send<{ quads: number[][] }>(t.tabId, "DOM.getContentQuads", { backendNodeId: surface })
        .then((answer) => answer.quads, () => []);
      const centre = visiblePoint(quads, state.width, state.height);
      if (!centre) {
        if (surface === t.backendNodeId) await addSurface(t, null, surfaces, over, null);
        continue;
      }
      ready = true;
      // The padding box the engine measures a position from, read with the
      // quads and again after the search: a surface that moved meanwhile is
      // tried again rather than given an offset from two layouts.
      const padding = () => send<{ model: { padding: number[] } }>(t.tabId, "DOM.getBoxModel", { backendNodeId: surface })
        .then((answer) => answer.model.padding, () => null);
      const before = await padding();
      const alternate = over.get(surface);
      const found = await uncoveredPoint(t, surface, alternate ?? quads, state.width, state.height);
      if (found.point) {
        // The centre is clear: the engine clicks it, as upstream does.
        if (found.centre && !alternate) return {};
        const box = await padding();
        if (!box || !before || JSON.stringify(box) !== JSON.stringify(before)) { covered = "that element is still moving"; continue; }
        const x0 = Math.min(box[0], box[2], box[4], box[6]), y0 = Math.min(box[1], box[3], box[5], box[7]);
        const position = { x: found.point.x - x0, y: found.point.y - y0 };
        if (position.x < 0 || position.y < 0) { covered = "that element is still moving"; continue; }
        return { [surface]: position };
      }
      if (surface === t.backendNodeId && !await addSurface(t, centre, surfaces, over, quads)) {
        covered = found.reason! + await overlayControls(t, centre);
      } else covered ??= found.reason!;
    }
    if (!ready) return {};
    await new Promise((resolve) => setTimeout(resolve, attempt < 2 ? 100 : 250));
  }
  if (covered) throw new ToolError("page_error", `Nothing was clicked. ${covered}`);
  return {};
}

const open: Method = async (params, policy) => {
  only(params, ["url", "tab", "dry_run"]);
  allowedChanges(policy);
  const url = checkUrl(params.url, policy);
  const dry = dryRun(params);
  if (params.tab !== undefined) {
    const tab = await resolveTab(params.tab);
    if (dry) return { dry_run: true, url, tab: tab.id, new_tab: false };
    await indicate(tab.id!).catch(() => {});
    const started = Date.now();
    await chrome.tabs.update(tab.id!, { url });
    return { dry_run: false, new_tab: false, ...(await settle(tab.id!, policy, started)) };
  }
  if (dry) return { dry_run: true, url, new_tab: true };
  const started = Date.now();
  const tab = await openInGroup(url);
  return { dry_run: false, new_tab: true, ...(await settle(tab.id!, policy, started)) };
};

// Going back works from a page off the allowed sites too, so a tab that
// wandered off can come back; nothing of that page is read.
const back: Method = async (params, policy) => {
  only(params, ["tab", "dry_run"]);
  allowedChanges(policy);
  const tab = await resolveTab(params.tab);
  const here = siteAllowed(tab.url ?? "", policy.sites, policy.all_sites, policy.blocked_sites) ? about(tab) : { tab: tab.id, site: hostOfUrl(tab.url ?? "") };
  if (dryRun(params)) return { dry_run: true, ...here };
  const started = Date.now();
  await chrome.tabs.goBack(tab.id!).catch(() => {
    throw new ToolError("page_error", "this tab has nothing to go back to");
  });
  return { dry_run: false, ...(await settle(tab.id!, policy, started)) };
};

const close: Method = async (params, policy) => {
  only(params, ["tab", "dry_run"]);
  allowedChanges(policy);
  if (params.tab === undefined) throw new ToolError("invalid_argument", "tab is required");
  const tab = await resolveTab(params.tab);
  const facts = siteAllowed(tab.url ?? "", policy.sites, policy.all_sites, policy.blocked_sites) ? about(tab) : { tab: tab.id, site: hostOfUrl(tab.url ?? "") };
  if (dryRun(params)) return { dry_run: true, ...facts };
  await chrome.tabs.remove(tab.id!);
  return { dry_run: false, closed: true, ...facts };
};

const click: Method = async (params, policy) => {
  only(params, ["tab", "ref", "submits", "dry_run", "unless_pays"]);
  allowedChanges(policy);
  const saysSubmits = flag(params, "submits", true);
  const unlessPays = flag(params, "unless_pays", false);
  const dry = dryRun(params);
  const t = await target(params, policy);
  const reason = submitReason(t.facts);
  if (!saysSubmits && reason) wouldSubmit(reason);
  const { surface, ...location } = await point(t, policy);
  // Re-read submission classification after waiting: a disabled/navigation
  // control may have become a submit button meanwhile. A card the click
  // lands on is judged too.
  const current = await target(params, policy);
  const surfaceOwn = surface !== t.backendNodeId ? await surfaceFacts(t.tabId, surface) : null;
  const currentReason = submitReason(current.facts) ?? (surfaceOwn ? submitReason(surfaceOwn) : null);
  if (!saysSubmits && currentReason) wouldSubmit(currentReason);
  const what = { target: described(current.facts),
    ...(surfaceOwn ? { activation_surface: surfaceOwn.tag === "label" ? "associated label" : `the ${surfaceOwn.role || surfaceOwn.tag} it's part of` } : {}),
    submits: currentReason !== null || saysSubmits, ...(currentReason ? { reason: currentReason } : {}),
    ...await purchaseOf(t.tabId, current, surfaceOwn, surfaceOwn ? surface : undefined) };
  // An automatic click never pays, judged again right before the press: the
  // page may have renamed the button since the dry run.
  if (unlessPays && what.purchase) throw new ToolError("needs_approval", PAYS);
  if (dry) {
    const shot = await preview({ ...current, backendNodeId: surface }, false);
    const now = await still(t.tabId, policy);
    allowedChanges(policy);
    return { dry_run: true, ...about(now), ...what, ...shot };
  }
  const started = Date.now();
  await pressAt(t, policy, surface, location, 1, unlessPays ? async () => {
    const now = await target(params, policy);
    const own = surface !== now.backendNodeId ? await surfaceFacts(now.tabId, surface) : null;
    if ((await purchaseOf(now.tabId, now, own, own ? surface : undefined)).purchase) throw new ToolError("needs_approval", PAYS);
  } : undefined);
  return { dry_run: false, ...what, ...(await settle(t.tabId, policy, started)) };
};

// Press `surface` of `t` at `location` once, as the click tool does: a
// guard against a layout change during dispatch, a hover, then a recheck
// that nothing now covers the point and the control is still ready before
// the press. Never retried after the press is sent. `ready` is asked
// right before each press goes, after every wait for the debugger (its
// guard): it throws to keep the press from going. A press that may have
// reached the page is released, after Stop, a refusal or its own timeout
// too, unless the browser let go of the tab first.
export async function pressAt(t: Target, policy: Policy, surface: number, location: Point, clicks = 1, beforePress?: (count: number) => Promise<void>, ready?: () => void): Promise<void> {
  const key = `__cwwPointer_${crypto.randomUUID()}`;
  const document = await mainDocument(t.tabId);
  const contextId = await isolatedContext(t.tabId);
  const obstruction = await callOn<string | null>(t.tabId, t.backendNodeId, INSTALL_POINTER_GUARD, [key, location], [surface]);
  if (obstruction) throw new ToolError("page_error", obstruction);
  const mouse = (type: string, extra: object = {}, options: SendOptions = {}) =>
    send(t.tabId, "Input.dispatchMouseEvent", { type, ...location, button: "left", clickCount: 1, ...extra }, options);
  // The release of a press that may have reached the page: sent even after
  // Stop, and to a tab that stopped answering, but only in the attachment
  // the press went through.
  const release = (count: number) => mouse("mouseReleased", { buttons: 0, clickCount: count }, { cleanup: true, existingOnly: true, evenIfStalled: true });
  try {
    await mouse("mouseMoved", { button: "none", clickCount: 0 });
    // Hover may reveal a menu/overlay. Recheck before pressing, and keep the
    // capture guard for a layout change during dispatch itself.
    allowedChanges(policy);
    await still(t.tabId, policy);
    const moved = await surfaceObstruction(t, surface, location);
    if (moved) throw new ToolError("page_error", moved);
    const state = await callOn<PointerState>(t.tabId, t.backendNodeId, POINTER_STATE, [], [surface]);
    if (state.reason) throw new ToolError("page_error", state.reason);
    // A hover can rename what's under the pointer ("Continue" to "Pay now").
    await beforePress?.(1);
    for (let count = 1; count <= clicks; count++) {
      if (count > 1) {
        // A double click's first press may have opened another page: the
        // second goes only to the document and site that were checked.
        const now = await mainDocument(t.tabId).catch(() => null);
        if (!now || now.loaderId !== document.loaderId) {
          throw new ToolError("page_error", "the first click of the double click opened another page, so the second wasn't sent; look again");
        }
        await still(t.tabId, policy);
        // And so can the first press.
        await beforePress?.(count);
      }
      // Whether the press went: one that failed before it did (refused, or
      // the tab stalled just before) has nothing to release.
      let went = false;
      try {
        await mouse("mousePressed", { buttons: 1, clickCount: count }, { ...(ready ? { guard: ready } : {}), onSent: () => { went = true; } });
      } catch (error) {
        // A press that timed out may still have reached the page: it's
        // released all the same, the tab stalled or not. A tab that stopped
        // answering may take its time, so that release isn't waited for.
        if (went) {
          const releasing = release(count).catch(() => {});
          if (!(error instanceof ToolError && error.code === "timeout")) await releasing;
        }
        throw error;
      }
      await release(count);
    }
    // Navigation destroys the old isolated context, which is normal after a
    // successful link click. A surviving guard reports intercepted events.
    const blocked = await guardResult(t.tabId, contextId, document, key);
    if (blocked) throw new ToolError("page_error", blocked);
  } finally {
    await cleanUp(t.tabId, async (options) => {
      await evaluateInContext(t.tabId, contextId, guardStatus(key, true), { ...options, existingOnly: true }).catch(() => {});
    }, { existingOnly: true });
  }
}

interface MainDocument { id: string; loaderId: string }

async function mainDocument(tabId: number): Promise<MainDocument> {
  const { frameTree } = await send<{ frameTree: { frame: MainDocument } }>(tabId, "Page.getFrameTree");
  return frameTree.frame;
}

// Only called after the single press/release completed. A missing old world
// is expected if that click replaced its document. Other debugger failures,
// and a guard's real refusal in the surviving document, must remain errors.
async function guardResult(tabId: number, contextId: number, before: MainDocument, key: string): Promise<string | null> {
  try {
    return await evaluateInContext<string | null>(tabId, contextId, guardStatus(key, false));
  } catch (error) {
    if (!missingEvaluationContext(error)) throw error;
    const after = await mainDocument(tabId);
    if (!before.loaderId || !after.loaderId ||
        (before.id === after.id && before.loaderId === after.loaderId)) throw error;
    return null;
  }
}

function missingEvaluationContext(error: unknown): boolean {
  const prefix = "Runtime.evaluate: ";
  if (!(error instanceof ToolError) || error.code !== "page_error" || !error.message.startsWith(prefix)) return false;
  try {
    const detail = JSON.parse(error.message.slice(prefix.length));
    return detail?.code === -32000 && [
      "Cannot find context with specified id", "Execution context was destroyed", "Execution context was destroyed.",
    ].includes(detail.message);
  } catch {
    return false;
  }
}

const TEXT_TYPES = new Set(["", "text", "search", "email", "url", "tel", "number", "password"]);

export function editable(facts: ElementFacts): boolean {
  const type = (facts.attrs.type ?? "").toLowerCase();
  return (
    (facts.tag === "input" && TEXT_TYPES.has(type)) ||
    facts.tag === "textarea" ||
    (facts.attrs.contenteditable !== undefined && facts.attrs.contenteditable !== "false") ||
    ["textbox", "searchbox", "combobox", "spinbutton"].includes(facts.role)
  );
}

const SELECT_CONTENTS = `function (clear) {
  this.focus();
  if (typeof this.select === "function" && clear) { this.select(); return; }
  if (typeof this.setSelectionRange === "function") {
    const end = (this.value || "").length;
    this.setSelectionRange(clear ? 0 : end, end);
    return;
  }
  const range = document.createRange();
  range.selectNodeContents(this);
  if (!clear) range.collapse(false);
  const selection = getSelection();
  selection.removeAllRanges();
  selection.addRange(range);
}`;

const TYPE_PAYS = "Enter in this field would press a button that pays or buys, so it needs the person's approval on its own card, whatever the automatic-actions choice";

// Whether the element has focus, through shadow roots.
const HAS_FOCUS = `function () {
  const root = Node.prototype.getRootNode.call(this);
  return root.activeElement === this;
}`;

// Why a bound key wasn't judged: it never reached the element's window or
// its frames, so it may have gone, but not where it was checked.
export const KEY_ELSEWHERE = "the key went somewhere other than where it was checked (a frame the page moved focus into, say)";
// Why a bound key's outcome isn't known: reading it back failed, so it may
// have been held back, or may have gone.
export const KEY_UNREAD = "the key's check couldn't be read back";

// Whether a bound key's outcome (KeyBinding.held) can't say what it did.
export function untold(held: string | null | undefined): boolean {
  return held === KEY_ELSEWHERE || held === KEY_UNREAD;
}

// A key the debugger sends goes to whatever has focus when the page gets it,
// and the page runs while the extension judges what the key would press. So
// an automatic Enter or Space is bound in the page itself, in the
// extension's own world: installed before the last judgment, it notes what
// that judgment depends on (where focus is, the element, the form's default
// button and what names it, whether the form takes card details, a submit
// button around the element) and watches it. When the key arrives it's let
// through only if it goes to that element and none of that changed since,
// so the state the page acts on is the one judged; otherwise it's stopped
// before the page's own listeners and its default action (a form sent, a
// button pressed). Decided once, on the key's own keydown, for the rest of
// that key, and no other key: a person's Tab still goes. `this` is the
// element, or nothing when nothing has focus.
// Answers why it can't be bound now (focus isn't on the element), or null.
export const INSTALL_KEY_GUARD = `function (name, key) {
  ${FORM_HELPERS}
  const paymentForm = ${PAYMENT_FORM};
  const defaultButton = ${DEFAULT_BUTTON};
  const element = this && typeof this === "object" && this.nodeType === 1 ? this : null;
  const doc = element ? element.ownerDocument : document;
  const win = doc.defaultView;
  const rootOf = (node) => Node.prototype.getRootNode.call(node);
  const safe = (read) => { try { return read(); } catch { return "failed"; } };
  if (element && rootOf(element).activeElement !== element) return "focus";
  // Where the key goes, as the element's document sees it (a shadow root's
  // host for an element inside one).
  const goesTo = doc.activeElement;
  const around = (el) => {
    const parent = el.parentElement;
    return parent ? Element.prototype.closest.call(parent, "button, input[type=submit], input[type=image]") : null;
  };
  const facts = () => element ? [safe(() => defaultButton.call(element)), safe(() => paymentForm.call(element)), safe(() => around(element))] : [];
  const judged = facts();
  // Changes delivered to the observer already, and (takeRecords) those not yet.
  let changed = false;
  const observer = new MutationObserver(() => { changed = true; });
  const watch = (node, options) => { if (node && typeof node === "object" && node.nodeType === 1) observer.observe(node, options); };
  const whole = { subtree: true, childList: true, attributes: true, characterData: true };
  const named = (el) => {
    if (!el || typeof el !== "object" || el.nodeType !== 1) return;
    watch(el, whole);
    const labels = safe(() => el.labels);
    if (labels && typeof labels === "object") for (const label of Array.from(labels)) watch(label, whole);
    const ids = String(Element.prototype.getAttribute.call(el, "aria-labelledby") || "").split(/\\s+/).filter(Boolean);
    for (const id of ids) watch(safe(() => rootOf(el).getElementById(id)), whole);
  };
  if (element) {
    named(element);
    named(judged[0]);
    named(judged[2]);
    const form = safe(() => ownerOf(element));
    if (form !== judged[0] && form !== judged[2]) watch(form, { attributes: true });
  }
  let moved = false;
  // The key goes to the frame that has focus when it arrives, so the page's
  // own frames are watched too: any that are there whenever focus moves.
  const windows = new Set();
  let result;
  const listener = (event) => {
    if (!event.isTrusted || event.key !== key) return;
    if (result === undefined) {
      if (event.type !== "keydown") return;
      result = decide(event);
      quiet();
    }
    if (result) {
      event.preventDefault();
      event.stopPropagation();
      event.stopImmediatePropagation();
    }
  };
  const events = ["keydown", "keypress", "keyup"];
  const onFocus = () => { moved = true; cover(win); };
  const cover = (w) => {
    try { if (!w.document) return; } catch { return; }
    if (!windows.has(w)) {
      windows.add(w);
      w.addEventListener("focusin", onFocus, true);
      w.addEventListener("focusout", onFocus, true);
      for (const type of events) w.addEventListener(type, listener, { capture: true, passive: false });
    }
    for (let i = 0; i < w.frames.length; i++) cover(w.frames[i]);
  };
  // A frame covered while it was the page's own may since have gone to
  // another site, where touching its window throws: the others still go.
  const off = (w, type, handler) => { try { w.removeEventListener(type, handler, true); } catch {} };
  const quiet = () => {
    observer.disconnect();
    for (const w of windows) {
      off(w, "focusin", onFocus);
      off(w, "focusout", onFocus);
    }
  };
  const decide = (event) => {
    if (moved || event.target !== goesTo || (element && rootOf(element).activeElement !== element)) return "the page moved focus";
    if (changed || observer.takeRecords().length) return "the page changed what the key would press";
    const now = facts();
    if (now.some((value, index) => value !== judged[index])) return "the page changed what the key would press";
    return null;
  };
  // A key no listener here saw went elsewhere (a frame of another site), or
  // the page's own listener took it first: never one judged.
  const outcome = () => result === undefined ? ${JSON.stringify(KEY_ELSEWHERE)} : result;
  const stop = () => {
    try {
      quiet();
      for (const w of windows) for (const type of events) off(w, type, listener);
    } finally {
      clearTimeout(timer);
      delete globalThis[name];
    }
    return outcome();
  };
  // Never a lasting key blocker, even if the extension never comes back.
  let timer = setTimeout(stop, 15000);
  // Right before the key goes: the binding still stands (or this isn't
  // there to call), and now lasts as long as the key's press and release
  // may take to arrive (15 seconds each).
  const arm = () => { clearTimeout(timer); timer = setTimeout(stop, 40000); return true; };
  cover(win);
  globalThis[name] = { stop, arm, result: outcome };
  return null;
}`;

export interface KeyBinding {
  // Why the page held the key back, or null when it let it through;
  // KEY_ELSEWHERE or KEY_UNREAD (untold) when that isn't known.
  held(): Promise<string | null>;
  // Right before the key goes: refuses it once the binding has expired.
  arm(): Promise<void>;
  stop(): Promise<void>;
}

// One bound key at a time in a tab: a binding judges the first such key to
// arrive, so another call's key must not be the one it judges.
const keyTurns = new Map<number, Promise<void>>();

// A call that runs out of time while it waits gives its turn up at once: the
// next key waits only for the ones before it.
async function keyTurn(tabId: number, deadline?: number): Promise<() => void> {
  const before = keyTurns.get(tabId) ?? Promise.resolve();
  let release!: () => void;
  const mine = new Promise<void>((done) => { release = done; });
  const turn = before.then(() => mine);
  keyTurns.set(tabId, turn);
  const done = () => {
    release();
    if (keyTurns.get(tabId) === turn) keyTurns.delete(tabId);
  };
  let timer: ReturnType<typeof setTimeout> | undefined;
  try {
    await Promise.race([
      before,
      ...(deadline === undefined ? [] : [new Promise<never>((_, reject) => {
        timer = setTimeout(() => reject(new ToolError("page_error", KEY_LATE)), Math.max(0, deadline - Date.now()));
      })]),
    ]);
  } catch (error) {
    // Still behind the keys before it: `turn` ends when they have.
    release();
    void turn.then(() => { if (keyTurns.get(tabId) === turn) keyTurns.delete(tabId); });
    throw error;
  } finally {
    clearTimeout(timer);
  }
  return done;
}

// `deadline`: when the call's caller stops waiting (ms since the epoch),
// which the standalone route sends with an automatic key and every typing
// (direct/tools.ts).
export function deadlineOf(params: Params): number | undefined {
  const deadline = params.deadline;
  if (deadline === undefined) return undefined;
  if (typeof deadline !== "number" || !Number.isFinite(deadline)) throw new ToolError("invalid_argument", "deadline must be a time in milliseconds");
  return deadline;
}

const KEY_EXPIRED = "the last check before the key took too long, so the key wasn't sent; look again";
// Past the call's deadline its caller has stopped waiting: no key goes then.
const KEY_LATE = "the call's time ran out before the key could go, so it wasn't sent; look again";
const TYPE_LATE = "the call's time ran out before typing, so nothing was typed and the field wasn't changed; look again";
const TYPE_LATE_CLEARED = "the call's time ran out once the field's old contents were deleted, so the field may now be empty and the text wasn't typed; look again";

// Bind `key` (a KeyboardEvent key, "Enter" or " ") to the element
// `backendNodeId`, or to nothing focused, before the last judgment of what
// it presses (INSTALL_KEY_GUARD). `notFocused` is the refusal when focus
// already isn't there. Waits for any other bound key in the tab to finish.
// `deadline` (ms since the epoch) is when the caller stops waiting: the key
// never goes after it, nor waits its turn past it.
export async function bindKey(tabId: number, backendNodeId: number | null, key: string, notFocused: string, deadline?: number): Promise<KeyBinding> {
  const release = await keyTurn(tabId, deadline);
  const name = `__cwwKeys_${crypto.randomUUID()}`;
  let contextId: number | null = null;
  const stop = async () => {
    try {
      if (contextId !== null) {
        const id = contextId;
        await cleanUp(tabId, async (options) => {
          await evaluateInContext(tabId, id, guardStatus(name, true), { ...options, existingOnly: true }).catch(() => {});
        }, { existingOnly: true });
      }
    } finally {
      release();
    }
  };
  let document: MainDocument;
  let refused: string | null;
  try {
    document = await mainDocument(tabId);
    contextId = await isolatedContext(tabId);
    refused = backendNodeId === null
      ? await evaluateInContext<string | null>(tabId, contextId, `(${INSTALL_KEY_GUARD}).call(null, ${JSON.stringify(name)}, ${JSON.stringify(key)})`)
      : await callOn<string | null>(tabId, backendNodeId, INSTALL_KEY_GUARD, [name, key]);
  } catch (error) {
    await stop();
    throw error;
  }
  if (refused) {
    await stop();
    throw new ToolError("page_error", notFocused);
  }
  const id = contextId;
  const arm = async () => {
    const armed = await evaluateInContext<boolean | null>(tabId, id, `globalThis[${JSON.stringify(name)}]?.arm() ?? null`);
    if (armed !== true) throw new ToolError("page_error", KEY_EXPIRED);
    // Last, as nothing is awaited between the guard's end and the key.
    if (deadline !== undefined && Date.now() >= deadline) throw new ToolError("page_error", KEY_LATE);
  };
  // A read that failed says neither that the key was held back nor that it
  // went: its outcome is unknown.
  return { held: () => guardResult(tabId, id, document, name).catch(() => KEY_UNREAD), arm, stop };
}

// One key, down then up. Its press goes only if `guard` lets it, checked
// as it's sent, and one that went is always released, as a pointer's press
// is (pressAt), even when its own answer timed out: never a key left down.
export async function keystroke(tabId: number, key: Record<string, unknown>, down: Record<string, unknown>, guard?: () => void | Promise<void>, onSent?: () => void): Promise<void> {
  let went = false;
  const release = () => send(tabId, "Input.dispatchKeyEvent", { type: "keyUp", ...key }, { cleanup: true, existingOnly: true, evenIfStalled: true });
  try {
    await send(tabId, "Input.dispatchKeyEvent", { type: "keyDown", ...down, ...key }, { ...(guard ? { guard } : {}), onSent: () => { went = true; onSent?.(); } });
  } catch (error) {
    if (went) {
      const releasing = release().catch(() => {});
      if (!(error instanceof ToolError && error.code === "timeout")) await releasing;
    }
    throw error;
  }
  await release();
}

// Puts `text` in the field `t`, over what's there when `clear`. Past
// `deadline` (deadlineOf) nothing that changes the field goes: each such
// step checks it at the moment it's sent. A Delete that went is still
// released, and once it went the field may be empty, which the refusal
// says; the text then isn't typed into it.
export async function fillField(t: Target, text: string, clear: boolean, deadline?: number): Promise<void> {
  let cleared = false;
  const inTime = () => {
    if (deadline === undefined || Date.now() < deadline) return;
    throw new ToolError("page_error", cleared ? TYPE_LATE_CLEARED : TYPE_LATE);
  };
  inTime();
  await send(t.tabId, "DOM.focus", { backendNodeId: t.backendNodeId }).catch(() => {});
  await callOn(t.tabId, t.backendNodeId, SELECT_CONTENTS, [clear]);
  // In a rich-text editor, text typed over a selection takes the selection's
  // formatting, so replacing a bold line typed everything bold. Delete the
  // old contents first, as a person replacing them would, then type.
  const rich = t.facts.tag !== "input" && t.facts.tag !== "textarea";
  if (clear && (rich || text.length === 0)) {
    await keystroke(t.tabId, { key: "Delete", code: "Delete", windowsVirtualKeyCode: 46 }, {}, inTime, () => { cleared = true; });
  }
  if (text.length > 0) await send(t.tabId, "Input.insertText", { text }, { guard: inTime });
}

const type: Method = async (params, policy) => {
  // `preflight`: the check right before an automatic typing into what has
  // focus, which must not replace what the card showed.
  // `unless_pays`: an automatic typing whose Enter would pay is refused, by
  // the field's form as it is right before the key.
  only(params, ["tab", "ref", "text", "submit", "clear", "dry_run", "unless_pays", "deadline", ...(params.ref === undefined ? ["preflight"] : [])]);
  allowedChanges(policy);
  const unlessPays = flag(params, "unless_pays", false);
  const deadline = deadlineOf(params);
  const text = params.text;
  if (typeof text !== "string" || Array.from(text).length > TYPE_MAX_CHARS) {
    throw new ToolError("invalid_argument", `text must be a string of up to ${TYPE_MAX_CHARS} characters`);
  }
  const submit = flag(params, "submit", false);
  const clear = flag(params, "clear", true);
  const dry = dryRun(params);
  // Without a ref, into whatever has focus (reached with Tab or a click by
  // position), under the same refusals.
  let t: Target;
  if (params.ref === undefined) {
    const tab = await tabFor(params, policy);
    const now = await focused(tab.id!, policy);
    if (!now) throw new ToolError("invalid_argument", "nothing has focus: give a ref, or move focus with Tab or a click first");
    t = now;
  } else {
    t = await target(params, policy);
  }
  if (isSensitiveField(t.facts)) {
    throw new ToolError(
      "sensitive_field",
      "Chat with Work never types into password, payment or one-time code fields; the person fills those in themselves",
    );
  }
  if (!editable(t.facts)) throw new ToolError("invalid_argument", "that element isn't a field to type in");
  // Enter after the text presses the form's default button: one that pays
  // makes this typing a purchase, as a click on that button would be.
  const pays = submit ? await pressPays(t.tabId, "Enter", t) : {};
  const what = { target: described(t.facts), text, submit, clear, ...pays };
  const intoFocus = params.ref === undefined;
  if (dry) {
    const shot = await preview(t);
    const now = await still(t.tabId, policy);
    if (intoFocus) showed(t.tabId, "type", params, [t.backendNodeId]);
    return { dry_run: true, ...about(now), ...what, ...shot };
  }
  // Into the field the card showed, not one focus moved to since.
  if (intoFocus) sameAsShown(t.tabId, "type", params, [t.backendNodeId]);
  if (unlessPays && pays.purchase) throw new ToolError("needs_approval", `${TYPE_PAYS}. Nothing was typed`);
  await fillField(t, text, clear, deadline);
  const verified = await callOn<boolean>(t.tabId, t.backendNodeId, VALUE_MATCHES, [text, clear]).then((v) => v === true, () => undefined);
  const started = Date.now();
  if (submit) {
    // An automatic Enter never pays, judged again right before it goes,
    // after any wait for the debugger (the key's guard): the page may have
    // renamed its button, or moved focus, as the text went in. And it's
    // bound in the page to the field as judged (bindKey), since the page
    // still runs between that judgment and the key's arrival.
    const LEFT = "focus left the field as the text went in, so Enter wasn't pressed; look again";
    const judged = unlessPays ? async () => {
      const focusedStill = await callOn<boolean>(t.tabId, t.backendNodeId, HAS_FOCUS).catch(() => false);
      if (!focusedStill) throw new ToolError("page_error", LEFT);
      const now = { ...t, facts: await surfaceFacts(t.tabId, t.backendNodeId) };
      if ((await pressPays(t.tabId, "Enter", now)).purchase) throw new ToolError("needs_approval", `${TYPE_PAYS}. The text was typed, Enter wasn't pressed`);
      await bound!.arm();
    } : undefined;
    const bound = unlessPays ? await bindKey(t.tabId, t.backendNodeId, "Enter", LEFT, deadline) : null;
    // Without a binding, whose arm() checks it, the deadline still holds.
    const enterInTime = () => {
      if (deadline !== undefined && Date.now() >= deadline) throw new ToolError("page_error", "the call's time ran out before Enter could go; the text was typed, Enter wasn't pressed. Look again");
    };
    try {
      const enter = { key: "Enter", code: "Enter", windowsVirtualKeyCode: 13, nativeVirtualKeyCode: 13 };
      await keystroke(t.tabId, enter, { text: "\r" }, judged ?? enterInTime);
      const held = await bound?.held();
      if (untold(held)) throw new ToolError("page_error", `${held}, so what it did can't be told; the text was typed. Look again`);
      if (held) throw new ToolError("page_error", `${held} right as Enter went, so the page never got it; the text was typed, Enter wasn't pressed. Look again`);
    } finally {
      await bound?.stop();
    }
  }
  // Checked by reading the field back (before Enter could clear it).
  // Typing into focus comes from acting by position: answer with a fresh
  // picture to point at next.
  return { dry_run: false, target: what.target, submit, ...(verified === undefined ? {} : { verified }), ...(await (intoFocus ? after(t.tabId, policy, started) : settle(t.tabId, policy, started))) };
};

export const CHOOSE = `function (values, apply) {
  if (!(this instanceof HTMLSelectElement)) return { error: "not_select" };
  const options = Array.from(this.options);
  const chosen = [];
  for (const value of values) {
    const option = options.find((o) => o.value === value || o.label.trim() === value || o.text.trim() === value);
    if (!option) return { missing: value, options: options.slice(0, 50).map((o) => o.label.trim() || o.value) };
    if (option.disabled) return { disabled: value };
    chosen.push(option);
  }
  if (!this.multiple && chosen.length > 1) return { error: "single" };
  if (apply) {
    for (const option of options) option.selected = chosen.includes(option);
    this.dispatchEvent(new Event("input", { bubbles: true }));
    this.dispatchEvent(new Event("change", { bubbles: true }));
  }
  return { chosen: chosen.map((o) => o.label.trim() || o.value) };
}`;

const select: Method = async (params, policy) => {
  only(params, ["tab", "ref", "values", "dry_run"]);
  allowedChanges(policy);
  const values = params.values;
  if (!Array.isArray(values) || values.length === 0 || values.length > 50 || !values.every((v) => typeof v === "string")) {
    throw new ToolError("invalid_argument", "values must be 1 to 50 option values or labels");
  }
  const dry = dryRun(params);
  const t = await target(params, policy);
  const result = await callOn<any>(t.tabId, t.backendNodeId, CHOOSE, [values, !dry]);
  if (result?.error === "not_select") return chooseInDrawnList(t, values as string[], dry, policy);
  if (result?.error === "single") throw new ToolError("invalid_argument", "that list takes one choice");
  if (result?.missing !== undefined) {
    throw new ToolError(
      "invalid_argument",
      `“${String(result.missing).slice(0, 100)}” isn't one of its options: ${result.options.join(", ").slice(0, 1000)}`,
    );
  }
  if (result?.disabled !== undefined) throw new ToolError("invalid_argument", "that option can't be chosen");
  const what = { target: described(t.facts), chosen: result.chosen };
  if (dry) {
    const shot = await preview(t);
    const now = await still(t.tabId, policy);
    return { dry_run: true, ...about(now), ...what, ...shot };
  }
  const now = await still(t.tabId, policy);
  return withDialog(t.tabId, { dry_run: false, ...about(now), ...what });
};

// A list the page drew itself: a combobox (a button or a field that opens a
// list of options), a listbox, or a menu. Chosen in as a person would: open
// it with a click (typing the value first into a field that filters its
// list), then click each option, with every check a click has. Options are
// matched by their accessible text, exactly first, then ignoring case, then
// by how it starts.
const OPTIONS_OF = `function (values) {
  const own = (id) => id ? this.ownerDocument.getElementById(id) : null;
  const ids = [this.getAttribute("aria-controls"), this.getAttribute("aria-owns"), this.getAttribute("list")].filter(Boolean).join(" ").split(/\\s+/);
  const scopes = [this, ...ids.map(own).filter(Boolean)];
  // Lists anywhere on the page count only once this one was opened, only
  // when it names none of its own, and only those that showed after it was
  // opened (LISTS_OPEN_BEFORE, this choice's own baseline by its key in
  // values[3]): a list already open beside it is another
  // field's, whose option of the same name must never be chosen in its place.
  const before = globalThis.__cwwListsOpenBefore?.get(values[3]);
  if (values[2] === true && before instanceof WeakSet && scopes.length === 1 && this.getAttribute("role") !== "listbox") {
    for (const box of this.ownerDocument.querySelectorAll('[role="listbox"], [role="menu"], [role="tree"], [role="grid"], datalist')) {
      const r = box.getBoundingClientRect();
      if (!scopes.includes(box) && !before.has(box) && r.width > 0 && r.height > 0) scopes.push(box);
    }
  }
  const options = [];
  for (const scope of scopes) for (const o of scope.querySelectorAll('[role="option"], [role="menuitem"], [role="menuitemradio"], [role="treeitem"], [role="gridcell"], option')) if (!options.includes(o)) options.push(o);
  const text = (o) => String(o.getAttribute("aria-label") || o.innerText || o.textContent || o.value || "").replace(/\\s+/g, " ").trim();
  const shown = (o) => { const r = o.getBoundingClientRect(); return r.width > 0 && r.height > 0 && getComputedStyle(o).visibility === "visible"; };
  const index = Number(values[1] ?? -1);
  const want = String(values[0]).replace(/\\s+/g, " ").trim();
  const lower = want.toLowerCase();
  const candidates = options.filter(shown);
  const pick = candidates.find((o) => text(o) === want) || candidates.find((o) => text(o).toLowerCase() === lower) ||
    candidates.find((o) => text(o).toLowerCase().startsWith(lower)) || candidates.find((o) => text(o).toLowerCase().includes(lower));
  if (index >= 0) return pick ?? null;
  return { found: !!pick, disabled: !!pick && (pick.getAttribute("aria-disabled") === "true" || pick.matches(":disabled")), shown: candidates.length, names: candidates.slice(0, 30).map(text) };
}`;
// The lists showing before this element is opened, kept in the extension's
// own world, so only one that shows after counts as the one it opened.
const LISTS_OPEN_BEFORE = `function (key) {
  const open = new WeakSet();
  for (const box of this.ownerDocument.querySelectorAll('[role="listbox"], [role="menu"], [role="tree"], [role="grid"], datalist')) {
    const r = box.getBoundingClientRect();
    if (r.width > 0 && r.height > 0 && getComputedStyle(box).visibility === "visible") open.add(box);
  }
  // Each choice keeps its own, so two at once never read each other's.
  globalThis.__cwwListsOpenBefore ??= new Map();
  globalThis.__cwwListsOpenBefore.set(key, open);
}`;
const FORGET_LISTS_OPEN_BEFORE = `function (key) { globalThis.__cwwListsOpenBefore?.delete(key); }`;
const LIST_KINDS = new Set(["combobox", "listbox", "menu", "button", "textbox", "searchbox"]);

async function chooseInDrawnList(t: Target, values: string[], dry: boolean, policy: Policy): Promise<object> {
  const kind = t.facts.role || (t.facts.attrs["aria-haspopup"] ? "button" : "");
  if (!LIST_KINDS.has(kind) && !t.facts.attrs["aria-haspopup"] && t.facts.attrs.list === undefined) {
    throw new ToolError("invalid_argument", "that element isn't a list to choose from: give the ref of a <select>, a combobox or a listbox, or click the list open and then its option");
  }
  if (isSensitiveField(t.facts)) throw new ToolError("sensitive_field", "Chat with Work never types into password, payment or one-time code fields");
  const what = { target: described(t.facts), chosen: values, drawn_list: true };
  if (dry) {
    // Options of a closed list often don't exist yet: they're checked when
    // it opens, and nothing is chosen unless each is found.
    const shot = await preview(t);
    const now = await still(t.tabId, policy);
    return { dry_run: true, ...about(now), ...what, ...shot };
  }
  const started = Date.now();
  const chosen: string[] = [];
  try {
    // The lists showing before this choice first opened anything, taken
    // once: a list it opened itself stays its own for the later values.
    const baseline = { key: crypto.randomUUID(), taken: false };
    try {
      for (const value of values) chosen.push(await chooseOne(t, value, policy, baseline));
    } finally {
      if (baseline.taken) await callOn(t.tabId, t.backendNodeId, FORGET_LISTS_OPEN_BEFORE, [baseline.key]).catch(() => {});
    }
  } catch (error) {
    // Choices already clicked stay chosen; asking again could undo them in a
    // list where a click toggles, so the answer names them.
    if (!chosen.length) throw error;
    const code = error instanceof ToolError ? error.code : "page_error";
    const message = error instanceof ToolError ? error.message : "a later choice failed";
    throw new ToolError(code, `${message} Already chosen before that: ${chosen.map((name) => `“${name}”`).join(", ")}. Read the list before choosing again: choosing those again may undo them.`);
  }
  const now = await settle(t.tabId, policy, started);
  return { dry_run: false, ...what, chosen, ...now };
}

// Open the list if `value` isn't showing, then click its option. Answers the
// option's name as chosen.
async function chooseOne(t: Target, value: string, policy: Policy, baseline: { key: string; taken: boolean }): Promise<string> {
  // Once this choice opened a list, it looks there first for later values.
  let opened = baseline.taken;
  let options = await callOn<any>(t.tabId, t.backendNodeId, OPTIONS_OF, [[value, -1, opened, baseline.key]]);
  if (!options.found) {
    opened = true;
    if (!baseline.taken) {
      await callOn(t.tabId, t.backendNodeId, LISTS_OPEN_BEFORE, [baseline.key]);
      baseline.taken = true;
    }
    const field = t.facts.tag === "input" || t.facts.tag === "textarea" || (t.facts.attrs.contenteditable !== undefined && t.facts.attrs.contenteditable !== "false");
    if (field) {
      await send(t.tabId, "DOM.focus", { backendNodeId: t.backendNodeId }).catch(() => {});
      await callOn(t.tabId, t.backendNodeId, SELECT_CONTENTS, [true]);
      await send(t.tabId, "Input.insertText", { text: value });
    } else if (t.facts.attrs["aria-expanded"] !== "true" || options.shown === 0) {
      // The opener must not itself send something (a form's button).
      const opens = submitReason(t.facts);
      if (opens) wouldSubmit(opens);
      const { surface, ...location } = await point(t, policy);
      if (surface !== t.backendNodeId) {
        const own = submitReason(await surfaceFacts(t.tabId, surface));
        if (own) wouldSubmit(own);
      }
      await pressAt(t, policy, surface, location);
    }
    for (const until = Date.now() + 3_000; Date.now() < until;) {
      await new Promise((resolve) => setTimeout(resolve, 150));
      allowedChanges(policy);
      await still(t.tabId, policy);
      options = await callOn<any>(t.tabId, t.backendNodeId, OPTIONS_OF, [[value, -1, true, baseline.key]]);
      if (options.found) break;
    }
  }
  if (!options.found) {
    throw new ToolError("invalid_argument", `“${value.slice(0, 100)}” isn't one of the list's options${options.names?.length ? `: ${options.names.join(", ").slice(0, 1000)}` : " (no options showed when it opened)"}. Nothing was chosen for it; read the page again`);
  }
  if (options.disabled) throw new ToolError("invalid_argument", `“${value.slice(0, 100)}” can't be chosen there`);
  const option = await relatedNode(t.tabId, t.backendNodeId, OPTIONS_OF, [[value, 0, opened, baseline.key]]);
  if (!option) throw new ToolError("page_error", "the option went away before it could be chosen; read the page again");
  const o: Target = { tabId: t.tabId, backendNodeId: option, facts: await surfaceFacts(t.tabId, option) };
  const reason = submitReason(o.facts);
  if (reason) wouldSubmit(reason);
  const { surface, ...location } = await point(o, policy);
  // What the press lands on is judged too, as a click's card is.
  if (surface !== o.backendNodeId) {
    const own = submitReason(await surfaceFacts(t.tabId, surface));
    if (own) wouldSubmit(own);
  }
  await pressAt(o, policy, surface, location);
  return o.facts.name.slice(0, 100) || value;
}

const HREF = `function () { return this.href || this.src || this.currentSrc || this.getAttribute("href") || ""; }`;

// The bytes of a file, fetched with the person's sign-in to the site, for
// the daemon to save in a shared folder.
const fetchFile: Method = async (params, policy) => {
  only(params, ["tab", "ref", "url", "dry_run"]);
  allowedChanges(policy);
  if ((params.url === undefined) === (params.ref === undefined)) {
    throw new ToolError("invalid_argument", "pass either url or ref");
  }
  let address: string;
  if (params.ref !== undefined) {
    const backendNodeId = refId(params.ref);
    const tab = await tabFor(params, policy);
    const href = await callOn<string>(tab.id!, backendNodeId, HREF);
    if (!href) throw new ToolError("invalid_argument", "that element doesn't link to a file");
    address = checkUrl(new URL(href, tab.url).href, policy);
  } else {
    address = checkUrl(params.url, policy);
  }
  const name = fileName(new URL(address).pathname);
  if (dryRun(params)) return { dry_run: true, url: address, name };
  // No redirects: following one would send the person's sign-in to an
  // address nobody checked before it's asked for.
  const response = await fetch(address, { credentials: "include", redirect: "error" }).catch((error) => {
    throw new ToolError(
      "page_error",
      `couldn't fetch the file (a link that redirects elsewhere isn't followed; pass the address it leads to): ${String(error?.message ?? error)}`,
    );
  });
  if (!siteAllowed(response.url, policy.sites, policy.all_sites, policy.blocked_sites)) {
    throw new ToolError("site_not_allowed", `the file is on ${hostOfUrl(response.url)}, which isn't allowed`);
  }
  if (!response.ok) throw new ToolError("page_error", `the site answered ${response.status}`);
  const declared = Number(response.headers.get("content-length") ?? "0");
  if (declared > DOWNLOAD_MAX_BYTES) throw new ToolError("too_large", "the file is over 10 MB");
  const reader = response.body?.getReader();
  const chunks: Uint8Array[] = [];
  let size = 0;
  while (reader) {
    const { done, value } = await reader.read();
    if (done) break;
    size += value.length;
    if (size > DOWNLOAD_MAX_BYTES) {
      await reader.cancel();
      throw new ToolError("too_large", "the file is over 10 MB");
    }
    chunks.push(value);
  }
  const bytes = new Uint8Array(size);
  let at = 0;
  for (const chunk of chunks) {
    bytes.set(chunk, at);
    at += chunk.length;
  }
  let binary = "";
  for (let i = 0; i < bytes.length; i += 0x8000) {
    binary += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
  }
  return {
    dry_run: false,
    url: response.url,
    name: dispositionName(response.headers.get("content-disposition")) ?? name,
    mime_type: (response.headers.get("content-type") ?? "").split(";")[0].trim().slice(0, 100),
    size,
    data: btoa(binary),
  };
};

function dispositionName(header: string | null): string | null {
  if (!header) return null;
  const star = /filename\*\s*=\s*UTF-8''([^;]+)/i.exec(header);
  if (star) {
    try {
      return decodeURIComponent(star[1].trim());
    } catch {
      // fall through
    }
  }
  const plain = /filename\s*=\s*"?([^";]+)"?/i.exec(header);
  return plain ? plain[1].trim() : null;
}

export const changeMethods: Record<string, Method> = {
  open,
  back,
  close,
  click,
  type,
  select,
  fetch: fetchFile,
};

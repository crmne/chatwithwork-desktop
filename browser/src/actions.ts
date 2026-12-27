// What the daemon can ask of the extension. Every method checks, itself,
// that the tab is in the Chat with Work group and on a site the person
// allowed, whatever the daemon decided.

import { callOn, cleanUp, evaluate, send, takeDialog } from "./cdp.js";
import { isSensitiveField, SENSITIVE_PATTERNS, type ElementFacts } from "./classify.js";
import { ToolError } from "./errors.js";
import { groupTabs, resolveTab } from "./group.js";
import { afterCapture, prepareForCapture } from "./page.js";
import { indicate } from "./presence.js";
import { linkTarget } from "./links.js";
import { hostOfUrl, siteAllowed } from "./sites.js";
import { documentIdentity, rememberRefs, sameDocument } from "./engine-refs.js";
import { page, snapshotText, type AXNode } from "./snapshot.js";
import { SCROLL_TARGET } from "./pointer.js";
import { uploadMarks, type DomNode, type UploadMark } from "./upload-marks.js";

export interface Policy {
  sites: string[];
  all_sites: boolean;
  blocked_sites: string[];
  // Stopped from the tray or `cww browser stop`.
  stopped: boolean;
  // The person allowed actions (clicking, typing, opening pages), not
  // only reading.
  changes: boolean;
}

export type Params = Record<string, unknown>;
export type Method = (params: Params, policy: Policy) => Promise<unknown>;

const READ_MAX_CHARS = 32_000;
// What a read may spend on its extras; Chat with Work waits 20 seconds for
// the whole answer, the daemon 18.
const READ_BUDGET_MS = 9_000;

// `work`, or `fallback` once `ms` passed (the work isn't cancelled). Stop
// still wins.
async function bounded<T>(work: Promise<T>, ms: number, fallback: T): Promise<T> {
  let timer: ReturnType<typeof setTimeout> | undefined;
  try {
    return await Promise.race([
      work,
      new Promise<T>((resolve) => { timer = setTimeout(() => resolve(fallback), ms); }),
    ]);
  } finally {
    clearTimeout(timer);
  }
}
const SCREENSHOT_MAX_BYTES = 180_000;
const SCREENSHOT_MAX_WIDTH = 1280;
const WAIT_MAX_SECONDS = 15;

const EDITABLE_ROLES = new Set(["textbox", "searchbox", "combobox", "spinbutton", "textarea"]);

export function only(params: Params, allowed: string[]): void {
  for (const key of Object.keys(params)) {
    if (!allowed.includes(key)) throw new ToolError("invalid_argument", `unknown argument ${key}`);
  }
}

export function integer(value: unknown, name: string, min: number, max: number, fallback: number): number {
  if (value === undefined || value === null) return fallback;
  if (typeof value !== "number" || !Number.isInteger(value) || value < min || value > max) {
    throw new ToolError("invalid_argument", `${name} must be a whole number from ${min} to ${max}`);
  }
  return value;
}

export function allowedTab(tab: chrome.tabs.Tab, policy: Policy): void {
  const url = tab.url ?? tab.pendingUrl ?? "";
  if (!siteAllowed(url, policy.sites, policy.all_sites, policy.blocked_sites)) {
    const host = hostOfUrl(url);
    throw new ToolError(
      "site_not_allowed",
      host
        ? `${host} isn't on the sites the person allowed for Chat with Work on this computer`
        : "this tab isn't on a site the person allowed for Chat with Work on this computer",
    );
  }
}

// The tab a call acts on, checked, with the indicator showing.
export async function tabFor(params: Params, policy: Policy): Promise<chrome.tabs.Tab> {
  const tab = await resolveTab(params.tab);
  allowedTab(tab, policy);
  await indicate(tab.id!);
  return tab;
}

// After reading: the tab must still be in the group and on an allowed site,
// or nothing read goes out.
export async function still(tabId: number, policy: Policy): Promise<chrome.tabs.Tab> {
  const tab = await resolveTab(tabId);
  allowedTab(tab, policy);
  return tab;
}

export function about(tab: chrome.tabs.Tab): { tab: number; url: string; title: string } {
  return { tab: tab.id!, url: tab.url ?? "", title: tab.title ?? "" };
}

export function withDialog<T extends object>(tabId: number, result: T): T & { dialog?: string } {
  const dialog = takeDialog(tabId);
  return dialog ? { ...result, dialog: `dismissed ${dialog}` } : result;
}

export async function elementFacts(tabId: number, backendNodeId: number, role = "", name = ""): Promise<ElementFacts> {
  const { node } = await send<{ node: { nodeName: string; attributes?: string[] } }>(tabId, "DOM.describeNode", {
    backendNodeId,
  }).catch(() => {
    throw new ToolError("not_found", `e${backendNodeId} isn't on the page any more; read the page again`);
  });
  const attrs: Record<string, string> = {};
  const list = node.attributes ?? [];
  for (let i = 0; i + 1 < list.length; i += 2) attrs[list[i].toLowerCase()] = list[i + 1];
  return { tag: node.nodeName.toLowerCase(), attrs, role, name };
}

const tabs: Method = async (params, policy) => {
  only(params, []);
  const list = await groupTabs();
  return {
    tabs: list.map((t) => siteAllowed(t.url ?? "", policy.sites, policy.all_sites, policy.blocked_sites)
      ? { ...about(t), allowed: true, active: t.active, loading: t.status === "loading" }
      : { tab: t.id, site: hostOfUrl(t.url ?? ""), allowed: false }),
  };
};

const read: Method = async (params, policy) => {
  only(params, ["tab", "offset", "max_chars"]);
  const offset = integer(params.offset, "offset", 0, Number.MAX_SAFE_INTEGER, 0);
  const maxChars = integer(params.max_chars, "max_chars", 1, READ_MAX_CHARS, READ_MAX_CHARS);
  const tab = await tabFor(params, policy);
  const tabId = tab.id!;
  const started = Date.now();
  const document = await documentIdentity(tabId);
  const { nodes, sensitive } = await sensitiveFields(tabId);
  // The extras (unlabelled controls, link targets, upload fields, drawn
  // areas) come from heavier snapshots of the page. On a big page in a
  // background tab they could take longer than Chat with Work waits for an
  // answer ("didn't answer in time"): each gets what's left of the read's
  // budget, and the read answers without what didn't come in time.
  const remaining = () => Math.max(0, READ_BUDGET_MS - (Date.now() - started));
  const [{ clickable, hrefs }, uploads, regions] = await Promise.all([
    bounded(clickableElements(tabId), remaining(), { clickable: new Set<number>(), hrefs: new Map<number, string>() }),
    bounded(pageUploads(tabId), remaining(), new Map<number, UploadMark>()),
    bounded(unreferenced(tabId), remaining(), ""),
  ]);
  const now = await still(tabId, policy);
  // Where links go, only as far as browser_open could go anyway (links.ts).
  const links = new Map<number, string>();
  for (const [backend, href] of hrefs) {
    const target = linkTarget(href, now.url ?? "", policy);
    if (target) links.set(backend, target);
  }
  const text = snapshotText(nodes, { sensitive, clickable, uploads, links }) + (regions ? `\n- note: ${regions}` : "");
  const current = await documentIdentity(tabId);
  if (!sameDocument(document, current)) throw new ToolError("page_error", "the page changed while reading; read it again");
  const slice = page(text, offset, maxChars);
  rememberRefs(tabId, document, slice.text);
  return withDialog(tabId, { ...about(now), ...slice });
};

const screenshot: Method = async (params, policy) => {
  only(params, ["tab", "max_bytes"]);
  const maxBytes = integer(params.max_bytes, "max_bytes", 20_000, SCREENSHOT_MAX_BYTES, SCREENSHOT_MAX_BYTES);
  const tab = await tabFor(params, policy);
  const tabId = tab.id!;
  const shot = await capture(tabId, maxBytes);
  const now = await still(tabId, policy);
  return withDialog(tabId, { ...about(now), ...shot });
};

// A JPEG of what the tab shows, at most `maxBytes` of base64, with
// sensitive fields blurred and the indicator hidden.
export async function capture(
  tabId: number,
  maxBytes: number,
): Promise<{ width: number; height: number; image: { mime_type: string; data: string } }> {
  const metrics = await send<{
    cssVisualViewport: { pageX: number; pageY: number; clientWidth: number; clientHeight: number };
  }>(tabId, "Page.getLayoutMetrics");
  const view = metrics.cssVisualViewport;
  let data = "";
  let scale = Math.min(1, SCREENSHOT_MAX_WIDTH / Math.max(1, view.clientWidth));
  let quality = 70;
  await blurredWhile(tabId, async () => {
    for (let attempt = 0; attempt < 5; attempt++) {
      const shot = await send<{ data: string }>(tabId, "Page.captureScreenshot", {
        format: "jpeg",
        quality,
        clip: { x: view.pageX, y: view.pageY, width: view.clientWidth, height: view.clientHeight, scale },
        captureBeyondViewport: false,
      });
      data = shot.data;
      if (data.length <= maxBytes) break;
      quality = Math.max(30, quality - 15);
      scale *= 0.75;
    }
  });
  if (data.length > maxBytes) {
    throw new ToolError("too_large", "the screenshot doesn't fit in a tool result");
  }
  return {
    width: Math.round(view.clientWidth * scale),
    height: Math.round(view.clientHeight * scale),
    image: { mime_type: "image/jpeg", data },
  };
}

// Runs `work` (a capture) with every password and payment field blurred,
// and puts them back after, even if Stop was pressed meanwhile.
export async function blurredWhile<T>(tabId: number, work: () => Promise<T>): Promise<T> {
  // What this screenshot blurs carries its own token, so a stalled earlier
  // screenshot's late cleanup leaves this one's blur alone.
  const token = crypto.randomUUID();
  // Each field blurred by its node, so those in shadow roots, which a
  // document query doesn't reach, are unblurred after too.
  const blurred: number[] = [];
  try {
    // Nothing is captured unless every field browser_read hides is blurred:
    // a field that can't be found or blurred refuses the screenshot.
    try {
      await prepareForCapture(tabId, SENSITIVE_PATTERNS, token);
      // Also every field browser_read hides, found the same way, including
      // those named only by a label and those in shadow roots.
      const { sensitive } = await sensitiveFields(tabId);
      for (const backendNodeId of sensitive) {
        await callOn(tabId, backendNodeId, BLUR, [true, token]);
        blurred.push(backendNodeId);
      }
    } catch (error) {
      if (error instanceof ToolError) throw error;
      throw new ToolError(
        "page_error",
        "the page changed while hiding its password and payment fields; take the screenshot again",
      );
    }
    return await work();
  } finally {
    // Put the fields back even if Stop was pressed meanwhile.
    await cleanUp(tabId, async (options) => {
      for (const backendNodeId of blurred) {
        await callOn(tabId, backendNodeId, BLUR, [false, token], [], options).catch(() => {});
      }
      await afterCapture(tabId, SENSITIVE_PATTERNS, token, options);
    });
  }
}

function scrollPage(direction: string, pages: number): { y: number; height: number; view: number } {
  const amount = Math.round(window.innerHeight * 0.85 * pages) * (direction === "up" ? -1 : 1);
  window.scrollBy({ top: amount, behavior: "instant" as ScrollBehavior });
  const root = document.scrollingElement ?? document.documentElement;
  return { y: Math.round(window.scrollY), height: root.scrollHeight, view: window.innerHeight };
}

const scroll: Method = async (params, policy) => {
  only(params, ["tab", "direction", "pages", "ref"]);
  const backendNodeId = params.ref === undefined ? undefined : refId(params.ref);
  const tab = await tabFor(params, policy);
  const tabId = tab.id!;
  if (backendNodeId !== undefined) {
    // At once, never following the page's smooth scrolling (pointer.ts).
    await callOn(tabId, backendNodeId, SCROLL_TARGET, [null]);
  } else {
    const direction = params.direction ?? "down";
    if (direction !== "up" && direction !== "down") {
      throw new ToolError("invalid_argument", "direction must be up or down");
    }
    const pages = integer(params.pages, "pages", 1, 10, 1);
    await evaluate(tabId, `(${scrollPage.toString()})(${JSON.stringify(direction)}, ${pages})`);
  }
  const position = await evaluate<{ y: number; height: number; view: number }>(
    tabId,
    `({ y: Math.round(window.scrollY), height: (document.scrollingElement ?? document.documentElement).scrollHeight, view: window.innerHeight })`,
  );
  const now = await still(tabId, policy);
  return withDialog(tabId, {
    ...about(now),
    scroll_y: position.y,
    page_height: position.height,
    view_height: position.view,
    at_end: position.y + position.view >= position.height - 2,
  });
};

// The page's accessibility tree, and the fields in it the extension never
// reads or shows: passwords, payment cards, one-time codes, judged by their
// attributes and accessible names (a label "Card number" included).
async function sensitiveFields(tabId: number): Promise<{ nodes: AXNode[]; sensitive: Set<number> }> {
  const { nodes } = await send<{ nodes: AXNode[] }>(tabId, "Accessibility.getFullAXTree");
  const sensitive = new Set<number>();
  const fields = nodes.filter((node) => !node.ignored && node.backendDOMNodeId !== undefined && EDITABLE_ROLES.has(String(node.role?.value ?? "")));
  // Looked at sixteen at a time: a form with hundreds of fields took one
  // round trip each.
  for (let i = 0; i < fields.length; i += 16) {
    await Promise.all(fields.slice(i, i + 16).map(async (node) => {
      const facts = await elementFacts(tabId, node.backendDOMNodeId!, String(node.role?.value ?? ""), String(node.name?.value ?? "")).catch(
        (error) => {
          if (error instanceof ToolError && error.code === "browser_stopped") throw error;
          return null;
        },
      );
      // A field the extension can't look at is treated as sensitive.
      if (!facts || isSensitiveField(facts)) sensitive.add(node.backendDOMNodeId!);
    }));
  }
  return { nodes, sensitive };
}

interface DomSnapshot {
  strings: string[];
  documents: {
    nodes: {
      parentIndex?: number[];
      nodeType?: number[];
      nodeName?: number[];
      backendNodeId?: number[];
      attributes?: number[][];
      isClickable?: { index: number[] };
    };
    baseURL?: number;
    documentURL?: number;
    layout: { nodeIndex: number[]; styles: number[][]; bounds: number[][] };
  }[];
}

// Interactive by what they are, so the accessibility tree already offers them.
const CONTROL_TAGS = new Set([
  "button", "input", "select", "textarea", "option", "label", "summary", "details", "iframe", "frame",
  "video", "audio", "embed", "object",
]);
const CONTROL_ROLES = new Set([
  "button", "link", "menuitem", "menuitemcheckbox", "menuitemradio", "checkbox", "radio", "switch", "tab",
  "option", "treeitem", "textbox", "searchbox", "combobox", "listbox", "slider", "spinbutton", "scrollbar",
]);
const NEVER_CLICKABLE = new Set(["html", "body", "head", "script", "style", "template", "noscript"]);
const CLICKABLE_LIMIT = 2_000;

// Elements in the page's own document that are evidently clickable though
// unlabelled: the browser knows of a click handler on them (or `onclick`),
// they take focus (`tabindex`), or they start a `cursor: pointer` region.
// Controls, what's inside one, and wrappers around one are left to the
// accessibility tree. Read from a DOM snapshot: no page script runs and
// nothing on the page changes. A page this can't read gets no extra refs.
// Elements a page made clickable without a role, and every link's address
// in the page's own document, resolved against its base (never shown as is:
// linkTarget decides what of it is).
async function clickableElements(tabId: number): Promise<{ clickable: Set<number>; hrefs: Map<number, string> }> {
  const found = new Set<number>();
  const hrefs = new Map<number, string>();
  const snapshot = await send<DomSnapshot>(tabId, "DOMSnapshot.captureSnapshot", {
    computedStyles: ["cursor", "visibility"],
  }).catch((error) => {
    if (error instanceof ToolError && error.code === "browser_stopped") throw error;
    return undefined;
  });
  const doc = snapshot?.documents[0];
  if (!snapshot || !doc) return { clickable: found, hrefs };
  const { strings } = snapshot;
  const nodes = doc.nodes;
  const parents = nodes.parentIndex ?? [];
  const count = parents.length;
  const tag = (i: number) => (strings[nodes.nodeName?.[i] ?? -1] ?? "").toLowerCase();
  const attrs = (i: number) => {
    const list = nodes.attributes?.[i] ?? [];
    const out: Record<string, string> = {};
    for (let a = 0; a + 1 < list.length; a += 2) out[(strings[list[a]] ?? "").toLowerCase()] = strings[list[a + 1]] ?? "";
    return out;
  };
  const layout = new Map<number, number>();
  doc.layout.nodeIndex.forEach((node, index) => layout.set(node, index));
  const style = (i: number, which: number) => {
    const index = layout.get(i);
    return index === undefined ? "" : strings[doc.layout.styles[index]?.[which] ?? -1] ?? "";
  };
  // The nearest element above, through shadow roots to their hosts.
  const parentElement = (i: number) => {
    let p = parents[i] ?? -1;
    while (p >= 0 && nodes.nodeType?.[p] !== 1) p = parents[p] ?? -1;
    return p;
  };
  const control = new Array<boolean>(count).fill(false);
  for (let i = 0; i < count; i++) {
    if (nodes.nodeType?.[i] !== 1) continue;
    const name = tag(i);
    const a = attrs(i);
    const role = (a.role ?? "").trim().toLowerCase();
    // A hidden input is no control anyone clicks; it doesn't hide its clickable wrapper.
    if (name === "input" && (a.type ?? "").trim().toLowerCase() === "hidden") continue;
    control[i] = CONTROL_TAGS.has(name) || (name === "a" && a.href !== undefined) || CONTROL_ROLES.has(role) ||
      (a.contenteditable !== undefined && a.contenteditable !== "false");
    const backend = nodes.backendNodeId?.[i];
    if ((name === "a" || name === "area") && a.href !== undefined && backend !== undefined && hrefs.size < LINK_LIMIT) {
      try { hrefs.set(backend, new URL(a.href.trim(), strings[doc.baseURL ?? -1] || strings[doc.documentURL ?? -1] || undefined).href); } catch { /* not an address */ }
    }
  }
  // Inside a control, or around one.
  const insideControl = new Array<boolean>(count).fill(false);
  const aroundControl = new Array<boolean>(count).fill(false);
  for (let i = 0; i < count; i++) {
    if (nodes.nodeType?.[i] !== 1) continue;
    for (let p = parentElement(i); p >= 0; p = parentElement(p)) {
      if (control[p]) { insideControl[i] = true; break; }
    }
    if (control[i]) for (let p = parentElement(i); p >= 0 && !aroundControl[p]; p = parentElement(p)) aroundControl[p] = true;
  }
  const clickHandler = new Set(nodes.isClickable?.index ?? []);
  for (let i = 0; i < count && found.size < CLICKABLE_LIMIT; i++) {
    if (nodes.nodeType?.[i] !== 1 || control[i] || insideControl[i] || aroundControl[i]) continue;
    const name = tag(i);
    if (NEVER_CLICKABLE.has(name)) continue;
    const index = layout.get(i);
    const bounds = index === undefined ? undefined : doc.layout.bounds[index];
    if (!bounds || !(bounds[2] > 0 && bounds[3] > 0) || style(i, 1) !== "visible") continue;
    const a = attrs(i);
    const pointer = style(i, 0) === "pointer";
    const parent = parentElement(i);
    const startsPointer = pointer && (parent < 0 || style(parent, 0) !== "pointer");
    if (clickHandler.has(i) || a.onclick !== undefined || a.tabindex !== undefined || startsPointer) {
      const backend = nodes.backendNodeId?.[i];
      if (backend !== undefined) found.add(backend);
    }
  }
  return { clickable: found, hrefs };
}
const LINK_LIMIT = 5_000;

// One field's blur, marked with the capture's token like blurSensitive's.
const BLUR = `function (on, token) {
  const ATTR = "data-chat-with-work-blur";
  const others = (this.getAttribute(ATTR) ?? "").split(/\\s+/).filter((t) => t && t !== token);
  if (on) {
    this.setAttribute(ATTR, [...others, token].join(" "));
    this.style.setProperty("filter", "blur(8px)", "important");
  } else if (this.hasAttribute(ATTR)) {
    if (others.length) {
      this.setAttribute(ATTR, others.join(" "));
    } else {
      this.removeAttribute(ATTR);
      this.style.removeProperty("filter");
    }
  }
}`;

export function refId(ref: unknown): number {
  const match = typeof ref === "string" ? /^e(\d{1,12})$/.exec(ref) : null;
  if (!match) throw new ToolError("invalid_argument", "ref must look like e123, from browser_read");
  return Number(match[1]);
}

const wait: Method = async (params, policy) => {
  only(params, ["tab", "text", "seconds"]);
  const seconds = integer(params.seconds, "seconds", 1, WAIT_MAX_SECONDS, params.text ? 10 : 2);
  const text = params.text;
  if (text !== undefined && (typeof text !== "string" || text.length === 0 || text.length > 500)) {
    throw new ToolError("invalid_argument", "text must be 1 to 500 characters");
  }
  const tab = await tabFor(params, policy);
  const tabId = tab.id!;
  const started = Date.now();
  const deadline = started + seconds * 1000;
  let found = false;
  while (Date.now() < deadline) {
    const state = await evaluate<{ ready: string; found: boolean }>(
      tabId,
      `({ ready: document.readyState, found: ${
        text ? `(document.body?.innerText ?? "").toLowerCase().includes(${JSON.stringify(text.toLowerCase())})` : "false"
      } })`,
    ).catch((error) => {
      if (error instanceof ToolError && error.code === "browser_stopped") throw error;
      return { ready: "loading", found: false };
    });
    // The page's raw text is only a quick first look: a match counts only
    // if it's in what browser_read shows, so a wait can't find text in a
    // password, card or one-time code field.
    if (text ? state.found && (await readableIncludes(tabId, text)) : state.ready === "complete" && Date.now() - started >= 500) {
      found = true;
      break;
    }
    await new Promise((resolve) => setTimeout(resolve, 250));
  }
  const now = await still(tabId, policy);
  return withDialog(tabId, { ...about(now), found, waited_ms: Date.now() - started });
};

// Parts of the page a person can use that the tree gives no reference:
// drawn on a canvas, or custom elements with no role. Said, so the model
// looks (a screenshot) and uses a position or the keyboard there.
const UNREFERENCED = `(() => {
  const shown = (el) => { const r = el.getBoundingClientRect(); return r.width >= 40 && r.height >= 24 && getComputedStyle(el).visibility !== "hidden"; };
  const canvases = [...document.querySelectorAll("canvas")].filter(shown).length;
  const custom = [...document.querySelectorAll("*")].filter((el) => el.tagName.includes("-") && !el.getAttribute("role") && shown(el) &&
    !el.querySelector("a[href],button,input,select,textarea,[role]") && (el.shadowRoot || getComputedStyle(el).cursor === "pointer")).length;
  return { canvases, custom };
})()`;

async function unreferenced(tabId: number): Promise<string> {
  const found = await evaluate<{ canvases: number; custom: number }>(tabId, UNREFERENCED).catch(() => ({ canvases: 0, custom: 0 }));
  const parts = [
    found.canvases ? `${found.canvases} drawn area${found.canvases === 1 ? "" : "s"} (canvas)` : "",
    found.custom ? `${found.custom} custom element${found.custom === 1 ? "" : "s"}` : "",
  ].filter(Boolean);
  return parts.length
    ? `this page has ${parts.join(" and ")} with no element references. Look at it with browser_screenshot, then use browser_click_at or browser_press there.`
    : "";
}

// The page as browser_read shows it, sensitive fields' values left out.
export async function readableText(tabId: number): Promise<string> {
  const { nodes, sensitive } = await sensitiveFields(tabId);
  return snapshotText(nodes, { sensitive });
}

// The page's upload fields, and the labels and buttons that go with them.
export async function pageUploads(tabId: number): Promise<Map<number, UploadMark>> {
  const { root } = await send<{ root: DomNode }>(tabId, "DOM.getDocument", { depth: -1, pierce: true }).catch((error) => {
    if (error instanceof ToolError && error.code === "browser_stopped") throw error;
    return { root: undefined as unknown as DomNode };
  });
  return root ? uploadMarks(root) : new Map();
}

// Whether the text browser_read would show for the page includes `text`.
async function readableIncludes(tabId: number, text: string): Promise<boolean> {
  const { nodes, sensitive } = await sensitiveFields(tabId).catch((error) => {
    if (error instanceof ToolError && error.code === "browser_stopped") throw error;
    return { nodes: [] as AXNode[], sensitive: new Set<number>() };
  });
  return snapshotText(nodes, { sensitive }).toLowerCase().includes(text.toLowerCase());
}

export const methods: Record<string, Method> = { tabs, read, screenshot, scroll, wait };

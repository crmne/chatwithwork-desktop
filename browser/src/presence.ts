// What a tab shows while Chat with Work can use it: a rainbow edge and a
// small label, on every tab of its group that is on an allowed site, from the
// moment the browser is connected. The label says when Chat with Work is
// using the tab right then. It's drawn with chrome.scripting, never the
// debugger, so a tab nobody acts on has no "started debugging" bar.
//
// Every tab drawn on holds a port to this service worker. Whatever ends the
// port (Stop, a lost connection, the tab leaving the group, the extension
// updated or removed) takes the edge and the label off the page, so they
// never outlive what they say.

import type { Policy } from "./actions.js";
import { ourGroupIds } from "./group.js";
import { siteAllowed } from "./sites.js";

export const INDICATOR_ID = "chat-with-work-indicator";
// On the page's root while a screenshot is taken (page.ts).
export const CAPTURES = "data-chat-with-work-capture";
export const AT_REST = "Chat with Work can use this tab";
export const USING = "Chat with Work is using this tab";
const PORT = "presence";
const USING_MS = 4_000;
// A tab that doesn't answer never holds up a call for its label.
const DRAW_MS = 1_000;

const ports = new Map<number, chrome.runtime.Port>();
const using = new Map<number, ReturnType<typeof setTimeout>>();
// The rules in force, or null while nothing may use the browser.
let rules: Policy | null = null;
// The same, to tell a change from every call's report.
let known: string | null = null;

const labelOf = (tabId: number) => (using.has(tabId) ? USING : AT_REST);

// Runs in the page, in the extension's own world there: it closes over
// nothing. Drawn once a document; after that only the label changes.
function draw(id: string, captures: string, name: string, text: string): void {
  const world = globalThis as { cwwPresence?: (text: string) => void };
  if (world.cwwPresence) return world.cwwPresence(text);
  const page = document.documentElement;
  if (!page) return;
  document.getElementById(id)?.remove();
  const host = document.createElement("div");
  host.id = id;
  host.setAttribute("aria-hidden", "true");
  const root = host.attachShadow({ mode: "closed" });
  const sheet = new CSSStyleSheet();
  sheet.replaceSync(`
    :host { all: initial; }
    .edge { position: fixed; inset: 0; pointer-events: none; z-index: 2147483647;
      border: 3px solid transparent; border-radius: 4px;
      border-image: linear-gradient(90deg, #ff5f6d, #ffc371, #47e891, #4facfe, #a77bff) 1; }
    .pill { position: fixed; top: 8px; left: 50%; transform: translateX(-50%);
      pointer-events: none; z-index: 2147483647; padding: 4px 12px; border-radius: 999px;
      background: #0b0b0c; color: #f4f4f5; font: 500 12px/1.4 system-ui, sans-serif;
      box-shadow: 0 4px 16px rgba(0,0,0,.3); white-space: nowrap; transition: opacity .15s; }
    .pill.aside { opacity: 0; }
    @media print { .edge, .pill { display: none; } }`);
  root.adoptedStyleSheets = [sheet];
  const edge = document.createElement("div");
  edge.className = "edge";
  const pill = document.createElement("div");
  pill.className = "pill";
  root.append(edge, pill);
  const say = (label: string) => {
    pill.textContent = label;
    // A screenshot being taken shows it again when it's done.
    host.style.display = page.hasAttribute(captures) ? "none" : "";
    // A page that draws itself anew can drop it.
    if (!host.isConnected) page.appendChild(host);
  };
  say(text);
  world.cwwPresence = say;
  // The label steps aside for what's under it when the pointer goes there.
  const aside = (event: MouseEvent) => {
    pill.classList.toggle("aside", event.clientY < 44 && Math.abs(event.clientX - innerWidth / 2) < 140);
  };
  addEventListener("mousemove", aside, { capture: true, passive: true });
  const port = chrome.runtime.connect({ name });
  port.onMessage.addListener((message: { text?: unknown }) => say(String(message.text)));
  port.onDisconnect.addListener(() => {
    host.remove();
    removeEventListener("mousemove", aside, { capture: true });
    delete world.cwwPresence;
  });
}

async function drawOn(tabId: number): Promise<void> {
  await chrome.scripting.executeScript({
    target: { tabId },
    func: draw,
    args: [INDICATOR_ID, CAPTURES, PORT, labelOf(tabId)],
    injectImmediately: true,
  }).catch(() => {});
}

function say(tabId: number): void {
  try {
    ports.get(tabId)?.postMessage({ text: labelOf(tabId) });
  } catch {
    // The page went away; its port's end follows.
  }
}

function drop(tabId: number): void {
  const port = ports.get(tabId);
  ports.delete(tabId);
  port?.disconnect();
}

function marks(tab: chrome.tabs.Tab, groups: Set<number>): boolean {
  return rules !== null && groups.has(tab.groupId) &&
    siteAllowed(tab.url ?? "", rules.sites, rules.all_sites, rules.blocked_sites);
}

async function check(tabId: number): Promise<void> {
  const [tab, groups] = await Promise.all([chrome.tabs.get(tabId).catch(() => undefined), ourGroupIds()]);
  if (!tab || !marks(tab, groups)) return drop(tabId);
  // A page still loading is drawn on once it's there, so nothing is added to
  // a document the page is still building.
  if (!ports.has(tabId) && tab.status === "complete") await drawOn(tabId);
}

// The rules as they are now, or null when Chat with Work can't use the
// browser: not connected, stopped or turned off.
export function present(policy: Policy | null): void {
  const next = policy && JSON.stringify([policy.sites, policy.all_sites, policy.blocked_sites]);
  if (next === known) return;
  known = next;
  rules = policy && { ...policy };
  if (!rules) {
    for (const tabId of [...ports.keys()]) drop(tabId);
    return;
  }
  void sweep();
}

async function sweep(): Promise<void> {
  if (!rules) return;
  const groups = await ourGroupIds();
  const tabs = groups.size ? (await chrome.tabs.query({})).filter((tab) => groups.has(tab.groupId)) : [];
  const ids = new Set([...ports.keys(), ...tabs.map((tab) => tab.id!)]);
  await Promise.all([...ids].map(check));
}

// Say Chat with Work is using the tab, for a few seconds after its last call.
export function inUse(tabId: number): void {
  const timer = using.get(tabId);
  if (timer) clearTimeout(timer);
  using.set(tabId, setTimeout(() => {
    using.delete(tabId);
    say(tabId);
  }, USING_MS));
  if (!timer) say(tabId);
}

// The same, drawn before the call goes on.
export async function indicate(tabId: number): Promise<void> {
  inUse(tabId);
  if (ports.has(tabId)) return;
  let timer: ReturnType<typeof setTimeout> | undefined;
  await Promise.race([drawOn(tabId), new Promise<void>((done) => { timer = setTimeout(done, DRAW_MS); })]);
  clearTimeout(timer);
}

chrome.runtime.onConnect.addListener((port) => {
  const tabId = port.sender?.tab?.id;
  if (port.name !== PORT || port.sender?.id !== chrome.runtime.id || tabId === undefined) return;
  // Stopped or disconnected while it was being drawn.
  if (!rules) return port.disconnect();
  ports.get(tabId)?.disconnect();
  ports.set(tabId, port);
  port.onDisconnect.addListener(() => {
    void chrome.runtime.lastError;
    if (ports.get(tabId) !== port) return;
    ports.delete(tabId);
    void check(tabId);
  });
  say(tabId);
  void check(tabId);
});

chrome.tabs.onUpdated.addListener((tabId, change) => {
  if (rules && (change.status === "complete" || change.groupId !== undefined || change.url !== undefined)) void check(tabId);
});
// A group named "Chat with Work", or renamed to something else.
chrome.tabGroups.onUpdated.addListener(() => void sweep());

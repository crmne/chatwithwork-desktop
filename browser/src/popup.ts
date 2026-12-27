// The extension's menu: whether it's connected, its tab group, the sites
// allowed on this computer, and the kill switch.

import { siteEntry, type Settings, type SettingsChange } from "./direct/settings.js";
import type { AuditEntry } from "./direct/audit.js";
import type { DirectState } from "./direct/connection.js";

interface PopupState {
  mode?: "desktop" | "direct" | "unknown";
  direct?: DirectState;
  settings?: Settings;
  audit?: AuditEntry[];
  problem?: string | null;
  native: string;
  daemon: string;
  error: string;
  stopped: boolean;
  stoppedOnComputer: boolean;
  sites: string[];
  all_sites?: boolean;
  blocked_sites?: string[];
  changes: boolean;
  tabs: number;
  fileAccess?: boolean;
}

const $ = (id: string) => document.getElementById(id)!;

let current: PopupState | null = null;

// How it stands, in a word or two beside the name, the same as the icon's
// badge. Only what the person has to do about it gets a sentence.
function show(tone: "positive" | "attention" | "negative", text: string, detail = ""): void {
  $("state").className = `state state--${tone}`;
  $("state-text").textContent = text;
  $("state-detail").textContent = detail;
  $("problem").hidden = !detail;
}

function showTabs(state: PopupState): void {
  $("tabs").textContent = state.tabs ? `${state.tabs} open` : "None open";
}

// The rest are in Chat with Work Desktop's settings, where they're changed.
const SITES_SHOWN = 5;

function siteNames(state: PopupState): string[] {
  const allowed = state.all_sites ? ["All sites"] : state.sites.length ? state.sites : ["None yet"];
  const names = [...allowed, ...(state.blocked_sites ?? []).map((site) => `Not ${site}`)];
  if (names.length <= SITES_SHOWN) return names;
  return [...names.slice(0, SITES_SHOWN - 1), `and ${names.length - SITES_SHOWN + 1} more`];
}

function render(state: PopupState): void {
  current = state;
  if (state.mode === "direct") return renderDirect(state);
  for (const id of ["account", "switches", "direct-sites", "activity-box", "sign-out"]) $(id).hidden = true;
  $("desktop-sites").hidden = false;
  const connected = state.native === "connected" && state.daemon === "connected";
  if (state.stopped) {
    show("negative", "Stopped");
  } else if (state.stoppedOnComputer) {
    show("negative", "Stopped", "Resume it in Chat with Work Desktop.");
  } else if (state.native !== "connected") {
    show("attention", "Not connected", "Install Chat with Work Desktop, then turn on the browser in its settings.");
  } else if (state.daemon === "not_running") {
    show("attention", "Not connected", "Open Chat with Work Desktop.");
  } else if (state.daemon === "refused") {
    show("negative", "Not turned on", state.error || "Turn on the browser in Chat with Work Desktop's settings.");
  } else if (!connected) {
    show("attention", "Connecting…");
  } else if (!state.all_sites && state.sites.length === 0) {
    show("attention", "No sites yet", "Allow some in Chat with Work Desktop's settings.");
  } else {
    show("positive", state.changes ? "On" : "On, reading only");
  }
  $("facts").hidden = !connected;
  $("sites").replaceChildren(...siteNames(state).map((site) => {
    const item = document.createElement("li");
    item.textContent = site;
    return item;
  }));
  showTabs(state);
  // Uploads need the browser's file access switch, which only the person
  // can turn on.
  $("uploads").hidden = !state.changes || state.fileAccess !== false;
  $("stop").hidden = state.stopped;
  $("resume").hidden = !state.stopped;
}

// Without Chat with Work Desktop: the extension's own sign-in, switches,
// sites and activity. Everything here is decided in this browser.
function renderDirect(state: PopupState): void {
  const direct = state.direct!;
  const settings = state.settings!;
  $("desktop-sites").hidden = true;
  $("uploads").hidden = true;
  $("account").hidden = false;
  const signedIn = !["signed_out", "pairing", "unsupported"].includes(direct.status);
  $("signed-out").hidden = direct.status !== "signed_out" && direct.status !== "unsupported";
  $("pairing").hidden = direct.status !== "pairing";
  $("signed-in").hidden = !signedIn;
  $("user-code").textContent = direct.userCode ?? "";
  $("organization").textContent = direct.organization ? `Connected to ${direct.organization} on ${new URL(direct.server).host}` : new URL(direct.server).host;
  $("account-problem").textContent = problem ?? direct.message ?? "";
  const server = $("server") as HTMLInputElement;
  if (document.activeElement !== server) server.value = direct.server;
  server.disabled = direct.serverLocked;
  ($("server-save") as HTMLButtonElement).disabled = direct.serverLocked;
  $("server-note").textContent = direct.serverLocked ? "Set by your administrator." : "For a self-hosted Chat with Work.";
  $("switches").hidden = !signedIn;
  $("direct-sites").hidden = !signedIn;
  $("activity-box").hidden = !signedIn || !state.audit?.length;
  $("sign-out").hidden = !signedIn;

  if (direct.status === "signed_out" || direct.status === "unsupported") {
    show("attention", "Not signed in");
  } else if (direct.status === "pairing") {
    show("attention", "Waiting for approval");
  } else if (state.stopped) {
    show("negative", "Stopped");
  } else if (!settings.enabled) {
    show("negative", "Off");
  } else if (direct.status === "unavailable") {
    show("negative", "Turned off", direct.message || "Your organization turned it off.");
  } else if (direct.status !== "connected") {
    show("attention", direct.status === "connecting" ? "Connecting…" : "Offline", direct.message);
  } else if (!settings.all_sites && settings.sites.length === 0) {
    show("attention", "No sites yet", "Allow the sites Chat with Work may use below.");
  } else {
    show("positive", settings.changes ? "On" : "On, reading only");
  }
  $("facts").hidden = !signedIn;
  showTabs(state);

  for (const key of ["enabled", "changes", "ask", "bots"] as const) {
    const box = $(key) as HTMLInputElement;
    box.checked = settings[key];
  }
  ($("ask") as HTMLInputElement).disabled = !settings.changes;
  ($("site-mode") as HTMLSelectElement).value = settings.all_sites ? "all" : "listed";
  $("allowed").hidden = settings.all_sites;
  (($("allow-input") as HTMLElement).parentElement as HTMLElement).hidden = settings.all_sites;
  list("allowed", settings.sites, (site) => void change({ remove: { sites: site } }));
  list("blocked", settings.blocked_sites, (site) => {
    // Removing a block widens what the browser shares: the person says so.
    if (confirm(`Unblock ${site}? Chat with Work may then use it${settings.all_sites ? "" : " if it's allowed"}.`)) {
      void change({ remove: { blocked_sites: site } });
    }
  });
  const activity = $("activity");
  activity.replaceChildren(...(state.audit ?? []).map((entry) => {
    const item = document.createElement("li");
    const what = document.createElement("span");
    what.textContent = [entry.tool.replace(/^browser_/, ""), entry.dry_run ? "checked" : entry.outcome === "allowed" ? "" : entry.outcome, entry.site].filter(Boolean).join(" · ");
    const when = document.createElement("span");
    when.textContent = new Date(entry.at).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
    item.append(what, when);
    return item;
  }));
  $("stop").hidden = state.stopped || !signedIn;
  $("resume").hidden = !state.stopped || !signedIn;
}

// A list whose entries can be taken off, redrawn only when it changed.
function list(id: string, entries: string[], remove: (entry: string) => void): void {
  const element = $(id);
  if (element.dataset.entries === JSON.stringify(entries)) return;
  element.dataset.entries = JSON.stringify(entries);
  element.replaceChildren(...(entries.length ? entries : ["None yet"]).map((entry) => {
    const item = document.createElement("li");
    item.className = "site";
    const name = document.createElement("span");
    name.textContent = entry;
    item.append(name);
    if (entries.length) {
      const button = document.createElement("button");
      button.textContent = "Remove";
      button.setAttribute("aria-label", `Remove ${entry}`);
      button.addEventListener("click", () => remove(entry));
      item.append(button);
    }
    return item;
  }));
}

// Sends only what was pressed: the background applies it to the settings as
// they are then, so a second press before the first's answer undoes nothing.
async function change(next: SettingsChange): Promise<void> {
  if (!current?.settings) return;
  const state = (await chrome.runtime.sendMessage({ type: "settings", change: next })) as PopupState;
  problem = state.problem ?? null;
  render(state);
}

// What the last thing pressed couldn't do, until something else is pressed.
let problem: string | null = null;

async function ask(type: string, extra: Record<string, unknown> = {}): Promise<void> {
  const state = (await chrome.runtime.sendMessage({ type, ...extra })) as PopupState;
  if (type !== "state") problem = state.problem ?? null;
  render(state);
}

$("sign-in").addEventListener("click", () => void ask("sign_in"));
$("cancel-sign-in").addEventListener("click", () => void ask("cancel_sign_in"));
$("sign-out").addEventListener("click", () => {
  if (confirm("Sign out? Chat with Work can't use this browser until you sign in again. Disconnect it in Settings to remove it there too.")) void ask("sign_out");
});
$("server-save").addEventListener("click", () => void ask("server", { server: ($("server") as HTMLInputElement).value }));
$("enabled").addEventListener("change", (event) => void change({ enabled: (event.target as HTMLInputElement).checked }));
$("changes").addEventListener("change", (event) => void change({ changes: (event.target as HTMLInputElement).checked }));
$("ask").addEventListener("change", (event) => {
  const box = event.target as HTMLInputElement;
  // Turning prompts off widens what runs unasked: the person says so here.
  if (!box.checked && !confirm("Let allowed actions run without asking you each time? Payments and uploads still ask. Bots always ask.")) {
    box.checked = true;
    return;
  }
  void change({ ask: box.checked });
});
$("bots").addEventListener("change", (event) => {
  const box = event.target as HTMLInputElement;
  if (box.checked && !confirm("Let your bots use this browser, on the same sites? Their actions always ask.")) {
    box.checked = false;
    return;
  }
  void change({ bots: box.checked });
});
$("site-mode").addEventListener("change", (event) => {
  const select = event.target as HTMLSelectElement;
  if (select.value === "all" && !confirm("Let Chat with Work use every site except the blocked ones?")) {
    select.value = "listed";
    return;
  }
  void change({ all_sites: select.value === "all" });
});
function addSite(input: string, key: "sites" | "blocked_sites"): void {
  const field = $(input) as HTMLInputElement;
  const entry = siteEntry(field.value);
  $("site-problem").textContent = entry ? "" : "Type a site like github.com, or an address like http://localhost:3000.";
  if (!entry || !current?.settings) return;
  field.value = "";
  // Sent even when the menu still lists it: a removal on its way may take
  // it off first, and the background drops an add of what's already there.
  void change({ add: { [key]: entry } });
}
$("allow").addEventListener("click", () => addSite("allow-input", "sites"));
$("block").addEventListener("click", () => addSite("block-input", "blocked_sites"));
$("allow-input").addEventListener("keydown", (event) => { if ((event as KeyboardEvent).key === "Enter") addSite("allow-input", "sites"); });
$("block-input").addEventListener("keydown", (event) => { if ((event as KeyboardEvent).key === "Enter") addSite("block-input", "blocked_sites"); });

$("stop").addEventListener("click", () => void ask("stop"));
$("resume").addEventListener("click", () => void ask("resume"));
$("file-access").addEventListener("click", () => void ask("file_access"));
void ask("state");
// The connection can change while the menu is open.
setInterval(() => void ask("state"), 1000);

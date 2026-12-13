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

function render(state: PopupState): void {
  current = state;
  if (state.mode === "direct") return renderDirect(state);
  for (const id of ["account", "switches", "direct-sites", "activity-box", "sign-out"]) $(id).hidden = true;
  $("desktop-sites").hidden = false;
  const box = $("state");
  let tone = "positive";
  let text = "Ready";
  let detail = state.changes
    ? "Chat with Work can read and act in its tab group, on permitted sites."
    : "Chat with Work can read the tabs in its tab group, on the sites below.";
  if (state.stopped) {
    tone = "negative";
    text = "Stopped";
    detail = "Chat with Work can't use the browser until you resume it.";
  } else if (state.stoppedOnComputer) {
    tone = "negative";
    text = "Stopped on this computer";
    detail = "Resume it from Chat with Work Desktop's menu, or with cww browser resume.";
  } else if (state.native !== "connected") {
    tone = "attention";
    text = "Chat with Work Desktop isn't installed";
    detail = "Install Chat with Work Desktop, then turn on the browser in its settings.";
  } else if (state.daemon === "not_running") {
    tone = "attention";
    text = "Chat with Work Desktop isn't running";
    detail = "Open Chat with Work Desktop, or start it with cww daemon install.";
  } else if (state.daemon === "refused") {
    tone = "negative";
    text = "Not turned on";
    detail = state.error || "Turn on the browser in Chat with Work Desktop's settings.";
  } else if (state.daemon !== "connected") {
    tone = "attention";
    text = "Connecting…";
    detail = "";
  } else if (!state.all_sites && state.sites.length === 0) {
    tone = "attention";
    text = "No sites allowed yet";
    detail = "Allow the sites Chat with Work may use in Chat with Work Desktop's settings.";
  }
  box.className = `state state--${tone}`;
  $("state-text").textContent = text;
  $("state-detail").textContent = detail;
  $("tabs").textContent =
    state.tabs === 0
      ? "No tabs yet. Chat with Work opens its tabs in its own group. Drag a tab in to share it."
      : `${state.tabs} ${state.tabs === 1 ? "tab" : "tabs"} in the “Chat with Work” group.`;
  const list = $("sites");
  list.replaceChildren(
    ...(state.all_sites ? ["All sites", ...(state.blocked_sites ?? []).map((site) => `Blocked: ${site}`)] : [...(state.sites.length ? state.sites : ["None yet"]), ...(state.blocked_sites ?? []).map((site) => `Blocked: ${site}`)]).map((site) => {
      const item = document.createElement("li");
      item.textContent = site;
      return item;
    }),
  );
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

  let tone = "positive";
  let text = "Ready";
  let detail = settings.changes ? "Chat with Work can read and act in its tab group, on the sites below." : "Chat with Work can read the tabs in its tab group, on the sites below.";
  if (direct.status === "signed_out" || direct.status === "unsupported") {
    tone = "attention"; text = "Not signed in"; detail = "";
  } else if (direct.status === "pairing") {
    tone = "attention"; text = "Waiting for approval"; detail = "";
  } else if (state.stopped) {
    tone = "negative"; text = "Stopped"; detail = "Chat with Work can't use the browser until you resume it.";
  } else if (!settings.enabled) {
    tone = "negative"; text = "Off"; detail = "Turn on Use this browser to let Chat with Work use it.";
  } else if (direct.status === "unavailable") {
    tone = "negative"; text = "Turned off by your organization"; detail = direct.message;
  } else if (direct.status !== "connected") {
    tone = "attention"; text = direct.status === "connecting" ? "Connecting…" : "Offline"; detail = direct.message;
  } else if (!settings.all_sites && settings.sites.length === 0) {
    tone = "attention"; text = "No sites allowed yet"; detail = "Allow the sites Chat with Work may use below.";
  }
  $("state").className = `state state--${tone}`;
  $("state-text").textContent = text;
  $("state-detail").textContent = detail;
  $("tabs").textContent = state.tabs === 0
    ? "No tabs yet. Chat with Work opens its tabs in its own group. Drag a tab in to share it."
    : `${state.tabs} ${state.tabs === 1 ? "tab" : "tabs"} in the “Chat with Work” group.`;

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

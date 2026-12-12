// What the person chose in the extension's menu, when it connects without
// Chat with Work Desktop: these are the switches Desktop's Browser page
// holds otherwise, decided here, on the computer, and never by the server.
// Nothing the server sends changes them; only the menu does
// (background.ts takes its messages from the extension's own pages alone).

// The rules the extension's methods take (actions.ts's Policy), as the
// daemon sends them otherwise.
export interface Policy {
  sites: string[];
  all_sites: boolean;
  blocked_sites: string[];
  stopped: boolean;
  changes: boolean;
}

export interface Settings {
  // Use this browser: off, no tool is offered and every call is refused.
  enabled: boolean;
  // Allow actions (opening, clicking, typing, choosing, uploads and
  // downloads), not only reading.
  changes: boolean;
  // Ask before browser actions: on by default. Off, permitted actions run
  // without a card in the owner's own chats; uploads and payments still ask.
  ask: boolean;
  // Only these sites (the default, none at first), or all sites but the blocked.
  sites: string[];
  all_sites: boolean;
  blocked_sites: string[];
  // Bots' chats may use this browser too, on the same sites.
  bots: boolean;
}

export const DEFAULTS: Settings = {
  enabled: true, changes: false, ask: true, sites: [], all_sites: false, blocked_sites: [], bots: false,
};

const KEY = "directSettings";

export function normalize(stored: unknown): Settings {
  const value = (stored && typeof stored === "object" ? stored : {}) as Record<string, unknown>;
  const list = (entry: unknown) => Array.isArray(entry) ? entry.filter((site): site is string => typeof site === "string" && site.length <= 300).slice(0, 500) : [];
  return {
    enabled: value.enabled !== false,
    changes: value.changes === true,
    ask: value.ask !== false,
    sites: list(value.sites),
    all_sites: value.all_sites === true,
    blocked_sites: list(value.blocked_sites),
    bots: value.bots === true,
  };
}

export async function loadSettings(): Promise<Settings> {
  return normalize((await chrome.storage.local.get(KEY))[KEY]);
}

export async function saveSettings(settings: Settings): Promise<void> {
  await chrome.storage.local.set({ [KEY]: normalize(settings) });
}

// The rules the extension's methods check, as the daemon sends them.
export function policyOf(settings: Settings, stopped: boolean): Policy {
  return {
    sites: settings.sites, all_sites: settings.all_sites, blocked_sites: settings.blocked_sites,
    stopped: stopped || !settings.enabled, changes: settings.changes,
  };
}

// Whether actions may run without a card: the owner turned off Ask before
// browser actions here, and actions are allowed and not stopped.
export function autoApproves(settings: Settings, stopped: boolean): boolean {
  return !settings.ask && settings.changes && settings.enabled && !stopped;
}

// A site as typed in the menu: a bare host, or an origin with its scheme.
// Returns what's kept, or null for something that names no site.
export function siteEntry(text: string): string | null {
  const entry = text.trim().toLowerCase().replace(/\/+$/, "");
  if (!entry || entry.length > 300) return null;
  if (entry.includes("://")) {
    try {
      const url = new URL(entry);
      if ((url.protocol !== "https:" && url.protocol !== "http:") || url.username || url.password || url.pathname !== "/" || url.search || url.hash) return null;
      return url.origin;
    } catch {
      return null;
    }
  }
  if (/[/?#@:*\s\\]/.test(entry)) return null;
  try {
    const host = new URL(`https://${entry}`).hostname.replace(/\.+$/, "");
    return host.includes(".") || host === "localhost" ? host : null;
  } catch {
    return null;
  }
}

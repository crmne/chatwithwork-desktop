// The local audit, when there is no daemon to keep it: each call's tool,
// tab, site (host only), outcome and duration, and which chat or bot asked,
// never page text, file names or what was typed. Kept in the extension's
// storage, newest last, the latest MAX_ENTRIES; the menu shows the newest.

export interface AuditEntry {
  at: string;
  tool: string;
  outcome: "allowed" | "denied" | "error";
  code?: string;
  site?: string;
  tab?: number;
  dry_run?: boolean;
  chat?: string;
  bot?: string;
  automatic?: boolean;
  duration_ms: number;
}

export const MAX_ENTRIES = 500;
const KEY = "directAudit";

// Only the fields above, each cut short, whatever a caller passes.
export function clean(entry: AuditEntry): AuditEntry {
  const text = (value: unknown, max: number) => typeof value === "string" ? value.slice(0, max) : undefined;
  return {
    at: entry.at,
    tool: text(entry.tool, 40) ?? "",
    outcome: entry.outcome,
    code: text(entry.code, 40),
    site: text(entry.site, 255),
    tab: typeof entry.tab === "number" ? entry.tab : undefined,
    dry_run: entry.dry_run === true ? true : undefined,
    chat: text(entry.chat, 40),
    bot: text(entry.bot, 20),
    automatic: entry.automatic === true ? true : undefined,
    duration_ms: Math.round(entry.duration_ms),
  };
}

let writing: Promise<void> = Promise.resolve();

export function append(entry: AuditEntry): Promise<void> {
  writing = writing.then(async () => {
    const stored = (await chrome.storage.local.get(KEY))[KEY];
    const entries = Array.isArray(stored) ? stored as AuditEntry[] : [];
    entries.push(clean(entry));
    await chrome.storage.local.set({ [KEY]: entries.slice(-MAX_ENTRIES) });
  }).catch(() => {});
  return writing;
}

export async function recent(count = 20): Promise<AuditEntry[]> {
  const stored = (await chrome.storage.local.get(KEY))[KEY];
  return (Array.isArray(stored) ? stored as AuditEntry[] : []).slice(-count).reverse();
}

export async function forget(): Promise<void> {
  await chrome.storage.local.remove(KEY);
}

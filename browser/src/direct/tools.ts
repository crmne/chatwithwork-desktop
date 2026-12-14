// The browser's tools, checked here when there is no daemon to check them
// first: what the daemon does around each call (src/browsing/tools.rs) is
// done here, before and after the extension's own methods, which check
// everything again as they always do. So each rule holds twice in the
// browser, and the server checks once more.
//
// - Stop and the person's Use this browser switch, before and after.
// - Actions only while the person allowed them in the menu.
// - Bots only while the person let them in, in the menu; never automatic.
// - Automatic actions (Ask before browser actions off) only for the owner's
//   ordinary chats (the server says so per call), each after its own dry run,
//   never a click that pays, never an upload; and the menu's switch checked
//   again after the dry run.
// - Every page an answer carries is on an allowed site, or nothing goes out.
// - Reads within the read budget, actions within the change budget.

import { ToolError, browserStopped } from "../errors.js";
import { hostOfUrl, siteAllowed } from "../sites.js";
import { DEFINITIONS, type Definition } from "./definitions.js";
import type { Limiter } from "./limits.js";
import { autoApproves, policyOf, type Policy, type Settings } from "./settings.js";

export type Params = Record<string, unknown>;

// Who a call is for, from the request's _meta as the server sets it.
export interface Caller {
  chat: string;
  // A bot's chat: its id.
  bot?: string;
  // The server says the owner's own chat may use the computer's automatic
  // browser actions for this call.
  automatic: boolean;
}

export interface Answer {
  value: Record<string, unknown>;
  images: { mime_type: string; data: string }[];
  site?: string;
}

export interface Environment {
  settings(): Settings;
  stopped(): boolean;
  limiter: Limiter;
  // One of the extension's own methods (actions.ts, changes.ts,
  // positional.ts), with the rules as they are now.
  method(name: string, params: Params, policy: Policy): Promise<unknown>;
  // Uploads and downloads through the chat's files, where they're offered.
  files?: ChatFiles;
}

export interface ChatFiles {
  definitions: Definition[];
  call(name: string, args: Params, environment: Environment, caller: Caller, deadline: CallDeadline): Promise<Answer>;
}

// How long one call may take the extension, as the daemon waits (18 s),
// inside the server's 20.
export const CALL_TIMEOUT_MS = 18_000;
// How often a call with several steps looks whether the person pressed
// Stop: nothing tells the tools at once, and a step that hasn't started by
// then never starts.
const STOP_CHECK_MS = 50;

// One deadline for a whole call of several steps (a file's transfer and
// the page's part): past it, or once the person stops the browser, the call
// fails, and its signal is aborted, so no step that hasn't started yet
// starts, and a request to Chat with Work still waiting is dropped. Racing
// only the answer would let a late step change the page after Chat with
// Work stopped waiting.
export class CallDeadline {
  private readonly controller = new AbortController();
  private readonly timer: ReturnType<typeof setTimeout>;
  private watcher: ReturnType<typeof setInterval> | undefined;
  private unknown: string | undefined;

  constructor(ms = CALL_TIMEOUT_MS, message = "the browser didn't finish in time; nothing more was done") {
    this.timer = setTimeout(() => this.controller.abort(new ToolError("page_error", message)), ms);
  }

  get signal(): AbortSignal {
    return this.controller.signal;
  }

  // Ends the call as browser_stopped as soon as `stopped` says so.
  watch(stopped: () => boolean): void {
    this.watcher = setInterval(() => {
      if (stopped()) this.controller.abort(browserStopped());
    }, STOP_CHECK_MS);
  }

  // Once a request that changes something has gone (a file sent into the
  // chat), the call ending can't say nothing was done: why it ended says
  // `note` too, what may have happened and what to check.
  outcomeUnknown(note: string): void {
    this.unknown = note;
  }

  // Why the call ended.
  reason(): unknown {
    const reason = this.signal.reason;
    if (!this.unknown || !(reason instanceof ToolError)) return reason;
    return new ToolError(reason.code, `${reason.message.replace(/; nothing more was done$/, "")}. ${this.unknown}`);
  }

  // Throws why the call ended, if it has.
  check(): void {
    if (this.signal.aborted) throw this.reason();
  }

  race<T>(work: Promise<T>): Promise<T> {
    return new Promise<T>((resolve, reject) => {
      if (this.signal.aborted) return reject(this.reason());
      const ended = () => reject(this.reason());
      this.signal.addEventListener("abort", ended, { once: true });
      work.then(resolve, reject).finally(() => this.signal.removeEventListener("abort", ended));
    });
  }

  end(): void {
    clearTimeout(this.timer);
    clearInterval(this.watcher);
  }
}

// The tools offered now: none while the browser is off, the reads, and the
// actions while the person allowed them.
export function offered(environment: Environment): Definition[] {
  const settings = environment.settings();
  if (!settings.enabled) return [];
  const all = [...DEFINITIONS, ...(environment.files?.definitions ?? [])];
  return all.filter((definition) => definition.kind === "read" || settings.changes);
}

// Actions the extension binds to what their dry run showed: the check
// right before an automatic one says `preflight`, so it doesn't replace it.
function bindsToPreview(name: string, args: Params): boolean {
  return ["browser_click_at", "browser_drag", "browser_press"].includes(name) || (name === "browser_type" && !("ref" in args));
}

function needsApproval(message: string): ToolError {
  return new ToolError("needs_approval", message);
}

const ALREADY_RAN = "The action may already have run, so the page shouldn't be acted on again before the person checks it";

function notAllowed(url: string): ToolError {
  return new ToolError("site_not_allowed", `${hostOfUrl(url) || "that page"} isn't on the sites the person allowed for Chat with Work in this browser`);
}

export function checkArguments(definition: Definition, args: Params): void {
  for (const key of Object.keys(args)) {
    if (!Object.hasOwn(definition.input.properties, key)) {
      throw new ToolError("invalid_argument", `unknown argument ${key.slice(0, 40)}`);
    }
  }
}

function checkAutomatic(environment: Environment, caller: Caller): void {
  if (!autoApproves(environment.settings(), environment.stopped()) || caller.bot) {
    throw needsApproval("Browser actions require the person's approval in this browser. The automatic-actions choice does not apply to bots.");
  }
}

// What the extension calls each tool: a screenshot is a `look` the
// positional tools can point at, and pointing with a scroll is a wheel.
export function methodFor(name: string, args: Params): string {
  if (name === "browser_screenshot") return "look";
  if (name === "browser_hover" && ("delta_x" in args || "delta_y" in args)) return "wheel";
  return name.replace(/^browser_/, "");
}

const NOT_IN_TIME = "the browser didn't answer in time; the page may still be loading";
// A typing past its deadline changes nothing more, but what went before it
// stays: the field may have been cleared, or typed into.
const TYPE_NOT_IN_TIME = "the browser didn't answer in time, and nothing more is typed or pressed now; the field may have been cleared, or typed into, so look at the page before trying again";

// Fails at `deadline` (ms since the epoch), which doesn't stop the work.
async function timed<T>(work: Promise<T>, deadline = Date.now() + CALL_TIMEOUT_MS, late = NOT_IN_TIME): Promise<T> {
  let timer: ReturnType<typeof setTimeout> | undefined;
  try {
    return await Promise.race([
      work,
      new Promise<T>((_, reject) => {
        timer = setTimeout(() => reject(new ToolError("page_error", late)), Math.max(0, deadline - Date.now()));
      }),
    ]);
  } finally {
    clearTimeout(timer);
  }
}

export async function callTool(name: string, args: Params, caller: Caller, environment: Environment): Promise<Answer> {
  const definition = offered(environment).find((entry) => entry.name === name);
  if (!definition) {
    const known = [...DEFINITIONS, ...(environment.files?.definitions ?? [])].some((entry) => entry.name === name);
    if (!known) throw new ToolError("invalid_argument", `${name.slice(0, 64)} is not a browser tool`);
    if (environment.stopped() || !environment.settings().enabled) throw browserStopped();
    throw new ToolError("not_writable", "the person allowed Chat with Work only to read in this browser; they can allow actions in the extension's menu");
  }
  if (!args || typeof args !== "object" || Array.isArray(args)) throw new ToolError("invalid_argument", "arguments must be an object");
  checkArguments(definition, args);
  if (caller.automatic && caller.bot) throw needsApproval("Bots keep their own browser approval rules.");
  if (environment.stopped()) throw browserStopped();
  if (caller.bot && !environment.settings().bots) {
    throw new ToolError("not_lent", "the person hasn't let bots use this browser; they can in the extension's menu");
  }
  environment.limiter.checkCall();
  if (environment.files?.definitions.some((entry) => entry.name === name)) {
    const deadline = new CallDeadline();
    deadline.watch(() => environment.stopped() || !environment.settings().enabled);
    try {
      return await deadline.race(environment.files.call(name, args, environment, caller, deadline));
    } finally {
      deadline.end();
    }
  }

  const isChange = definition.kind !== "read";
  const dryRun = args.dry_run === true;
  const method = methodFor(name, args);
  if (isChange && caller.automatic && !dryRun) {
    checkAutomatic(environment, caller);
    const preview: Params = { ...args, dry_run: true };
    if (bindsToPreview(name, preview)) preview.preflight = true;
    const checked = await timed(environment.method(method, preview, policyOf(environment.settings(), environment.stopped()))) as Params;
    // A click that pays or buys is never automatic: the person approves it
    // on its own card, which names the amount.
    if (checked?.purchase === true) {
      throw needsApproval("This action pays or buys something, so it needs the person's approval on its own card, whatever the automatic-actions choice.");
    }
    // The person may have restored prompts during the dry run.
    checkAutomatic(environment, caller);
  }
  if (isChange && !dryRun) environment.limiter.checkChange();

  const params: Params = { ...args };
  // An automatic click, Enter or Space on what has focus, or Enter after
  // typing, is refused by the extension right before the press if it pays:
  // the page can rename a button, or move focus to one, after the dry run.
  if (caller.automatic && !dryRun && (method === "click" || method === "click_at" || method === "press" || (method === "type" && args.submit === true))) params.unless_pays = true;
  // Its key waits for any other in the tab (bindKey), and timed() doesn't
  // stop it: it's told when this call stops waiting, so it never goes after.
  // Nor does typing change the field after (fillField).
  const deadline = Date.now() + CALL_TIMEOUT_MS;
  const typing = method === "type" && !dryRun;
  if ((params.unless_pays && method === "press") || typing) params.deadline = deadline;
  // A read holds what it may return until it ends, so two reads in one
  // chat at once can't both spend what's left of the hour.
  const reading = name === "browser_read" ? environment.limiter.reserveRead(caller.chat) : null;
  let read = 0;
  try {
    if (reading) {
      const asked = typeof params.max_chars === "number" ? params.max_chars : 32_000;
      params.max_chars = Math.max(1, Math.min(asked, reading.allowance));
    }

    let value = (await timed(environment.method(method, params, policyOf(environment.settings(), environment.stopped())), deadline, typing ? TYPE_NOT_IN_TIME : NOT_IN_TIME)) as Record<string, unknown>;
    if (!value || typeof value !== "object") throw new ToolError("page_error", "the browser sent no answer");
    // The person may have stopped the browser, or taken a site off the list,
    // while the extension worked: the answer follows the rules as they are now.
    // An action has run by then, which the refusal says, never the page.
    const settings = environment.settings();
    const ran = (refusal: ToolError) => isChange && !dryRun ? new ToolError(refusal.code, `${refusal.message}. ${ALREADY_RAN}`, true) : refusal;
    if (environment.stopped() || !settings.enabled) throw ran(browserStopped());
    const url = typeof value.url === "string" ? value.url : undefined;
    if (url !== undefined && !siteAllowed(url, settings.sites, settings.all_sites, settings.blocked_sites)) throw ran(notAllowed(url));
    if (name === "browser_tabs") value = tabsAnswer(value, settings);
    // Counted in characters, as `browser_read` pages its text, so an emoji
    // is one, not two.
    if (reading && typeof value.text === "string") read = Array.from(value.text).length;
    return finish(name, value, url);
  } finally {
    reading?.settle(read);
  }
}

// An answer with its picture apart, as the daemon sends it: an action's
// fresh look carries its picture inside it.
export function finish(name: string, value: Record<string, unknown>, url?: string): Answer {
  const look = value.look as Record<string, unknown> | undefined;
  if (!("image" in value) && look && typeof look === "object" && "image" in look) {
    value.image = look.image;
    delete look.image;
  }
  const image = takeImage(value);
  if (name === "browser_screenshot" && !image) throw new ToolError("page_error", "the browser sent no picture");
  return { value, images: image ? [image] : [], site: url ? hostOfUrl(url) : undefined };
}

function takeImage(value: Record<string, unknown>): { mime_type: string; data: string } | null {
  const image = value.image as Record<string, unknown> | undefined;
  delete value.image;
  if (!image || typeof image !== "object") return null;
  const { mime_type: mime, data } = image;
  return (mime === "image/jpeg" || mime === "image/png") && typeof data === "string" ? { mime_type: mime, data } : null;
}

// Tabs on sites that aren't allowed show only their site.
export function tabsAnswer(value: Record<string, unknown>, settings: Settings): Record<string, unknown> {
  const tabs = Array.isArray(value.tabs) ? value.tabs as Record<string, unknown>[] : [];
  return {
    tabs: tabs.map((tab) => {
      const url = typeof tab.url === "string" ? tab.url : "";
      if (siteAllowed(url, settings.sites, settings.all_sites, settings.blocked_sites)) {
        return { tab: tab.tab ?? null, title: tab.title ?? null, url, allowed: true, loading: tab.loading === true };
      }
      const site = url ? hostOfUrl(url) : typeof tab.site === "string" ? tab.site : "";
      return { tab: tab.tab ?? null, site, allowed: false };
    }),
    sites: settings.sites, all_sites: settings.all_sites, blocked_sites: settings.blocked_sites,
  };
}

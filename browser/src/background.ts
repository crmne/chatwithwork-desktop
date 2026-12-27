// The service worker: connects to Chat with Work Desktop through native
// messaging, answers the daemon's requests with the methods in actions.ts,
// and keeps the kill switch. An open native port keeps the worker alive;
// an alarm brings it back to reconnect.

import { methods as readMethods, type Policy } from "./actions.js";
import { changeMethods } from "./changes.js";
import { cancelEngine, engineEvents, engineMethods } from "./engine.js";
import { halt } from "./cdp.js";
import { browserStopped, ToolError } from "./errors.js";
import { groupTabs } from "./group.js";
import { directUploadMethods, fileAccess, uploadMethods } from "./uploads.js";
import { positionalMethods } from "./positional.js";
import { present } from "./presence.js";
import { cancelScript, scriptEvents, scriptMethods } from "./script.js";
import { DirectConnection } from "./direct/connection.js";
import { Limiter, limitsFrom } from "./direct/limits.js";
import { applyChange, DEFAULTS, loadSettings, policyOf, saveSettings, type Settings } from "./direct/settings.js";
import { recent } from "./direct/audit.js";
import { chatFiles } from "./direct/files.js";
import type { Environment } from "./direct/tools.js";

export const HOST = "com.chatwithwork.desktop";
const RECONNECT_ALARM = "reconnect";
const methods = { ...readMethods, ...changeMethods, ...uploadMethods, ...positionalMethods, ...engineMethods, ...scriptMethods };

type DaemonState = "connected" | "not_running" | "refused" | "unknown";

const state = {
  // Native messaging: whether `cww` is running for us.
  native: "disconnected" as "connected" | "disconnected",
  // The daemon behind it.
  daemon: "unknown" as DaemonState,
  error: "",
  policy: { sites: [], all_sites: false, blocked_sites: [], stopped: false, changes: false } as Policy,
  // The person pressed Stop in this extension.
  stopped: false,
  // Calls in progress, for the icon's title.
  busy: 0,
};

let port: chrome.runtime.Port | null = null;
let connectionGeneration = 0;
// Whether the native host answered on the current port: Chat with Work
// Desktop is installed. A port that closes before it answers means there's
// no Desktop, and the extension connects on its own (direct/), if the person
// signed in there. One browser is never two devices: while Desktop answers,
// the direct connection stays closed.
let nativeAnswered = false;
let mode: "desktop" | "direct" | "unknown" = "unknown";

// What the person chose in the menu for the direct connection.
let settings: Settings = DEFAULTS;
const limiter = new Limiter();
const environment: Environment = {
  settings: () => settings,
  // Desktop taking over stops what the direct connection still runs, as
  // Stop does: a call's deadline ends it, and its last checks refuse.
  stopped: () => state.stopped || mode !== "direct",
  limiter,
  method: (name, params, policy) => runMethod(name, params, policy),
};
const direct = new DirectConnection(environment, chrome.runtime.getManifest().version, () => void refreshBadge());
environment.files = chatFiles(direct);

async function loadDirect(): Promise<void> {
  settings = await loadSettings();
  try {
    limiter.limits = limitsFrom(await chrome.storage.managed.get(null));
  } catch {
    // No managed policy in this browser.
  }
}
const directLoaded = loadDirect();

function useDirect(): void {
  if (mode === "direct") return;
  mode = "direct";
  void Promise.all([directLoaded, loaded]).then(async () => {
    // Desktop may have answered while the settings loaded: then it's Desktop's.
    if (mode !== "direct") return;
    // A Stop Desktop sent stays with Desktop: here only this menu's Stop and
    // Use this browser decide.
    await halt(state.stopped || !settings.enabled, stopAll);
    if (mode === "direct") await direct.start();
  });
  void refreshBadge();
}

function useDesktop(): void {
  if (mode === "desktop") return;
  mode = "desktop";
  direct.stop();
  void refreshBadge();
}

async function loadStopped(): Promise<void> {
  const stored = await chrome.storage.local.get("stopped");
  state.stopped = stored.stopped === true;
  await halt(state.stopped || state.policy.stopped);
}

// The kill switch is read before anything connects or answers, so a worker
// that just started never says it isn't stopped when it is.
const loaded = loadStopped();

async function connect(): Promise<void> {
  await loaded;
  if (port) return;
  let next: chrome.runtime.Port;
  try {
    next = chrome.runtime.connectNative(HOST);
  } catch (error) {
    state.error = String((error as Error)?.message ?? error);
    useDirect();
    scheduleReconnect();
    return;
  }
  port = next;
  nativeAnswered = false;
  state.native = "connected";
  state.error = "";
  next.onMessage.addListener((message) => {
    if (!nativeAnswered) {
      nativeAnswered = true;
      useDesktop();
    }
    void onMessage(message);
  });
  next.onDisconnect.addListener(() => {
    state.error = chrome.runtime.lastError?.message ?? "";
    connectionGeneration++;
    void cancelEngine(); void cancelScript();
    port = null;
    state.native = "disconnected";
    state.daemon = "unknown";
    // The host never answered: there's no Desktop here.
    if (!nativeAnswered) useDirect();
    void refreshBadge();
    scheduleReconnect();
  });
  announceHello();
  void refreshBadge();
}

function announceHello(): void {
  // Turning the browser's file access switch reloads the extension, so it
  // says it again in the next hello.
  void fileAccess().then((access) => post({
    event: "hello",
    version: chrome.runtime.getManifest().version,
    site_policy_version: 2,
    engine_protocol: 1,
    uploads: 1,
    pointer: 1,
    // Refuses an automatic click that pays, right before the press (unless_pays).
    purchases: 1,
    scripts: 1,
    file_access: access,
    browser: navigator.userAgent,
    stopped: state.stopped,
  }));
}

function scheduleReconnect(): void {
  void chrome.alarms.create(RECONNECT_ALARM, { delayInMinutes: 0.5 });
}

engineEvents(message => post(message));
scriptEvents(message => post(message));
async function stopAll(): Promise<void> { await Promise.all([cancelEngine(), cancelScript()]); }

function post(message: unknown): void {
  try {
    port?.postMessage(message);
  } catch {
    // The port closed meanwhile; onDisconnect reconnects.
  }
}

async function onMessage(message: any): Promise<void> {
  if (!message || typeof message !== "object") return;
  if (message.event === "daemon") {
    connectionGeneration++;
    void cancelEngine(); void cancelScript();
    state.daemon = (["connected", "not_running", "refused"].includes(message.state) ? message.state : "unknown") as DaemonState;
    state.error = typeof message.message === "string" ? message.message.slice(0, 300) : "";
    // The native host survives a daemon restart. The new daemon needs our
    // identity and current Stop state even though this native port stayed open.
    if (state.daemon === "connected") announceHello();
    void refreshBadge();
    return;
  }
  if (message.method === "policy" && message.id === undefined) {
    const params = message.params ?? {};
    Object.assign(state.policy, {
      sites: Array.isArray(params.sites) ? params.sites.filter((s: unknown) => typeof s === "string") : [],
      all_sites: params.all_sites === true,
      blocked_sites: Array.isArray(params.blocked_sites) ? params.blocked_sites.filter((s: unknown) => typeof s === "string") : [],
      stopped: params.stopped === true,
      changes: params.changes === true,
    });
    if (state.stopped || state.policy.stopped) await halt(true, stopAll);
    else {
      // A script runs only while actions are allowed.
      const cancellation = Promise.all([cancelEngine(), state.policy.changes ? undefined : cancelScript()]);
      await halt(false); await cancellation;
    }
    void refreshBadge();
    return;
  }
  if (typeof message.id !== "number" || typeof message.method !== "string") return;
  const connection = port;
  const generation = connectionGeneration;
  const reply = await answer(message.method, message.params ?? {});
  if (port === connection && generation === connectionGeneration) post({ id: message.id, ...reply });
}

const READS = new Set(["tabs", "read", "screenshot", "look", "wait"]);
// The direct connection reaches the methods of single actions only: the
// bundled engine and scripts are Desktop's, and `fetch` (a download's bytes)
// only through the chat's files (direct/files.ts).
const DIRECT_METHODS = new Set(["tabs", "read", "look", "scroll", "wait", "hover", "wheel", "open", "back", "close", "select", "click", "type", "click_at", "drag", "press", "fetch", "upload_bytes"]);
// Methods only the direct connection reaches: an upload of bytes the
// extension holds, never one the daemon could ask for.
const directMethods = { ...methods, ...directUploadMethods };

// One of the extension's methods, with the rules in `policy`; throws a
// ToolError. Stop pressed while it ran: what it found doesn't go out.
async function runMethod(method: string, params: unknown, policy: Policy, viaDirect = true): Promise<unknown> {
  await loaded;
  const stopped = () => state.stopped || policy.stopped || (!viaDirect && state.policy.stopped) || (viaDirect && (mode !== "direct" || !settings.enabled));
  if (stopped() && method !== "engine_cancel") throw browserStopped();
  if (viaDirect && !DIRECT_METHODS.has(method)) throw new ToolError("invalid_argument", `unknown method ${method.slice(0, 40)}`);
  const table: Record<string, typeof methods[string]> = viaDirect ? directMethods : methods;
  const run = Object.hasOwn(table, method) ? table[method] : undefined;
  if (!run) throw new ToolError("invalid_argument", `unknown method ${method.slice(0, 40)}`);
  if (!params || typeof params !== "object" || Array.isArray(params)) {
    throw new ToolError("invalid_argument", "params must be an object");
  }
  state.busy++;
  void refreshBadge();
  try {
    let result: unknown;
    try {
      result = await run(params as Record<string, unknown>, policy);
    } catch (error) {
      // A read that another extension's frame broke midway (the browser let
      // go of the tab as the frame loaded) is read once more: it changes
      // nothing, and the frame is out of the tab by then.
      if (!READS.has(method) || !(error instanceof ToolError) || !/another extension's frame|attachment ended|not attached|Cannot find context|context was destroyed/i.test(error.message)) throw error;
      result = await run(params as Record<string, unknown>, policy);
    }
    if (stopped() && method !== "engine_cancel") throw browserStopped();
    return result;
  } catch (error) {
    // Stop lets go of the tab while a call may still be asking it something,
    // so the call can fail on that first ("not found", a page error): say it
    // was stopped, unless the error tells what the action already did.
    if (stopped() && method !== "engine_cancel" && !(error instanceof ToolError && error.afterAction)) throw browserStopped();
    throw error;
  } finally {
    state.busy--;
    setTimeout(() => void refreshBadge(), 1500);
  }
}

async function answer(method: string, params: unknown): Promise<{ result: unknown } | { error: { code: string; message: string } }> {
  try {
    return { result: await runMethod(method, params, state.policy, false) };
  } catch (error) {
    if (error instanceof ToolError) return { error: { code: error.code, message: error.message } };
    return { error: { code: "internal", message: String((error as Error)?.message ?? error).slice(0, 300) } };
  }
}


// The icon's badge and the marks on the group's tabs say the same as the
// menu: ON for as long as Chat with Work can use the browser, not only in
// the moments it does.
async function refreshBadge(): Promise<void> {
  const off = state.stopped || (mode === "direct" ? !settings.enabled : state.policy.stopped);
  const ready = mode === "direct" ? direct.snapshot().status === "connected" : state.native === "connected" && state.daemon === "connected";
  const rules = mode === "direct" ? policyOf(settings, state.stopped) : state.policy;
  const sites = rules.all_sites || rules.sites.length > 0;
  present(ready && !off ? rules : null);
  let text = "ON";
  let color = "#16a34a";
  let title = state.busy > 0 ? "Chat with Work is using a tab" : "Chat with Work is connected";
  if (off) {
    text = "OFF";
    color = "#71717a";
    title = "Chat with Work: stopped";
  } else if (!ready) {
    text = "!";
    color = "#d97706";
    title = mode === "direct" ? "Chat with Work: not connected" : "Chat with Work: Chat with Work Desktop isn't connected";
  } else if (!sites) {
    text = "!";
    color = "#d97706";
    title = "Chat with Work: no sites allowed yet";
  }
  await chrome.action.setBadgeText({ text }).catch(() => {});
  await chrome.action.setBadgeBackgroundColor({ color }).catch(() => {});
  await chrome.action.setTitle({ title }).catch(() => {});
}

async function setStopped(stopped: boolean): Promise<void> {
  state.stopped = stopped;
  await Promise.all([chrome.storage.local.set({ stopped }), halt(state.stopped || (mode === "direct" ? !settings.enabled : state.policy.stopped), stopAll)]);
  post({ event: "state", stopped });
  await refreshBadge();
}

let menuQueue: Promise<void> = Promise.resolve();

// The popup's questions.
chrome.runtime.onMessage.addListener((message, sender, reply) => {
  // Only the extension's own menu, in its popup or opened as a page.
  if (sender.id !== chrome.runtime.id || !sender.url?.startsWith(chrome.runtime.getURL("popup.html"))) {
    return false;
  }
  // Stop never waits behind anything.
  if (message?.type === "stop") void setStopped(true);
  // One at a time, in the order the menu sent them: a server saved, then Sign in, signs in there.
  menuQueue = menuQueue.then(async () => {
    let problem: string | null = null;
    if (message?.type === "stop") await setStopped(true);
    if (message?.type === "resume") await setStopped(false);
    if (message?.type === "reconnect") await connect();
    if (message?.type === "sign_in" && mode === "direct") await direct.signIn();
    if (message?.type === "cancel_sign_in") await direct.cancelPairing();
    if (message?.type === "sign_out") await direct.signOut();
    if (message?.type === "server" && typeof message.server === "string") problem = await direct.setServer(message.server);
    if (message?.type === "settings" && message.change) await changeSettings(applyChange(settings, message.change));
    // The browser's own page for this extension, where its file access switch is.
    if (message?.type === "file_access") {
      await chrome.tabs.create({ url: `chrome://extensions/?id=${chrome.runtime.id}` }).catch(() => {});
    }
    const tabs = await groupTabs();
    reply({
      native: state.native,
      daemon: state.daemon,
      error: state.error,
      stopped: state.stopped,
      stoppedOnComputer: state.policy.stopped,
      sites: state.policy.sites,
      all_sites: state.policy.all_sites,
      blocked_sites: state.policy.blocked_sites,
      changes: state.policy.changes,
      tabs: tabs.length,
      fileAccess: await fileAccess(),
      version: chrome.runtime.getManifest().version,
      mode,
      direct: direct.snapshot(),
      settings,
      audit: mode === "direct" ? await recent(8) : [],
      problem,
    });
  }).catch(() => {});
  return true;
});

// The menu's switches, saved here and only here. Turning the browser off
// detaches at once, as Stop does.
async function changeSettings(next: Settings): Promise<void> {
  settings = next;
  await saveSettings(next);
  await halt(state.stopped || !next.enabled, stopAll);
  await refreshBadge();
}

chrome.alarms.onAlarm.addListener((alarm) => {
  if (alarm.name === RECONNECT_ALARM) {
    void connect();
    if (mode === "direct") void direct.wake();
  }
});
// A worker that slept comes back to its socket within the alarm's period.
void chrome.alarms.create(RECONNECT_ALARM, { periodInMinutes: 0.5 });
chrome.runtime.onStartup.addListener(() => void connect());
chrome.runtime.onInstalled.addListener(() => void connect());

void connect().then(() => refreshBadge());

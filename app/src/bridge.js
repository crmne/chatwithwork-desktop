// Chat with Work Desktop's bridge, run before every page of the main
// window. On pages of the server it belongs to, it gives the page
// `window.ChatWithWorkDesktop` (docs/desktop-server-contract.md) and sends
// links and forms that leave the server to the default browser. On any
// other page it does nothing: the app refuses their requests anyway.
(() => {
  const ORIGIN = __ORIGIN__;
  if (window.location.origin !== ORIGIN || window.ChatWithWorkDesktop) return;
  const internals = window.__TAURI_INTERNALS__;
  if (!internals || typeof internals.invoke !== "function") return;
  const invoke = (command, args) => internals.invoke(command, args || {});
  // This content belongs to a separate native webview. The proof stays in
  // this main-frame closure; embedded frames cannot place a local pane.
  const preferences = window.top === window ? Object.freeze({
    present: (request) => invoke("settings_present", {
      proof: __SETTINGS_PROOF__,
      request: { ...request, viewport: { width: window.innerWidth, height: window.innerHeight } },
    }),
    hide: () => invoke("settings_hide", { proof: __SETTINGS_PROOF__ }),
  }) : undefined;

  const change = (action, fields) => invoke("computer_change", { change: { action, ...fields } });

  // This computer: what it shares and allows, decided here. Narrowing
  // happens at once; widening only after the person's yes in the app's own
  // dialog, which resolves { declined: true } when they say no.
  const computer = Object.freeze({
    status: () => invoke("computer"),
    pause: () => change("pause"),
    resume: () => change("resume"),
    addFolder: () => invoke("computer_add_folder"),
    removeFolder: (folder) => change("remove", { folder: String(folder) }),
    renameFolder: (folder, label) => change("rename", { folder: String(folder), label: String(label) }),
    allowChanges: (folder, on) => change("changes", { folder: String(folder), on: Boolean(on) }),
    allowCommands: (folder, on) => change("commands", { folder: String(folder), on: Boolean(on) }),
    allowNetwork: (folder, on) => change("network", { folder: String(folder), on: Boolean(on) }),
    allowLocalServices: (folder, on) => change("local_services", { folder: String(folder), on: Boolean(on) }),
    // Asks the person, in the app's own dialog, to let a folder's commands
    // reach one address a command was refused. The app places the address
    // and names the bot, folder and service itself. It resolves
    // { allowed: true } or { declined: true }, and nothing else.
    allowReach: ({ folder, host, port, bot, once }) => invoke("computer_allow_reach", {
      request: {
        folder: String(folder),
        host: String(host),
        port: Number(port),
        ...(bot ? { bot: String(bot) } : {}),
        once: Boolean(once),
      },
    }),
    notifications: () => invoke("computer_notifications", { ask: false }),
    allowNotifications: () => invoke("computer_notifications", { ask: true }),
    // Asks the person, in the app's own window, to let a bot code here. It
    // resolves { ready: true } or { declined: true }, and nothing else.
    setUpCoding: ({ bot, agent, repository }) => invoke("computer_set_up_coding", {
      request: { bot: String(bot), ...(agent ? { agent: String(agent) } : {}), ...(repository ? { repository: String(repository) } : {}) },
    }),
  });

  // A scan for the composer: the scan window opens, and once the person
  // attaches what they scanned, it comes back as a PDF File (null if they
  // close the window instead).
  //
  // `scan_file` answers raw bytes: an ArrayBuffer through Tauri's IPC
  // protocol, but a plain array of numbers once the page's Content Security
  // Policy made Tauri fall back to postMessage, as Chat with Work's pages
  // do. A File made from that array holds its numbers as text ("37,80,68,"),
  // which no PDF reader opens, so the bytes become bytes again first.
  const fileOf = async (scanned) => {
    if (!scanned) return null;
    const answer = await invoke("scan_file", { id: scanned.id });
    const bytes = Array.isArray(answer) ? Uint8Array.from(answer) : answer;
    return new File([bytes], scanned.name, { type: "application/pdf" });
  };
  const scan = async () => fileOf(await invoke("scan"));

  // A scan the person sent to a new chat from the scan window: the new
  // chat's composer takes it as it opens (null when there is none).
  const pendingScan = async () => fileOf(await invoke("scan_pending"));

  const api = Object.freeze({
    version: __VERSION__,
    components: Object.freeze(__COMPONENTS__),
    openExternal: (url) => invoke("open_external", { url: String(url) }),
    openPreferences: (page) => invoke("open_preferences", page ? { page: String(page) } : {}),
    listen: () => invoke("listen"),
    computer,
    preferences,
    scan,
    pendingScan,
  });
  Object.defineProperty(window, "ChatWithWorkDesktop", {
    value: api,
    writable: false,
    configurable: false,
  });

  // Notifications. The page offers them in its own word before the
  // system's prompt (Chat with Work's notification_offer_controller.js),
  // only while nobody has decided, which it reads from data-push-status on
  // <html> as it does in a browser. Here that comes from this computer:
  // not_determined is "default", granted (or Linux's unknown, where nothing
  // needs allowing) "on", denied "denied". Its Turn on dispatches
  // notification-offer:accept, which asks the system; Not now asks
  // nothing. The app itself never asks at launch (first_launch.rs).
  if (window.top === window) {
    const PUSH_STATUS = { not_determined: "default", granted: "on", unknown: "on", denied: "denied" };
    const wait = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
    let permission = null;
    // Only the latest read counts: an older one answering late never
    // writes over what a newer one found (Turn on's answer included).
    let reads = 0;
    const show = () => {
      const status = PUSH_STATUS[permission];
      if (status && document.documentElement) document.documentElement.dataset.pushStatus = status;
    };
    const read = async () => {
      const mine = ++reads;
      let answer = null;
      try {
        answer = (await computer.notifications())?.permission ?? null;
      } catch {}
      if (mine !== reads) return;
      permission = answer;
      show();
    };
    // Until the agent's helper answers (it starts at launch), or while the
    // system's prompt is open.
    const settle = async (pending, tries) => {
      for (let i = 0; i < tries; i++) {
        await read();
        if (!pending(permission)) return;
        await wait(2000);
      }
    };
    const offered = () => Boolean(document.querySelector?.("[data-controller~='notification-offer']"));
    // Read on every page that offers them: the person may have allowed
    // them in Settings since.
    const notice = () => {
      show();
      if (offered()) settle((p) => !PUSH_STATUS[p], 15);
    };
    document.addEventListener("turbo:load", notice);
    window.addEventListener("DOMContentLoaded", notice);
    document.addEventListener("notification-offer:accept", async () => {
      try {
        await computer.allowNotifications();
      } catch {
        return;
      }
      settle((p) => !PUSH_STATUS[p] || p === "not_determined", 60);
    });
  }

  // Dialogs. The dialog plugin's own script replaces window.alert() and
  // window.confirm() with calls these pages may not make, so a
  // data-turbo-confirm button did nothing and an alert showed nothing.
  // Here Turbo's confirmation, confirm() and alert() ask through the bridge
  // instead, in the system's message box titled with the server's name. The
  // labels are the ones the phone apps read: data-bridge-confirm names the
  // button, data-bridge-description adds detail, and a DELETE (or
  // data-bridge-destructive="true") is destructive with "Delete" as its
  // button. confirm() answers a promise, as the plugin's did: a native
  // dialog can't answer at once. prompt() stays the web view's own.
  const dialog = (fields) =>
    invoke("page_dialog", { dialog: fields }).then((answer) => answer === true, () => false);

  const confirmSubmission = (message, form, submitter) => {
    const attribute = (name) =>
      submitter?.getAttribute?.(`data-bridge-${name}`) ?? form?.getAttribute?.(`data-bridge-${name}`) ?? null;
    const method = (form?.querySelector?.("input[name=_method]")?.value || form?.getAttribute?.("method") || "").toLowerCase();
    const deletes = method === "delete";
    const destructive = attribute("destructive") ? attribute("destructive") === "true" : deletes;
    return dialog({
      kind: "confirm",
      message: String(message ?? ""),
      detail: attribute("description"),
      confirm: attribute("confirm") || (deletes ? "Delete" : "OK"),
      destructive,
    });
  };

  // Turbo loads after this script, so its confirmation is taken over once
  // it has: Turbo 8's config.forms.confirm, or setConfirmMethod before it.
  let confirming = false;
  const useAppDialogs = () => {
    if (confirming) return;
    const turbo = window.Turbo;
    if (turbo?.config?.forms) {
      turbo.config.forms.confirm = confirmSubmission;
      confirming = true;
    } else if (typeof turbo?.setConfirmMethod === "function") {
      turbo.setConfirmMethod(confirmSubmission);
      confirming = true;
    }
  };
  document.addEventListener("turbo:load", useAppDialogs);
  window.addEventListener("DOMContentLoaded", useAppDialogs);
  window.addEventListener("load", useAppDialogs);

  window.alert = (message) => {
    dialog({ kind: "alert", message: String(message ?? "") });
  };
  window.confirm = (message) => dialog({ kind: "confirm", message: String(message ?? "") });

  const leaves = (url) =>
    url.origin !== ORIGIN && /^(https?|mailto):$/.test(url.protocol);

  // Links: after the page's own handlers, so a link the page handles itself
  // (and prevents) is left to it.
  window.addEventListener("click", (event) => {
    if (event.defaultPrevented || event.button !== 0) return;
    const link = event.target instanceof Element && event.target.closest("a[href]");
    if (!link || link.hasAttribute("download")) return;
    let url;
    try {
      url = new URL(link.href, document.baseURI);
    } catch {
      return;
    }
    if (!leaves(url)) return;
    event.preventDefault();
    api.openExternal(url.href);
  });

  // Forms that GET another site (a search box, say) open it in the browser.
  // Posts to other sites are left to the page and the app's navigation rules.
  window.addEventListener("submit", (event) => {
    if (event.defaultPrevented) return;
    const form = event.target;
    if (!(form instanceof HTMLFormElement)) return;
    const submitter = event.submitter;
    const method = (submitter?.getAttribute("formmethod") || form.method || "get").toLowerCase();
    if (method !== "get") return;
    let url;
    try {
      url = new URL(submitter?.getAttribute("formaction") || form.action, document.baseURI);
    } catch {
      return;
    }
    if (!leaves(url)) return;
    event.preventDefault();
    url.search = new URLSearchParams(new FormData(form, submitter)).toString();
    api.openExternal(url.href);
  });

  // Ctrl+, (Cmd+, on macOS) opens the settings, as in most apps: this
  // computer's part of Chat with Work's Settings where the page names it
  // (a server that has it), else the app's own settings window.
  window.addEventListener("keydown", (event) => {
    const mac = navigator.platform.startsWith("Mac");
    if (event.key === "," && (mac ? event.metaKey : event.ctrlKey) && !event.altKey && !event.shiftKey) {
      event.preventDefault();
      const path = document.querySelector('meta[name="chatwithwork-desktop-settings"]')?.content;
      if (path && path.startsWith("/") && !path.startsWith("//")) {
        window.location.assign(path);
      } else {
        api.openPreferences();
      }
    }
  });
})();

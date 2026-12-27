// The extension on its own, with no Chat with Work Desktop: a real Chromium
// with the built extension and no native messaging host, signing in from its
// menu through the device flow, and serving its tools over its own socket to
// a server that checks every proof the way Chat with Work does
// (fake-server.ts).

import { chromium, expect, test, type BrowserContext, type Page } from "@playwright/test";
import { chmodSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { EXTENSION_ID, extensionDir, inWorker, NO_HOSTED_SERVICE, serve } from "./harness.js";
import { FakeServer } from "./fake-server.js";

let home: string;
let context: BrowserContext;
let server: FakeServer;
let site: { server: import("node:http").Server; origin: string };

test.beforeEach(async () => {
  home = mkdtempSync(join(tmpdir(), "cww-direct-"));
  server = new FakeServer();
  await server.listen();
  site = await serve({
    "/": "<title>Notes</title><h1>Quarterly notes</h1><a href=\"/report.txt\">The report</a>",
    "/form": `<title>Form</title><label>Attach <input type=file id=f></label><p id=got></p>
      <script>document.getElementById("f").addEventListener("change", async (e) => {
        const file = e.target.files[0]; document.getElementById("got").textContent = file.name + ": " + await file.text(); });</script>`,
    "/report.txt": { body: "numbers", headers: { "content-type": "text/plain" } },
    // Moves on as soon as the file is chosen, to a site that isn't allowed.
    "/leaves": `<title>Leaves</title><label>Attach <input type=file id=f></label>
      <script>document.getElementById("f").addEventListener("change", () => { location.href = location.href.replace("127.0.0.1", "localhost"); });</script>`,
    "/pay": `<title>Checkout</title><input id=coupon aria-label=Coupon><button id=pay onclick="document.title = 'Paid'">Pay €10</button>`,
    // Answers the debugger slowly once busy() starts: each command waits
    // for a stretch of script to end.
    "/slow-form": `<title>Slow form</title><label>Attach <input type=file id=f></label><p id=got>nothing</p>
      <script>document.getElementById("f").addEventListener("change", (e) => { document.getElementById("got").textContent = e.target.files[0].name; });
      window.busy = () => { window.timer = setInterval(() => { const end = performance.now() + 400; while (performance.now() < end); }, 0); };</script>`,
    "/checkout": `<title>Checkout</title><form onsubmit="event.preventDefault(); document.title = 'Paid'"><input type=email aria-label=Email><button>Pay $10</button></form>`,
  });
  // Desktop's host, registered in this profile, exits without a word, as an
  // absent one does: a Chat with Work Desktop installed on the machine
  // running the tests (its system-wide host, which the profile's own
  // overrides) never answers for it, so these tests always see the
  // extension on its own.
  const profile = join(home, "profile");
  const hosts = join(profile, "NativeMessagingHosts");
  mkdirSync(hosts, { recursive: true });
  const silent = join(home, "no-desktop.sh");
  writeFileSync(silent, "#!/bin/sh\nexit 0\n");
  chmodSync(silent, 0o755);
  writeFileSync(join(hosts, "com.chatwithwork.desktop.json"), JSON.stringify({
    name: "com.chatwithwork.desktop", description: "No Chat with Work Desktop", path: silent, type: "stdio",
    allowed_origins: [`chrome-extension://${EXTENSION_ID}/`],
  }));
  context = await chromium.launchPersistentContext(profile, {
    channel: "chromium",
    headless: process.env.HEADED !== "1",
    args: [NO_HOSTED_SERVICE, `--disable-extensions-except=${extensionDir}`, `--load-extension=${extensionDir}`],
    // Scrollbars as the host draws them, so the menu's width is checked with
    // one: headless Chromium's classic scrollbar takes 15px from the page;
    // a headed run on a host with overlay scrollbars takes none, and the
    // check holds either way.
    ignoreDefaultArgs: ["--hide-scrollbars"],
  });
});

test.afterEach(async () => {
  await context.close().catch(() => {});
  await server.close();
  site.server.close();
  rmSync(home, { recursive: true, force: true });
});

async function menu(): Promise<Page> {
  const page = await context.newPage();
  await page.goto(`chrome-extension://${EXTENSION_ID}/popup.html`);
  return page;
}

async function signIn(): Promise<Page> {
  const popup = await menu();
  await expect(popup.locator("#state-text")).toHaveText("Not signed in");
  if (process.env.SHOTS) {
    await popup.setViewportSize({ width: 320, height: 500 });
    for (const scheme of ["light", "dark"] as const) {
      await popup.emulateMedia({ colorScheme: scheme });
      await popup.screenshot({ path: join(process.env.SHOTS, `menu-signed-out-${scheme}.png`), fullPage: true });
    }
  }
  await popup.locator("#server-box summary").click();
  await popup.locator("#server").fill(server.origin);
  await popup.locator("#server-save").click();
  await popup.locator("#sign-in").focus();
  await popup.waitForTimeout(1_500);
  await expect(popup.locator("#server")).toHaveValue(server.origin);
  // Fail closed: this build refuses the hosted service, and signs in only to the stand-in.
  await popup.locator("#server").fill("https://chatwithwork.com");
  await popup.locator("#server-save").click();
  await expect(popup.locator("#account-problem")).toContainText("Use an https:// address");
  await popup.locator("#server").fill(server.origin);
  await popup.locator("#server-save").click();
  await popup.waitForTimeout(1_500);
  const chosen = await inWorker(context, async () => (await chrome.storage.local.get("directServer")).directServer);
  expect(chosen).toBe(server.origin);
  expect(new URL(String(chosen)).hostname).not.toMatch(/(^|\.)chatwithwork\.com$/);
  await popup.locator("#sign-in").click();
  await expect.poll(async () => `${await popup.locator("#user-code").textContent()} ${await popup.locator("#account-problem").textContent()} ${server.log.join(",")}`, { timeout: 15_000 }).toMatch(/^BCDF-GHJK/);
  // The approval page opened in a tab of its own.
  await expect.poll(() => server.approvalPageSeen).toBe(true);
  expect(server.pairing).toMatchObject({ platform: "browser", scope: "desktop:serve", client_version: "0.2.1" });
  expect(server.pairing!.name).toMatch(/^Chromium on (Linux|macOS|Windows)$/);
  server.approved = true;
  await expect.poll(() => server.subscribed, { timeout: 20_000 }).toBe(true);
  await expect(popup.locator("#organization")).toContainText("Connected to Plenty");
  return popup;
}

test("signs in from its menu, connects with its proof as subprotocols, and serves the browser's tools", async () => {
  const popup = await signIn();
  expect(server.offered[0]).toBe("actioncable-v1-json");
  expect(server.offered.some((protocol) => protocol.startsWith("cww.version."))).toBe(true);
  // The key never leaves WebCrypto.
  const extractable = await inWorker(context, () => new Promise<boolean>((done) => {
    const open = indexedDB.open("chatwithwork");
    open.onsuccess = () => {
      const get = open.result.transaction("keys").objectStore("keys").get("device");
      get.onsuccess = () => done(get.result.privateKey.extractable);
    };
  }));
  expect(extractable).toBe(false);

  const discover = await server.request("server/discover");
  expect(discover.result.supportedVersions).toEqual(["2026-07-28"]);
  let tools = (await server.request("tools/list")).result.tools.map((tool: { name: string }) => tool.name);
  expect(tools).toEqual(["browser_tabs", "browser_read", "browser_screenshot", "browser_scroll", "browser_wait", "browser_hover"]);

  // Reads only, and no site yet: opening is refused.
  expect((await server.call("browser_open", { url: `${site.origin}/`, dry_run: true })).structuredContent.error.code).toBe("not_writable");
  await popup.locator("#allow-input").fill(site.origin);
  await popup.locator("#allow").click();
  await popup.locator("#changes").check();
  await expect(popup.locator("#state-text")).toHaveText("On");
  tools = (await server.request("tools/list")).result.tools.map((tool: { name: string }) => tool.name);
  expect(tools).toContain("browser_click");
  expect(tools).toContain("browser_upload");
  expect(tools).not.toContain("browser_script");

  const checked = await server.call("browser_open", { url: `${site.origin}/`, dry_run: true });
  expect(checked.isError).toBe(false);
  const opened = await server.call("browser_open", { url: `${site.origin}/` });
  expect(opened.isError).toBe(false);
  const tab = opened.structuredContent.tab;
  await expect.poll(async () => (await server.call("browser_read", { tab })).structuredContent?.text ?? "", { timeout: 15_000 }).toContain("Quarterly notes");

  const shot = await server.call("browser_screenshot", { tab });
  expect(shot.content.some((block: { type: string }) => block.type === "image")).toBe(true);

  // A bot is refused until the person lets bots in.
  const bot = await server.call("browser_tabs", {}, { "com.chatwithwork/botId": "9" });
  expect(bot.structuredContent.error.code).toBe("not_lent");

  // Stop in the menu refuses everything, and the activity says what ran, never what pages said.
  await popup.locator("#stop").click();
  const stopped = await server.call("browser_tabs");
  expect(stopped.structuredContent.error.code).toBe("browser_stopped");
  await popup.locator("#resume").click();
  await expect(popup.locator("#activity")).toContainText("read");
  // Signed in, the menu is taller than a 320 by 500 window: it scrolls down,
  // never sideways.
  await popup.setViewportSize({ width: 320, height: 500 });
  const width = await popup.evaluate(() => ({ scroll: document.documentElement.scrollWidth, client: document.documentElement.clientWidth, height: document.documentElement.scrollHeight }));
  expect(width.height).toBeGreaterThan(500);
  expect(width.scroll).toBeLessThanOrEqual(width.client);
  // The menu as people see it, for review (SHOTS=<folder>).
  if (process.env.SHOTS) {
    for (const scheme of ["light", "dark"] as const) {
      await popup.emulateMedia({ colorScheme: scheme });
      // Tall enough for no scrollbar: a full-page capture of a page with one
      // lays it out at 320px and cuts it at the narrower width.
      await popup.setViewportSize({ width: 320, height: 1400 });
      await popup.locator("body").screenshot({ path: join(process.env.SHOTS, `menu-signed-in-${scheme}.png`) });
    }
  }
  await expect(popup.locator("#activity")).not.toContainText("Quarterly");
});

test("uploads come from the chat's files and downloads go into them, each through a grant", async () => {
  const popup = await signIn();
  await popup.locator("#allow-input").fill(site.origin);
  await popup.locator("#allow").click();
  await popup.locator("#changes").check();
  await expect(popup.locator("#state-text")).toHaveText("On");

  const opened = await server.call("browser_open", { url: `${site.origin}/form` });
  const tab = opened.structuredContent.tab;
  await expect.poll(async () => (await server.call("browser_read", { tab })).structuredContent?.text ?? "", { timeout: 15_000 }).toContain("Attach");
  const text = (await server.call("browser_read", { tab })).structuredContent.text as string;
  const ref = /\[ref=(e\d+)\][^\n]*\[upload/.exec(text)?.[1] ?? /file.*\[ref=(e\d+)\]/i.exec(text)?.[1];
  expect(ref).toBeTruthy();

  const bytes = Buffer.from("hello from the chat");
  const sha256 = (await import("node:crypto")).createHash("sha256").update(bytes).digest("hex");
  server.transfers.set("grant-1", bytes);
  const file = { name: "hello.txt", size: bytes.length, mime_type: "text/plain", sha256 };
  const dry = await server.call("browser_upload", { tab, ref, files: ["hello.txt"], dry_run: true, chat_files: [file] });
  expect(dry.isError, JSON.stringify(dry)).toBe(false);
  const done = await server.call("browser_upload", { tab, ref, files: ["hello.txt"], chat_files: [{ ...file, transfer: "grant-1" }] });
  expect(done.isError, JSON.stringify(done)).toBe(false);
  await expect.poll(async () => (await server.call("browser_read", { tab })).structuredContent?.text ?? "").toContain("hello.txt: hello from the chat");

  // A file that isn't the one approved never reaches the page.
  server.transfers.set("grant-2", Buffer.from("something else"));
  const wrong = await server.call("browser_upload", { tab, ref, files: ["hello.txt"], chat_files: [{ ...file, transfer: "grant-2" }] });
  expect(wrong.structuredContent.error.code).toBe("conflict");

  const saved = await server.call("browser_download", { url: `${site.origin}/report.txt`, name: "report.txt", transfer: "upload-1" });
  expect(saved.isError, JSON.stringify(saved)).toBe(false);
  expect(server.uploads).toHaveLength(1);
  expect(server.uploads[0].body.toString()).toBe("numbers");
  expect(server.uploads[0].transfer).toBe("upload-1");

  // Chat with Work kept the file and the answer was lost: whether it was
  // saved isn't known, never "nothing was saved".
  server.dropUploadAnswer = true;
  const lost = await server.call("browser_download", { url: `${site.origin}/report.txt`, name: "again.txt", transfer: "upload-2" });
  expect(lost.structuredContent?.error?.code, JSON.stringify(lost)).toBe("unavailable");
  expect(lost.structuredContent.error.message).toContain("check the chat's files");
  expect(lost.structuredContent.error.message).not.toContain("nothing was saved");
  // Chrome itself may send it again on a fresh connection when a reused one
  // closed unanswered; the grant is the server's to honour once.
  expect(server.uploads.slice(1).map((upload) => upload.transfer)).toContain("upload-2");
  expect(server.uploads.slice(1).every((upload) => upload.transfer === "upload-2")).toBe(true);
});

test("automatic actions type into what has focus, never press a key that pays, and an upload that leaves says it happened", async () => {
  const popup = await signIn();
  await popup.locator("#allow-input").fill(site.origin);
  await popup.locator("#allow").click();
  await popup.locator("#changes").check();
  popup.on("dialog", (dialog) => void dialog.accept());
  await popup.locator("#ask").uncheck();
  await expect(popup.locator("#ask")).not.toBeChecked();
  const auto = { "com.chatwithwork/browserAutoApprove": true };

  const opened = await server.call("browser_open", { url: `${site.origin}/pay` });
  const tab = opened.structuredContent.tab;
  await expect.poll(async () => (await server.call("browser_read", { tab })).structuredContent?.text ?? "", { timeout: 15_000 }).toContain("Pay");

  // Typing into the focused field runs, with its own check first.
  await server.call("browser_press", { tab, key: "Tab", submits: false });
  const typed = await server.call("browser_type", { tab, text: "SPRING" }, auto);
  expect(typed.isError, JSON.stringify(typed)).toBe(false);

  // Focus on "Pay €10": Enter would pay, so it asks, and the key never goes.
  await server.call("browser_press", { tab, key: "Tab", submits: false });
  const dry = await server.call("browser_press", { tab, key: "Enter", dry_run: true });
  expect(dry.structuredContent.purchase).toBe(true);
  const paid = await server.call("browser_press", { tab, key: "Enter" }, auto);
  expect(paid.structuredContent?.error?.code, JSON.stringify(paid)).toBe("needs_approval");
  const read = (await server.call("browser_read", { tab })).structuredContent;
  expect(read.title).toBe("Checkout");

  // Typing that ends with Enter in a checkout's field presses its Pay
  // button: asked, and nothing typed; without Enter it runs.
  const checkout = (await server.call("browser_open", { url: `${site.origin}/checkout` })).structuredContent.tab;
  await expect.poll(async () => (await server.call("browser_read", { tab: checkout })).structuredContent?.text ?? "", { timeout: 15_000 }).toContain("Pay");
  await server.call("browser_press", { tab: checkout, key: "Tab", submits: false });
  const submitted = await server.call("browser_type", { tab: checkout, text: "a@b.c", submit: true }, auto);
  expect(submitted.structuredContent?.error?.code, JSON.stringify(submitted)).toBe("needs_approval");
  const quiet = await server.call("browser_type", { tab: checkout, text: "a@b.c" }, auto);
  expect(quiet.isError, JSON.stringify(quiet)).toBe(false);
  expect((await server.call("browser_read", { tab: checkout })).structuredContent.title).toBe("Checkout");

  // The page takes the file and goes to a site that isn't allowed: the
  // upload still happened, and nothing of the new page comes back.
  const form = await server.call("browser_open", { url: `${site.origin}/leaves` });
  const formTab = form.structuredContent.tab;
  await expect.poll(async () => (await server.call("browser_read", { tab: formTab })).structuredContent?.text ?? "", { timeout: 15_000 }).toContain("Attach");
  const text = (await server.call("browser_read", { tab: formTab })).structuredContent.text as string;
  const ref = /\[ref=(e\d+)\][^\n]*\[upload/.exec(text)?.[1] ?? /file.*\[ref=(e\d+)\]/i.exec(text)?.[1];
  const bytes = Buffer.from("hello");
  const sha256 = (await import("node:crypto")).createHash("sha256").update(bytes).digest("hex");
  server.transfers.set("grant-3", bytes);
  const file = { name: "hello.txt", size: bytes.length, mime_type: "text/plain", sha256 };
  const done = await server.call("browser_upload", { tab: formTab, ref, files: ["hello.txt"], chat_files: [{ ...file, transfer: "grant-3" }] });
  expect(done.isError, JSON.stringify(done)).toBe(false);
  expect(done.structuredContent.allowed).toBe(false);
  expect(done.structuredContent.url).toBeUndefined();
  expect(done.structuredContent.files).toEqual([{ name: "hello.txt", size: 5, mime_type: "text/plain" }]);
});

test("past the call's deadline, an upload stops before the page gets the files, however far it got", async () => {
  test.setTimeout(120_000);
  const popup = await signIn();
  await popup.locator("#allow-input").fill(site.origin);
  await popup.locator("#allow").click();
  await popup.locator("#changes").check();
  await expect(popup.locator("#state-text")).toHaveText("On");

  const tab = (await server.call("browser_open", { url: `${site.origin}/slow-form` })).structuredContent.tab;
  await expect.poll(async () => (await server.call("browser_read", { tab })).structuredContent?.text ?? "", { timeout: 15_000 }).toContain("Attach");
  const text = (await server.call("browser_read", { tab })).structuredContent.text as string;
  const ref = /\[ref=(e\d+)\][^\n]*\[upload/.exec(text)?.[1] ?? /file.*\[ref=(e\d+)\]/i.exec(text)?.[1];
  const page = context.pages().find((p) => p.url().endsWith("/slow-form"))!;

  const bytes = Buffer.from("hello from the chat");
  const sha256 = (await import("node:crypto")).createHash("sha256").update(bytes).digest("hex");
  server.transfers.set("grant-slow", bytes);
  // The file arrives two seconds before the call's 18, and the page then
  // answers each debugger command slowly: handing it over takes longer than
  // what's left.
  server.transferHold = async () => {
    await new Promise((resolve) => setTimeout(resolve, 16_000));
    await page.evaluate("busy()");
  };
  const file = { name: "hello.txt", size: bytes.length, mime_type: "text/plain", sha256 };
  const late = await server.call("browser_upload", { tab, ref, files: ["hello.txt"], chat_files: [{ ...file, transfer: "grant-slow" }] });
  expect(late.structuredContent?.error?.code, JSON.stringify(late)).toBe("page_error");
  // Long enough for every step left to have run, had it gone on.
  await new Promise((resolve) => setTimeout(resolve, 8_000));
  await page.evaluate("clearInterval(window.timer)");
  await expect(page.locator("#got")).toHaveText("nothing");
});

test("Desktop taking over while an upload is handed over keeps the files from the page", async () => {
  test.setTimeout(120_000);
  const popup = await signIn();
  await popup.locator("#allow-input").fill(site.origin);
  await popup.locator("#allow").click();
  await popup.locator("#changes").check();
  await expect(popup.locator("#state-text")).toHaveText("On");

  const tab = (await server.call("browser_open", { url: `${site.origin}/slow-form` })).structuredContent.tab;
  await expect.poll(async () => (await server.call("browser_read", { tab })).structuredContent?.text ?? "", { timeout: 15_000 }).toContain("Attach");
  const text = (await server.call("browser_read", { tab })).structuredContent.text as string;
  const ref = /\[ref=(e\d+)\][^\n]*\[upload/.exec(text)?.[1] ?? /file.*\[ref=(e\d+)\]/i.exec(text)?.[1];
  const page = context.pages().find((p) => p.url().endsWith("/slow-form"))!;

  const bytes = Buffer.from("hello from the chat");
  const sha256 = (await import("node:crypto")).createHash("sha256").update(bytes).digest("hex");
  server.transfers.set("grant-taken", bytes);
  // The file arrives, the page then answers each debugger command slowly,
  // and Chat with Work Desktop starts answering on this computer while the
  // upload works: its host answers from now on, and the extension tries it
  // again at once, as it does every 30 seconds.
  server.transferHold = async () => {
    await page.evaluate("busy()");
    setTimeout(() => void (async () => {
      writeFileSync(join(home, "no-desktop.sh"), `#!${process.execPath}
const body = Buffer.from(JSON.stringify({ event: "daemon", state: "not_running" }));
const length = Buffer.alloc(4); length.writeUInt32LE(body.length);
process.stdout.write(Buffer.concat([length, body]));
process.stdin.resume();
`);
      await inWorker(context, () => chrome.alarms.create("reconnect", { when: Date.now() }));
    })(), 300);
  };
  const file = { name: "hello.txt", size: bytes.length, mime_type: "text/plain", sha256 };
  // Desktop's taking over closes the extension's own connection, so this
  // call may never be answered.
  void server.call("browser_upload", { tab, ref, files: ["hello.txt"], chat_files: [{ ...file, transfer: "grant-taken" }] }).catch(() => {});
  await expect(popup.locator("#state-text")).toHaveText("Not connected", { timeout: 15_000 });
  await expect(popup.locator("#state-detail")).toHaveText("Open Chat with Work Desktop.");
  // Long enough for every step left to have run, had it gone on.
  await new Promise((resolve) => setTimeout(resolve, 15_000));
  await page.evaluate("clearInterval(window.timer)");
  await expect(page.locator("#got")).toHaveText("nothing");
});

test("a site taken off the list while an upload is handed over keeps the files from the page", async () => {
  test.setTimeout(120_000);
  const popup = await signIn();
  await popup.locator("#allow-input").fill(site.origin);
  await popup.locator("#allow").click();
  await popup.locator("#changes").check();
  await expect(popup.locator("#state-text")).toHaveText("On");

  const tab = (await server.call("browser_open", { url: `${site.origin}/slow-form` })).structuredContent.tab;
  await expect.poll(async () => (await server.call("browser_read", { tab })).structuredContent?.text ?? "", { timeout: 15_000 }).toContain("Attach");
  const text = (await server.call("browser_read", { tab })).structuredContent.text as string;
  const ref = /\[ref=(e\d+)\][^\n]*\[upload/.exec(text)?.[1] ?? /file.*\[ref=(e\d+)\]/i.exec(text)?.[1];
  const page = context.pages().find((p) => p.url().endsWith("/slow-form"))!;

  const bytes = Buffer.from("hello from the chat");
  const sha256 = (await import("node:crypto")).createHash("sha256").update(bytes).digest("hex");
  server.transfers.set("grant-gone", bytes);
  // The file arrives, the page then answers each debugger command slowly,
  // and the person takes the site off the list while the upload works.
  server.transferHold = async () => {
    await page.evaluate("busy()");
    setTimeout(() => void popup.locator("#allowed").getByRole("button", { name: /^Remove / }).first().click(), 300);
  };
  const file = { name: "hello.txt", size: bytes.length, mime_type: "text/plain", sha256 };
  const gone = await server.call("browser_upload", { tab, ref, files: ["hello.txt"], chat_files: [{ ...file, transfer: "grant-gone" }] });
  expect(gone.structuredContent?.error?.code, JSON.stringify(gone)).toBe("site_not_allowed");
  await page.evaluate("clearInterval(window.timer)");
  await expect(page.locator("#got")).toHaveText("nothing");
});

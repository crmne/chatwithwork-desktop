import { expect, test, type Page } from "@playwright/test";
import { launch, serve, type Setup } from "./harness.js";

// The page side of an automatic Enter or Space's binding (changes.ts's
// INSTALL_KEY_GUARD), run on its own in a page with keys a person types:
// what it holds back, and for how long it stands.

// changes.ts registers Chrome listeners as it loads; none is used here.
const listener = () => ({ addListener: () => {} });
(globalThis as unknown as { chrome: unknown }).chrome = {
  tabs: { onRemoved: listener(), onCreated: listener(), onUpdated: listener() },
  downloads: { onCreated: listener() },
  debugger: { onEvent: listener(), onDetach: listener() },
  runtime: { id: "ours", onConnect: listener() },
  tabGroups: { onUpdated: listener() },
};
const { INSTALL_KEY_GUARD } = await import("../src/changes.js");

const pages = {
  "/form": `<title>Checkout</title><form onsubmit="event.preventDefault(); document.title = 'Sent'"><input id=i><button id=b>Continue</button></form>
    <script>window.keys = []; addEventListener("keydown", (e) => keys.push(e.key));</script>`,
  "/blank": "<title>Blank</title>",
};

let setup: Setup;
let origin: string;
let server: import("node:http").Server;
// Another site, for a frame that leaves the page's own.
let other: { origin: string; server: import("node:http").Server };

test.beforeAll(async () => {
  ({ origin, server } = await serve(pages));
  other = await serve({ "/away": "<title>Away</title>" });
  setup = await launch([origin, other.origin]);
});
test.afterAll(async () => { await setup?.cleanup(); server?.close(); other?.server.close(); });

async function bound(page: Page): Promise<void> {
  await page.locator("#i").focus();
  const refused = await page.evaluate(`(${INSTALL_KEY_GUARD}).call(document.getElementById("i"), "guard", "Enter")`);
  expect(refused).toBeNull();
}

test("a refused Enter holds back only Enter, never the keys a person presses next", async () => {
  const page = await setup.context.newPage();
  await page.goto(origin + "/form");
  await bound(page);
  await page.evaluate(`b.textContent = "Pay $10"`);
  await page.keyboard.press("Enter");
  expect(await page.evaluate("guard.result()")).toBe("the page changed what the key would press");
  await expect(page).toHaveTitle("Checkout");
  // Before the extension takes the binding away.
  await page.keyboard.press("Tab");
  expect(await page.evaluate("keys")).toEqual(["Tab"]);
  await expect(page.locator("#b")).toBeFocused();
  await page.close();
});

test("a binding stands until the key goes once armed, and can't be armed once it expired", async () => {
  const page = await setup.context.newPage();
  await page.clock.install();
  await page.goto(origin + "/form");
  await bound(page);
  // The last judgment took longer than the binding lasts unarmed.
  await page.clock.runFor(15_001);
  expect(await page.evaluate(`globalThis.guard?.arm() ?? null`)).toBeNull();

  await bound(page);
  await page.clock.runFor(10_000);
  expect(await page.evaluate("guard.arm()")).toBe(true);
  // Past the unarmed lifetime, the key still meets the binding.
  await page.clock.runFor(10_000);
  await page.evaluate(`b.textContent = "Pay $10"`);
  await page.keyboard.press("Enter");
  expect(await page.evaluate("guard.result()")).toBe("the page changed what the key would press");
  await expect(page).toHaveTitle("Checkout");
  expect(await page.evaluate("keys")).toEqual([]);
  await page.close();
});

test("a frame that went to another site after it was covered never keeps the binding from ending", async () => {
  const page = await setup.context.newPage();
  await page.goto(origin + "/form");
  const load = (src: string) => page.evaluate((src) => new Promise((done) => {
    const frame = document.querySelector("iframe") ?? document.body.appendChild(document.createElement("iframe"));
    frame.onload = done;
    frame.src = src;
  }), src);
  await load(origin + "/blank");
  await bound(page);
  // Covered while it was the page's own, then gone to another site.
  await load(other.origin + "/away");
  await page.evaluate("guard.stop()");
  expect(await page.evaluate("typeof globalThis.guard")).toBe("undefined");
  // No listener stayed behind to hold Enter back.
  await page.locator("#i").focus();
  await page.keyboard.press("Enter");
  await expect(page).toHaveTitle("Sent");
  expect(await page.evaluate("keys")).toEqual(["Enter"]);
  await page.close();
});

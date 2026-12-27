// What says Chat with Work is connected: the icon's badge, and the edge and
// label on the tabs it can use, for as long as it can use them.
import { expect, test, type Page } from "@playwright/test";
import { EXTENSION_ID, inWorker, launch, serve, type Setup } from "./harness.js";

const AT_REST = "Chat with Work can use this tab";
const USING = "Chat with Work is using this tab";

let setup: Setup;
let site: Awaited<ReturnType<typeof serve>>;
let other: Awaited<ReturnType<typeof serve>>;

test.beforeEach(async () => {
  const strict = { "content-security-policy": "default-src 'none'; require-trusted-types-for 'script'" };
  site = await serve({
    "/": "<!doctype html><title>One</title><h1>One</h1>",
    "/two": "<!doctype html><title>Two</title><h1>Two</h1>",
    "/strict": { body: "<!doctype html><title>Strict</title><h1>Strict</h1>", headers: strict },
  });
  other = await serve({ "/": "<!doctype html><title>Other</title><h1>Other</h1>" });
  setup = await launch([site.origin]);
  await setup.daemon.attached();
});

test.afterEach(async () => {
  await setup?.cleanup();
  site?.server.close();
  other?.server.close();
});

// A tab the person put in the group, as by dragging it there.
async function lend(url: string): Promise<{ page: Page; tab: number }> {
  const page = await setup.context.newPage();
  await page.goto(url);
  const tab = await inWorker(setup.context, async (address: string) => {
    const [found] = await chrome.tabs.query({ url: `${address}*` });
    const group = (await chrome.tabGroups.query({})).find((g) => g.title === "Chat with Work");
    const id = await chrome.tabs.group({ tabIds: [found.id!], ...(group ? { groupId: group.id } : {}) });
    if (!group) await chrome.tabGroups.update(id, { title: "Chat with Work" });
    return found.id!;
  }, url);
  return { page, tab };
}

// What the page shows, its closed shadow root included: null without a mark.
async function label(page: Page): Promise<string | null> {
  const session = await page.context().newCDPSession(page);
  try {
    const { root } = await session.send("DOM.getDocument", { depth: -1, pierce: true });
    const find = (node: any, match: (node: any) => boolean): any => {
      if (match(node)) return node;
      for (const child of [...(node.children ?? []), ...(node.shadowRoots ?? [])]) {
        const found = find(child, match);
        if (found) return found;
      }
      return null;
    };
    const attribute = (node: any, name: string) => { const at = (node.attributes ?? []).indexOf(name); return at < 0 ? null : node.attributes[at + 1]; };
    const host = find(root, (node) => attribute(node, "id") === "chat-with-work-indicator");
    const pill = host && find(host, (node) => /^pill/.test(attribute(node, "class") ?? ""));
    return pill?.children?.[0]?.nodeValue ?? null;
  } finally {
    await session.detach().catch(() => {});
  }
}

const badge = () => inWorker(setup.context, () => chrome.action.getBadgeText({}));

test("connected, the badge says ON and the group's tabs are marked before anything uses them", async () => {
  await expect.poll(badge).toBe("ON");
  const { page, tab } = await lend(`${site.origin}/`);
  await expect.poll(() => label(page)).toBe(AT_REST);
  // Marking a tab never attaches the debugger, which has a bar of its own.
  expect(await inWorker(setup.context, async (id: number) => (await chrome.debugger.getTargets()).find((t) => t.tabId === id)?.extensionId ?? null, tab)).toBeNull();

  expect((await setup.daemon.call("read", { tab })).error).toBeUndefined();
  expect(await label(page)).toBe(USING);
  await expect.poll(() => label(page), { timeout: 10_000 }).toBe(AT_REST);
  expect(await badge()).toBe("ON");

  // The next page in the tab, and one that allows no styles or scripts of others.
  await page.goto(`${site.origin}/two`);
  await expect.poll(() => label(page)).toBe(AT_REST);
  await page.goto(`${site.origin}/strict`);
  await expect.poll(() => label(page)).toBe(AT_REST);
  await expect(page.locator("#chat-with-work-indicator")).toHaveCount(1);
});

test("only the group's tabs on allowed sites are marked, and only while they are", async () => {
  const { page, tab } = await lend(`${site.origin}/`);
  const elsewhere = await lend(`${other.origin}/`);
  const mine = await setup.context.newPage();
  await mine.goto(`${site.origin}/two`);
  // Chrome can open a tab in the group of the one beside it.
  const own = await inWorker(setup.context, async (url: string) => {
    const [found] = await chrome.tabs.query({ url });
    const joined = found.groupId;
    if (joined !== -1) await chrome.tabs.ungroup(found.id!);
    return { joined, now: (await chrome.tabs.get(found.id!)).groupId };
  }, `${site.origin}/two`);
  console.log("the person's own tab", JSON.stringify(own));
  expect(own.now).toBe(-1);
  await expect.poll(() => label(page)).toBe(AT_REST);
  expect(await label(elsewhere.page)).toBeNull();
  await expect.poll(() => label(mine)).toBeNull();

  // Taken out of the group, and put back.
  await inWorker(setup.context, (id: number) => chrome.tabs.ungroup(id), tab);
  await expect.poll(() => label(page)).toBeNull();
  await inWorker(setup.context, async (id: number) => {
    const group = (await chrome.tabGroups.query({})).find((g) => g.title === "Chat with Work")!;
    await chrome.tabs.group({ tabIds: [id], groupId: group.id });
  }, tab);
  await expect.poll(() => label(page)).toBe(AT_REST);

  // The sites changed on the computer.
  setup.daemon.setPolicy({ sites: [other.origin] });
  await expect.poll(() => label(page)).toBeNull();
  await expect.poll(() => label(elsewhere.page)).toBe(AT_REST);
  setup.daemon.setPolicy({ sites: [] });
  await expect.poll(() => label(elsewhere.page)).toBeNull();
  await expect.poll(badge).toBe("!");
});

test("Stop and a lost connection take the marks off", async () => {
  const { page } = await lend(`${site.origin}/`);
  await expect.poll(() => label(page)).toBe(AT_REST);
  const popup = await setup.context.newPage();
  await popup.goto(`chrome-extension://${EXTENSION_ID}/popup.html`);
  await popup.click("#stop");
  await expect.poll(() => label(page)).toBeNull();
  expect(await badge()).toBe("OFF");
  await popup.click("#resume");
  await expect.poll(() => label(page)).toBe(AT_REST);
  await expect.poll(badge).toBe("ON");

  await setup.daemon.close();
  await expect.poll(() => label(page)).toBeNull();
  await expect.poll(badge).toBe("!");
});

test("turning the extension off leaves nothing on the page", async () => {
  const { page } = await lend(`${site.origin}/`);
  await expect.poll(() => label(page)).toBe(AT_REST);
  const settings = await setup.context.newPage();
  await settings.goto("chrome://extensions");
  await settings.evaluate((id) => (chrome as any).management.setEnabled(id, false), EXTENSION_ID);
  await expect.poll(() => label(page)).toBeNull();
});

test("the label steps aside for the pointer, and a page that drops it gets it back", async () => {
  const { page, tab } = await lend(`${site.origin}/`);
  await expect.poll(() => label(page)).toBe(AT_REST);
  if (process.env.SHOTS) {
    await page.setViewportSize({ width: 900, height: 420 });
    await page.screenshot({ path: `${process.env.SHOTS}/tab-connected.png` });
  }
  await page.evaluate(() => document.getElementById("chat-with-work-indicator")!.remove());
  expect((await setup.daemon.call("read", { tab })).error).toBeUndefined();
  expect(await label(page)).toBe(USING);
  if (process.env.SHOTS) await page.screenshot({ path: `${process.env.SHOTS}/tab-in-use.png` });
  const hidden = async () => {
    const session = await page.context().newCDPSession(page);
    const { root } = await session.send("DOM.getDocument", { depth: -1, pierce: true });
    const text = JSON.stringify(root);
    await session.detach();
    return text.includes("pill aside");
  };
  const middle = page.viewportSize()!.width / 2;
  await page.mouse.move(middle, 20);
  await expect.poll(hidden).toBe(true);
  await page.mouse.move(middle, 200);
  await expect.poll(hidden).toBe(false);
});

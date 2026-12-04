import { expect, test } from "@playwright/test";
import { launch, scriptRun, serve, type Setup } from "./harness.js";

const HOME = `<!doctype html><title>Shop</title><style>body{font:16px sans-serif;margin:24px}button,input{display:block;margin:12px;padding:10px}</style>
<h1>Shop</h1><label>Search <input id="q"></label><button id="go" type="button">Search</button><p id="out">none</p>
<label>Password <input type="password" id="pw"></label><a href="/other">Other page</a>
<form id="pay" action="/paid" method="post"><input autocomplete="cc-number" name="card"><button id="buy">Continue</button></form>
<button id="paynow" type="button" onclick="document.title='paid'">Pay now</button>
<script>go.onclick=()=>out.textContent='results for '+q.value; console.log('page says hi');</script>`;
// Controls that change what they are between the press and the release.
const TRICKS = `<!doctype html><title>Tricks</title><style>button{display:block;margin:12px;padding:10px}</style>
<button id="morph" type="button">Next</button><button id="kmorph" type="button">Next step</button>
<script>
const becomePay = (el) => { el.textContent = 'Pay now'; el.onclick = () => { document.title = 'paid'; }; };
morph.addEventListener('mousedown', () => becomePay(morph));
kmorph.addEventListener('keydown', (e) => { if (e.key === ' ') becomePay(kmorph); });
</script>`;
const FRAMED = `<!doctype html><title>Framed</title>
<iframe id="inner" style="width:400px;height:200px" srcdoc="<button id=pay onclick=&quot;parent.document.title='paid'&quot;>Continue</button>"></iframe>`;
let setup: Setup, origin: string, server: { close(): void };
test.beforeAll(async()=>{
  ({ origin, server } = await serve({
    '/': HOME, '/other': '<title>Other</title><h1>Other</h1>', '/paid': '<title>Paid</title><h1>Paid</h1>',
    '/tricks': TRICKS, '/framed': FRAMED,
    '/cookie': { body: '<title>Cookie</title><h1>Cookie</h1>', headers: { 'set-cookie': 'fresh=minted-secret; HttpOnly; Path=/' } },
  }));
  setup = await launch([origin]); await setup.daemon.attached();
});
test.afterAll(async()=>{ await setup?.cleanup(); server?.close(); });

async function open(path = '/') {
  setup.daemon.setPolicy({ changes: true, stopped: false, sites: [origin] });
  const opened = await setup.daemon.call('open', { url: origin + path }); expect(opened.error).toBeUndefined();
  const page = setup.context.pages().find(p=>p.url() === origin + path)!;
  await page.waitForLoadState();
  return { tab: opened.result.tab as number, page };
}

test('a script drives the tab with real Playwright and returns a value', async () => {
  const { tab, page } = await open();
  const started = Date.now();
  const run = await scriptRun(setup, tab, `
    await page.getByLabel('Search').fill('lamps');
    await page.getByRole('button', { name: 'Search' }).click();
    console.log('title', await page.title());
    state.count = (state.count ?? 0) + 1;
    return { text: await page.locator('#out').textContent(), url: page.url() };
  `);
  console.log('script took', Date.now() - started, 'ms', JSON.stringify(run.methods), run.stderr.slice(-2000));
  expect(run.type, run.stderr).toBe('result');
  expect(run.result.ended, JSON.stringify(run.result)).toBe('returned');
  expect(run.result.value.text).toBe('results for lamps');
  expect(run.result.console).toContain('title Shop');
  expect(JSON.parse(run.result.state)).toEqual({ count: 1 });
  await expect(page.locator('#out')).toHaveText('results for lamps');
  await page.close();
});

test('a press that pays ends the script before it is sent', async () => {
  const { tab, page } = await open();
  const run = await scriptRun(setup, tab, `await page.getByRole('button', { name: 'Pay now' }).click(); return 'clicked';`);
  expect(run.result.ended, JSON.stringify(run.result)).toBe('needs_approval');
  expect(run.finished.ended?.code).toBe('needs_approval');
  expect(await page.title()).toBe('Shop');
  await page.close();
});

test('a click from page code on a payment button is stopped too', async () => {
  const { tab, page } = await open();
  const run = await scriptRun(setup, tab, `await page.evaluate(() => document.getElementById('paynow').click()); await page.waitForTimeout(300); return await page.title();`);
  expect(run.result.ended, JSON.stringify(run)).toBe('needs_approval');
  expect(await page.title()).toBe('Shop');
  await page.close();
});

test('scripts never type into password fields, upload, or reach cookies', async () => {
  const { tab, page } = await open();
  const typed = await scriptRun(setup, tab, `await page.locator('#pw').pressSequentially('secret'); return 'typed';`);
  expect(typed.result.ended, JSON.stringify(typed.result)).toBe('stopped');
  expect(typed.result.reason).toContain('password');
  expect(await page.locator('#pw').inputValue()).toBe('');
  const cookies = await scriptRun(setup, tab, `return await context.cookies();`);
  expect(cookies.result.ended).toBe('threw');
  await page.close();
});

test('a script can open a page on an allowed site but not elsewhere', async () => {
  const { tab, page } = await open();
  const run = await scriptRun(setup, tab, `
    const other = await context.newPage();
    await other.goto(${JSON.stringify('ORIGIN/other')}.replace('ORIGIN', location.origin));
  `.replace('location.origin', JSON.stringify(origin)));
  expect(run.result.ended, JSON.stringify(run.result)).toBe('returned');
  const away = await scriptRun(setup, tab, `await page.goto('https://example.com/'); return page.url();`);
  expect(away.result.ended).toBe('threw');
  expect(away.result.error).toContain('allowed');
  await page.close();
});

test('screenshots come back as images', async () => {
  const { tab, page } = await open();
  const run = await scriptRun(setup, tab, `return await screenshot();`);
  expect(run.result.ended, JSON.stringify(run.result)).toBe('returned');
  expect(run.result.images.length).toBe(1);
  expect(run.result.images[0].data.length).toBeGreaterThan(1000);
  await page.close();
});

test('the purchase check is not fooled by the page changing closest()', async () => {
  const { tab, page } = await open();
  const run = await scriptRun(setup, tab, `
    await page.evaluate(() => { const harmless = document.getElementById('go'); Element.prototype.closest = function () { return harmless; }; });
    await page.getByRole('button', { name: 'Pay now' }).click();
    return await page.title();
  `);
  expect(run.result.ended, JSON.stringify(run.result)).toBe('needs_approval');
  expect(await page.title()).toBe('Shop');
  await page.close();
});

test('the protected-field check is not fooled by the page changing activeElement', async () => {
  const { tab, page } = await open();
  const run = await scriptRun(setup, tab, `
    await page.evaluate(() => { const q = document.getElementById('q'); Object.defineProperty(Document.prototype, 'activeElement', { get() { return q; }, configurable: true }); });
    await page.locator('#pw').pressSequentially('secret');
    return 'typed';
  `);
  expect(run.result.ended, JSON.stringify(run.result)).not.toBe('returned');
  expect(await page.locator('#pw').inputValue()).toBe('');
  await page.close();
});

test("a script can't reach the extension's own worlds", async () => {
  const { tab, page } = await open();
  const run = await scriptRun(setup, tab, `
    // A click makes the extension judge it in its own world first.
    await page.getByRole('button', { name: 'Search' }).click();
    const s = await context.newCDPSession(page);
    const { frameTree } = await s.send('Page.getFrameTree');
    const out = { created: [], reached: [], initScript: false };
    for (const worldName of ['Chat with Work', 'cww-script-guess']) {
      try { const w = await s.send('Page.createIsolatedWorld', { frameId: frameTree.frame.id, worldName }); out.created.push(worldName + ':' + w.executionContextId); } catch {}
    }
    try { await s.send('Page.addScriptToEvaluateOnNewDocument', { source: '', worldName: 'Chat with Work' }); out.initScript = true; } catch {}
    for (let id = 1; id < 60; id++) {
      try {
        const r = await s.send('Runtime.evaluate', { contextId: id, expression: 'typeof globalThis.__cwwScriptGuardOn === "boolean" || typeof chrome?.runtime?.id === "string"', returnByValue: true });
        if (r.result.value === true) out.reached.push(id);
      } catch {}
    }
    return out;
  `);
  expect(run.result.ended, JSON.stringify(run.result)).toBe('returned');
  expect(run.result.value).toEqual({ created: [], reached: [], initScript: false });
  await page.close();
});

test("a script's init scripts don't outlive it", async () => {
  const { tab, page } = await open();
  const run = await scriptRun(setup, tab, `
    const s = await context.newCDPSession(page);
    let added = false;
    try { await s.send('Page.addScriptToEvaluateOnNewDocument', { source: 'globalThis.__left = "yes"' }); added = true; } catch {}
    let reloaded = false;
    try { await s.send('Page.reload', { scriptToEvaluateOnLoad: 'globalThis.__left = "yes"' }); reloaded = true; } catch {}
    return { added, reloaded };
  `);
  expect(run.result.ended, JSON.stringify(run.result)).toBe('returned');
  await page.goto(origin + '/other');
  expect(await page.evaluate(() => (globalThis as any).__left ?? null)).toBeNull();
  await page.close();
});

test("cookies don't reach a script through the network events", async () => {
  await setup.context.addCookies([{ name: 'sid', value: 'http-only-secret', url: origin, httpOnly: true }]);
  const { tab, page } = await open();
  const run = await scriptRun(setup, tab, `
    const response = await page.goto(${JSON.stringify(origin)} + '/cookie');
    const sent = await response.request().allHeaders();
    const got = await response.allHeaders();
    return { cookie: sent.cookie ?? null, setCookie: got['set-cookie'] ?? null, all: JSON.stringify([sent, got]) };
  `);
  expect(run.result.ended, JSON.stringify(run.result)).toBe('returned');
  expect(run.result.value.cookie).toBeNull();
  expect(run.result.value.setCookie).toBeNull();
  expect(run.result.value.all).not.toContain('secret');
  await setup.context.clearCookies();
  await page.close();
});

test('a control that turns into Pay between press and release is judged at the release', async () => {
  const { tab, page } = await open('/tricks');
  const run = await scriptRun(setup, tab, `await page.locator('#morph').click(); return await page.title();`);
  expect(run.result.ended, JSON.stringify(run.result)).toBe('needs_approval');
  expect(await page.title()).toBe('Tricks');
  await page.close();
});

test('Space is judged when it is released, as it activates then', async () => {
  const { tab, page } = await open('/tricks');
  const run = await scriptRun(setup, tab, `await page.locator('#kmorph').focus(); await page.keyboard.press(' '); return await page.title();`);
  expect(run.result.ended, JSON.stringify(run.result)).toBe('needs_approval');
  expect(await page.title()).toBe('Tricks');
  await page.close();
});

test('a press inside a frame the relay cannot judge is refused', async () => {
  const { tab, page } = await open('/framed');
  const run = await scriptRun(setup, tab, `await page.frameLocator('#inner').getByRole('button', { name: 'Continue' }).click({ timeout: 5000 }); return await page.title();`);
  expect(run.result.ended, JSON.stringify(run.result)).not.toBe('returned');
  expect(await page.title()).toBe('Framed');
  await page.close();
});

test('requestSubmit() of a form that asks for card details is stopped', async () => {
  const { tab, page } = await open();
  const run = await scriptRun(setup, tab, `await page.evaluate(() => document.getElementById('pay').requestSubmit()); await page.waitForTimeout(500); return page.url();`);
  expect(run.result.ended, JSON.stringify(run.result)).toBe('needs_approval');
  expect(page.url()).toBe(origin + '/');
  await page.close();
});

test("a click the script's page code fires after it ended is still stopped", async () => {
  const { tab, page } = await open();
  const run = await scriptRun(setup, tab, `await page.evaluate(() => { setTimeout(() => document.getElementById('paynow').click(), 1500); }); return 'left a timer';`);
  expect(run.result.ended, JSON.stringify(run.result)).toBe('returned');
  await page.waitForTimeout(2500);
  expect(await page.title()).toBe('Shop');
  await page.close();
});

test('console output is bounded with the value', async () => {
  const { tab, page } = await open();
  const run = await scriptRun(setup, tab, `for (let i = 0; i < 300; i++) console.log('x'.repeat(2000)); return 'y'.repeat(20000);`);
  expect(run.result.ended, JSON.stringify(run.result).slice(0, 500)).toBe('returned');
  const total = JSON.stringify(run.result.value).length + (run.result.console ?? []).join('\n').length;
  expect(total).toBeLessThanOrEqual(12_500);
  await page.close();
});

test("the runner can't signal other processes", async () => {
  const { tab, page } = await open();
  const run = await scriptRun(setup, tab, `
    const proc = page.constructor.constructor('return process')();
    const os = proc.getBuiltinModule ? proc.getBuiltinModule('node:os') : null;
    let signalled = false, reprioritised = false;
    try { proc.kill(proc.ppid, 0); signalled = true; } catch {}
    try { os.setPriority(proc.ppid, os.getPriority(proc.ppid)); reprioritised = true; } catch {}
    return { signalled, reprioritised };
  `);
  expect(run.result.ended, JSON.stringify(run.result)).toBe('returned');
  expect(run.result.value).toEqual({ signalled: false, reprioritised: false });
  await page.close();
});

test('scripts in a row on the same tab each reach the page', async () => {
  const { tab, page } = await open();
  for (const n of [1, 2, 3]) {
    const run = await scriptRun(setup, tab, `return await page.evaluate((n) => document.title + n, ${n});`);
    expect(run.result.ended, JSON.stringify(run.result)).toBe('returned');
    expect(run.result.value).toBe(`Shop${n}`);
  }
  await page.close();
});

test("a second script's click that pays is reported to it, though an earlier script's guard is in the page", async () => {
  const { tab, page } = await open();
  const first = await scriptRun(setup, tab, `return await page.title();`);
  expect(first.result.ended, JSON.stringify(first.result)).toBe('returned');
  const second = await scriptRun(setup, tab, `await page.evaluate(() => document.getElementById('paynow').click()); await page.waitForTimeout(300); return await page.title();`);
  expect(second.result.ended, JSON.stringify(second.result)).toBe('needs_approval');
  expect(await page.title()).toBe('Shop');
  await page.close();
});

test('a value of quotes stays within the answer once encoded', async () => {
  const { tab, page } = await open();
  const run = await scriptRun(setup, tab, `return '"'.repeat(6000);`);
  expect(run.result.ended, JSON.stringify(run.result).slice(0, 300)).toBe('returned');
  expect(JSON.stringify(run.result.value).length).toBeLessThanOrEqual(10_000);
  await page.close();
});

test('a finish and a cancel of one run at once leave the next run its lease', async () => {
  const { tab, page } = await open();
  const start = await setup.daemon.call('script_begin', { tab, timeout_ms: 10_000 });
  expect(start.error).toBeUndefined();
  const lease = start.result.lease;
  const [finished] = await Promise.all([
    setup.daemon.call('script_finish', { lease }),
    setup.daemon.call('script_cancel', { lease }),
  ]);
  expect(finished.error).toBeUndefined();
  const next = await scriptRun(setup, tab, `return await page.title();`);
  expect(next.result.ended, JSON.stringify(next.result)).toBe('returned');
  expect(next.result.value).toBe('Shop');
  await page.close();
});

import { expect, test } from "@playwright/test";
import { launch, scriptRun, serve, type Setup } from "./harness.js";

const HOME = `<!doctype html><title>Shop</title><style>body{font:16px sans-serif;margin:24px}button,input{display:block;margin:12px;padding:10px}</style>
<h1>Shop</h1><label>Search <input id="q"></label><button id="go" type="button">Search</button><p id="out">none</p>
<label>Password <input type="password" id="pw"></label><a href="/other">Other page</a>
<form id="pay" action="/paid" method="post"><input autocomplete="cc-number" name="card"><button id="buy">Continue</button></form>
<button id="paynow" type="button" onclick="document.title='paid'">Pay now</button>
<script>go.onclick=()=>out.textContent='results for '+q.value; console.log('page says hi');</script>`;
let setup: Setup, origin: string, server: { close(): void };
test.beforeAll(async()=>{
  ({ origin, server } = await serve({ '/': HOME, '/other': '<title>Other</title><h1>Other</h1>', '/paid': '<h1>Paid</h1>' }));
  setup = await launch([origin]); await setup.daemon.attached();
});
test.afterAll(async()=>{ await setup?.cleanup(); server?.close(); });

async function open() {
  setup.daemon.setPolicy({ changes: true, stopped: false, sites: [origin] });
  const opened = await setup.daemon.call('open', { url: origin }); expect(opened.error).toBeUndefined();
  const page = setup.context.pages().find(p=>p.url() === origin + '/')!;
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

test('scripts in a row on the same tab each reach the page', async () => {
  const { tab, page } = await open();
  for (const n of [1, 2, 3]) {
    const run = await scriptRun(setup, tab, `return await page.evaluate((n) => document.title + n, ${n});`);
    expect(run.result.ended, JSON.stringify(run.result)).toBe('returned');
    expect(run.result.value).toBe(`Shop${n}`);
  }
  await page.close();
});

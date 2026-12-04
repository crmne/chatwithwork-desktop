// The script helpers against headless Chromium and synthetic local pages.
import { test, before, after } from 'node:test';
import assert from 'node:assert/strict';
import { createServer } from 'node:http';
import { spawnSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright-core';
import { createHelpers, LLM_MAX_DIMENSION } from '../helpers.mjs';
import { createSmartDiff, diffLines, searchLines } from '../diff.mjs';
import { evaluateIsolated } from '../cdp.mjs';

const PAGES = {
  '/form': `<!doctype html><html><head><title>Form</title><style>.primary { color: rgb(255, 0, 0); padding: 4px; }</style></head><body>
    <nav><a href="/home">Home</a> <a href="/docs">Docs</a></nav>
    <main>
      <h1>Sign up</h1>
      <form>
        <label>Email <input type="email" name="email"></label>
        <label><input type="checkbox" checked> Keep me posted</label>
        <button class="primary" data-testid="save-btn">Save</button>
        <button>Cancel</button>
        <button>Cancel</button>
        <div contenteditable="true">Notes</div>
      </form>
    </main>
    <div aria-hidden="true"><span>decor</span></div>
    <script>console.log('hello from the page'); console.warn('careful');</script>
  </body></html>`,
  '/article': `<!doctype html><html lang="en"><head><title>Ports</title>
    <meta name="author" content="Ada"><meta property="og:site_name" content="Example">
    <meta name="description" content="A short piece about ports.">
  </head><body>
    <nav><a href="/x">Menu item</a></nav>
    <article>
      <h1>Ports</h1>
      <p>Porting code is <strong>careful</strong> work. Read <a href="https://example.com/more">more</a> about it, because there is quite a lot to say about it in a paragraph that needs to be long enough to count as an article for the picker.</p>
      <ul><li>One</li><li>Two<ul><li>Two and a half</li></ul></li></ul>
      <pre>const x = 1;</pre>
      <table><tr><th>A</th><th>B</th></tr><tr><td>1</td><td>2</td></tr></table>
    </article>
    <footer>Copyright</footer>
  </body></html>`,
  '/busy': `<!doctype html><html><body><p>Busy</p><script>
    fetch('/slow').then(r => r.text()).then(t => { document.body.dataset.done = t; });
    fetch('/missing');
    throw new Error('boom');
  </script></body></html>`,
  '/panel': `<!doctype html><html><body><button>Delete</button><div id="panel"><button>Delete</button><button>Delete</button></div>
    <table><tr><th>A</th></tr><tr><td>Shown</td></tr><tr hidden><td>Hidden text</td></tr></table>
    <input name="city" placeholder="City"></body></html>`,
  '/uploads': `<!doctype html><html><body><p>Uploads</p><script>
    window.addEventListener('load', () => fetch('/api/uploads.json').then(r => r.text()).then(t => { document.body.dataset.done = t; }));
  </script></body></html>`,
  '/wide': `<!doctype html><html><body style="margin:0"><button style="margin:40px">Wide</button></body></html>`,
};

let server;
let origin;
let browser;
let context;

before(async () => {
  server = createServer((request, response) => {
    if (request.url === '/api/uploads.json') {
      setTimeout(() => response.end('uploads done'), 1200);
      return;
    }
    if (request.url === '/slow') {
      setTimeout(() => response.end('slow done'), 800);
      return;
    }
    const body = PAGES[request.url];
    if (!body) {
      response.writeHead(404).end('missing');
      return;
    }
    response.writeHead(200, { 'content-type': 'text/html' }).end(body);
  });
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  origin = `http://127.0.0.1:${server.address().port}`;
  browser = await chromium.launch({ headless: true });
  context = await browser.newContext({ viewport: { width: 1000, height: 700 } });
});

after(async () => {
  await browser?.close();
  await new Promise(resolve => server?.close(resolve));
});

async function open(path) {
  const page = await context.newPage();
  await page.goto(`${origin}${path}`);
  return page;
}

// Width and height from a JPEG's start-of-frame marker.
function jpegSize(base64) {
  const bytes = Buffer.from(base64, 'base64');
  let offset = 2;
  while (offset < bytes.length) {
    const marker = bytes[offset + 1];
    const length = bytes.readUInt16BE(offset + 2);
    if (marker >= 0xc0 && marker <= 0xc3) return { height: bytes.readUInt16BE(offset + 5), width: bytes.readUInt16BE(offset + 7) };
    offset += 2 + length;
  }
  throw new Error('no frame header');
}

test('the helpers load under the permission model with nothing granted', () => {
  const folder = fileURLToPath(new URL('..', import.meta.url));
  const result = spawnSync(process.execPath, [
    '--permission', `--allow-fs-read=${folder}`,
    '--input-type=module', '-e',
    "const { createHelpers } = await import('./helpers.mjs'); console.log(Object.keys(createHelpers({})).length)",
  ], { cwd: folder, encoding: 'utf8' });
  assert.equal(result.status, 0, result.stderr);
  assert.ok(Number(result.stdout.trim()) > 10);
});

test('diffLines and createSmartDiff give unified hunks, or the whole text', () => {
  const before = Array.from({ length: 20 }, (_, i) => `line ${i}`);
  const after = [...before];
  after[10] = 'changed';
  const ops = diffLines(before, after);
  assert.equal(ops.filter(op => op.type === '-').length, 1);
  assert.equal(ops.filter(op => op.type === '+').length, 1);
  const diff = createSmartDiff({ oldContent: before.join('\n'), newContent: after.join('\n'), label: 'x' });
  assert.equal(diff.type, 'diff');
  assert.match(diff.content, /@@ -8,7 \+8,7 @@/);
  assert.match(diff.content, /^-line 10$/m);
  assert.match(diff.content, /^\+changed$/m);
  assert.equal(createSmartDiff({ oldContent: 'a\nb', newContent: 'a\nb' }).type, 'no-change');
  assert.equal(createSmartDiff({ oldContent: 'a\nb', newContent: 'c\nd' }).type, 'full');
  assert.deepEqual(diffLines(['a', 'b', 'c'], ['b', 'c', 'd']).map(op => op.type + op.line), ['-a', ' b', ' c', '+d']);
});

test('searchLines shows matches with context and a count', () => {
  const text = Array.from({ length: 30 }, (_, i) => (i === 3 || i === 25 ? `Button ${i}` : `row ${i}`)).join('\n');
  const found = searchLines(text, 'button', { header: true });
  assert.match(found, /^2 matches/);
  assert.match(found, /---/);
  assert.equal(searchLines(text, /nothing/), 'No matches found');
});

test('snapshot lists roles, states, refs and locators that work', async () => {
  const page = await open('/form');
  const helpers = createHelpers({ context });
  try {
    const text = await helpers.snapshot({ page });
    assert.match(text, /^URL: http:\/\/127\.0\.0\.1:\d+\/form/);
    assert.match(text, /^- navigation:\n {2}- \[ref=e1\] role=link\[name="Home"i\]$/m);
    assert.match(text, /heading "Sign up" \[level=1\]/);
    assert.match(text, /- \[checked\] \[ref=e\d+\] role=checkbox\[name="Keep me posted"i\]/);
    assert.match(text, /button "Save" \[ref=e\d+\] \[data-testid="save-btn"\]/);
    assert.match(text, /role=button\[name="Cancel"i\] >> nth=1/);
    assert.match(text, /textbox \[ref=e\d+\] \[contenteditable="true"\]/);
    assert.doesNotMatch(text, /decor/);
    const saveRef = text.match(/button "Save" \[ref=(e\d+)\]/)[1];
    assert.equal(helpers.refToLocator({ page, ref: saveRef }), '[data-testid="save-btn"]');
    const cancelRef = text.match(/\[ref=(e\d+)\] role=button\[name="Cancel"i\] >> nth=1/)[1];
    const cancel = page.locator(helpers.refToLocator({ page, ref: cancelRef }));
    assert.equal(await cancel.count(), 1);
    assert.equal(helpers.refToLocator({ page, ref: 'e999' }), null);

    // Unchanged, then a diff once the page changes
    assert.match(await helpers.snapshot({ page }), /No changes since last snapshot/);
    await page.evaluate(() => document.querySelector('form').insertAdjacentHTML('beforeend', '<button>Delete</button>'));
    const diff = await helpers.snapshot({ page });
    assert.match(diff, /^\+.*role=button\[name="Delete"i\]/m);
    assert.match(await helpers.snapshot({ page, search: /delete/i }), /1 match/);

    const scoped = await helpers.snapshot({ page, locator: page.locator('nav'), showDiffSinceLastCall: false });
    assert.match(scoped, /role=link\[name="Docs"i\]/);
    assert.match(scoped, /refToLocator\(\{ page, ref: 'e1' \}\)/);
    assert.doesNotMatch(scoped, /Sign up/);
    assert.equal(await page.locator('[data-cww-script-mark]').count(), 0);

    const interactive = await helpers.snapshot({ page, interactiveOnly: true, showDiffSinceLastCall: false });
    assert.doesNotMatch(interactive, /heading/);
    assert.match(interactive, /button "Save"/);
  } finally {
    helpers.dispose();
    await page.close();
  }
});

test('getCleanHTML keeps content and useful attributes only', async () => {
  const page = await open('/form');
  const helpers = createHelpers({ context });
  try {
    const html = await helpers.getCleanHTML({ locator: page });
    assert.match(html, /<button data-testid="save-btn">Save<\/button>/);
    assert.match(html, /<input type="email" name="email">/);
    assert.doesNotMatch(html, /<script|<style|<head|class=|decor/);
    assert.match(await helpers.getCleanHTML({ locator: page }), /No changes since last call/);
    const scoped = await helpers.getCleanHTML({ locator: page.locator('form'), includeStyles: true });
    assert.match(scoped, /class="primary"/);
    assert.doesNotMatch(scoped, /<nav/);
    assert.match(await helpers.getCleanHTML({ locator: page, search: 'save-btn' }), /save-btn/);
    await assert.rejects(helpers.getCleanHTML({}), /requires \{ locator \}/);
  } finally {
    helpers.dispose();
    await page.close();
  }
});

test('getPageMarkdown writes the article as Markdown', async () => {
  const page = await open('/article');
  const helpers = createHelpers({ context });
  try {
    const markdown = await helpers.getPageMarkdown({ page });
    assert.match(markdown, /^# Ports\n\nAuthor: Ada \| Site: Example\n\n> A short piece about ports\.\n\nPorting code/);
    assert.match(markdown, /\*\*careful\*\*/);
    assert.match(markdown, /\[more\]\(https:\/\/example\.com\/more\)/);
    assert.match(markdown, /^- One$/m);
    assert.match(markdown, /^ {2}- Two and a half$/m);
    assert.match(markdown, /```\nconst x = 1;\n```/);
    assert.match(markdown, /\| A \| B \|/);
    assert.doesNotMatch(markdown, /Menu item|Copyright/);
    assert.match(await helpers.getPageMarkdown({ page }), /No changes since last call/);
    assert.match(await helpers.getPageMarkdown({ page, search: 'half' }), /Two and a half/);
  } finally {
    helpers.dispose();
    await page.close();
  }
});

test('waitForPageLoad waits for pending requests', async () => {
  const page = await context.newPage();
  const helpers = createHelpers({ context });
  try {
    await page.goto(`${origin}/busy`, { waitUntil: 'commit' });
    const result = await helpers.waitForPageLoad({ page, timeout: 5000 });
    assert.equal(result.success, true);
    assert.equal(result.timedOut, false);
    assert.equal(await page.evaluate(() => document.body.dataset.done), 'slow done');
  } finally {
    helpers.dispose();
    await page.close();
  }
});

test('getLatestLogs reads page console and errors, separately from the script', async () => {
  const logs = [];
  const helpers = createHelpers({ context, logs });
  const page = await open('/form');
  try {
    await page.evaluate(() => console.error('broken thing'));
    const all = await helpers.getLatestLogs({ page });
    assert.ok(all.includes('[log] hello from the page'));
    assert.ok(all.includes('[warning] careful'));
    assert.ok(all.includes('[error] broken thing'));
    assert.deepEqual(logs, []);
    assert.equal((await helpers.getLatestLogs({ page, sinceLastCall: true })).length, 3);
    assert.deepEqual(await helpers.getLatestLogs({ page, sinceLastCall: true }), []);
    await page.evaluate(() => console.log('later'));
    assert.deepEqual(await helpers.getLatestLogs({ page, sinceLastCall: true }), ['[log] later']);
    assert.deepEqual(await helpers.getLatestLogs({ page, search: 'broken', count: 1 }), ['[log] later']);
    assert.equal((await helpers.getLatestLogs({ page, count: 2 })).length, 2);
    const busy = await open('/busy');
    await busy.waitForFunction(() => document.body.dataset.done);
    assert.ok((await helpers.getLatestLogs({ page: busy })).some(entry => entry.startsWith('[pageerror] boom')));
    await busy.close();
    helpers.clearAllLogs();
    assert.deepEqual(await helpers.getLatestLogs({ page }), []);
  } finally {
    helpers.dispose();
    await page.close();
  }
});

test('getNetworkRequests lists requests with status and timing', async () => {
  const helpers = createHelpers({ context });
  const page = await open('/busy');
  try {
    await page.waitForFunction(() => document.body.dataset.done);
    await page.waitForTimeout(100);
    const all = helpers.getNetworkRequests({ page });
    const documentRequest = all.find(entry => entry.url.endsWith('/busy'));
    assert.equal(documentRequest.method, 'GET');
    assert.equal(documentRequest.status, 200);
    assert.equal(documentRequest.resourceType, 'document');
    const slow = all.find(entry => entry.url.endsWith('/slow'));
    assert.equal(slow.status, 200);
    assert.ok(slow.durationMs >= 700, `slow took ${slow.durationMs} ms`);
    assert.equal(helpers.getNetworkRequests({ page, search: 'missing' })[0].status, 404);
    assert.equal(helpers.getNetworkRequests({ page, search: /\/slow$/ }).length, 1);
    assert.equal(helpers.getNetworkRequests({ page, count: 1 }).length, 1);
    assert.ok(helpers.getNetworkRequests({ page, sinceLastCall: true }).length >= 3);
    assert.deepEqual(helpers.getNetworkRequests({ page, sinceLastCall: true }), []);
    helpers.clearNetworkRequests();
    assert.deepEqual(helpers.getNetworkRequests({ page }), []);
  } finally {
    helpers.dispose();
    await page.close();
  }
});

test('screenshotWithAccessibilityLabels adds a labelled JPEG within the limit', async () => {
  const images = [];
  const helpers = createHelpers({ context, images });
  const page = await open('/form');
  try {
    const description = await helpers.screenshotWithAccessibilityLabels({ page });
    assert.match(description, /1000x700, \d+ labels/);
    assert.equal(images.length, 1);
    const [image] = images;
    assert.equal(image.mimeType, 'image/jpeg');
    assert.ok(image.labelCount > 3);
    assert.match(image.snapshot, /button "Save"/);
    assert.deepEqual(jpegSize(image.data), { width: 1000, height: 700 });
    // Labels are gone after the shot, and their refs resolve
    assert.equal(await page.locator('#__cww_script_labels__').count(), 0);
    const saveRef = image.snapshot.match(/button "Save" \[ref=(e\d+)\]/)[1];
    assert.equal(helpers.refToLocator({ page, ref: saveRef }), '[data-testid="save-btn"]');

    await page.setViewportSize({ width: 2000, height: 1000 });
    await page.goto(`${origin}/wide`);
    await helpers.screenshotWithAccessibilityLabels({ page });
    assert.deepEqual(jpegSize(images[1].data), { width: LLM_MAX_DIMENSION, height: 784 });
  } finally {
    helpers.dispose();
    await page.close();
  }
});

test('getLocatorStringForElement writes a unique Playwright locator', async () => {
  const helpers = createHelpers({ context });
  const page = await open('/form');
  try {
    assert.equal(await helpers.getLocatorStringForElement(page.locator('button.primary')), "getByTestId('save-btn')");
    const email = await helpers.getLocatorStringForElement(page.locator('input[type=email]'));
    assert.match(email, /getByRole\('textbox', \{ name: 'Email' \}\)/);
    const secondCancel = await helpers.getLocatorStringForElement(page.locator('button', { hasText: 'Cancel' }).nth(1));
    assert.equal(secondCancel, "getByRole('button', { name: 'Cancel' }).nth(1)");
    const handle = await page.locator('nav a').first().elementHandle();
    assert.match(await helpers.getLocatorStringForElement(handle), /getByRole\('link', \{ name: 'Home' \}\)/);
    assert.equal(await page.locator('[data-cww-script-mark]').count(), 0);
    await assert.rejects(helpers.getLocatorStringForElement('button'), /must be a Playwright Locator/);
  } finally {
    helpers.dispose();
    await page.close();
  }
});

test('inspect and getStylesForLocator describe layout and CSS', async () => {
  const helpers = createHelpers({ context });
  const page = await open('/form');
  try {
    const info = await helpers.inspect({ locator: page.locator('input[type=checkbox]') });
    assert.match(info, /^Element: input/);
    assert.match(info, /Box: x=\d+/);
    assert.match(info, /Input: value="on" checked=true/);
    const styles = await helpers.getStylesForLocator({ locator: page.getByTestId('save-btn') });
    assert.equal(styles.element, 'button.primary');
    const rule = styles.rules.find(r => r.selector === '.primary');
    assert.equal(rule.declarations.color, 'rgb(255, 0, 0)');
    assert.ok(rule.source.line >= 1);
    assert.ok(styles.rules.every(r => r.origin !== 'user-agent'));
    const text = helpers.formatStylesAsText(styles);
    assert.match(text, /Matched rules:\n {2}\.primary \{/);
    assert.equal(await page.locator('[data-cww-script-mark]').count(), 0);
  } finally {
    helpers.dispose();
    await page.close();
  }
});

test('evaluateIsolated runs where the page can not see it', async () => {
  const page = await open('/form');
  try {
    await page.evaluate(() => { window.pageSecret = 'visible to the page'; });
    const seen = await evaluateIsolated({ context, page, fn: () => [typeof window.pageSecret, document.title] });
    assert.deepEqual(seen, ['undefined', 'Form']);
    await assert.rejects(evaluateIsolated({ context, page, fn: () => { throw new Error('from the page'); } }), /from the page/);
  } finally {
    await page.close();
  }
});

test('helpers need a page and stop listening after dispose', async () => {
  const helpers = createHelpers({ context });
  await assert.rejects(helpers.snapshot({}), /snapshot needs \{ page \}/);
  assert.throws(() => helpers.refToLocator({}), /refToLocator needs \{ page \}/);
  const cdpPage = await context.newPage();
  const cdp = await helpers.getCDPSession({ page: cdpPage });
  assert.ok((await cdp.send('Runtime.evaluate', { expression: '1 + 1', returnByValue: true })).result.value === 2);
  await cdp.detach();
  helpers.dispose();
  await cdpPage.evaluate(() => console.log('unheard'));
  assert.deepEqual(await helpers.getLatestLogs({ page: cdpPage }), []);
  await cdpPage.close();
});

test('a part of the page gets locators that find its own elements on the whole page', async () => {
  const page = await open('/panel');
  const helpers = createHelpers({ context });
  try {
    const scoped = await helpers.snapshot({ page, locator: page.locator('#panel'), showDiffSinceLastCall: false });
    const refs = [...scoped.matchAll(/\[ref=(e\d+)\]/g)].map(match => match[1]);
    assert.equal(refs.length, 2, scoped);
    for (const [index, ref] of refs.entries()) {
      const inside = await page.locator(helpers.refToLocator({ page, ref })).evaluate((element, i) => element === document.querySelectorAll('#panel button')[i], index);
      assert.equal(inside, true, helpers.refToLocator({ page, ref }));
    }
  } finally {
    helpers.dispose();
    await page.close();
  }
});

test('getCleanHTML of a field keeps the field, and Markdown leaves hidden rows out', async () => {
  const page = await open('/panel');
  const helpers = createHelpers({ context });
  try {
    assert.match(await helpers.getCleanHTML({ locator: page.locator('input') }), /<input name="city" placeholder="City">/);
    const markdown = await helpers.getPageMarkdown({ page });
    assert.match(markdown, /Shown/);
    assert.doesNotMatch(markdown, /Hidden text/);
  } finally {
    helpers.dispose();
    await page.close();
  }
});

test('waitForPageLoad waits for a site\'s own request whose address has ads. in it', async () => {
  const page = await context.newPage();
  const helpers = createHelpers({ context });
  try {
    await page.goto(`${origin}/uploads`);
    const result = await helpers.waitForPageLoad({ page, timeout: 5000 });
    assert.equal(result.success, true);
    assert.equal(await page.evaluate(() => document.body.dataset.done), 'uploads done');
  } finally {
    helpers.dispose();
    await page.close();
  }
});

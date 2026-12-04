// The helpers a browser_script has in scope beside page, context and state:
// accessibility snapshots with refs, labelled screenshots, cleaned HTML,
// page text, load waits, locator strings, element layout and styles, and
// read-only page console and network history. Nothing here writes files,
// reaches the network, starts processes or changes a request.
//
// Ported from Playwriter (MIT, Copyright (c) 2026 Tommy D. Rossi),
// https://github.com/remorses/playwriter/tree/530eebc55332b8e2ad3b19d25a2e0472aa9d39db
//   playwriter/src/executor.ts (the sandbox's snapshot, refToLocator,
//     getLatestLogs, clearAllLogs, inspect, getCDPSession,
//     getStylesForLocator and screenshotWithAccessibilityLabels wrappers,
//     setupPageConsoleListener, addBrowserLog, pagesRelatedToPage)
//   playwriter/src/aria-snapshot.ts (screenshotWithAccessibilityLabels,
//     LLM_MAX_DIMENSION)
//   playwriter/src/clean-html.ts (getCleanHTML)
//   playwriter/src/page-markdown.ts (getPageMarkdown)
// getNetworkRequests is our own; Playwriter reads requests through route
// interception, which scripts here never get.
import { pageOf, withCDP, evaluateIsolated } from './cdp.mjs';
import { presentText } from './diff.mjs';
import { getAriaSnapshot, getLabelBoxesForRefs, showAriaRefLabels, hideAriaRefLabels } from './aria-snapshot.mjs';
import { parseHtmlInPage, formatHtmlTree } from './clean-html.mjs';
import { extractMarkdownInPage, formatMarkdown } from './page-markdown.mjs';
import { waitForPageLoad as waitForLoad } from './wait-for-page-load.mjs';
import { getLocatorStringForElement as locatorString } from './locator-string.mjs';
import { getStylesForLocator as stylesFor, formatStylesAsText } from './styles.mjs';

// Claude scales images past 1568 px on a side down anyway, at a cost in time
export const LLM_MAX_DIMENSION = 1568;
const MAX_LOGS_PER_PAGE = 5000;
const MAX_LOG_LENGTH = 4000;
const MAX_REQUESTS_PER_PAGE = 1000;
const MAX_URL_LENGTH = 1000;
const DEFAULT_INSPECT_PROPS = ['overflow-y', 'overflow-x', 'position', 'max-height', 'display', 'flex-direction', 'flex-shrink'];
const INSPECT_ARIA = ['aria-expanded', 'aria-selected', 'aria-hidden', 'aria-disabled', 'aria-checked', 'aria-pressed', 'aria-current'];

const clip = (text, max) => (text.length > max ? `${text.slice(0, max)}... [${text.length - max} more characters]` : text);

/**
 * createHelpers({ context, images, logs }) returns the helper functions.
 * `images` receives { mimeType, data (base64), labelCount, snapshot } for
 * each labelled screenshot. `logs` is the script's own console and is never
 * written here: page console messages stay apart, read by getLatestLogs.
 * Call dispose() when the helpers are no longer needed.
 */
export function createHelpers({ context, images = [], logs } = {}) {
  void logs;
  const browserLogs = new Map();
  const logCursors = new Map();
  const requests = new Map();
  const requestCursors = new Map();
  const requestEntries = new WeakMap();
  const inflight = new Map();
  const generations = new WeakMap();
  const refMaps = new WeakMap();
  const memories = { snapshot: new WeakMap(), html: new WeakMap(), markdown: new WeakMap() };
  const attached = new WeakSet();
  const detachers = [];

  const memoryFor = (kind, page) => {
    let memory = memories[kind].get(page);
    if (!memory) memories[kind].set(page, (memory = new Map()));
    return memory;
  };

  const addLog = (page, entry) => {
    if (!browserLogs.has(page)) browserLogs.set(page, []);
    const pageLogs = browserLogs.get(page);
    pageLogs.push(clip(entry, MAX_LOG_LENGTH));
    if (pageLogs.length > MAX_LOGS_PER_PAGE) {
      pageLogs.shift();
      const cursor = logCursors.get(page);
      if (cursor) logCursors.set(page, cursor - 1);
    }
  };

  const addRequest = (page, entry) => {
    if (!requests.has(page)) requests.set(page, []);
    const list = requests.get(page);
    list.push(entry);
    if (list.length > MAX_REQUESTS_PER_PAGE) {
      list.shift();
      const cursor = requestCursors.get(page);
      if (cursor) requestCursors.set(page, cursor - 1);
    }
  };

  // Listens to a page's console, errors, requests and navigations. Logs are
  // kept across navigations so errors from a page transition aren't lost.
  const attach = page => {
    if (attached.has(page)) return;
    attached.add(page);
    if (!browserLogs.has(page)) browserLogs.set(page, []);
    const listeners = {
      console: message => {
        try {
          addLog(page, `[${message.type()}] ${message.text()}`);
        } catch {
          // a message whose text can't be read is skipped
        }
      },
      pageerror: error => addLog(page, `[pageerror] ${error.message}`),
      request: request => {
        const entry = {
          method: request.method(),
          url: clip(request.url(), MAX_URL_LENGTH),
          resourceType: request.resourceType(),
          status: null,
          statusText: null,
          failure: null,
          startedAt: new Date().toISOString(),
          durationMs: null,
        };
        requestEntries.set(request, { entry, start: Date.now() });
        addRequest(page, entry);
        if (!inflight.has(page)) inflight.set(page, new Map());
        inflight.get(page).set(request, { url: request.url(), start: Date.now() });
      },
      response: response => {
        const known = requestEntries.get(response.request());
        if (!known) return;
        known.entry.status = response.status();
        known.entry.statusText = response.statusText();
      },
      requestfinished: request => {
        inflight.get(page)?.delete(request);
        const known = requestEntries.get(request);
        if (known) known.entry.durationMs = Date.now() - known.start;
      },
      requestfailed: request => {
        inflight.get(page)?.delete(request);
        const known = requestEntries.get(request);
        if (!known) return;
        known.entry.durationMs = Date.now() - known.start;
        known.entry.failure = request.failure()?.errorText ?? 'failed';
      },
      framenavigated: frame => {
        if (frame !== page.mainFrame()) return;
        // A new document invalidates refs and diff baselines
        generations.set(page, (generations.get(page) ?? 0) + 1);
        refMaps.delete(page);
        for (const kind of Object.keys(memories)) memories[kind].delete(page);
      },
      close: () => {
        browserLogs.delete(page);
        logCursors.delete(page);
        requests.delete(page);
        requestCursors.delete(page);
        inflight.delete(page);
      },
    };
    for (const [event, listener] of Object.entries(listeners)) page.on(event, listener);
    detachers.push(() => {
      for (const [event, listener] of Object.entries(listeners)) page.off(event, listener);
    });
  };

  if (context) {
    for (const page of context.pages()) attach(page);
    context.on('page', attach);
    detachers.push(() => context.off('page', attach));
  }

  const resolvePage = (helper, { page, locator } = {}) => {
    const resolved = page ?? pageOf(locator);
    if (!resolved || typeof resolved.mainFrame !== 'function') {
      throw new Error(`${helper} needs { page }, for example ${helper}({ page })`);
    }
    if (resolved.isClosed()) throw new Error(`${helper}: the page is closed`);
    attach(resolved);
    return resolved;
  };

  // Pages whose URL is one of this page's frames, as popups and frames log apart
  const pagesRelatedToPage = page => {
    const frameUrls = new Set(page.frames().map(frame => frame.url()).filter(url => url && url !== 'about:blank'));
    return page.context().pages().filter(candidate => candidate === page || frameUrls.has(candidate.url()));
  };

  async function snapshot(options = {}) {
    const { locator, search, showDiffSinceLastCall = !search, interactiveOnly = false } = options;
    const page = resolvePage('snapshot', options);
    const withPageUrl = body => `URL: ${page.url()}\n${body}`;
    const generation = generations.get(page) ?? 0;
    const { snapshot: text, refToLocator: refs } = await withCDP(context, page, cdp => getAriaSnapshot({ context, page, cdp, locator, interactiveOnly }));
    if ((generations.get(page) ?? 0) !== generation) throw new Error('The page navigated while the snapshot was being taken. Try again.');
    refMaps.set(page, refs);
    const key = `${locator ? `locator:${locator.toString()}` : 'page'}:${interactiveOnly ? 'interactive' : 'all'}`;
    const body = presentText({
      memory: memoryFor('snapshot', page),
      key,
      text,
      search,
      showDiffSinceLastCall,
      label: 'snapshot',
      noChange: 'No changes since last snapshot. Use showDiffSinceLastCall: false to see full content.',
      searchHeader: true,
    });
    const example = refs.keys().next().value;
    const hint = !search && example && !body.startsWith('No changes')
      ? `\n\nUse refToLocator({ page, ref: '${example}' }) for a ref's locator.`
      : '';
    return withPageUrl(`${body}${hint}`);
  }

  function refToLocator({ page, ref } = {}) {
    const resolved = resolvePage('refToLocator', { page });
    return refMaps.get(resolved)?.get(ref) ?? null;
  }

  async function getCleanHTML(options = {}) {
    const { locator, search, showDiffSinceLastCall = !search, includeStyles = false, maxAttrLen = 200, maxContentLen = 500 } = options;
    if (!locator) {
      throw new Error("getCleanHTML requires { locator }, e.g. getCleanHTML({ locator: page }) or getCleanHTML({ locator: page.locator('main') }).");
    }
    const isPage = typeof locator.mainFrame === 'function';
    const page = resolvePage('getCleanHTML', isPage ? { page: locator } : { locator });
    // The element itself too: an input's name and type are its whole content.
    const html = isPage ? await page.content() : await locator.evaluate(element => element.outerHTML);
    const tree = await evaluateIsolated({ context, page, fn: parseHtmlInPage, arg: { html, fragment: !isPage } });
    let text = formatHtmlTree(tree, { keepStyles: includeStyles, maxAttrLen, maxContentLen });
    text = text.toWellFormed?.() ?? text;
    return presentText({
      memory: memoryFor('html', page),
      key: isPage ? 'page' : `locator:${locator.toString()}`,
      text,
      search,
      showDiffSinceLastCall,
      label: 'html',
      noChange: 'No changes since last call. Use showDiffSinceLastCall: false to see full content.',
    });
  }

  async function getPageMarkdown(options = {}) {
    const { search, showDiffSinceLastCall = !search } = options;
    const page = resolvePage('getPageMarkdown', options);
    const result = await evaluateIsolated({ context, page, fn: extractMarkdownInPage });
    return presentText({
      memory: memoryFor('markdown', page),
      key: 'page',
      text: formatMarkdown(result),
      search,
      showDiffSinceLastCall,
      label: 'content',
      noChange: 'No changes since last call. Use showDiffSinceLastCall: false to see full content.',
    });
  }

  async function waitForPageLoad(options = {}) {
    const page = resolvePage('waitForPageLoad', options);
    const pending = () => [...(inflight.get(page)?.values() ?? [])].map(({ url, start }) => ({ url, elapsed: Date.now() - start }));
    return await waitForLoad({ ...options, context, page, inflight: pending });
  }

  async function getLocatorStringForElement(element) {
    return await locatorString({ context, element });
  }

  // A viewport screenshot within LLM_MAX_DIMENSION, as JPEG, through
  // DevTools so it can be scaled down; Playwright's screenshot, cropped to
  // the limit, if DevTools refuses.
  const captureForModel = async ({ page, cdp, quality }) => {
    const viewport = await evaluateIsolated({
      context,
      page,
      cdp,
      fn: () => ({
        x: window.visualViewport?.pageLeft ?? window.scrollX,
        y: window.visualViewport?.pageTop ?? window.scrollY,
        width: window.visualViewport?.width ?? window.innerWidth,
        height: window.visualViewport?.height ?? window.innerHeight,
        zoom: window.visualViewport?.scale ?? 1,
        dpr: window.devicePixelRatio || 1,
      }),
    });
    const fit = Math.min(1, LLM_MAX_DIMENSION / Math.max(viewport.width, viewport.height));
    const width = Math.max(1, Math.round(viewport.width * fit));
    const height = Math.max(1, Math.round(viewport.height * fit));
    try {
      const { data } = await cdp.send('Page.captureScreenshot', {
        format: 'jpeg',
        quality,
        clip: { x: viewport.x, y: viewport.y, width: viewport.width, height: viewport.height, scale: (viewport.zoom * fit) / viewport.dpr },
        captureBeyondViewport: false,
      });
      return { data, width, height };
    } catch {
      const clipWidth = Math.min(viewport.width, LLM_MAX_DIMENSION);
      const clipHeight = Math.min(viewport.height, LLM_MAX_DIMENSION);
      const buffer = await page.screenshot({ type: 'jpeg', quality, scale: 'css', clip: { x: 0, y: 0, width: clipWidth, height: clipHeight } });
      return { data: buffer.toString('base64'), width: Math.round(clipWidth), height: Math.round(clipHeight) };
    }
  };

  async function screenshotWithAccessibilityLabels(options = {}) {
    const { locator, interactiveOnly = true, quality = 80 } = options;
    const page = resolvePage('screenshotWithAccessibilityLabels', options);
    return await withCDP(context, page, async cdp => {
      const { snapshot: text, refs, refToLocator: refLocators } = await getAriaSnapshot({ context, page, cdp, locator, interactiveOnly });
      // The labels show these refs, so refToLocator must resolve them
      refMaps.set(page, refLocators);
      const labels = await getLabelBoxesForRefs({ cdp, refs });
      let labelCount = 0;
      let shot;
      try {
        labelCount = await showAriaRefLabels({ context, page, cdp, labels });
        shot = await captureForModel({ page, cdp, quality });
      } finally {
        await hideAriaRefLabels({ context, page, cdp });
      }
      images.push({ mimeType: 'image/jpeg', data: shot.data, labelCount, snapshot: text });
      return `Screenshot of ${page.url()} (${shot.width}x${shot.height}, ${labelCount} labels) added to the answer. ` +
        "Use refToLocator({ page, ref: 'e3' }) for a label's locator.";
    });
  }

  async function getLatestLogs(options = {}) {
    const { count, search, sinceLastCall = false } = options;
    const pages = options.page ? pagesRelatedToPage(resolvePage('getLatestLogs', options)) : [...browserLogs.keys()];
    let all = pages.flatMap(page => {
      const pageLogs = browserLogs.get(page) ?? [];
      return sinceLastCall ? pageLogs.slice(logCursors.get(page) ?? 0) : pageLogs;
    });
    if (sinceLastCall) for (const page of pages) logCursors.set(page, browserLogs.get(page)?.length ?? 0);
    if (search) {
      // Every match with five entries around it, sections split by '---'
      const matches = all.flatMap((entry, index) => {
        if (typeof search === 'string') return entry.includes(search) ? [index] : [];
        search.lastIndex = 0;
        return search.test(entry) ? [index] : [];
      });
      const included = new Set();
      for (const index of matches) {
        for (let i = Math.max(0, index - 5); i <= Math.min(all.length - 1, index + 5); i++) included.add(i);
      }
      const sorted = [...included].sort((a, b) => a - b);
      all = sorted.flatMap((index, i) => (i > 0 && sorted[i - 1] !== index - 1 ? ['---', all[index]] : [all[index]]));
    }
    return count !== undefined ? all.slice(-count) : all;
  }

  function clearAllLogs() {
    for (const pageLogs of browserLogs.values()) pageLogs.length = 0;
    logCursors.clear();
  }

  // Recent requests, oldest first: { method, url, resourceType, status,
  // statusText, failure, startedAt, durationMs }. status is null until the
  // response arrives, durationMs until the body finished or failed.
  function getNetworkRequests(options = {}) {
    const { search, count = 100, sinceLastCall = false } = options;
    const pages = options.page ? pagesRelatedToPage(resolvePage('getNetworkRequests', options)) : [...requests.keys()];
    let list = pages.flatMap(page => {
      const pageRequests = requests.get(page) ?? [];
      return sinceLastCall ? pageRequests.slice(requestCursors.get(page) ?? 0) : pageRequests;
    });
    if (sinceLastCall) for (const page of pages) requestCursors.set(page, requests.get(page)?.length ?? 0);
    if (search) {
      const needle = typeof search === 'string' ? search.toLowerCase() : null;
      list = list.filter(entry => {
        const line = `${entry.method} ${entry.url} ${entry.status ?? ''} ${entry.resourceType}`;
        if (needle !== null) return line.toLowerCase().includes(needle);
        search.lastIndex = 0;
        if (search.test(entry.url)) return true;
        search.lastIndex = 0;
        return search.test(line);
      });
    }
    list.sort((a, b) => a.startedAt.localeCompare(b.startedAt));
    return list.slice(-count).map(entry => ({ ...entry }));
  }

  function clearNetworkRequests() {
    for (const list of requests.values()) list.length = 0;
    requestCursors.clear();
  }

  // Layout, scroll, visibility, input state and aria attributes of an element, as text.
  async function inspect({ locator, properties } = {}) {
    if (!locator) throw new Error('inspect needs { locator }');
    const box = await locator.boundingBox();
    const boxStr = box ? `x=${Math.round(box.x)} y=${Math.round(box.y)} w=${Math.round(box.width)} h=${Math.round(box.height)}` : 'not visible';
    return await locator.evaluate((el, args) => {
      const cs = window.getComputedStyle(el);
      const tag = el.tagName.toLowerCase();
      const cls = (el.getAttribute('class') || '').split(/\s+/).filter(Boolean)[0];
      const lines = [
        `Element: ${cls ? `${tag}.${cls}` : tag}`,
        `Box: ${args.box}`,
        `Children: ${el.children.length}  Text length: ${(el.textContent || '').trim().length}`,
        `Scroll Y: size=${el.scrollHeight} client=${el.clientHeight} overflowing=${el.scrollHeight > el.clientHeight} top=${el.scrollTop}`,
        `Scroll X: size=${el.scrollWidth} client=${el.clientWidth} overflowing=${el.scrollWidth > el.clientWidth} left=${el.scrollLeft}`,
        `Styles: ${args.props.map(p => `${p}=${cs.getPropertyValue(p) || 'unset'}`).join(' ')}`,
      ];
      const vis = [
        cs.opacity !== '1' && `opacity=${cs.opacity}`,
        cs.visibility !== 'visible' && `visibility=${cs.visibility}`,
        cs.pointerEvents !== 'auto' && `pointer-events=${cs.pointerEvents}`,
        !args.hasBox && 'not rendered',
      ].filter(Boolean);
      if (vis.length) lines.push(`Visibility: ${vis.join(' ')}`);
      if (el.matches('input, textarea, select, button, option')) {
        const parts = [
          el.matches('input, textarea, select, option') && `value="${String(el.value).slice(0, 200)}"`,
          el.matches('input') && 'checked' in el && `checked=${el.checked}`,
          el.disabled && 'disabled',
          el.readOnly && 'readOnly',
        ].filter(Boolean);
        if (parts.length) lines.push(`Input: ${parts.join(' ')}`);
      }
      const aria = args.aria.map(a => {
        const v = el.getAttribute(a);
        return v !== null ? `${a}=${v}` : null;
      }).filter(Boolean);
      if (aria.length) lines.push(`Aria: ${aria.join(' ')}`);
      return lines.join('\n');
    }, { props: properties?.length ? properties : DEFAULT_INSPECT_PROPS, aria: INSPECT_ARIA, box: boxStr, hasBox: !!box });
  }

  async function getStylesForLocator({ locator, includeUserAgentStyles = false } = {}) {
    if (!locator) throw new Error('getStylesForLocator needs { locator }');
    const page = resolvePage('getStylesForLocator', { locator });
    return await withCDP(context, page, cdp => stylesFor({ cdp, locator, includeUserAgentStyles }));
  }

  // A DevTools session for the page. The browser refuses domains scripts
  // may not use; detach it when done.
  async function getCDPSession(options = {}) {
    const page = resolvePage('getCDPSession', options);
    return await context.newCDPSession(page);
  }

  function dispose() {
    while (detachers.length) detachers.pop()();
  }

  return {
    snapshot,
    accessibilitySnapshot: snapshot,
    refToLocator,
    getCleanHTML,
    getPageMarkdown,
    waitForPageLoad,
    getLocatorStringForElement,
    screenshotWithAccessibilityLabels,
    getLatestLogs,
    clearAllLogs,
    getNetworkRequests,
    clearNetworkRequests,
    inspect,
    getStylesForLocator,
    formatStylesAsText,
    getCDPSession,
    dispose,
  };
}

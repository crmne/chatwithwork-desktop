// A Playwright locator string, such as getByRole('button', { name: 'Save' }),
// for the element a locator or element handle points at.
//
// Ported from Playwriter (MIT, Copyright (c) 2026 Tommy D. Rossi),
// https://github.com/remorses/playwriter/tree/530eebc55332b8e2ad3b19d25a2e0472aa9d39db
//   playwriter/src/executor.ts (getLocatorStringForElement)
// Playwriter injects a bundle of @mizchi/selector-generator, a copy of
// Playwright's own selector generator. Here, a Playwright that offers its
// generator (Locator._resolveSelector, as @xmorse/playwright-core does) is
// asked directly; otherwise candidates are tried in Playwriter's order of
// preference (test id, role and accessible name, id, text, CSS path) and
// the first one that names only this element wins. Playwright's own
// Locator.toString() then writes it in its JavaScript form.
import { markElement, findMarkedNode, MARK_ATTRIBUTE, withCDP } from './cdp.mjs';

const ROLE_SELECTOR_ROLES = new Set([
  'button', 'link', 'textbox', 'combobox', 'searchbox', 'checkbox', 'radio', 'slider', 'spinbutton', 'switch',
  'menuitem', 'menuitemcheckbox', 'menuitemradio', 'option', 'tab', 'treeitem', 'img', 'heading', 'dialog',
  'alertdialog', 'listitem', 'cell', 'row', 'columnheader', 'rowheader', 'navigation', 'region', 'list', 'listbox',
  'menu', 'menubar', 'tablist', 'tabpanel', 'progressbar', 'meter', 'alert', 'status', 'article', 'figure',
]);
const TEST_ID_ATTRS = ['data-testid', 'data-test-id', 'data-test', 'data-cy', 'data-pw', 'data-qa', 'data-e2e', 'data-automation-id'];

const quote = value => `"${value.replace(/\\/g, '\\\\').replace(/"/g, '\\"')}"`;

// Runs in the page: what the element offers for a selector.
function describeForSelector(element) {
  const attrs = {};
  for (const attribute of element.attributes) attrs[attribute.name] = attribute.value;
  const path = [];
  for (let node = element; node && node.nodeType === 1 && node !== document.documentElement; node = node.parentElement) {
    const tag = node.localName;
    let index = 1;
    for (let sibling = node.previousElementSibling; sibling; sibling = sibling.previousElementSibling) {
      if (sibling.localName === tag) index++;
    }
    path.unshift(`${tag}:nth-of-type(${index})`);
  }
  const text = (element.innerText || element.textContent || '').replace(/\s+/g, ' ').trim();
  return { attrs, cssPath: path.join(' > '), text: text.length <= 80 ? text : '' };
}

export async function getLocatorStringForElement({ context, element }) {
  if (!element || typeof element.evaluate !== 'function') {
    throw new Error('getLocatorStringForElement: argument must be a Playwright Locator or ElementHandle');
  }
  const page = typeof element.page === 'function' ? element.page() : (await element.ownerFrame())?.page();
  if (!page) throw new Error('getLocatorStringForElement: could not get the page of this element');

  // Playwright's own generator, where the client offers it
  const locator = typeof element.page === 'function' ? element : null;
  if (locator && typeof locator._resolveSelector === 'function') {
    try {
      const { resolvedSelector } = await locator._resolveSelector();
      if (resolvedSelector) return page.locator(resolvedSelector).toString();
    } catch {
      // fall through to the candidates
    }
  }

  const info = await element.evaluate(describeForSelector);
  const mark = await markElement(element);
  try {
    const role = await withCDP(context, page, async cdp => {
      await cdp.send('DOM.enable');
      const { nodes } = await cdp.send('DOM.getFlattenedDocument', { depth: -1, pierce: true });
      const node = findMarkedNode(nodes, mark.value);
      if (!node) return null;
      const { nodes: ax } = await cdp.send('Accessibility.getPartialAXTree', { backendNodeId: node.backendNodeId, fetchRelatives: false });
      const own = ax.find(entry => entry.backendDOMNodeId === node.backendNodeId) ?? ax[0];
      if (!own || own.ignored) return null;
      return { role: String(own.role?.value ?? '').toLowerCase(), name: String(own.name?.value ?? '').trim() };
    }).catch(() => null);

    const candidates = [];
    for (const attr of TEST_ID_ATTRS) {
      const value = info.attrs[attr];
      if (value) candidates.push(attr === 'data-testid' ? `internal:testid=[data-testid=${quote(value)}s]` : `[${attr}=${quote(value)}]`);
    }
    if (role && ROLE_SELECTOR_ROLES.has(role.role)) {
      candidates.push(role.name ? `internal:role=${role.role}[name=${quote(role.name)}i]` : `internal:role=${role.role}`);
    }
    if (info.attrs.placeholder) candidates.push(`internal:attr=[placeholder=${quote(info.attrs.placeholder)}s]`);
    if (info.attrs.id && /^[A-Za-z][\w-]*$/.test(info.attrs.id)) candidates.push(`#${info.attrs.id}`);
    if (info.text) candidates.push(`internal:text=${quote(info.text)}i`);
    candidates.push(info.cssPath);

    let fallback = null;
    for (const selector of candidates) {
      const found = await page.locator(selector).evaluateAll(
        (elements, [name, value]) => ({ count: elements.length, index: elements.findIndex(el => el.getAttribute(name) === value) }),
        [MARK_ATTRIBUTE, mark.value],
      ).catch(() => null);
      if (!found || found.index < 0) continue;
      if (found.count === 1 && (selector !== info.cssPath || !fallback)) return page.locator(selector).toString();
      // A repeated role or text with its position reads better than a CSS path
      fallback ??= `${selector} >> nth=${found.index}`;
    }
    if (fallback) return page.locator(fallback).toString();
    throw new Error('getLocatorStringForElement: could not generate a locator for this element (elements in frames are not supported)');
  } finally {
    await mark.clear();
  }
}

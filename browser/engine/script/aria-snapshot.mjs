// Accessibility snapshot: the browser's accessibility tree, filtered to what
// a model needs (interactive elements, labels and landmarks, text), with a
// Playwright locator and a short ref (e1, e2...) on every interactive line.
// Also the Vimium-style labels drawn over a screenshot.
//
// Ported from Playwriter (MIT, Copyright (c) 2026 Tommy D. Rossi),
// https://github.com/remorses/playwriter/tree/530eebc55332b8e2ad3b19d25a2e0472aa9d39db
//   playwriter/src/aria-snapshot.ts (getAriaSnapshot and its tree filters,
//     getLabelBoxesForRefs, showAriaRefLabels, hideAriaRefLabels)
//   playwriter/src/a11y-client.ts (renderA11yLabels, hideA11yLabels)
// Changes: plain JavaScript, no cross-origin frame sessions (they need the
// Target domain), refs printed on snapshot lines, labels drawn from an
// isolated world instead of an injected bundle, no sharp or files.
import { evaluateIsolated, markElement, findMarkedNode } from './cdp.mjs';

export const INTERACTIVE_ROLES = new Set([
  'button', 'link', 'textbox', 'combobox', 'searchbox', 'checkbox', 'radio', 'slider', 'spinbutton', 'switch',
  'menuitem', 'menuitemcheckbox', 'menuitemradio', 'option', 'tab', 'treeitem', 'img', 'video', 'audio',
]);
const LABEL_ROLES = new Set(['labeltext']);
const CONTEXT_ROLES = new Set([
  'navigation', 'main', 'contentinfo', 'banner', 'form', 'section', 'region', 'list', 'listitem', 'table',
  'rowgroup', 'row', 'cell',
]);
const SKIP_WRAPPER_ROLES = new Set(['generic', 'group', 'none', 'presentation']);
const TEST_ID_ATTRS = ['data-testid', 'data-test-id', 'data-test', 'data-cy', 'data-pw', 'data-qa', 'data-e2e', 'data-automation-id'];
// Chrome reports an implicit level for every listitem, so only show it where it means something
const LEVEL_ROLES = new Set(['heading', 'treeitem']);
const MAX_LABEL_POSITION_CONCURRENCY = 24;
const BOX_MODEL_TIMEOUT_MS = 5000;

function toAttributeMap(attributes) {
  const result = new Map();
  if (!attributes) return result;
  for (let i = 0; i < attributes.length; i += 2) {
    if (attributes[i]) result.set(attributes[i], attributes[i + 1] ?? '');
  }
  return result;
}

function getStableRefFromAttributes(attributes) {
  // Test IDs first: placed by developers for automation, steadier than ids
  for (const attr of TEST_ID_ATTRS) {
    const value = attributes.get(attr);
    if (value) return { value, attr };
  }
  const id = attributes.get('id');
  return id ? { value: id, attr: 'id' } : null;
}

function escapeLocatorValue(value) {
  return value.replace(/\\/g, '\\\\').replace(/"/g, '\\"');
}

function buildLocatorFromStable(stable) {
  return `[${stable.attr}="${escapeLocatorValue(stable.value)}"]`;
}

function buildBaseLocator({ role, name, stable, isPromotedContentEditable }) {
  if (stable) return buildLocatorFromStable(stable);
  // Playwright's role=textbox doesn't match a bare contenteditable div
  if (isPromotedContentEditable) return '[contenteditable="true"]';
  const trimmed = name.trim();
  return trimmed ? `role=${role}[name="${escapeLocatorValue(trimmed)}"i]` : `role=${role}`;
}

function getAxValueString(value) {
  if (!value) return '';
  const raw = value.value;
  if (typeof raw === 'string') return raw;
  if (raw === undefined || raw === null) return '';
  return String(raw);
}

function getAxRole(node) {
  return getAxValueString(node.role).toLowerCase();
}

/** Element state in Playwright aria snapshot syntax, e.g. `[checked] [level=2]`. */
export function getAxState(node) {
  const props = new Map((node.properties ?? []).map(p => [p.name, getAxValueString(p.value)]));
  const parts = [];
  const checked = props.get('checked');
  if (checked === 'true') parts.push('[checked]');
  if (checked === 'mixed') parts.push('[checked=mixed]');
  if (props.get('disabled') === 'true') parts.push('[disabled]');
  if (props.get('expanded') === 'true') parts.push('[expanded]');
  const level = props.get('level');
  if (level && LEVEL_ROLES.has(getAxRole(node))) parts.push(`[level=${level}]`);
  const pressed = props.get('pressed');
  if (pressed === 'true') parts.push('[pressed]');
  if (pressed === 'mixed') parts.push('[pressed=mixed]');
  if (props.get('selected') === 'true') parts.push('[selected]');
  return parts.length ? parts.join(' ') : undefined;
}

function buildSnapshotLine({ role, name, state, baseLocator, ref, indent, hasChildren, backendNodeId }) {
  let text = `${'  '.repeat(indent)}- ${role}`;
  if (name) text += ` "${name.replace(/"/g, '\\"')}"`;
  if (state) text += ` ${state}`;
  return { text, baseLocator, ref, hasChildren, role, name, state, indent, backendNodeId };
}

function buildTextLine(text, indent) {
  return { text: `${'  '.repeat(indent)}- text: "${text.replace(/"/g, '\\"')}"` };
}

export function buildSnapshotLines(nodes, indent = 0) {
  return nodes.flatMap(node => {
    const nodeIndent = indent + (node.indentOffset ?? 0);
    const line = node.role === 'text'
      ? buildTextLine(node.name, nodeIndent)
      : buildSnapshotLine({ ...node, indent: nodeIndent, hasChildren: node.children.length > 0 });
    return [line, ...buildSnapshotLines(node.children, nodeIndent + 1)];
  });
}

function shiftIndent(nodes, offset) {
  return nodes.map(node => ({ ...node, indentOffset: (node.indentOffset ?? 0) + offset }));
}

function buildRawSnapshotTree({ nodeId, axById, isNodeInScope }) {
  const node = axById.get(nodeId);
  if (!node) return null;
  const children = (node.childIds ?? []).map(childId => buildRawSnapshotTree({ nodeId: childId, axById, isNodeInScope })).filter(Boolean);
  if (!isNodeInScope(node) && !children.length) return null;
  return {
    role: getAxRole(node),
    name: getAxValueString(node.name).trim(),
    state: getAxState(node),
    backendNodeId: node.backendDOMNodeId,
    ignored: node.ignored,
    children,
  };
}

function isTextRole(role) {
  return role === 'statictext' || role === 'inlinetextbox';
}

// Per HTML, contenteditable is on when present as "", "true" or "plaintext-only"
function isContentEditable(value) {
  if (value == null) return false;
  const v = value.trim().toLowerCase();
  return v === '' || v === 'true' || v === 'plaintext-only';
}

function isSubstringOfAny(needle, haystack) {
  for (const str of haystack) if (str.includes(needle)) return true;
  return false;
}

// One filter for both modes. interactiveOnly keeps interactive elements,
// labels, landmarks and containers, and text only inside labels; the full
// mode keeps everything with a name. Both drop text repeating an ancestor's
// name and hoist unnamed wrappers.
function filterSnapshotTree(options) {
  const { node, ancestorNames, interactiveOnly } = options;
  const { role, name } = node;
  const hasName = name.length > 0;
  const nextAncestors = hasName ? [...ancestorNames, name] : ancestorNames;
  const isLabel = LABEL_ROLES.has(role);
  const labelContext = options.labelContext || isLabel;
  const childResults = node.children.map(child => filterSnapshotTree({ ...options, node: child, ancestorNames: nextAncestors, labelContext }));
  const childNodes = childResults.flatMap(result => result.nodes);
  const childNames = new Set(childResults.flatMap(result => [...result.names]));

  if (node.ignored) return { nodes: shiftIndent(childNodes, 1), names: childNames };

  if (isTextRole(role)) {
    if (!hasName || (interactiveOnly && !options.labelContext)) return { nodes: childNodes, names: childNames };
    if (ancestorNames.some(ancestor => ancestor.includes(name) || name.includes(ancestor))) return { nodes: childNodes, names: childNames };
    return { nodes: [{ role: 'text', name, children: [] }], names: new Set([...childNames, name]) };
  }

  const hasChildren = childNodes.length > 0;
  const nameToUse = hasName && (childNames.has(name) || isSubstringOfAny(name, childNames)) ? '' : name;
  const hasNameToUse = nameToUse.length > 0;
  const isWrapper = SKIP_WRAPPER_ROLES.has(role);
  const includeInteractive = INTERACTIVE_ROLES.has(role);
  const isContext = CONTEXT_ROLES.has(role);
  const shouldInclude = interactiveOnly
    ? includeInteractive || isLabel || isContext || hasChildren
    : includeInteractive || hasNameToUse || hasChildren;
  if (!shouldInclude) return { nodes: childNodes, names: childNames };
  if (interactiveOnly && !includeInteractive && !isLabel && !isContext) return { nodes: hasChildren ? childNodes : [], names: childNames };
  if (isWrapper && !hasNameToUse) return { nodes: hasChildren ? childNodes : [], names: childNames };

  let baseLocator;
  let ref = null;
  if (includeInteractive) {
    const domInfo = node.backendNodeId ? options.domByBackendId.get(node.backendNodeId) : undefined;
    const stable = domInfo ? getStableRefFromAttributes(domInfo.attributes) : null;
    const isPromoted = node.backendNodeId != null && options.promotedContentEditableIds.has(node.backendNodeId);
    baseLocator = buildBaseLocator({ role, name, stable, isPromotedContentEditable: isPromoted });
    ref = options.createRefForNode({ backendNodeId: node.backendNodeId, role, name });
  }
  const names = new Set(childNames);
  if (hasNameToUse) names.add(nameToUse);
  return {
    nodes: [{ role, name: nameToUse, state: node.state, baseLocator, ref: ref ?? undefined, backendNodeId: node.backendNodeId, children: childNodes }],
    names,
  };
}

function buildLocatorLineText({ line, locator, shortRef }) {
  const prefix = '  '.repeat(line.indent ?? 0);
  const role = line.role ?? '';
  const name = line.name ?? '';
  const escapedName = name.replace(/"/g, '\\"');
  const parts = [];
  if (role && !locator.includes(role)) parts.push(role);
  if (name && !locator.includes(escapedName)) parts.push(`"${escapedName}"`);
  // State and ref go before the locator so the locator can still be copied as is
  if (line.state) parts.push(line.state);
  if (shortRef) parts.push(`[ref=${shortRef}]`);
  return `${parts.length ? `${prefix}- ${parts.join(' ')}` : `${prefix}-`} ${locator}`;
}

function locatorIdentity(locator) {
  return locator.startsWith('role=') ? locator.toUpperCase() : locator;
}

// Adds `>> nth=N` to locators that repeat, so every line's locator is unique.
// The locators are used on the whole page (page.locator), so repeats are
// counted across `pageLines`, the whole page's lines, even when `lines` are
// only a part of it: a same-named control before the part shifts the index.
function uniqueLocators(lines) {
  const counts = new Map();
  for (const line of lines) {
    if (line.baseLocator) counts.set(locatorIdentity(line.baseLocator), (counts.get(locatorIdentity(line.baseLocator)) ?? 0) + 1);
  }
  const seen = new Map();
  return lines.map(line => {
    if (!line.baseLocator) return undefined;
    const key = locatorIdentity(line.baseLocator);
    const index = seen.get(key) ?? 0;
    seen.set(key, index + 1);
    return (counts.get(key) ?? 0) > 1 ? `${line.baseLocator} >> nth=${index}` : line.baseLocator;
  });
}

function finalizeSnapshotOutput(lines, shortRefMap, pageLines) {
  const own = uniqueLocators(lines);
  const onPage = new Map();
  if (pageLines) {
    const locators = uniqueLocators(pageLines);
    pageLines.forEach((line, index) => { if (line.backendNodeId && locators[index]) onPage.set(line.backendNodeId, locators[index]); });
  }
  const locatorByRef = new Map();
  const snapshot = lines.map((line, index) => {
    let text = line.text;
    if (line.baseLocator) {
      const locator = pageLines ? onPage.get(line.backendNodeId) : own[index];
      const shortRef = line.ref ? shortRefMap.get(line.ref) : undefined;
      if (shortRef && locator) locatorByRef.set(shortRef, locator);
      text = buildLocatorLineText({ line, locator: locator ?? line.baseLocator, shortRef });
    }
    return line.hasChildren ? `${text}:` : text;
  }).join('\n');
  return { snapshot, locatorByRef };
}

/** Resolves after the next rendered frame. Runs in the page, so it must be self-contained. */
function waitForRenderedFrame() {
  return new Promise(resolve => {
    const win = document.defaultView;
    if (!win) return resolve();
    if (document.visibilityState !== 'visible') {
      document.documentElement.getBoundingClientRect();
      return resolve();
    }
    win.requestAnimationFrame(() => win.requestAnimationFrame(() => resolve()));
  });
}

/**
 * The snapshot of a page, or of the subtree a locator points at.
 * Returns { snapshot, refs: [{ ref, shortRef, role, name, backendNodeId }],
 * refToLocator: Map(shortRef -> locator string) }.
 */
export async function getAriaSnapshot({ context, page, cdp, locator, interactiveOnly = false }) {
  await Promise.all([
    cdp.send('DOM.enable'),
    cdp.send('Accessibility.enable'),
    // Blink updates its accessibility cache while rendering, after a framework changes the DOM.
    evaluateIsolated({ context, page, cdp, fn: waitForRenderedFrame }).catch(() => {}),
  ]);
  const mark = locator ? await markElement(locator) : null;
  try {
    // AX tree first: every node in it is also in the later DOM
    const { nodes: axNodes } = await cdp.send('Accessibility.getFullAXTree');
    const { nodes: domNodes } = await cdp.send('DOM.getFlattenedDocument', { depth: -1, pierce: true });
    const domById = new Map();
    const domByBackendId = new Map();
    const childrenByParent = new Map();
    for (const node of domNodes) {
      const info = { nodeId: node.nodeId, backendNodeId: node.backendNodeId, attributes: toAttributeMap(node.attributes) };
      domById.set(node.nodeId, info);
      domByBackendId.set(node.backendNodeId, info);
      if (node.parentId) {
        if (!childrenByParent.has(node.parentId)) childrenByParent.set(node.parentId, []);
        childrenByParent.get(node.parentId).push(node.nodeId);
      }
    }
    const subtree = rootNodeId => {
      const result = new Set();
      const stack = [rootNodeId];
      while (stack.length) {
        const current = stack.pop();
        const node = domById.get(current);
        if (node) result.add(node.backendNodeId);
        stack.push(...(childrenByParent.get(current) ?? []));
      }
      return result;
    };

    let scopeRootBackendId = null;
    let allowedBackendIds = null;
    if (mark) {
      const scopeNode = findMarkedNode(domNodes, mark.value);
      if (!scopeNode) throw new Error('The locator matched no element in the main frame');
      scopeRootBackendId = scopeNode.backendNodeId;
      allowedBackendIds = subtree(scopeNode.nodeId);
    }

    const axById = new Map();
    const axByBackendId = new Map();
    for (const node of axNodes) {
      axById.set(node.nodeId, node);
      if (node.backendDOMNodeId) axByBackendId.set(node.backendDOMNodeId, node);
    }

    // Rich text editors use a bare contenteditable div that Chrome calls
    // "generic"; show them as textboxes so they can be targeted.
    const promotedContentEditableIds = new Set();
    for (const [, domInfo] of domByBackendId) {
      if (!isContentEditable(domInfo.attributes.get('contenteditable'))) continue;
      const axNode = axByBackendId.get(domInfo.backendNodeId);
      if (!axNode || INTERACTIVE_ROLES.has(getAxRole(axNode))) continue;
      axNode.role = { type: 'role', value: 'textbox' };
      promotedContentEditableIds.add(domInfo.backendNodeId);
    }

    const rootAxNodeId = (() => {
      if (scopeRootBackendId) {
        const scoped = axByBackendId.get(scopeRootBackendId);
        if (scoped) return scoped.nodeId;
      }
      return (axNodes.find(node => getAxRole(node) === 'rootwebarea')
        ?? axNodes.find(node => getAxRole(node) === 'webarea')
        ?? axNodes.find(node => !node.parentId))?.nodeId ?? null;
    })();

    const refCounts = new Map();
    let fallbackCounter = 0;
    const refs = [];
    const createRefForNode = ({ backendNodeId, role, name }) => {
      if (!INTERACTIVE_ROLES.has(role)) return null;
      const domInfo = backendNodeId ? domByBackendId.get(backendNodeId) : undefined;
      const stable = domInfo ? getStableRefFromAttributes(domInfo.attributes) : null;
      let baseRef = stable?.value;
      if (!baseRef) baseRef = `e${++fallbackCounter}`;
      const count = refCounts.get(baseRef) ?? 0;
      refCounts.set(baseRef, count + 1);
      const ref = count === 0 ? baseRef : `${baseRef}-${count + 1}`;
      refs.push({ ref, role, name, backendNodeId });
      return ref;
    };

    const isNodeInScope = node => !allowedBackendIds || (node.backendDOMNodeId ? allowedBackendIds.has(node.backendDOMNodeId) : false);

    let snapshotNodes = [];
    if (rootAxNodeId) {
      const rootNode = axById.get(rootAxNodeId);
      const rootRole = rootNode ? getAxRole(rootNode) : '';
      const rawRoots = rootNode && (rootRole === 'rootwebarea' || rootRole === 'webarea') && rootNode.childIds
        ? rootNode.childIds.map(childId => buildRawSnapshotTree({ nodeId: childId, axById, isNodeInScope })).filter(Boolean)
        : [buildRawSnapshotTree({ nodeId: rootAxNodeId, axById, isNodeInScope })].filter(Boolean);
      snapshotNodes = rawRoots.flatMap(node => filterSnapshotTree({
        node, ancestorNames: [], labelContext: false, interactiveOnly, domByBackendId, promotedContentEditableIds, createRefForNode,
      }).nodes);
    }

    // Short refs (e1, e2...) in document order, the names labels show
    const shortRefMap = new Map(refs.map((entry, index) => [entry.ref, `e${index + 1}`]));
    // A part of the page is counted against the whole page's lines.
    let pageLines;
    if (allowedBackendIds) {
      const pageRoot = axNodes.find(node => getAxRole(node) === 'rootwebarea') ?? axNodes.find(node => getAxRole(node) === 'webarea') ?? axNodes.find(node => !node.parentId);
      const everything = () => true;
      const roots = pageRoot?.childIds?.map(childId => buildRawSnapshotTree({ nodeId: childId, axById, isNodeInScope: everything })).filter(Boolean) ?? [];
      pageLines = buildSnapshotLines(roots.flatMap(node => filterSnapshotTree({
        node, ancestorNames: [], labelContext: false, interactiveOnly, domByBackendId, promotedContentEditableIds,
        createRefForNode: ({ role }) => INTERACTIVE_ROLES.has(role) ? 'page' : null,
      }).nodes));
    }
    const { snapshot: indented, locatorByRef } = finalizeSnapshotOutput(buildSnapshotLines(snapshotNodes), shortRefMap, pageLines);
    // Ignored wrappers (html, body) indent everything; drop the common indent
    const lines = indented.split('\n');
    const common = Math.min(...lines.filter(Boolean).map(line => line.length - line.trimStart().length));
    const snapshot = Number.isFinite(common) && common > 0 ? lines.map(line => line.slice(common)).join('\n') : indented;
    return {
      snapshot: snapshot.toWellFormed?.() ?? snapshot,
      refs: refs.map(entry => ({ ...entry, shortRef: shortRefMap.get(entry.ref) })),
      refToLocator: locatorByRef,
    };
  } finally {
    await mark?.clear();
  }
}

function buildBoxFromQuad(quad) {
  if (!quad || quad.length < 8) return null;
  const xs = [quad[0], quad[2], quad[4], quad[6]];
  const ys = [quad[1], quad[3], quad[5], quad[7]];
  const left = Math.min(...xs);
  const top = Math.min(...ys);
  return { x: left, y: top, width: Math.max(0, Math.max(...xs) - left), height: Math.max(0, Math.max(...ys) - top) };
}

// Viewport boxes of the interactive refs, a few at a time.
export async function getLabelBoxesForRefs({ cdp, refs, maxConcurrency = MAX_LABEL_POSITION_CONCURRENCY }) {
  const pending = refs.filter(ref => ref.backendNodeId && INTERACTIVE_ROLES.has(ref.role));
  const labels = [];
  let next = 0;
  const worker = async () => {
    while (next < pending.length) {
      const ref = pending[next++];
      let timer;
      try {
        const response = await Promise.race([
          cdp.send('DOM.getBoxModel', { backendNodeId: ref.backendNodeId }),
          new Promise(resolve => { timer = setTimeout(() => resolve(null), BOX_MODEL_TIMEOUT_MS); }),
        ]);
        const box = response && buildBoxFromQuad(response.model.border);
        if (box) labels.push({ ref: ref.shortRef, role: ref.role, box, order: pending.indexOf(ref) });
      } catch {
        // Elements without a box (hidden, detached) get no label
      } finally {
        clearTimeout(timer);
      }
    }
  };
  await Promise.all(Array.from({ length: Math.min(maxConcurrency, pending.length) }, worker));
  return labels.sort((a, b) => a.order - b.order).map(({ order, ...label }) => label);
}

const LABELS_CONTAINER_ID = '__cww_script_labels__';

// Runs in the page: draws the labels, returns how many were placed.
function renderA11yLabels({ labels, containerId }) {
  const ROLE_COLORS = {
    link: ['#FFF785', '#FFC542', '#E3BE23'],
    button: ['#FFE0B2', '#FFCC80', '#FFB74D'],
    textbox: ['#FFCDD2', '#EF9A9A', '#E57373'],
    combobox: ['#F8BBD0', '#F48FB1', '#F06292'],
    searchbox: ['#F8BBD0', '#F48FB1', '#F06292'],
    checkbox: ['#C8E6C9', '#A5D6A7', '#81C784'],
    radio: ['#C8E6C9', '#A5D6A7', '#81C784'],
    slider: ['#BBDEFB', '#90CAF9', '#64B5F6'],
    spinbutton: ['#BBDEFB', '#90CAF9', '#64B5F6'],
    switch: ['#D1C4E9', '#B39DDB', '#9575CD'],
    menuitem: ['#FFE0B2', '#FFCC80', '#FFB74D'],
    menuitemcheckbox: ['#FFE0B2', '#FFCC80', '#FFB74D'],
    menuitemradio: ['#FFE0B2', '#FFCC80', '#FFB74D'],
    option: ['#FFE0B2', '#FFCC80', '#FFB74D'],
    tab: ['#FFE0B2', '#FFCC80', '#FFB74D'],
    treeitem: ['#FFE0B2', '#FFCC80', '#FFB74D'],
    img: ['#B3E5FC', '#81D4FA', '#4FC3F7'],
    video: ['#B3E5FC', '#81D4FA', '#4FC3F7'],
    audio: ['#B3E5FC', '#81D4FA', '#4FC3F7'],
  };
  const DEFAULT_COLORS = ['#FFF9C4', '#FFF59D', '#FFEB3B'];
  const doc = document;
  const win = window;
  doc.getElementById(containerId)?.remove();
  const viewportWidth = win.innerWidth;
  const viewportHeight = win.innerHeight;
  const container = doc.createElement('div');
  container.id = containerId;
  // Fixed: boxes come from DOM.getBoxModel, in viewport coordinates
  container.style.cssText = 'position:fixed;left:0;top:0;width:0;height:0;z-index:2147483647;pointer-events:none;';
  const svgNs = 'http://www.w3.org/2000/svg';
  const svg = doc.createElementNS(svgNs, 'svg');
  svg.style.cssText = 'position:absolute;left:0;top:0;pointer-events:none;overflow:visible;';
  svg.setAttribute('width', `${viewportWidth}`);
  svg.setAttribute('height', `${viewportHeight}`);
  const defs = doc.createElementNS(svgNs, 'defs');
  svg.appendChild(defs);
  const markers = {};
  const markerFor = color => {
    if (markers[color]) return markers[color];
    const id = `${containerId}-arrow-${color.replace('#', '')}`;
    const marker = doc.createElementNS(svgNs, 'marker');
    for (const [key, value] of Object.entries({ id, viewBox: '0 0 10 10', refX: '9', refY: '5', markerWidth: '6', markerHeight: '6', orient: 'auto-start-reverse' })) marker.setAttribute(key, value);
    const path = doc.createElementNS(svgNs, 'path');
    path.setAttribute('d', 'M 0 0 L 10 5 L 0 10 z');
    path.setAttribute('fill', color);
    marker.appendChild(path);
    defs.appendChild(marker);
    markers[color] = id;
    return id;
  };
  container.appendChild(svg);
  const placed = [];
  const LABEL_HEIGHT = 17;
  const LABEL_CHAR_WIDTH = 7;
  let count = 0;
  for (const { ref, role, box } of labels) {
    const right = box.x + box.width;
    const bottom = box.y + box.height;
    if (box.width <= 0 || box.height <= 0) continue;
    if (right < 0 || box.x > viewportWidth || bottom < 0 || box.y > viewportHeight) continue;
    const labelWidth = ref.length * LABEL_CHAR_WIDTH + 8;
    const labelLeft = box.x;
    const labelTop = Math.max(0, box.y - LABEL_HEIGHT);
    const rect = { left: labelLeft, top: labelTop, right: labelLeft + labelWidth, bottom: labelTop + LABEL_HEIGHT };
    if (placed.some(p => rect.left < p.right && rect.right > p.left && rect.top < p.bottom && rect.bottom > p.top)) continue;
    const [gradTop, gradBottom, border] = ROLE_COLORS[role] || DEFAULT_COLORS;
    const label = doc.createElement('div');
    label.textContent = ref;
    label.style.cssText = 'position:absolute;font:bold 12px Helvetica,Arial,sans-serif;padding:1px 4px;border-radius:3px;color:black;text-shadow:0 1px 0 rgba(255,255,255,0.6);white-space:nowrap;';
    label.style.background = `linear-gradient(to bottom, ${gradTop} 0%, ${gradBottom} 100%)`;
    label.style.border = `1px solid ${border}`;
    label.style.left = `${labelLeft}px`;
    label.style.top = `${labelTop}px`;
    container.appendChild(label);
    const line = doc.createElementNS(svgNs, 'line');
    line.setAttribute('x1', `${labelLeft + labelWidth / 2}`);
    line.setAttribute('y1', `${labelTop + LABEL_HEIGHT}`);
    line.setAttribute('x2', `${box.x + box.width / 2}`);
    line.setAttribute('y2', `${box.y + box.height / 2}`);
    line.setAttribute('stroke', border);
    line.setAttribute('stroke-width', '1.5');
    line.setAttribute('marker-end', `url(#${markerFor(border)})`);
    svg.appendChild(line);
    placed.push(rect);
    count++;
  }
  doc.documentElement.appendChild(container);
  // Never leave labels behind if the caller fails before removing them
  win.setTimeout(() => container.remove(), 30000);
  return count;
}

function hideA11yLabels({ containerId }) {
  document.getElementById(containerId)?.remove();
}

export async function showAriaRefLabels({ context, page, cdp, labels }) {
  return await evaluateIsolated({ context, page, cdp, fn: renderA11yLabels, arg: { labels, containerId: LABELS_CONTAINER_ID } });
}

export async function hideAriaRefLabels({ context, page, cdp }) {
  await evaluateIsolated({ context, page, cdp, fn: hideA11yLabels, arg: { containerId: LABELS_CONTAINER_ID } }).catch(() => {});
}

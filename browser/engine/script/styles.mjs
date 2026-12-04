// The CSS rules that apply to an element, like the Styles panel of
// DevTools, read through the CSS domain without changing anything.
//
// Ported from Playwriter (MIT, Copyright (c) 2026 Tommy D. Rossi),
// https://github.com/remorses/playwriter/tree/530eebc55332b8e2ad3b19d25a2e0472aa9d39db
//   playwriter/src/styles.ts (getStylesForLocator, formatStylesAsText)
// Changes: the element's node is found through a temporary marker in a
// flattened document instead of Playwright's private object id, and a
// stylesheet's source is its URL from CSS.styleSheetAdded when it has one.
import { markElement, findMarkedNode } from './cdp.mjs';

function extractDeclarations(style) {
  const result = {};
  for (const prop of style?.cssProperties ?? []) {
    if (!prop.value || prop.value === 'initial' || prop.name.startsWith('-webkit-')) continue;
    result[prop.name] = prop.important ? `${prop.value} !important` : prop.value;
  }
  return result;
}

function formatElementDescription(node) {
  let desc = node.localName || node.nodeName?.toLowerCase() || 'element';
  const attrs = {};
  for (let i = 0; i < (node.attributes?.length ?? 0); i += 2) attrs[node.attributes[i]] = node.attributes[i + 1];
  if (attrs.id) desc += `#${attrs.id}`;
  if (attrs.class) desc += `.${attrs.class.trim().split(/\s+/).join('.')}`;
  return desc;
}

export async function getStylesForLocator({ cdp, locator, includeUserAgentStyles = false }) {
  const sheets = new Map();
  const onSheet = ({ header }) => sheets.set(header.styleSheetId, header.sourceURL || '');
  cdp.on('CSS.styleSheetAdded', onSheet);
  const mark = await markElement(locator);
  try {
    await cdp.send('DOM.enable');
    await cdp.send('CSS.enable');
    const { nodes } = await cdp.send('DOM.getFlattenedDocument', { depth: -1, pierce: true });
    const marked = findMarkedNode(nodes, mark.value);
    if (!marked) throw new Error('The locator matched no element in the main frame');
    const { nodeId } = marked;
    const { node } = await cdp.send('DOM.describeNode', { nodeId });
    const element = formatElementDescription(node);
    const matched = await cdp.send('CSS.getMatchedStylesForNode', { nodeId });
    const sourceOf = rule => {
      const range = rule.selectorList?.selectors?.[0]?.range ?? rule.style?.range;
      if (!rule.styleSheetId || !range) return null;
      return { url: sheets.get(rule.styleSheetId) || `stylesheet:${rule.styleSheetId}`, line: range.startLine + 1, column: range.startColumn };
    };
    const rules = (matched.matchedCSSRules ?? []).map(({ rule }) => ({
      selector: rule.selectorList.text,
      source: sourceOf(rule),
      origin: rule.origin,
      declarations: extractDeclarations(rule.style),
      inheritedFrom: null,
    }));
    (matched.inherited ?? []).forEach((entry, index) => {
      const inheritedFrom = `ancestor[${index + 1}]`;
      if (entry.inlineStyle) {
        const declarations = extractDeclarations(entry.inlineStyle);
        if (Object.keys(declarations).length) rules.push({ selector: 'element.style', source: null, origin: 'regular', declarations, inheritedFrom });
      }
      for (const { rule } of entry.matchedCSSRules ?? []) {
        const declarations = extractDeclarations(rule.style);
        if (Object.keys(declarations).length) rules.push({ selector: rule.selectorList.text, source: sourceOf(rule), origin: rule.origin, declarations, inheritedFrom });
      }
    });
    const inline = matched.inlineStyle ? extractDeclarations(matched.inlineStyle) : {};
    return {
      element,
      inlineStyle: Object.keys(inline).length ? inline : null,
      rules: includeUserAgentStyles ? rules : rules.filter(rule => rule.origin !== 'user-agent'),
    };
  } finally {
    cdp.off?.('CSS.styleSheetAdded', onSheet);
    await cdp.send('CSS.disable').catch(() => {});
    await mark.clear();
  }
}

export function formatStylesAsText(styles) {
  const lines = [`Element: ${styles.element}`, ''];
  if (styles.inlineStyle) {
    lines.push('Inline styles:');
    for (const [prop, value] of Object.entries(styles.inlineStyle)) lines.push(`  ${prop}: ${value}`);
    lines.push('');
  }
  const printRule = rule => {
    lines.push(`  ${rule.selector} {`);
    if (rule.source) lines.push(`    /* ${rule.source.url}:${rule.source.line}:${rule.source.column} */`);
    for (const [prop, value] of Object.entries(rule.declarations)) lines.push(`    ${prop}: ${value};`);
    lines.push('  }');
  };
  const direct = styles.rules.filter(rule => !rule.inheritedFrom);
  if (direct.length) {
    lines.push('Matched rules:');
    direct.forEach(printRule);
    lines.push('');
  }
  const byAncestor = new Map();
  for (const rule of styles.rules.filter(r => r.inheritedFrom)) {
    if (!byAncestor.has(rule.inheritedFrom)) byAncestor.set(rule.inheritedFrom, []);
    byAncestor.get(rule.inheritedFrom).push(rule);
  }
  for (const [ancestor, rules] of byAncestor) {
    lines.push(`Inherited from ${ancestor}:`);
    rules.forEach(printRule);
    lines.push('');
  }
  return lines.join('\n');
}

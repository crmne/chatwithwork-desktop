// Cleaned HTML for a model: no scripts, styles, head or decorative
// subtrees, only descriptive attributes, long values cut, one element a line.
//
// Ported from Playwriter (MIT, Copyright (c) 2026 Tommy D. Rossi),
// https://github.com/remorses/playwriter/tree/530eebc55332b8e2ad3b19d25a2e0472aa9d39db
//   playwriter/src/htmlrewrite.ts (formatHtmlForPrompt and its plugins)
//   playwriter/src/clean-html.ts (getCleanHTML)
// Changes: Playwriter parses with posthtml and prints with js-beautify. Here
// the browser parses the HTML into the same { tag, attrs, content } tree
// (comments dropped), the plugins run unchanged on it in Node, and a small
// printer of our own lays it out one element a line with one-space indents.

const TAGS_TO_REMOVE = ['hint', 'style', 'link', 'script', 'meta', 'noscript', 'svg', 'head'];
const ATTRIBUTES_TO_KEEP = [
  'label', 'title', 'alt', 'href', 'name', 'value', 'checked', 'placeholder', 'type', 'role', 'target',
  'aria-label', 'aria-placeholder', 'aria-valuetext', 'aria-roledescription',
  'aria-hidden', 'aria-expanded', 'aria-checked', 'aria-selected', 'aria-disabled', 'aria-pressed', 'aria-required', 'aria-current',
  'testid', 'test-id', 'tid', 'qa', 'qa-id', 'e2e', 'e2e-id', 'automation-id', 'automationid', 'selenium', 'pw', 'vimium-label',
];
const VOID_TAGS = new Set(['area', 'base', 'br', 'col', 'embed', 'hr', 'img', 'input', 'link', 'meta', 'source', 'track', 'wbr']);

// Runs in the page: parses HTML without running it and returns a plain tree.
export function parseHtmlInPage({ html, fragment }) {
  const convert = node => {
    if (node.nodeType === 3) return node.nodeValue;
    if (node.nodeType !== 1) return null;
    const attrs = {};
    for (const attribute of node.attributes) attrs[attribute.name] = attribute.value;
    const source = node.localName === 'template' ? node.content : node;
    return { tag: node.localName, attrs, content: [...source.childNodes].map(convert).filter(item => item !== null) };
  };
  if (fragment) {
    const template = document.createElement('template');
    template.innerHTML = html;
    return [...template.content.childNodes].map(convert).filter(item => item !== null);
  }
  const doc = new DOMParser().parseFromString(html, 'text/html');
  return [convert(doc.documentElement)];
}

const truncate = (str, maxLen) => (str.length <= maxLen ? str : `${str.slice(0, maxLen)}...${str.length - maxLen} more characters`);

function removeTagsAndAttrs(tree, { keepStyles, maxAttrLen, maxContentLen }) {
  const keep = keepStyles ? [...ATTRIBUTES_TO_KEEP, 'style', 'class'] : ATTRIBUTES_TO_KEEP;
  const processNode = node => {
    if (typeof node === 'string') return node.trim().length === 0 ? node : truncate(node, maxContentLen);
    if (node.tag && TAGS_TO_REMOVE.includes(node.tag.toLowerCase())) return null;
    if (node.attrs) {
      const attrs = {};
      for (const [attr, value] of Object.entries(node.attrs)) {
        if (attr.startsWith('data-') || keep.includes(attr)) attrs[attr] = typeof value === 'string' ? truncate(value, maxAttrLen) : value;
      }
      node.attrs = attrs;
    }
    if (Array.isArray(node.content)) node.content = node.content.map(processNode).filter(item => item !== null);
    return node;
  };
  return tree.map(processNode).filter(item => item !== null);
}

// Removes subtrees matching `drop`, depth first.
function pruneTree(tree, drop) {
  const processNode = node => {
    if (typeof node === 'string' || !node.tag) return node;
    if (drop(node)) return null;
    if (Array.isArray(node.content)) node.content = node.content.map(processNode).filter(item => item !== null);
    return node;
  };
  return tree.map(processNode).filter(item => item !== null);
}

// aria-hidden="true" subtrees are hidden from assistive tech and usually decorative
const removeAriaHidden = tree => pruneTree(tree, node => node.attrs?.['aria-hidden'] === 'true');

// Images with empty or missing alt are decorative
const removeEmptyAltImages = tree => pruneTree(tree, node => node.tag.toLowerCase() === 'img' && (node.attrs?.alt === '' || node.attrs?.alt === undefined));

// Subtrees with no text, no form fields, no described images and no
// actionable element with a meaningful attribute
function removeDecorativeSubtrees(tree) {
  const actionableTags = ['button', 'a', 'input', 'select', 'textarea'];
  const meaningfulAttrs = ['aria-label', 'title', 'alt', 'value', 'placeholder', 'href', 'name'];
  const formTags = ['input', 'select', 'textarea'];
  const semanticTags = ['html', 'body', 'main', 'header', 'footer', 'nav', 'section', 'article', 'aside'];
  const hasUsefulContent = node => {
    if (typeof node === 'string') return node.trim().length > 0;
    if (!node.tag) return false;
    const tag = node.tag.toLowerCase();
    if (formTags.includes(tag)) return true;
    if (tag === 'img' && typeof node.attrs?.alt === 'string' && node.attrs.alt.trim().length > 0) return true;
    if (actionableTags.includes(tag) && node.attrs && meaningfulAttrs.some(attr => typeof node.attrs[attr] === 'string' && node.attrs[attr].trim().length > 0)) return true;
    return Array.isArray(node.content) && node.content.some(hasUsefulContent);
  };
  const processNode = node => {
    if (typeof node === 'string' || !node.tag) return node;
    if (Array.isArray(node.content)) node.content = node.content.map(processNode).filter(item => item !== null);
    if (semanticTags.includes(node.tag.toLowerCase())) return node;
    return hasUsefulContent(node) ? node : null;
  };
  return tree.map(processNode).filter(item => item !== null);
}

function removeEmptyElements(tree) {
  const isEmpty = node => {
    if (typeof node === 'string' || !node.tag) return false;
    const hasAttrs = node.attrs && Object.keys(node.attrs).length > 0;
    const hasContent = node.content && node.content.some(c => (typeof c === 'string' ? c.trim().length > 0 : true));
    return !hasAttrs && !hasContent;
  };
  const removeEmpty = content => {
    if (!Array.isArray(content)) return content;
    return content.map(node => {
      if (typeof node !== 'string' && node.content) node.content = removeEmpty(node.content);
      return node;
    }).filter(node => !isEmpty(node));
  };
  let result = removeEmpty(tree);
  let previous = '';
  let current = JSON.stringify(result);
  while (previous !== current) {
    previous = current;
    result = removeEmpty(result);
    current = JSON.stringify(result);
  }
  return result;
}

// <div><div><p>text</p></div></div> becomes <p>text</p> when the wrappers carry nothing
function unwrapNestedWrappers(tree) {
  const isWhitespaceOnly = node => typeof node === 'string' && node.trim().length === 0;
  const unwrapNode = node => {
    if (typeof node === 'string' || !node.tag) return node;
    if (Array.isArray(node.content)) node.content = node.content.map(unwrapNode);
    if ((!node.attrs || Object.keys(node.attrs).length === 0) && Array.isArray(node.content)) {
      const children = node.content.filter(c => !isWhitespaceOnly(c));
      if (children.length === 1 && typeof children[0] !== 'string' && children[0].tag) return children[0];
    }
    return node;
  };
  let result = tree.map(unwrapNode);
  let previous = '';
  let current = JSON.stringify(result);
  while (previous !== current) {
    previous = current;
    result = result.map(unwrapNode);
    current = JSON.stringify(result);
  }
  return result;
}

const escapeText = text => text.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;');
const escapeAttr = text => text.replace(/&/g, '&amp;').replace(/"/g, '&quot;');

function openTag(node) {
  const attrs = Object.entries(node.attrs || {}).map(([name, value]) => (value === '' ? ` ${name}` : ` ${name}="${escapeAttr(String(value))}"`)).join('');
  return `<${node.tag}${attrs}>`;
}

// One element a line, one space per level; an element holding only text
// stays on its line.
export function printTree(tree, depth = 0) {
  const lines = [];
  const indent = ' '.repeat(depth);
  for (const node of tree) {
    if (typeof node === 'string') {
      const text = node.replace(/\s+/g, ' ').trim();
      if (text) lines.push(`${indent}${escapeText(text)}`);
      continue;
    }
    const content = node.content || [];
    if (VOID_TAGS.has(node.tag)) {
      lines.push(`${indent}${openTag(node)}`);
    } else if (content.every(child => typeof child === 'string')) {
      lines.push(`${indent}${openTag(node)}${escapeText(content.join('').replace(/\s+/g, ' ').trim())}</${node.tag}>`);
    } else {
      lines.push(`${indent}${openTag(node)}`, ...printTree(content, depth + 1), `${indent}</${node.tag}>`);
    }
  }
  return lines;
}

export function formatHtmlTree(tree, { keepStyles = false, maxAttrLen = 200, maxContentLen = 500 } = {}) {
  let result = removeTagsAndAttrs(tree, { keepStyles, maxAttrLen, maxContentLen });
  result = removeAriaHidden(result);
  result = removeEmptyAltImages(result);
  result = removeDecorativeSubtrees(result);
  result = removeEmptyElements(result);
  result = unwrapNestedWrappers(result);
  return `${printTree(result).join('\n')}\n`;
}

// A page's main content as Markdown: title, metadata, excerpt, then the
// article's headings, paragraphs, lists, links, quotes, code and tables.
//
// The output format and getPageMarkdown's flow are ported from Playwriter
// (MIT, Copyright (c) 2026 Tommy D. Rossi),
// https://github.com/remorses/playwriter/tree/530eebc55332b8e2ad3b19d25a2e0472aa9d39db
//   playwriter/src/page-markdown.ts (getPageMarkdown)
// Playwriter injects a bundle of Mozilla Readability and returns its plain
// text. Bundling Readability (about 2,800 lines) isn't worth it here, so
// extractMarkdownInPage is our own, smaller extractor: it picks the main
// content (article, main, role=main, else body), leaves out navigation,
// headers, footers, asides, forms, hidden and aria-hidden parts, and writes
// Markdown rather than plain text.

// Runs in the page; must be self-contained.
export function extractMarkdownInPage() {
  const SKIP = new Set(['script', 'style', 'noscript', 'template', 'svg', 'canvas', 'iframe', 'nav', 'header', 'footer', 'aside', 'form', 'button', 'select', 'textarea', 'input', 'dialog']);
  const SKIP_ROLES = new Set(['navigation', 'banner', 'contentinfo', 'complementary', 'search', 'dialog', 'alertdialog', 'menu', 'menubar']);
  const BLOCK = new Set(['p', 'div', 'section', 'article', 'main', 'figure', 'figcaption', 'details', 'summary', 'address', 'dl', 'dt', 'dd', 'center']);
  const meta = (...selectors) => {
    for (const selector of selectors) {
      const value = document.querySelector(selector)?.getAttribute('content');
      if (value && value.trim()) return value.trim();
    }
    return null;
  };
  const textLength = element => (element.innerText || '').trim().length;
  const pickRoot = () => {
    const articles = [...document.querySelectorAll('article')].filter(el => textLength(el) > 200);
    if (articles.length) return articles.sort((a, b) => textLength(b) - textLength(a))[0];
    return document.querySelector('main, [role="main"]') || document.body || document.documentElement;
  };
  const hidden = element => {
    if (element.hidden || element.getAttribute('aria-hidden') === 'true') return true;
    if (typeof element.checkVisibility === 'function' && element.checkVisibility()) return false;
    const style = getComputedStyle(element);
    if (style.display === 'contents') return false;
    return typeof element.checkVisibility === 'function' || style.display === 'none' || style.visibility === 'hidden';
  };
  const inline = text => text.replace(/\s+/g, ' ');
  const blocks = [];
  let current = '';
  const flush = () => {
    const text = current.replace(/[ \t]+/g, ' ').trim();
    if (text) blocks.push(text);
    current = '';
  };
  const inlineText = (node, exclude) => {
    let out = '';
    for (const child of node.childNodes) {
      if (child.nodeType === 3) out += inline(child.nodeValue);
      else if (child.nodeType === 1 && !exclude?.has(child) && !SKIP.has(child.localName) && !hidden(child)) {
        if (child.localName === 'br') out += ' ';
        else if (child.localName === 'a') out += link(child);
        else if (child.localName === 'code') out += `\`${child.textContent}\``;
        else if (child.localName === 'img') out += child.alt ? `![${child.alt}]` : '';
        else if (['strong', 'b'].includes(child.localName)) out += `**${inlineText(child).trim()}**`;
        else if (['em', 'i'].includes(child.localName)) out += `_${inlineText(child).trim()}_`;
        else out += inlineText(child);
      }
    }
    return out;
  };
  const link = anchor => {
    const text = inlineText(anchor).trim();
    const href = anchor.href;
    if (!text) return '';
    return href && /^https?:/i.test(href) ? `[${text}](${href})` : text;
  };
  const walk = (node, listDepth = 0) => {
    for (const child of node.childNodes) {
      if (child.nodeType === 3) {
        current += inline(child.nodeValue);
        continue;
      }
      if (child.nodeType !== 1) continue;
      const tag = child.localName;
      if (SKIP.has(tag) || SKIP_ROLES.has(child.getAttribute('role')) || hidden(child)) continue;
      if (/^h[1-6]$/.test(tag)) {
        flush();
        blocks.push(`${'#'.repeat(Number(tag[1]))} ${inlineText(child).trim()}`);
      } else if (tag === 'ul' || tag === 'ol') {
        flush();
        const items = [];
        let index = 1;
        for (const item of child.children) {
          if (item.localName !== 'li' || hidden(item)) continue;
          const marker = tag === 'ol' ? `${index++}.` : '-';
          const nested = [...item.children].filter(el => el.localName === 'ul' || el.localName === 'ol');
          items.push(`${'  '.repeat(listDepth)}${marker} ${inlineText(item, new Set(nested)).replace(/\s+/g, ' ').trim()}`);
          for (const list of nested) {
            const saved = blocks.length;
            walk({ childNodes: [list] }, listDepth + 1);
            items.push(...blocks.splice(saved));
          }
        }
        if (items.length) blocks.push(items.join('\n'));
      } else if (tag === 'pre') {
        flush();
        blocks.push(`\`\`\`\n${child.textContent.replace(/\n$/, '')}\n\`\`\``);
      } else if (tag === 'blockquote') {
        flush();
        const saved = blocks.length;
        walk(child, listDepth);
        flush();
        const quoted = blocks.splice(saved).join('\n\n');
        if (quoted) blocks.push(quoted.split('\n').map(line => `> ${line}`).join('\n'));
      } else if (tag === 'table') {
        flush();
        // Hidden rows are left out, and a hidden cell keeps its column, empty.
        const rows = [...child.querySelectorAll('tr')].filter(row => !hidden(row) && !(row.parentElement && row.parentElement !== child && hidden(row.parentElement))).map(row => [...row.children].map(cell => hidden(cell) ? '' : inlineText(cell).replace(/\s+/g, ' ').replace(/\|/g, '\\|').trim()));
        if (rows.length) {
          const width = Math.max(...rows.map(row => row.length));
          const line = row => `| ${[...row, ...Array(width - row.length).fill('')].join(' | ')} |`;
          blocks.push([line(rows[0]), `|${' --- |'.repeat(width)}`, ...rows.slice(1).map(line)].join('\n'));
        }
      } else if (tag === 'hr') {
        flush();
        blocks.push('---');
      } else if (tag === 'br') {
        current += '\n';
      } else if (tag === 'a') {
        current += link(child);
      } else if (tag === 'img') {
        if (child.alt) current += `![${child.alt}]`;
      } else if (BLOCK.has(tag) || tag === 'li') {
        flush();
        walk(child, listDepth);
        flush();
      } else {
        current += inlineText({ childNodes: [child] });
      }
    }
  };
  walk(pickRoot());
  flush();
  const content = blocks.join('\n\n');
  return {
    content,
    title: meta('meta[property="og:title"]') || document.title || null,
    author: meta('meta[name="author"]', 'meta[property="article:author"]'),
    excerpt: meta('meta[name="description"]', 'meta[property="og:description"]'),
    siteName: meta('meta[property="og:site_name"]'),
    lang: document.documentElement?.lang || null,
    publishedTime: meta('meta[property="article:published_time"]', 'meta[name="date"]'),
  };
}

// Title, metadata line, excerpt and content, as Playwriter lays them out.
export function formatMarkdown(result) {
  const lines = [];
  let content = result.content;
  // The article's own first heading often repeats the title
  if (result.title && content.startsWith(`# ${result.title}\n`)) content = content.slice(result.title.length + 2).trimStart();
  if (result.title) lines.push(`# ${result.title}`, '');
  const metadata = [];
  if (result.author) metadata.push(`Author: ${result.author}`);
  if (result.siteName) metadata.push(`Site: ${result.siteName}`);
  if (result.publishedTime) metadata.push(`Published: ${result.publishedTime}`);
  if (metadata.length) lines.push(metadata.join(' | '), '');
  if (result.excerpt && !content.includes(result.excerpt.slice(0, 80))) lines.push(`> ${result.excerpt}`, '');
  lines.push(content);
  const markdown = lines.join('\n').trim();
  return markdown.toWellFormed?.() ?? markdown;
}

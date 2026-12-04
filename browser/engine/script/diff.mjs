// Line diffs for "what changed since the last call", and line search with
// context, for snapshots, clean HTML and page text.
//
// createSmartDiff and searchLines are ported from Playwriter (MIT,
// Copyright (c) 2026 Tommy D. Rossi),
// https://github.com/remorses/playwriter/tree/530eebc55332b8e2ad3b19d25a2e0472aa9d39db
//   playwriter/src/diff-utils.ts (createSmartDiff)
//   playwriter/src/executor.ts (searchSnapshot)
//   playwriter/src/clean-html.ts, playwriter/src/page-markdown.ts (search)
// Playwriter uses the `diff` package's structuredPatch; diffLines below is
// our own Myers diff, so no dependency is needed.
import { isRegExp } from './cdp.mjs';

// Myers' O(ND) diff over lines. Returns [{ type: ' ' | '-' | '+', line }].
// Past `maxEdits` edits it gives up and returns null: the caller then shows
// the whole new text, which a diff that large wouldn't beat.
export function diffLines(oldLines, newLines, maxEdits = 4000) {
  let start = 0;
  while (start < oldLines.length && start < newLines.length && oldLines[start] === newLines[start]) start++;
  let oldEnd = oldLines.length;
  let newEnd = newLines.length;
  while (oldEnd > start && newEnd > start && oldLines[oldEnd - 1] === newLines[newEnd - 1]) {
    oldEnd--;
    newEnd--;
  }
  const a = oldLines.slice(start, oldEnd);
  const b = newLines.slice(start, newEnd);
  const n = a.length;
  const m = b.length;
  const max = n + m;
  const offset = max + 1;
  const v = new Int32Array(2 * max + 3);
  const trace = [];
  let found = n === 0 && m === 0;
  for (let d = 0; d <= max && !found; d++) {
    if (d > maxEdits) return null;
    trace.push(v.slice());
    for (let k = -d; k <= d; k += 2) {
      let x = k === -d || (k !== d && v[offset + k - 1] < v[offset + k + 1]) ? v[offset + k + 1] : v[offset + k - 1] + 1;
      let y = x - k;
      while (x < n && y < m && a[x] === b[y]) {
        x++;
        y++;
      }
      v[offset + k] = x;
      if (x >= n && y >= m) {
        found = true;
        break;
      }
    }
  }
  if (!found && (n || m)) return null;
  // Walk the trace back from (n, m) to collect the edit script.
  const middle = [];
  let x = n;
  let y = m;
  for (let d = trace.length - 1; d >= 0 && (x > 0 || y > 0); d--) {
    const saved = trace[d];
    const k = x - y;
    const prevK = k === -d || (k !== d && saved[offset + k - 1] < saved[offset + k + 1]) ? k + 1 : k - 1;
    const prevX = saved[offset + prevK];
    const prevY = prevX - prevK;
    while (x > prevX && y > prevY) {
      middle.push({ type: ' ', line: a[--x] });
      y--;
    }
    if (d > 0) {
      if (x === prevX) middle.push({ type: '+', line: b[--y] });
      else middle.push({ type: '-', line: a[--x] });
    }
  }
  while (x > 0 && y > 0) {
    middle.push({ type: ' ', line: a[--x] });
    y--;
  }
  middle.reverse();
  return [
    ...oldLines.slice(0, start).map(line => ({ type: ' ', line })),
    ...middle,
    ...oldLines.slice(oldEnd).map(line => ({ type: ' ', line })),
  ];
}

// Unified diff hunks with `context` lines around each change.
export function unifiedHunks(ops, context = 3) {
  const changed = [];
  ops.forEach((op, index) => {
    if (op.type !== ' ') changed.push(index);
  });
  if (!changed.length) return [];
  const ranges = [];
  for (const index of changed) {
    const from = Math.max(0, index - context);
    const to = Math.min(ops.length - 1, index + context);
    const last = ranges.at(-1);
    if (last && from <= last.to + 1) last.to = Math.max(last.to, to);
    else ranges.push({ from, to });
  }
  // Line numbers before each op, 1-based.
  const oldAt = [];
  const newAt = [];
  let oldLine = 1;
  let newLine = 1;
  for (const op of ops) {
    oldAt.push(oldLine);
    newAt.push(newLine);
    if (op.type !== '+') oldLine++;
    if (op.type !== '-') newLine++;
  }
  return ranges.map(({ from, to }) => {
    const slice = ops.slice(from, to + 1);
    const oldLines = slice.filter(op => op.type !== '+').length;
    const newLines = slice.filter(op => op.type !== '-').length;
    return {
      oldStart: oldLines ? oldAt[from] : oldAt[from] - 1,
      oldLines,
      newStart: newLines ? newAt[from] : newAt[from] - 1,
      newLines,
      lines: slice.map(op => `${op.type}${op.line}`),
    };
  });
}

// The whole new text when most of it changed or the diff isn't shorter,
// else a unified diff.
export function createSmartDiff({ oldContent, newContent, threshold = 0.5, label = 'content' }) {
  const oldLines = oldContent.split('\n');
  const newLines = newContent.split('\n');
  const ops = diffLines(oldLines, newLines);
  if (!ops) return { type: 'full', content: newContent };
  let added = 0;
  let removed = 0;
  for (const op of ops) {
    if (op.type === '+') added++;
    else if (op.type === '-') removed++;
  }
  if (!added && !removed) return { type: 'no-change', content: newContent };
  const maxLines = Math.max(oldLines.length, newLines.length, 1);
  const changeRatio = Math.min(Math.max(added, removed) / maxLines, 1);
  const out = [`--- ${label} (previous)`, `+++ ${label} (current)`];
  for (const hunk of unifiedHunks(ops)) {
    out.push(`@@ -${hunk.oldStart},${hunk.oldLines} +${hunk.newStart},${hunk.newLines} @@`, ...hunk.lines);
  }
  const diff = out.join('\n');
  if (changeRatio >= threshold || diff.length >= newContent.length) return { type: 'full', content: newContent };
  return { type: 'diff', content: diff };
}

const SEARCH_MAX_MATCHES = 10;
const SEARCH_CONTEXT_LINES = 5;

// Matching lines with five lines of context, at most ten matches, sections
// split by `---`. Strings match case-insensitively. With `header`, the first
// line says how many matched.
export function searchLines(text, search, { header = false } = {}) {
  const lines = text.split('\n');
  const needle = typeof search === 'string' ? search.toLowerCase() : '';
  const isMatch = line => {
    if (typeof search === 'string') return line.toLowerCase().includes(needle);
    if (!isRegExp(search)) return false;
    // A /g or /y regex keeps lastIndex between test() calls and skips matches.
    search.lastIndex = 0;
    return search.test(line);
  };
  const matches = lines.flatMap((line, index) => (isMatch(line) ? [index] : []));
  if (!matches.length) return 'No matches found';
  const shown = matches.slice(0, SEARCH_MAX_MATCHES);
  const included = new Set();
  for (const index of shown) {
    for (let i = Math.max(0, index - SEARCH_CONTEXT_LINES); i <= Math.min(lines.length - 1, index + SEARCH_CONTEXT_LINES); i++) included.add(i);
  }
  const result = [];
  if (header) {
    const total = matches.length;
    result.push(total > shown.length
      ? `${total} matches (showing ${shown.length}). Use a more specific search to see the rest.`
      : `${total} ${total === 1 ? 'match' : 'matches'}`);
  }
  const sorted = [...included].sort((x, y) => x - y);
  sorted.forEach((index, i) => {
    if (i > 0 && sorted[i - 1] !== index - 1) result.push('---');
    result.push(lines[index]);
  });
  return result.join('\n');
}

// Shared by snapshot, getCleanHTML and getPageMarkdown: remembers the last
// text per key, then returns a diff, "no changes", a search, or the text.
export function presentText({ memory, key, text, search, showDiffSinceLastCall = !search, label, noChange, searchHeader = false }) {
  const previous = memory.get(key);
  memory.set(key, text);
  if (showDiffSinceLastCall && previous !== undefined) {
    const diff = createSmartDiff({ oldContent: previous, newContent: text, label });
    if (diff.type === 'no-change') return noChange;
    if (diff.type === 'diff' || !search) return diff.content;
  }
  if (search) return searchLines(text, search, { header: searchHeader });
  return text;
}

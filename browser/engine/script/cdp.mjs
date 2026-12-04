// Small DevTools helpers shared by the script helpers: a session per call,
// evaluation in an isolated world the page's own scripts can't see, and a
// temporary marker that finds a locator's element in DOM domain results.
//
// Ported in part from Playwriter (MIT, Copyright (c) 2026 Tommy D. Rossi),
// https://github.com/remorses/playwriter/tree/530eebc55332b8e2ad3b19d25a2e0472aa9d39db
//   playwriter/src/cdp-session.ts (evaluateInPlaywriterWorld)
//   playwriter/src/playwright-import.ts (evaluateIsolated)
import { randomUUID } from 'node:crypto';

const WORLD_NAME = '__cww_script_helpers__';
export const MARK_ATTRIBUTE = 'data-cww-script-mark';

export function pageOf(target) {
  if (!target) return null;
  if (typeof target.mainFrame === 'function') return target;
  if (typeof target.page === 'function') return target.page();
  return null;
}

// A DevTools session for one helper call, always detached afterwards.
export async function withCDP(context, page, fn) {
  if (page.isClosed()) throw new Error('The page is closed');
  const session = await context.newCDPSession(page);
  try {
    return await fn(session);
  } finally {
    await session.detach().catch(() => {});
  }
}

// Runs `fn(arg)` in an isolated world of the page's main frame: it sees the
// DOM but not the page's globals, and the page can't see the call. Falls
// back to page.evaluate, which Playwright runs in the main world, when the
// session refuses an isolated world.
export async function evaluateIsolated({ context, page, fn, arg, cdp }) {
  const run = async session => {
    const { frameTree } = await session.send('Page.getFrameTree');
    const { executionContextId } = await session.send('Page.createIsolatedWorld', {
      frameId: frameTree.frame.id,
      worldName: WORLD_NAME,
    });
    const { result, exceptionDetails } = await session.send('Runtime.callFunctionOn', {
      functionDeclaration: typeof fn === 'string' ? fn : fn.toString(),
      executionContextId,
      arguments: [{ value: arg ?? null }],
      returnByValue: true,
      awaitPromise: true,
      silent: true,
    });
    if (exceptionDetails) {
      const error = new Error(exceptionDetails.exception?.description?.split('\n')[0] || exceptionDetails.text);
      error.fromPage = true;
      throw error;
    }
    return result.value;
  };
  try {
    return cdp ? await run(cdp) : await withCDP(context, page, run);
  } catch (error) {
    if (error.fromPage) throw error;
    return await page.evaluate(fn, arg ?? null);
  }
}

// Marks the element a locator or element handle points at with a unique
// attribute, so DOM.getFlattenedDocument can find its node. Call clear()
// in a finally block.
export async function markElement(target) {
  const value = randomUUID();
  await target.evaluate((element, [name, mark]) => element.setAttribute(name, mark), [MARK_ATTRIBUTE, value]);
  return {
    value,
    clear: () => target.evaluate((element, name) => element.removeAttribute(name), MARK_ATTRIBUTE).catch(() => {}),
  };
}

// The DOM node carrying `value` in MARK_ATTRIBUTE, from a flattened document
// that pierces shadow roots.
export function findMarkedNode(nodes, value) {
  for (const node of nodes) {
    const attributes = node.attributes || [];
    for (let i = 0; i < attributes.length; i += 2) {
      if (attributes[i] === MARK_ATTRIBUTE && attributes[i + 1] === value) return node;
    }
  }
  return null;
}

export function isRegExp(value) {
  return typeof value === 'object' && value !== null && typeof value.test === 'function' && typeof value.exec === 'function';
}

export function sleep(ms) {
  return new Promise(resolve => setTimeout(resolve, ms));
}

// browser_script's runner (docs/browser-scripts.md): runs one script the
// person approved, written by the model as real Playwright code, against
// the Chat with Work tab group. The daemon starts it under Node's
// permission model (no files but its own, no network, no processes, no
// workers, no addons) and relays its CDP, through the extension's filter,
// over stdin and stdout; nothing else leaves.
//
// The script runs in a `vm` context, which keeps its globals apart but is
// not a boundary: any object handed in (page, context) leads back to this
// process (`page.constructor.constructor('return process')()`). What holds
// is the permission model, the extension's filter, and the calls taken
// away below, which the permission model doesn't cover.
//
// Shaped after Playwriter's `execute` tool (playwriter/src/executor.ts and
// mcp.ts, MIT, Copyright (c) 2026 Tommy D. Rossi,
// https://github.com/remorses/playwriter at 530eebc): the script is the body
// of an async function with `page`, `context`, `state` and helpers in scope;
// its console output and return value come back, bounded the same way.
import { createRequire } from 'node:module';
import { dirname, join } from 'node:path';
import vm from 'node:vm';
import { inspect } from 'node:util';
import { createHelpers } from './script/helpers.mjs';

const require = createRequire(import.meta.url);
const root = dirname(require.resolve('@xmorse/playwright-core/package.json'));
const server = require(join(root, 'lib/server/index.js'));
const { CRBrowser } = require(join(root, 'lib/server/chromium/crBrowser.js'));
const { Connection } = require(join(root, 'lib/client/connection.js'));
const { nodePlatform } = require(join(root, 'lib/server/utils/nodePlatform.js'));

// Node's permission model doesn't cover signals or other processes'
// priorities: a script that reaches `process` can't use them either.
const refusedCall = () => { throw Error('not available to scripts'); };
for (const name of ['kill', '_kill', '_debugProcess', '_debugEnd']) delete process[name];
const os = require('node:os');
os.setPriority = refusedCall;

const MAX_FRAME = 8 * 1024 * 1024;
const MAX_TOTAL = 256 * 1024 * 1024;
// Playwriter's MAX_EXECUTE_OUTPUT_LENGTH and per-line console bound. The
// value and the console together come back at most MAX_RESULT characters:
// the value up to MAX_OUTPUT, the console what's left (at least
// MIN_CONSOLE). The daemon checks the same and charges them to the chat's
// reading allowance.
const MAX_OUTPUT = 10_000;
const MAX_RESULT = 12_000;
const MIN_CONSOLE = 2_000;
const MAX_LINES = 200;
const MAX_IMAGES = 6;
const MAX_STATE = 256 * 1024;

let received = 0, written = 0, next = 0, started = false, finished = false, buffer = Buffer.alloc(0);
const pending = new Map();
let receiveEvent;
const queue = [];
let ended; // { code, message, purchase? } from the extension

function send(value) {
  if (finished) return;
  const line = JSON.stringify(value) + '\n';
  const size = Buffer.byteLength(line);
  written += size;
  if (size > MAX_FRAME || written > MAX_TOTAL) { if (value.type !== 'error') fail('too_large'); return; }
  process.stdout.write(line);
}

function fail(code = 'page_error', message) {
  if (finished) return;
  send({ type: 'error', error: { code, message: message ?? 'The script could not run.' } });
  finished = true;
  for (const wait of pending.values()) wait.reject(Error('operation_cancelled'));
  pending.clear();
  process.stdin.destroy();
  setTimeout(() => process.exit(0), 100).unref();
}

const wire = {
  command(command) {
    if (finished) return Promise.reject(Error('operation_cancelled'));
    const id = ++next;
    return new Promise((resolve, reject) => { pending.set(id, { resolve, reject }); send({ type: 'command', id, command }); });
  },
};

// The relay transport Playwright's CRConnection speaks, in place of the
// WebSocket connectOverCDP opens.
function relayTransport() {
  let closed = false;
  const transport = {
    send(command) {
      if (closed) return;
      wire.command(command).then((reply) => {
        if (closed) return;
        if (reply.error) {
          if (['needs_approval', 'site_not_allowed', 'browser_stopped', 'sensitive_field'].includes(reply.error.code) && !ended) ended = { code: reply.error.code, message: reply.error.message };
          transport.onmessage?.({ id: command.id, sessionId: command.sessionId, error: { code: -32000, message: `${reply.error.code}: ${reply.error.message ?? ''}`.slice(0, 500) } });
        } else transport.onmessage?.({ id: command.id, sessionId: command.sessionId, result: reply.result ?? {} });
      }).catch(() => {
        if (!closed) transport.onmessage?.({ id: command.id, sessionId: command.sessionId, error: { code: -32000, message: 'browser_unavailable' } });
      });
    },
    close() { if (!closed) { closed = true; transport.onclose?.(); } },
  };
  receiveEvent = (message) => {
    if (message.method === 'Cww.scriptEnded') { if (!ended) ended = { code: message.params?.code ?? 'browser_stopped', message: message.params?.message }; abort?.(); return; }
    if (!closed) transport.onmessage?.(message);
  };
  for (const event of queue.splice(0)) receiveEvent(event);
  return transport;
}
let abort;

// An in-process Playwright client whose connectOverCDP uses the relay,
// like lib/inProcessFactory.js without launchers or a WebSocket.
async function connect() {
  const playwright = server.createPlaywright({ sdkLanguage: 'javascript' });
  const transport = relayTransport();
  playwright.chromium._connectOverCDPInternal = async (progress) => {
    const options = {
      name: 'chromium', isChromium: true, persistent: { noDefaultViewport: true },
      browserProcess: { close: async () => transport.close(), kill: async () => transport.close() },
      protocolLogger: () => {}, browserLogsCollector: { log() {}, recentLogs: () => [] },
      // Never written: downloads, traces and videos aren't offered.
      artifactsDir: '/nonexistent', downloadsPath: '/nonexistent', tracesDir: '/nonexistent', originalLaunchOptions: {},
    };
    return await progress.race(CRBrowser.connect(playwright, transport, options));
  };
  const client = new Connection(nodePlatform);
  client.useRawBuffers();
  const dispatcher = new server.DispatcherConnection(true);
  // Synchronous while the root objects are made, as inProcessFactory does.
  dispatcher.onmessage = (message) => client.dispatch(message);
  client.onmessage = (message, signal) => dispatcher.dispatch(message, signal);
  const rootScope = new server.RootDispatcher(dispatcher);
  new server.PlaywrightDispatcher(rootScope, playwright);
  const api = client.getObjectWithKnownName('Playwright');
  dispatcher.onmessage = (message) => setImmediate(() => client.dispatch(message));
  client.onmessage = (message, signal) => setImmediate(() => dispatcher.dispatch(message, signal));
  return await api.chromium.connectOverCDP('cww://relay');
}

// Playwriter's boundExecuteOutput: the head and tail of anything too long.
function bound(text, limit = MAX_OUTPUT) {
  if (text.length <= limit) return text;
  const half = Math.floor((limit - 60) / 2);
  return `${text.slice(0, half)}\n[... ${text.length - 2 * half} characters left out ...]\n${text.slice(-half)}`;
}

function format(args) {
  return args.map((arg) => typeof arg === 'string' ? arg : inspect(arg, { depth: 3, breakLength: 120, maxArrayLength: 50, maxStringLength: 2_000 })).join(' ');
}

function plain(value) {
  if (value === undefined) return undefined;
  try {
    const text = JSON.stringify(value);
    if (text === undefined) return fitted(inspect(value, { depth: 2 }));
    return text.length > MAX_OUTPUT ? fitted(text) : JSON.parse(text);
  } catch { return fitted(inspect(value, { depth: 2 })); }
}

// A string cut so that, as the JSON the answer carries it in, it stays
// within MAX_OUTPUT: quotes and backslashes count twice there.
function fitted(text) {
  let limit = MAX_OUTPUT;
  let out = bound(text, limit);
  for (let size = JSON.stringify(out).length; size > MAX_OUTPUT && limit > 100; size = JSON.stringify(out).length) {
    limit = Math.max(100, Math.floor(limit * MAX_OUTPUT / size) - 2);
    out = bound(text, limit);
  }
  return out;
}

async function run(call) {
  const { script, state: saved, timeout_ms: timeout } = call;
  if (typeof script !== 'string' || script.length > 20_000 || !Number.isSafeInteger(timeout) || timeout < 1_000 || timeout > 120_000) return fail('invalid_argument', 'The script is invalid.');
  const lines = [];
  const images = [];
  const log = (level) => (...args) => { if (lines.length < MAX_LINES) lines.push(bound(`${level === 'log' ? '' : `[${level}] `}${format(args)}`, 2_000)); };
  const scriptConsole = { log: log('log'), info: log('info'), warn: log('warn'), error: log('error'), debug: log('debug') };
  let browser;
  const clock = new AbortController();
  abort = () => clock.abort();
  let outcome = 'returned', value, error;
  try {
    browser = await connect();
    const context = browser.contexts()[0];
    const pages = context.pages();
    // The tab the call names is announced first (script.ts).
    const page = pages[0];
    if (!page) throw Error('the tab is gone');
    const state = saved && typeof saved === 'object' ? saved : {};
    // Playwriter's helpers (script/helpers.mjs); dispose stays out of reach.
    const { dispose, ...helpers } = createHelpers({ context, images, logs: lines });
    void dispose;
    const sandbox = vm.createContext({
      page, context, state, console: scriptConsole, ...helpers,
      screenshot: async (options = {}) => {
        if (images.length >= MAX_IMAGES) throw Error(`at most ${MAX_IMAGES} screenshots a script`);
        const target = options.page ?? page;
        const data = await (options.locator ?? target).screenshot({ type: 'jpeg', quality: options.quality ?? 70, scale: 'css', ...(options.fullPage ? { fullPage: true } : {}) });
        images.push({ mime_type: 'image/jpeg', data: Buffer.from(data).toString('base64') });
        return `screenshot ${images.length} attached`;
      },
      setTimeout, clearTimeout, setInterval, clearInterval, URL, URLSearchParams, TextEncoder, TextDecoder, structuredClone, AbortController, AbortSignal,
      signal: clock.signal,
    }, { codeGeneration: { strings: false, wasm: false } });
    const body = `(async () => {\n${script}\n})()`;
    const timer = setTimeout(() => { outcome = 'timed_out'; clock.abort(); }, timeout);
    try {
      const promise = vm.runInContext(body, sandbox, { timeout: Math.min(timeout, 10_000), filename: 'script.js' });
      value = await Promise.race([promise, new Promise((_, reject) => clock.signal.addEventListener('abort', () => reject(Error('stopped')), { once: true }))]);
    } finally { clearTimeout(timer); }
    let kept = JSON.stringify(state ?? {});
    if (kept.length > MAX_STATE) { kept = undefined; lines.push('[warn] state is over 256 KB, so it was not kept'); }
    send({ type: 'result', result: finish(outcome, value, undefined, lines, images, kept) });
  } catch (thrown) {
    if (outcome !== 'timed_out') outcome = ended ? (ended.code === 'needs_approval' ? 'needs_approval' : 'stopped') : 'threw';
    error = outcome === 'threw' ? bound(String(thrown?.stack ?? thrown?.message ?? thrown).replace(/\n\s+at (?!script\.js).*$/gm, ''), 4_000) : undefined;
    send({ type: 'result', result: finish(outcome, undefined, error, lines, images, undefined) });
  } finally {
    finished = true;
    process.stdin.destroy();
    setTimeout(() => process.exit(0), 100).unref();
  }
}

// Console lines up to `budget` characters in all, the last one cut, and a
// line saying how many were left out.
function boundLines(lines, budget) {
  if (lines.reduce((sum, line) => sum + line.length, 0) <= budget) return [...lines];
  // Room for the line saying how many were left out, inside the budget.
  budget -= 60;
  const kept = [];
  let used = 0;
  for (const line of lines) {
    if (used + line.length > budget) {
      const room = budget - used;
      if (room > 40) kept.push(line.slice(0, room - 20) + ' [... cut ...]');
      kept.push(`[... ${lines.length - kept.length} more console lines left out ...]`);
      break;
    }
    kept.push(line);
    used += line.length;
  }
  return kept;
}

function finish(outcome, value, error, lines, images, kept) {
  const shown = value !== undefined ? plain(value) : undefined;
  const valueLength = shown === undefined ? 0 : JSON.stringify(shown).length;
  const consoleLines = boundLines(lines, Math.max(MIN_CONSOLE, MAX_RESULT - valueLength));
  return {
    ended: ended?.code === 'needs_approval' ? 'needs_approval' : ended?.code === 'site_not_allowed' ? 'stopped' : outcome,
    ...(shown !== undefined ? { value: shown } : {}),
    ...(error ? { error } : {}),
    ...(ended?.message && outcome !== 'returned' ? { reason: ended.message } : {}),
    ...(consoleLines.length ? { console: consoleLines } : {}),
    images: images.slice(0, MAX_IMAGES).map((image) => ({ mime_type: image.mime_type ?? image.mimeType ?? 'image/jpeg', data: image.data })),
    ...(kept !== undefined ? { state: kept } : {}),
  };
}

// Replies and events reach Playwright in the order they came, each in a
// task of its own, as its own pipe transport delivers them: a reply handed
// over in a microtask while the next event went at once let the event
// overtake it, and Playwright dropped a page's first execution context
// that arrived before the frame tree it belongs to.
const inbound = [];
let draining = false;
function inOrder(deliver) {
  inbound.push(deliver);
  if (!draining) { draining = true; setImmediate(drain); }
}
function drain() {
  const deliver = inbound.shift();
  if (deliver && !finished) deliver();
  if (inbound.length) setImmediate(drain);
  else draining = false;
}

function message(value) {
  if (!value || typeof value !== 'object') return fail('invalid_argument');
  if (value.type === 'cancel') { ended ??= { code: 'browser_stopped' }; abort?.(); return; }
  if (value.type === 'reply') {
    const wait = pending.get(value.id); if (!wait) return fail('invalid_argument');
    pending.delete(value.id); inOrder(() => wait.resolve(value)); return;
  }
  if (value.type === 'event') {
    if (inbound.length >= 65_536) return fail('too_large');
    inOrder(() => {
      if (receiveEvent) receiveEvent(value.message);
      else if (queue.length < 1024) queue.push(value.message);
    });
    return;
  }
  if (value.type !== 'call' || started) return fail('invalid_argument');
  started = true;
  void run(value.operation ?? {});
}

process.stdin.on('data', (chunk) => {
  received += chunk.length;
  if (received > MAX_TOTAL || buffer.length + chunk.length > MAX_FRAME) return fail('too_large');
  buffer = Buffer.concat([buffer, chunk]);
  let newline;
  while (!finished && (newline = buffer.indexOf(10)) >= 0) {
    const line = buffer.subarray(0, newline); buffer = buffer.subarray(newline + 1);
    try { message(JSON.parse(line.toString('utf8'))); } catch { fail('invalid_argument'); }
  }
});
process.stdin.on('end', () => { if (!finished) fail('browser_unavailable'); });
process.stdout.on('error', () => { finished = true; process.exit(0); });
// Playwright's own late rejections (a session closed under a pending
// command) don't end the script; its awaited calls report their errors.
process.on('unhandledRejection', () => {});
send({ type: 'ready', protocol: 1, runner: 'script' });

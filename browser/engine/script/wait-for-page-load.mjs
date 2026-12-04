// Waits until the document is complete and no request that matters is
// still loading, ignoring analytics, ads, chat widgets, fonts and requests
// stuck for over ten seconds.
//
// Ported from Playwriter (MIT, Copyright (c) 2026 Tommy D. Rossi),
// https://github.com/remorses/playwriter/tree/530eebc55332b8e2ad3b19d25a2e0472aa9d39db
//   playwriter/src/wait-for-page-load.ts (waitForPageLoad)
// Changes: plain JavaScript; the check runs in our isolated world. The
// browser lists a resource timing entry only once its request is done, so
// requests still loading also come from the helpers' own request listeners
// (`inflight`), filtered the same way.
import { evaluateIsolated, sleep } from './cdp.mjs';

const FILTERED_DOMAINS = [
  'doubleclick', 'googlesyndication', 'googleadservices', 'google-analytics', 'googletagmanager', 'facebook.net',
  'fbcdn.net', 'twitter.com', 'linkedin.com', 'hotjar', 'mixpanel', 'segment.io', 'segment.com', 'newrelic',
  'datadoghq', 'sentry.io', 'fullstory', 'amplitude', 'intercom', 'crisp.chat', 'zdassets.com', 'zendesk', 'tawk.to',
  'hubspot', 'marketo', 'pardot', 'optimizely', 'crazyegg', 'mouseflow', 'clarity.ms', 'bing.com/bat', 'ads.',
  'analytics.', 'tracking.', 'pixel.',
];
const FILTERED_EXTENSIONS = ['.gif', '.ico', '.cur', '.woff', '.woff2', '.ttf', '.otf', '.eot'];

// Runs in the page: the document's state and the requests it lists as
// still loading, filtered here (`stillLoading`).
function checkPageReady() {
  const readyState = document.readyState;
  if (readyState !== 'complete') return { ready: false, readyState, pending: [] };
  const now = performance.now();
  const pending = performance.getEntriesByType('resource')
    .filter(r => !(r.responseEnd > 0))
    .map(r => ({ url: r.name, elapsed: now - r.startTime }));
  return { ready: true, readyState, pending };
}

const STUCK_THRESHOLD = 10000;
const SLOW_RESOURCE_THRESHOLD = 3000;

// Whether `url` goes to one of the filtered services: matched on its host
// (`ads.` as the start of a host or one of its labels, `bing.com/bat` as a
// host and the start of its path), never anywhere in the address, so a
// site's own /api/uploads.json still counts.
function filteredService(url) {
  const host = url.hostname.toLowerCase();
  const path = url.pathname.toLowerCase();
  return FILTERED_DOMAINS.some(entry => {
    const slash = entry.indexOf('/');
    if (slash >= 0) {
      const domain = entry.slice(0, slash);
      return (host === domain || host.endsWith(`.${domain}`)) && path.startsWith(entry.slice(slash));
    }
    if (entry.endsWith('.')) return host.startsWith(entry) || host.includes(`.${entry}`);
    return host === entry || host.endsWith(`.${entry}`) || host.includes(entry);
  });
}

function stillLoading(requests) {
  return requests.filter(({ url: address, elapsed }) => {
    if (address.toLowerCase().startsWith('data:')) return false;
    if (elapsed > STUCK_THRESHOLD) return false;
    let url;
    try { url = new URL(address); } catch { return true; }
    if (filteredService(url)) return false;
    return !(elapsed > SLOW_RESOURCE_THRESHOLD && FILTERED_EXTENSIONS.some(ext => url.pathname.toLowerCase().endsWith(ext)));
  }).map(({ url }) => url);
}

export async function waitForPageLoad({ context, page, inflight = () => [], timeout = 30000, pollInterval = 100, minWait = 500 }) {
  const startTime = Date.now();
  const check = async () => {
    const result = await evaluateIsolated({ context, page, fn: checkPageReady });
    if (!result.ready) return { ready: false, readyState: result.readyState, pendingRequests: [`document.readyState: ${result.readyState}`] };
    const pendingRequests = [...new Set([...stillLoading(result.pending), ...stillLoading(inflight())])];
    return { ready: pendingRequests.length === 0, readyState: result.readyState, pendingRequests };
  };
  let lastReadyState = '';
  let lastPendingRequests = [];
  // Fast path: already ready
  try {
    const first = await check();
    if (first.ready) return { success: true, readyState: first.readyState, pendingRequests: [], waitTimeMs: Date.now() - startTime, timedOut: false };
    lastReadyState = first.readyState;
    lastPendingRequests = first.pendingRequests;
  } catch {
    // A navigation can destroy the context; keep polling
  }
  // Let scripts settle and late requests start
  await sleep(Math.min(minWait, timeout));
  while (Date.now() - startTime < timeout) {
    try {
      const { ready, readyState, pendingRequests } = await check();
      lastReadyState = readyState;
      lastPendingRequests = pendingRequests;
      if (ready) return { success: true, readyState, pendingRequests: [], waitTimeMs: Date.now() - startTime, timedOut: false };
    } catch {
      // A navigation can destroy the context between checks: the next page
      // may still load in time. A closed page never will.
      if (page.isClosed()) {
        return {
          success: false,
          readyState: 'error',
          pendingRequests: ['The page closed'],
          waitTimeMs: Date.now() - startTime,
          timedOut: false,
        };
      }
      lastPendingRequests = ['The page was navigating'];
    }
    await sleep(pollInterval);
  }
  return { success: false, readyState: lastReadyState, pendingRequests: lastPendingRequests.slice(0, 10), waitTimeMs: Date.now() - startTime, timedOut: true };
}

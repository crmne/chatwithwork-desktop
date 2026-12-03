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

// Runs in the page.
function checkPageReady({ filteredDomains, filteredExtensions, stuckThreshold, slowResourceThreshold }) {
  const readyState = document.readyState;
  if (readyState !== 'complete') return { ready: false, readyState, pendingRequests: [`document.readyState: ${readyState}`] };
  const now = performance.now();
  const pendingRequests = performance.getEntriesByType('resource')
    .filter(r => {
      if (r.responseEnd > 0) return false;
      const elapsed = now - r.startTime;
      const url = r.name.toLowerCase();
      if (url.startsWith('data:')) return false;
      if (filteredDomains.some(domain => url.includes(domain))) return false;
      if (elapsed > stuckThreshold) return false;
      if (elapsed > slowResourceThreshold && filteredExtensions.some(ext => url.includes(ext))) return false;
      return true;
    })
    .map(r => r.name);
  return { ready: pendingRequests.length === 0, readyState, pendingRequests };
}

const STUCK_THRESHOLD = 10000;
const SLOW_RESOURCE_THRESHOLD = 3000;

function stillLoading(inflight) {
  return inflight().filter(({ url, elapsed }) => {
    const lower = url.toLowerCase();
    if (lower.startsWith('data:') || FILTERED_DOMAINS.some(domain => lower.includes(domain))) return false;
    if (elapsed > STUCK_THRESHOLD) return false;
    return !(elapsed > SLOW_RESOURCE_THRESHOLD && FILTERED_EXTENSIONS.some(ext => lower.includes(ext)));
  }).map(({ url }) => url);
}

export async function waitForPageLoad({ context, page, inflight = () => [], timeout = 30000, pollInterval = 100, minWait = 500 }) {
  const startTime = Date.now();
  const check = async () => {
    const result = await evaluateIsolated({
      context,
      page,
      fn: checkPageReady,
      arg: { filteredDomains: FILTERED_DOMAINS, filteredExtensions: FILTERED_EXTENSIONS, stuckThreshold: STUCK_THRESHOLD, slowResourceThreshold: SLOW_RESOURCE_THRESHOLD },
    });
    if (!result.ready) return result;
    const pendingRequests = stillLoading(inflight);
    return { ...result, ready: pendingRequests.length === 0, pendingRequests };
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
      return {
        success: false,
        readyState: 'error',
        pendingRequests: ['The page could not be read: it may have closed or navigated'],
        waitTimeMs: Date.now() - startTime,
        timedOut: false,
      };
    }
    await sleep(pollInterval);
  }
  return { success: false, readyState: lastReadyState, pendingRequests: lastPendingRequests.slice(0, 10), waitTimeMs: Date.now() - startTime, timedOut: true };
}

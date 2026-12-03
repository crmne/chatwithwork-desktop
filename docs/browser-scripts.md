# Browser scripts

`browser_script` runs a short Playwright script, written by the model, against the "Chat with Work" tab group in the person's own browser: for a flow of many steps on pages it has already looked at, such as filling a long form from a table, paging through a list collecting rows, or repeating an edit on every item of a board. It's [Playwriter](https://github.com/remorses/playwriter)'s `execute` tool, kept inside the tab group, the allowed sites and the approvals of the single actions.

Single actions stay the way to do one step ([browser.md](browser.md): refs, and positions and keys on a screenshot). A script is for what takes a dozen of them.

## What Carmine decided (2026-11-19, 2026-12-03)

- **Under the driver's Allow everything, a script runs without a card,** as a command does: audited `tool_call.auto_approved` with `via: "mode"`. The organization's opt-in, its cap on modes, and the computer's own "Allow scripts" switch still apply. In every other mode each script asks, showing its steps and the whole script, and is never allowed for the rest of a chat.
- **Bots, agents, guests and runs are never offered scripts.**
- **Scripts never change outgoing requests.** Listing the page's requests, read-only, stays.
- **Scripts never upload.** `setInputFiles`, a file chooser, and a drop of files are refused inside a script in every mode, pointing to `browser_upload`, which keeps its own card every time.
- **A payment always asks on its own card,** even under Allow everything (2026-12-03): every press, tap and Enter a script sends is judged as a click by reference is, and one that pays stops the script before it's sent. The model then asks with `browser_click` on that button, which shows the purchase card with the amount.
- **Copy as much of Playwriter as fits** (2026-12-03): its relay's target emulation, its executor's shape and output bounds, its helpers and its guide for models are ported, with attribution (below).

## How a script runs

1. The server approves the call (its card, or the driver's Allow everything) and sends it to the computer. The computer refuses it unless "Allow scripts" is on there, the browser allows changes, the caller isn't a bot, and the call isn't the computer's own automatic approval: like an upload, a script always needs the server's approval of that very script.
2. The daemon asks the extension for a lease on the tab (`script_begin`). The extension adopts the group's tabs on allowed sites, holds their debugger attachments for the run, and installs its purchase guard in their pages.
3. The daemon starts the bundled engine's verified Node with `script.mjs` under Node's permission model: it reads only the engine's own files, and has no network, no child processes, no workers and no addons. Its only way out is its pipes to the daemon, which relays CDP to the extension and the extension's events back, as the fixed engine operations do.
4. `script.mjs` builds an in-process Playwright client whose `connectOverCDP` speaks to that relay instead of a WebSocket, and runs the script as the body of an async function with `page` (the tab the call names), `context`, `state` and the helpers in scope.
5. When it returns, throws, times out or is stopped, the daemon asks the extension how the run ended (`script_finish`): the extension's own verdict wins, so a payment or a protected field it refused is reported even if the script caught the error.

A clock ends it: 30 seconds by default, at most 120. So do the extension's Stop and the tray's, pausing the computer, turning the browser or its changes off, and the daemon dropping the call.

## What the relay lets through

The extension serves a script's CDP only through a filter written for scripts (`browser/src/script.ts`) and refuses anything it doesn't know:

- **Targets**: only tabs in the "Chat with Work" group, on allowed sites. `Target.*` is answered from the group alone, so `context.pages()` lists only those tabs, `newPage()` opens in the group, and a tab a script's tab opens joins once it shows an allowed site. A tab that leaves the group or the allowed sites gets nothing more. Frames of other sites that run in their own process aren't attached; the page's own frames are.
- **Navigation**: `Page.navigate` and `newPage` only to allowed sites; a tab whose main frame goes anywhere else, however it got there, ends the script before anything of the new site reaches it.
- **Domains**: what Playwright's page API needs (`Runtime`, `DOM`, `CSS`, `Accessibility`, `Page`, `Input`, `Log`, `Overlay`, `DOMSnapshot`, `IO` and a few read-only ones). `Browser`, `Target` beyond the group, `Storage`, `IndexedDB`, `DOMStorage`, `CacheStorage`, `ServiceWorker`, `Fetch`, `Security`, `Debugger`, `Profiler`, `HeapProfiler`, `Tracing`, `Memory`, `WebAuthn`, `Autofill` and the rest are refused.
- **Requests**: `Network` is read-only: enable, response bodies, post data and searching them. Cookies (reading or writing), extra headers, blocking, interception and changed conditions are refused.
- **Files**: `DOM.setFileInputFiles`, `Page.setInterceptFileChooserDialog` and drag events are refused. A download a page starts is cancelled, as for every attached tab; `browser_download` saves files.
- **Device**: `Emulation` only for focus, media and dark mode; no viewport, device, user agent, location or time changes.
- **Protected fields**: typing, text insertion and key events into password, payment or one-time code fields, or into a frame, end the script.
- **Paying**: before every mouse press, touch and Enter or Space, the extension finds what it lands on and judges it with the same `purchaseOf` the single clicks use (purchase words, the surface it's part of, a form that asks for card details, a payment provider's frame). One that pays ends the script with `needs_approval` before the press goes out. Input goes out in the order it came, so a release never overtakes its press while the press is checked.
- **Page code**: a click or submit the script triggers from inside the page (`el.click()`, `form.requestSubmit()`) on something that pays is stopped by a guard in the extension's own world of each frame, and ends the script the same way.
- **Screenshots** blur password, payment and one-time code fields first, as `browser_screenshot` does.

What the filter can't see: code a script runs inside an allowed page (`page.evaluate`, `locator.evaluate`) runs as the page does, with the person's sign-in on that site. It can read what the page shows, protected fields included, change the page, and send requests the page itself could send, including a `form.submit()` or `fetch()` the guard doesn't see. That is why every script outside Allow everything asks with the whole script on the card, and why the card says so in one line.

## The card, the switches, the audit

- **The organization** turns scripts on, off by default, like commands on computers.
- **The person** turns on "Allow scripts" on Desktop's Browser page or with `cww browser allow-scripts`, on this computer, off by default. Nothing on the server can turn it on.
- **The card** shows the dry run's screenshot, the site and page, the purpose, the steps in plain words, the whole script folded under them, and: "A script runs its own code inside these pages, with your sign-in there. The steps are the assistant's own description of it."
- **Effect**: destructive, never allowed for the rest of a chat, and never covered by the computer's automatic browser actions.
- **Audit**, without contents: the script's length in characters and lines, the site, how long it ran, how it ended, how many commands it sent and screenshots it took. Never the script, the page, or what it returned.

## Results

- The return value as JSON, bounded at 10,000 characters by keeping its head and tail (Playwriter's `boundExecuteOutput`).
- Its console output (up to 200 lines) and, when it throws, the error with the script's own line numbers.
- Screenshots it took (`screenshot()` or `screenshotWithAccessibilityLabels()`, at most six) as pictures the model sees.
- How it ended: returned, threw, timed out, stopped (with why), or needs approval (with the control and amount).
- `state`, kept between a chat's scripts in the daemon's memory, JSON values only, at most 256 KB, cleared after 30 idle minutes.

Everything that comes back is outside text, fenced like a page's.

## What it adds for a compromised server

Today a compromised server could ask for single actions on allowed sites, each checked by the extension, and, where the person turned off asking before browser actions, run them unasked. With scripts it could also, wherever the organization and the person allowed scripts and the driver chose Allow everything:

- run code in any allowed site's pages as that site, with the person's sign-in, reading what those pages show and sending what they could send;
- do so many times a minute, within the clock and the change limits.

It still couldn't leave the tab group or the allowed sites, type into protected fields or press a button that pays through the relay, upload a file, change a request, read cookies, reach the computer's files, network or processes, or turn any of the switches on.

## What came from Playwriter

Playwriter is MIT licensed (Copyright (c) 2026 Tommy D. Rossi), read at commit `530eebc`. Each ported file names its sources in its header, and [THIRD-PARTY-NOTICES](../browser/static/THIRD-PARTY-NOTICES.txt) carries the licence.

Ported:

- **The tool's shape** (`playwriter/src/executor.ts`, `mcp.ts`): the script as an async function body with `page`, `context` and `state`, console capture, the output bound, and errors with the script's line.
- **The relay's target emulation** (`playwriter/src/cdp-relay.ts`, `extension/src/background.ts`): one flattened session per tab, `Target.setAutoAttach`, `getTargets`, `createTarget`, `attachToTarget` for `newCDPSession`, announcing a new target before answering, popups joining.
- **The helpers** (`browser/engine/script/`): `snapshot` with short refs and `refToLocator` (`aria-snapshot.ts`, `a11y-client.ts`), `screenshotWithAccessibilityLabels`, `getCleanHTML` (`clean-html.ts`, `htmlrewrite.ts`), `getPageMarkdown` (`page-markdown.ts`), `waitForPageLoad` (`wait-for-page-load.ts`), `getLocatorStringForElement`, `getLatestLogs` and `clearAllLogs`, `inspect`, `getStylesForLocator` and `formatStylesAsText` (`styles.ts`), `getCDPSession`, diffs since the last call (`diff-utils.ts`), and a read-only `getNetworkRequests` of our own.
- **The guide for models** (`skill.md`, `resource.md`), adapted as `browser/engine/script/prompt.md`, which is the tool's description.

Left out, and why:

- **Uploads, request interception, cookies and storage**: the decisions above.
- **`createDebugger`, `createEditor`**: they need the `Debugger` domain, refused.
- **`getReactSource`, `getReactComponentInfo`, `inspectPinnedElement`**: they need Playwriter's injected React bundle and its pinning flow.
- **`ghostCursor`, `recording`, `stream`, `createDemoVideo`**: screencasts and video files.
- **`handoff`, `cloud`, `chrome` (Ghost Browser), session management and remote control**: they reach past one person's own browser on this computer.
- **`require`, `importModule`, `process`, `fs`, `resizeImageForAgent`**: no files, modules or native code in a script; screenshots are sized by the browser instead.
- **Snapshots of out-of-process frames**: those frames aren't attached (above).
- **Readability, posthtml, js-beautify and the `diff` package**: replaced by small extractors and printers of ours rather than adding dependencies.

## In the code

- `browser/src/script.ts`: the relay, its filter, the purchase checks and the in-page guard.
- `browser/engine/script.mjs`: the runner; `browser/engine/script/`: the helpers and `prompt.md`.
- `src/browsing/`: the tool, its gating, the runner's start and relay, `state`.
- `browser/e2e/scripts.spec.ts`: a script through the real runner and extension: Playwright's page API, a payment stopped by press and from page code, protected fields, cookies, sites, new tabs and screenshots.

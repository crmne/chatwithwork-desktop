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
3. The daemon starts the bundled engine's verified Node with `script.mjs` under Node's permission model: it reads only the engine's own files, and has no network, no child processes, no workers and no addons. Its only way out is its pipes to the daemon, which relays CDP to the extension and the extension's events back, as the fixed engine operations do. The daemon's own sandbox (Landlock, Seatbelt), where this computer enforces it, covers it too, for files.
4. `script.mjs` builds an in-process Playwright client whose `connectOverCDP` speaks to that relay instead of a WebSocket, and runs the script as the body of an async function with `page` (the tab the call names), `context`, `state` and the helpers in scope, in a `vm` context of its own. That context only keeps the script's globals apart: it is not a boundary, since every object handed in leads back to the runner's `process` (`page.constructor.constructor('return process')()`). So a script can do anything the runner can, and the runner's confinement (below) is what holds.
5. When it returns, throws, times out or is stopped, the daemon asks the extension how the run ended (`script_finish`): the extension's own verdict wins, so a payment or a protected field it refused is reported even if the script caught the error. The extension first lets the commands already sent be answered or refused (a command arriving after the finish began is refused), then cleans up, keeping the lease until it's done, so no other script starts or sends a command meanwhile. What the run gives back (value, console, error) is cut to what the chat may still read.

A clock ends it: 30 seconds by default, at most 120. So do the extension's Stop and the tray's, pausing the computer, turning the browser or its changes off, and the daemon dropping the call.

## What the relay lets through

The extension serves a script's CDP only through a filter written for scripts (`browser/src/script.ts`) and refuses anything it doesn't know:

- **Targets**: only tabs in the "Chat with Work" group, on allowed sites. `Target.*` is answered from the group alone, so `context.pages()` lists only those tabs, `newPage()` opens in the group, `newCDPSession` gets a session on one of them, and a tab a script's tab opens joins once it shows an allowed site. A tab that leaves the group or the allowed sites gets nothing more. Frames of other sites that run in their own process aren't attached; the page's own frames are.
- **Worlds**: a script sees, and may name, only the execution contexts of the pages' own worlds on allowed sites (or opaque origins, which hold no site's data) and the isolated worlds it made itself. Every `contextId`, `executionContextId`, `uniqueContextId` and object id a command carries must be one of those, so it can't reach the extension's own worlds (where it judges presses, blurs screenshots and runs the guard), another extension's content scripts, or a frame of a site that isn't allowed, by name or by guessing ids. Making a world or adding a binding with the extension's world names is refused, events of the other worlds aren't forwarded, and a world a script makes never gets universal access.
- **Later pages**: code that runs on documents yet to load (`Page.addScriptToEvaluateOnNewDocument` with any source, `Page.reload`'s `scriptToEvaluateOnLoad`) is refused, since it would run on whatever site a document shows and outlive the script. Playwright's own empty marker of its utility world is taken and removed when the script ends. So `addInitScript`, `exposeFunction` and `exposeBinding` aren't available.
- **Navigation**: `Page.navigate` and `newPage` only to allowed sites; a tab whose main frame goes anywhere else, however it got there, ends the script before anything of the new site reaches it.
- **Domains**: what Playwright's page API needs (`Runtime`, `DOM`, `CSS`, `Accessibility`, `Page`, `Input`, `Log`, `Overlay`, `DOMSnapshot`, `IO` and a few read-only ones). `Browser`, `Target` beyond the group, `Storage`, `IndexedDB`, `DOMStorage`, `CacheStorage`, `ServiceWorker`, `Fetch`, `Security`, `Debugger`, `Profiler`, `HeapProfiler`, `Tracing`, `Memory`, `WebAuthn`, `Autofill` and the rest are refused.
- **Requests**: `Network` is read-only: enable, response bodies, post data and searching them, only of requests to allowed sites (and `Page.getResourceContent` only of their resources), as a page can't read another site's opaque responses either. Cookies (reading or writing), extra headers, blocking, interception and changed conditions are refused. Events never carry the person's sign-in: the `*ExtraInfo` events, which carry the raw `Cookie` and `Set-Cookie` headers, HttpOnly cookies included, aren't forwarded (Playwright is told there are none), and `Cookie`, `Set-Cookie` and `Authorization` are taken out of every header list and raw header text.
- **Files**: `DOM.setFileInputFiles`, `Page.setInterceptFileChooserDialog` and drag events are refused. A download a page starts is cancelled, as for every attached tab; `browser_download` saves files.
- **Device**: `Emulation` only for focus, media and dark mode; no viewport, device, user agent, location or time changes.
- **Protected fields**: typing, text insertion and key events into password, payment or one-time code fields, or into a frame, end the script. The focused element is read in the extension's own world, where the page can't change what `activeElement` answers.
- **Paying**: the extension judges every mouse press and release (a page can change what's under the pointer in between), every touch as it starts, moves and ends, and every key event that is Enter or Space however it's spelled (`key`, `code`, a `\r`, `\n` or space in its text, virtual key 13 or 32, a newline editing command), on its press and its release, since Space activates on release. It finds what the press lands on and judges it with the same `purchaseOf` the single clicks use (purchase words, the surface it's part of, a form that asks for card details, a payment provider's frame), all in its own world, where the page's scripts can't change what `closest()` or anything else answers. One that pays ends the script with `needs_approval` before the press goes out. A press it can't judge is refused, not sent: nothing found at the point, a node it can't resolve, a point inside a frame (a document of its own, which it doesn't judge in, as `browser_click_at` refuses frames), or a frame element, whose content it can't see. Input goes out in the order it came, so a release never overtakes its press, and the script's other commands wait while a press is judged, so it can't change the page between the verdict and the press.
- **Page code**: a click or submit the script triggers from inside the page (`el.click()`, `form.requestSubmit()`) on something that pays is stopped by a guard in the extension's own world of each frame, and ends the script the same way. While the script runs, every submit of a form that asks for card details or by a control that pays is stopped, trusted or not, with a submitter or without. Untrusted clicks and submits on such controls stay stopped for the life of the documents the script ran in, since timers it left in the page can fire after it ended; the person's own presses there are theirs again once it ends. A document has one guard, whichever script put it there, and it reports to the script running now, so one left by an earlier script never swallows a later one's verdict.
- **Screenshots** blur password, payment and one-time code fields first, as `browser_screenshot` does.

What the filter can't see: code a script runs inside an allowed page (`page.evaluate`, `locator.evaluate`) runs as the page does, with the person's sign-in on that site. It can read what the page shows, protected fields included, change the page, and send requests the page itself could send, including a `form.submit()` or `fetch()` the guard doesn't see, and, after the script ended, a `requestSubmit()` from a timer it left. That is why every script outside Allow everything asks with the whole script on the card, and why the card says so in one line.

## The runner's confinement

The runner holds the script's code, and since the `vm` context isn't a boundary, the script holds the runner:

- **Files**: it reads only the engine's own files (Node's permission model) and writes none; the daemon's Landlock or Seatbelt sandbox, which it inherits where this computer enforces it, holds too.
- **Network, processes, workers, addons, the inspector**: refused by the permission model. `process.binding` is refused with it.
- **Signals and priorities**, which the permission model doesn't cover: the runner takes `process.kill`, `process._kill`, `process._debugProcess` and `os.setPriority` away before the script starts. That is a measure inside the process, not one the kernel enforces.
- **Memory**: `--max-old-space-size=512` bounds the JavaScript heap, not `ArrayBuffer`s and other memory outside it, so a script can use more until the clock ends it.
- **Its pipes**: it can write any frame to the daemon, which checks each (sizes, counts, known fields) and relays commands only through the extension's filter; the extension's own verdict on how the run ended wins over the runner's.

Not done yet: kernel-enforced confinement of the runner on its own, apart from the daemon's (Landlock's signal scoping on Linux, a Seatbelt profile without `signal` on macOS, a job object on Windows), and a limit on its memory outside the heap (`RLIMIT_DATA`, a job object's memory limit).

## The card, the switches, the audit

- **The organization** turns scripts on, off by default, like commands on computers.
- **The person** turns on "Allow scripts" on Desktop's Browser page or with `cww browser allow-scripts`, on this computer, off by default. Nothing on the server can turn it on.
- **The card** shows the dry run's screenshot, the site and page, the purpose, the steps in plain words, the whole script folded under them, and: "A script runs its own code inside these pages, with your sign-in there. The steps are the assistant's own description of it." One line under the script says "It can read what the page holds, password and card fields included." (the relay stops it typing into them, not reading them), and the cards Chat with Work Desktop, the chat apps and the terminal draw from the call's details show it as a Reads row (crmne/chatwithwork 2748fdd3).
- **Effect**: destructive, never allowed for the rest of a chat, and never covered by the computer's automatic browser actions.
- **Audit**, without contents: the script's length in characters and lines, the site, how long it ran, how it ended, how many commands it sent and screenshots it took. Never the script, the page, or what it returned.

## Results

- The return value as JSON, bounded at 10,000 characters by keeping its head and tail (Playwriter's `boundExecuteOutput`).
- Its console output (up to 200 lines of up to 2,000 characters), bounded together with the value: both come back in at most 12,000 characters, the console getting what the value leaves and at least 2,000. When it throws, the error with the script's own line numbers. The daemon checks the same bounds.
- The value, the console and the error count against the chat's reading allowance (the `[limits]` in `config.toml`) as a `browser_read`'s text does, and a script is refused once that allowance is used up.
- Screenshots it took (`screenshot()` or `screenshotWithAccessibilityLabels()`, at most six) as pictures the model sees.
- How it ended: returned, threw, timed out, stopped (with why), or needs approval (with the control and amount).
- `state`, kept between a chat's scripts in the daemon's memory, JSON values only, at most 256 KB, cleared after 30 idle minutes.

Everything that comes back is outside text, fenced like a page's.

## What it adds for a compromised server

Today a compromised server could ask for single actions on allowed sites, each checked by the extension, and, where the person turned off asking before browser actions, run them unasked. With scripts it could also, wherever the organization and the person allowed scripts and the driver chose Allow everything:

- run code in any allowed site's pages as that site, with the person's sign-in, reading what those pages show and sending what they could send;
- do so many times a minute, within the clock and the change limits.

It still couldn't leave the tab group or the allowed sites, type into protected fields or press a button that pays through the relay, upload a file, change a request, read cookies, reach the extension's own worlds, leave code behind for later pages, reach the computer's files, network or other processes (beyond the gaps under "The runner's confinement"), or turn any of the switches on.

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
- `browser/e2e/scripts.spec.ts`: a script through the real runner and extension: Playwright's page API, a payment stopped by press, by release, by Space's release and from page code (`click()`, `requestSubmit()`, a timer firing after the script), checks the page can't fool, presses in frames, the extension's worlds, code for later pages, cookies in network events, protected fields, sites, new tabs, screenshots, the output bound and the runner's signals.

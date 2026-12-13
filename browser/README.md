# Chat with Work browser extension

Lets Chat with Work use tabs in its own tab group, "Chat with Work", in your Chromium-family browser (Chrome, Chromium, Edge, Brave, Vivaldi), on sites you allow, through Chat with Work Desktop or on its own (signed in from its menu, [docs/browser.md](../docs/browser.md#without-chat-with-work-desktop)). How it works and what it never does: [docs/browser.md](../docs/browser.md). The wire contract: [PROTOCOL.md 8.16](../PROTOCOL.md) and [CONTROL.md, Browser](../CONTROL.md).

It's TypeScript compiled by `tsc`, with no runtime dependencies and no bundler.

```sh
npm ci
npm run build      # build/: the unpacked extension, for development (never chatwithwork.com)
npm test           # unit tests (sites, classification, the page as text)
npm run e2e        # Chromium with the extension and `cww` as its native host
npm run package    # chatwithwork-browser.zip for the Chrome Web Store
npm run package:unpacked  # versioned ZIP for manual installation
```

`npm run e2e` builds `cww` (`cargo build --bin cww` in the repository root) if it isn't built, starts a throwaway Chromium profile with the extension loaded and `cww` registered as its native messaging host in that profile, and stands in for the daemon on the control socket, except `daemon.spec.ts`, which runs the real `cww daemon run`, and `direct.spec.ts`, which loads the extension with a native host that never answers (as with no Desktop, even on a machine where Desktop is installed) and signs it in on its own against a stand-in for Chat with Work's server (`e2e/fake-server.ts`). The stand-in checks every DPoP proof's signature and key, its method and its whole address (scheme, host, port and path), its age, its access token's hash and the server's nonce where one is due. `HEADED=1` shows the browser.

## Trying it

Install it from the [Chrome Web Store](https://chromewebstore.google.com/detail/ehjfihpogoacjodjnanclodinjnnpmcp), which also keeps it up to date. To load a build by hand instead:

1. Download the [0.2.0 manual installation ZIP](https://github.com/crmne/chatwithwork-desktop/releases/download/browser-v0.2.0/chatwithwork-browser-0.2.0-unpacked.zip), extract it into a folder you will keep, then select that folder at `chrome://extensions` with "Load unpacked" (Developer mode on). To build from source instead, run `npm run package:unpacked` and select `browser/build` (or extract the `chatwithwork-browser-<version>-unpacked.zip` it writes): only that build and the store's sign in to chatwithwork.com on their own, and `npm run build` is for development, against a server of your own.
2. Without Chat with Work Desktop: open the extension's menu, press **Sign in**, and approve the code in the tab that opens. Then allow a site in the menu (and turn on **Allow actions** to let Chat with Work open pages and act).
3. With Chat with Work Desktop: `cww browser enable` registers `cww` with the browsers it finds and turns on the browser tools; `cww browser allow github.com` allows a site. The extension then uses Desktop, and its menu says whether it reached it.
4. Drag a tab into a group named "Chat with Work", or let Chat with Work open one.

To update a manual installation, replace the files in its existing folder with
the newly extracted files, then press **Reload** on its card at
`chrome://extensions`. Confirm the card shows **0.2.0**. Updating Desktop alone
does not update an unpacked extension. Keep using the `-unpacked.zip` download:
the store upload ZIP intentionally omits the public key that keeps a manual
installation's identity stable.

## Releasing the extension

Its version is independent of Desktop's. Bump `static/manifest.json`,
`package.json` and the root package entries in `package-lock.json` together.
Run `npm test`, `npm run test:package` and the Chromium end-to-end tests, then
prepare both `npm run package` (store upload) and `npm run package:unpacked`
(manual installation). Neither command reads or packages a private key.

After main's CI and the release review pass, tag `browser-v<version>` on main
and publish the manual ZIP with the committed notes in
`packaging/release-notes/browser-v<version>.md`. Use `gh release create
browser-v<version> <manual-zip> --latest=false --notes-file <notes>`: extension
releases must never replace Desktop as the repository's latest release, which
the Desktop updater and the stable download links read. If one does,
`keep-desktop-latest.yml` marks it not latest and the newest Desktop release
latest again as soon as it's published or edited, and its daily run catches
anything else. There is no automatic
browser-tag workflow.
Uploading to the Chrome Web Store is a separate, explicitly authorized step
in [the store checklist](store/checklist.md).

## The extension's ID

`static/manifest.json` carries the public half of the extension's key, so the unpacked build and the Chrome Web Store item have the same ID, `ehjfihpogoacjodjnanclodinjnnpmcp`, which `cww` allows in its native messaging manifest. The private key is kept outside the repository and uploaded once, as `key.pem` in the first package sent to the store; `npm run package` drops the `key` field the store doesn't accept. A build with another key needs its ID in `[browser] extension_ids` in `config.toml`.

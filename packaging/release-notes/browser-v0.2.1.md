You can now always see which tabs Chat with Work can use: every tab in its group, on a site you allow, has a rainbow edge and a label for as long as the extension is connected. The extension's menu is much shorter too.

[Download the manual installation ZIP](https://github.com/crmne/chatwithwork-desktop/releases/download/browser-v0.2.1/chatwithwork-browser-0.2.1-unpacked.zip).
The Chrome Web Store updates the extension by itself once Google has reviewed this version. For a manual installation, replace the files in its existing folder, press **Reload** at `chrome://extensions`, and confirm version **0.2.1**. Your saved site choices stay unchanged.

![A tab in the Chat with Work group while it's connected, and while Chat with Work is using it; from a test with synthetic data](https://github.com/crmne/chatwithwork-desktop/releases/download/browser-v0.2.1/browser-tabs.png)

![The extension's menu, on and stopped; from a test with synthetic data](https://github.com/crmne/chatwithwork-desktop/releases/download/browser-v0.2.1/browser-menu.png)

## New

- **Tabs Chat with Work can use are marked the whole time.** While the extension is connected, each tab in the "Chat with Work" group that is on a site you allow has a rainbow edge and says "Chat with Work can use this tab", and "Chat with Work is using this tab" while it works there. Before, a tab was marked only during an action, so it looked as if Chat with Work barely used it. The marks go when you press Stop or the connection ends, and they never show in the screenshots Chat with Work takes. By @crmne in [`64ed74e`](https://github.com/crmne/chatwithwork-desktop/commit/64ed74e).
- **A shorter menu.** With Chat with Work Desktop, it says whether it's on, which sites it may use, how many tabs are open, and has Stop. By @crmne in [`64ed74e`](https://github.com/crmne/chatwithwork-desktop/commit/64ed74e).

## Fixed

- **Stop says a call was stopped** when it lets go of the tab before the call can finish, instead of reporting a page error. By @crmne in [`099b880`](https://github.com/crmne/chatwithwork-desktop/commit/099b880).

## Known limitations

- On its own, the extension uses only the browser. Files and folders on your computer, commands, browser scripts and Desktop's bundled browser engine still need Chat with Work Desktop.
- Signing in on its own needs Chrome 137 or later, or a Chromium-family browser built on it (Chromium, Edge, Brave, Vivaldi). Firefox and Safari aren't supported.
- This version has been tested on Linux with Chromium.

**Full changelog**: https://github.com/crmne/chatwithwork-desktop/compare/browser-v0.2.0...browser-v0.2.1

The browser extension now works on its own. Install it, sign in from its menu, approve the code on Chat with Work, and your chats can use tabs in its "Chat with Work" tab group without Chat with Work Desktop. Its menu holds every choice Desktop's settings held, and files go from your chat to a site and from a site into your chat.

[Download the manual installation ZIP](https://github.com/crmne/chatwithwork-desktop/releases/download/browser-v0.2.0/chatwithwork-browser-0.2.0-unpacked.zip).
The Chrome Web Store updates the extension by itself. For a manual installation, replace the files in its existing folder, press **Reload** at `chrome://extensions`, and confirm version **0.2.0**. Your saved site choices stay unchanged. With Chat with Work Desktop installed, nothing changes: the extension keeps using Desktop.

![The extension's menu on its own, before signing in and connected; from a test with synthetic data](https://github.com/crmne/chatwithwork-desktop/releases/download/browser-v0.2.0/browser-menu.png)

## New

- **No Chat with Work Desktop needed.** When Desktop isn't installed, **Sign in** in the extension's menu shows a code and opens Chat with Work, where you approve it as you would a computer. The extension then connects to Chat with Work itself and answers your chats there. Its key is made by the browser and can't be read out of it, and its requests never carry your sign-in to the site. Disconnect it in Chat with Work's settings, or press **Sign out** in its menu. If Desktop is installed later, the extension steps aside for it within 30 seconds. By @crmne in [#300](https://github.com/crmne/chatwithwork-desktop/pull/300).
- **Every choice in its menu.** On its own, the menu has the switches Desktop's Browser settings have: **Use this browser**, **Allow actions**, **Ask before actions** (on), **Let bots use it** (off), and the sites, **Only these sites** or **All sites except** the ones you block. Turning a safeguard off asks you to confirm first. **Recent activity** lists what ran and on which site, never what a page said or what was typed. By @crmne in [#300](https://github.com/crmne/chatwithwork-desktop/pull/300).
- **Uploads come from your chat's files, and saves go into them.** On its own the extension has no folder: a file you approve uploading is fetched from the chat for that upload only, and only if it is the exact file the approval showed. A file Chat with Work saves from an allowed site goes into the chat's files, never over one already there. If the connection drops after a file was sent, the extension says it can't tell whether it was saved and to look in the chat's files before trying again, rather than that nothing was saved. By @crmne in [#300](https://github.com/crmne/chatwithwork-desktop/pull/300).
- **Self-hosted Chat with Work.** **Server** in the menu points the extension at your organization's own Chat with Work. Administrators can set that address by browser policy, along with limits on calls, actions and characters read, and the menu then can't change it. By @crmne in [#300](https://github.com/crmne/chatwithwork-desktop/pull/300).

## Fixed

- **Enter or Space on a button that pays counts as paying.** A key press, or typing that ends with Enter, is checked by the button it would press (one outside the form that names it too, or, in a form with no button, by whether the form asks for card details), so its check says it pays and with what total. Signed in on its own with Ask before actions off, the extension refuses the key right before it's sent. By @crmne in [#300](https://github.com/crmne/chatwithwork-desktop/pull/300).
- **The menu no longer scrolls sideways** when it's taller than its window and shows a scrollbar. By @crmne in [#300](https://github.com/crmne/chatwithwork-desktop/pull/300).

## Known limitations

- On its own, the extension uses only the browser. Files and folders on your computer, commands, browser scripts and Desktop's bundled browser engine still need Chat with Work Desktop.
- Signing in on its own needs Chrome 137 or later, or a Chromium-family browser built on it (Chromium, Edge, Brave, Vivaldi). Older versions are told to update and still work with Desktop. Firefox and Safari aren't supported.
- With the browser closed, the extension is offline, as a sleeping computer is.
- Uploads take up to 10 files of at most 50 MB each; a saved file is at most 10 MB and is never followed through a redirect.
- Working on its own has been tested on Linux with Chromium so far.

## Thanks

- CodeRabbit for reviewing every change.

**Full changelog**: https://github.com/crmne/chatwithwork-desktop/compare/browser-v0.1.7...browser-v0.2.0

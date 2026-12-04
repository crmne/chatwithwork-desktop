The browser extension can now run a short script Chat with Work writes for a flow of many steps, chooses from lists pages draw themselves, clicks through a card's see-through layers, and stops any click that pays unless you approved it. It also keeps working in tabs where a password manager's menu used to block it.

[Download the manual installation ZIP](https://github.com/crmne/chatwithwork-desktop/releases/download/browser-v0.1.7/chatwithwork-browser-0.1.7-unpacked.zip).
The Chrome Web Store updates the extension by itself. For a manual installation, replace the files in its existing folder, press **Reload** at `chrome://extensions`, and confirm version **0.1.7**. Your saved site choices stay unchanged.

## New

- **Browser scripts.** With **Allow scripts** on in Chat with Work Desktop 0.21.0, the extension relays a Playwright script's commands to the "Chat with Work" tab group's tabs on your allowed sites, and nothing else: no cookies, other sites' storage, request changes, uploads, device emulation or other tabs. Typing into password, card or one-time code fields ends the script, screenshots blur those fields, and a press, tap or Enter that pays stops the script before it's sent, as does a click from the page's own code. By @crmne in [#285](https://github.com/crmne/chatwithwork-desktop/pull/285).
- **Lists a page draws itself** (comboboxes, listboxes, suggestions) are opened and their option clicked, with every check a click has. By @crmne in [#284](https://github.com/crmne/chatwithwork-desktop/pull/284).
- **A click that pays says so,** with the total it found, and is refused right before the press when Chat with Work acts by itself, judged again after the hover and before each press of a double click, so a button renamed to "Pay now" at the last moment still asks. By @crmne in [#284](https://github.com/crmne/chatwithwork-desktop/pull/284).

## Fixed

- **Clicks land on the card, option or label an element belongs to** when the page draws a see-through layer over it, as easyJet does, and only when that card does what the control does. Dialogs over the page are still never clicked through; the answer names their own buttons. By @crmne in [#284](https://github.com/crmne/chatwithwork-desktop/pull/284).
- **Controls below the fold in a background tab are scrolled to at once,** instead of waiting for smooth scrolling that never moves there. By @crmne in [#284](https://github.com/crmne/chatwithwork-desktop/pull/284).
- **Typing follows a field that hands focus to a search box,** and reads the text back. By @crmne in [#284](https://github.com/crmne/chatwithwork-desktop/pull/284).
- **Another extension's frame no longer blocks a tab.** In tabs of the Chat with Work group only, the extension removes other extensions' frames (a password manager's menu, say) and tries again, as Playwriter does. This needs the new `scripting` permission. By @crmne in [#284](https://github.com/crmne/chatwithwork-desktop/pull/284), [#237](https://github.com/crmne/chatwithwork-desktop/issues/237).

## Known limitations

- Scripts, drawn lists and the checks on paying need Chat with Work Desktop 0.21.0.

## Thanks

- @remorses for Playwriter, whose relay, frame removal and reattaching this release ports (MIT).
- CodeRabbit for reviewing every change.

**Full changelog**: https://github.com/crmne/chatwithwork-desktop/compare/browser-v0.1.6...browser-v0.1.7

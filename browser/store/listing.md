# Chrome Web Store listing

What goes into each field of the Developer Dashboard for the Chat with Work extension. Keep it in step with `static/manifest.json` and [docs/browser.md](../../docs/browser.md): every claim here must be true of the build that is uploaded.

## Store listing

**Name:** Chat with Work (from the manifest)

**Summary** (the manifest's `description`, at most 132 characters):

> Lets Chat with Work use tabs in its own tab group, on sites you allow.

**Category:** Productivity, Workflow & Planning

**Language:** English

**Description:**

> Chat with Work is an AI assistant for your work. With this extension, it can also use your own browser, with the sign-ins you already have, on the sites you allow. Sign in from the extension's menu, or use it with Chat with Work Desktop on your computer.
>
> It works only in its own tab group, "Chat with Work", in the background, so you keep using your other tabs. It reads a page the way a screen reader does, takes a screenshot when it needs to see the layout, scrolls and waits for pages to load.
>
> If you also allow actions, it can open pages on your allowed sites, click, type, choose from lists (on a page drawn without buttons, such as a canvas, it clicks, drags or presses keys at a spot of a screenshot, marked for you), close its tabs, save files from a site into your chat's files (or a folder you share, with Desktop), and upload files from your chat (or a folder you share) to a site (each upload asks you, every time). Actions ask first, unless you let them run. Anything that may send, buy, post or delete something shows you a screenshot of the tab with the button outlined before you approve it.
>
> What it never does:
> - Act on a tab outside its tab group, or on a site you didn't allow.
> - Read or type into password, card or one-time code fields in its own actions. They are blurred in its screenshots too.
> - Run code a website sends it.
>
> If you turn on scripts in Chat with Work Desktop (off by default), a short program you approve in Chat with Work (or that runs because you allowed everything in that chat) can also run in its tab group's pages, on your allowed sites. It runs in Chat with Work Desktop, not in the extension, and can read and change what those pages hold, password and card fields included. It still can't leave the tab group or your allowed sites, read cookies, upload files or press a button that pays.
>
> Its menu holds every choice: whether it may act, whether it asks first, which sites, and whether your bots may use it. Stop in its menu, or in Chat with Work Desktop, ends it at once. The extension and Chat with Work Desktop are open source: https://github.com/crmne/chatwithwork-desktop
>
> Signed in on its own, the extension talks only to your Chat with Work (chatwithwork.com, or your organization's own server). With Chat with Work Desktop installed, it talks only to Desktop on your computer instead.

**Images:** `images/1-tab-group.png`, `images/2-approval.png`, `images/3-stop.png` (1280×800), and `images/promo-small-440x280.png` (the small promo tile). The icon is `static/icons/icon-128.png`. Made by `store/render.mjs` from `store/captures/`.

**Homepage:** https://chatwithwork.com
**Support:** https://support.chatwithwork.com

## Privacy practices

**Single purpose:**

> Lets the Chat with Work assistant read and, with the person's approval, act on web pages in the extension's own tab group, on sites the person allowed in the extension or in Chat with Work Desktop on their computer.

**Permission justifications:**

| Permission | Why |
|---|---|
| `debugger` | The single purpose. It attaches only to tabs in the "Chat with Work" tab group, on allowed sites, to read the page's accessibility tree, take screenshots, scroll, click and type for actions the person approved, and hand an upload field the files the person approved, from a folder they share with Desktop (only their name and size are read back, never their contents) or, signed in on its own, from the chat's files, which the extension fetches for that upload only and hands to the field as files made in its own isolated world. It detaches after a minute without a call. Where the person turned on scripts in the Chat with Work Desktop app, a Playwright script they approved in Chat with Work runs in the desktop app, never in the extension, and its commands reach these tabs only through the extension's filter, which refuses cookies, storage, request changes, file inputs, other tabs and other sites, and stops any press that pays. No code runs inside the extension itself. |
| `tabs` | Lists the tabs in its group with their titles and addresses, checks each tab's address against the allowed sites before acting, and opens allowed pages in its group. |
| `tabGroups` | Finds and creates its "Chat with Work" tab group, the only place it acts. |
| `nativeMessaging` | Talks to Chat with Work Desktop on the person's computer (`com.chatwithwork.desktop`) when it's installed, and then only to it. |
| `storage` | Remembers that the person pressed Stop, so the kill switch survives restarts, and, signed in on its own, the person's choices in its menu (actions, asking first, sites, bots), its sign-in, and its own activity log. |
| `alarms` | Reconnects to Chat with Work Desktop when it starts later than the browser, or to Chat with Work after the browser slept. |
| `downloads` | Cancels and removes downloads a page starts by itself while the extension acts on its tab. Files the assistant saves don't go through the browser's downloads: with Chat with Work Desktop they go only into a folder the person shares, and signed in on its own, the extension fetches the file from the allowed site and sends it only into the chat's files, after the person approved it. |
| `scripting` | Another extension's frame in a page (a password manager's menu) makes the browser refuse the debugger for that whole tab. In tabs of the Chat with Work group only, the extension removes other extensions' frames from the page so it can keep using the tab; it runs no other script. |
| Host permission `<all_urls>` | The person chooses which sites to allow, in the extension's menu or in Chat with Work Desktop, and can allow any site; the extension needs access to read and act on whichever they allow. Signed in on its own, it also connects to the person's own Chat with Work (chatwithwork.com, or their organization's server, which may be self-hosted at any address) over a WebSocket and HTTPS, to pair, receive the assistant's requests and send back their results, and fetch or store files of the chat it works for. It refuses every other site itself. |

The manifest's `storage.managed_schema` (new in 0.2.0) isn't a permission and has no field in the dashboard: it lets an organization's administrator set, by browser policy, the address of their self-hosted Chat with Work and limits on calls, actions and characters read (`static/managed-schema.json`). The extension only reads them; none is set by default.

**Remote code:** No. Everything the extension runs is in the package, and the extension never evaluates what it receives. Chat with Work Desktop, or Chat with Work over the extension's own connection when it's signed in on its own, sends it requests by name ("read", "click") with plain arguments. Only when the person turns on scripts in Chat with Work Desktop (off by default) and a script runs, approved on its card or under the "Allow everything" they chose in that chat, does Desktop also send Chrome DevTools Protocol commands, as DevTools does, which the extension filters and relays to the debugger for pages in its tab group on allowed sites; those can evaluate the approved script's code in those pages, never in the extension.

**Data usage**, what to tick:

- **Website content**: text, the accessibility tree, and screenshots of pages in its tab group, on allowed sites, and, signed in on its own, a file the person approved saving from an allowed site into the chat's files.
- **Web history**: the titles and addresses of tabs in its tab group.
- **Personally identifiable information**, **Health information**, **Financial and payment information** and **Personal communications**: none of these is read on its own, but a page the person allows and asks about (a bank, a clinic, a webmail) can show them, and its text or screenshot then carries them.

Not collected: authentication information (its own actions never read password or one-time code fields, and blur them in screenshots; a script the person turned on and approved can read what a page holds, those fields included; its own sign-in is a token Chat with Work issues to the extension, kept in its storage and sent only back to Chat with Work, never the person's password), card numbers (its own actions never read card fields), location, user activity (it doesn't watch the person's clicks or keystrokes).

What happens to it: signed in on its own, the extension sends it only to the person's own Chat with Work (chatwithwork.com, or their organization's self-hosted server), over its own connection, for the chat that asked; with Chat with Work Desktop installed, only to Desktop on the same computer, which passes it on the same way. Its own key for that connection is made by the browser and can't be read out of it. A file the person approves uploading to a site comes from the chat's files, fetched from Chat with Work for that upload only, and goes from the extension only to that site's upload field. It isn't sold, isn't used for anything but the single purpose, and isn't used for credit decisions.

Certify all three: not sold to third parties; not used or transferred for purposes unrelated to the single purpose; not used to determine creditworthiness.

**Privacy policy:** https://chatwithwork.com/privacy-policy (its "Your browser" paragraph covers the extension, and it must also say that the extension's use of browser data follows the Chrome Web Store User Data Policy: see checklist.md).

## Test instructions for the reviewer

> The extension works on its own: nothing else needs installing. (With Chat with Work Desktop installed on the computer, it uses Desktop instead; that path is at the end.)
>
> 1. Install the extension, then press its icon in the toolbar to open its menu. It says "Not signed in".
> 2. Press Sign in. A tab opens on chatwithwork.com showing a code, the same code as in the menu. Sign in there with the test account below and approve. The menu then says "Connected to" the test account's organization.
> 3. In the menu, under Sites, type example.com and press Allow, then turn on Allow actions. The menu says Ready.
> 4. On chatwithwork.com, in a new chat, ask: "Open example.com in my browser and tell me what the page says." The assistant asks to open the page (approve it). A tab opens in the background in a group named "Chat with Work", and the assistant reads it.
> 5. Ask it to open a site that isn't allowed, such as wikipedia.org: it is refused.
> 6. Press Stop in the menu: the next request is refused until you press Resume. Recent activity in the menu lists what ran, by site.
> 7. Sign out in the menu, and confirm: the extension stops answering until it's signed in again.
>
> With Chat with Work Desktop (optional): install it (https://github.com/crmne/chatwithwork-desktop#install), sign in with the test account, run `cww browser enable`, `cww browser allow example.com` and `cww browser allow-changes`, and reopen the menu: it says Ready, lists example.com, and steps 4 to 6 work the same way through Desktop.
>
> Test account: (given in the dashboard's private field)

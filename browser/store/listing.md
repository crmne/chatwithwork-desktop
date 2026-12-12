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
| `debugger` | The single purpose. It attaches only to tabs in the "Chat with Work" tab group, on allowed sites, to read the page's accessibility tree, take screenshots, scroll, click and type for actions the person approved, and hand an upload field the files the person approved from a folder they share (only their name and size are read back, never their contents). It detaches after a minute without a call. Where the person turned on scripts in the Chat with Work Desktop app, a Playwright script they approved in Chat with Work runs in the desktop app, never in the extension, and its commands reach these tabs only through the extension's filter, which refuses cookies, storage, request changes, file inputs, other tabs and other sites, and stops any press that pays. No code runs inside the extension itself. |
| `tabs` | Lists the tabs in its group with their titles and addresses, checks each tab's address against the allowed sites before acting, and opens allowed pages in its group. |
| `tabGroups` | Finds and creates its "Chat with Work" tab group, the only place it acts. |
| `nativeMessaging` | Talks to Chat with Work Desktop on the person's computer (`com.chatwithwork.desktop`) when it's installed, and then only to it. |
| `storage` | Remembers that the person pressed Stop, so the kill switch survives restarts, and, signed in on its own, the person's choices in its menu (actions, asking first, sites, bots), its sign-in, and its own activity log. |
| `alarms` | Reconnects to Chat with Work Desktop when it starts later than the browser, or to Chat with Work after the browser slept. |
| `downloads` | Cancels and removes downloads a page starts by itself while the extension acts on its tab; files the assistant saves go only into a folder the person shares. |
| `scripting` | Another extension's frame in a page (a password manager's menu) makes the browser refuse the debugger for that whole tab. In tabs of the Chat with Work group only, the extension removes other extensions' frames from the page so it can keep using the tab; it runs no other script. |
| Host permission `<all_urls>` | The person chooses which sites to allow, in the extension's menu or in Chat with Work Desktop, and can allow any site; the extension needs access to read and act on whichever they allow, and to reach their own Chat with Work server, which may be self-hosted at any address. It refuses every other site itself. |

**Remote code:** No. Everything the extension runs is in the package, and the extension never evaluates what it receives. Chat with Work Desktop sends it requests by name ("read", "click") with plain arguments. Only when the person turns on scripts in Chat with Work Desktop (off by default) and a script runs, approved on its card or under the "Allow everything" they chose in that chat, does Desktop also send Chrome DevTools Protocol commands, as DevTools does, which the extension filters and relays to the debugger for pages in its tab group on allowed sites; those can evaluate the approved script's code in those pages, never in the extension.

**Data usage**, what to tick:

- **Website content**: text, the accessibility tree, and screenshots of pages in its tab group, on allowed sites.
- **Web history**: the titles and addresses of tabs in its tab group.
- **Personally identifiable information**, **Health information**, **Financial and payment information** and **Personal communications**: none of these is read on its own, but a page the person allows and asks about (a bank, a clinic, a webmail) can show them, and its text or screenshot then carries them.

Not collected: authentication information (its own actions never read password or one-time code fields, and blur them in screenshots; a script the person turned on and approved can read what a page holds, those fields included), card numbers (its own actions never read card fields), location, user activity (it doesn't watch the person's clicks or keystrokes).

What happens to it: signed in on its own, the extension sends it only to the person's own Chat with Work (chatwithwork.com, or their organization's self-hosted server), over its own connection, for the chat that asked; with Chat with Work Desktop installed, only to Desktop on the same computer, which passes it on the same way. Its own key for that connection is made by the browser and can't be read out of it. It isn't sold, isn't used for anything but the single purpose, and isn't used for credit decisions.

Certify all three: not sold to third parties; not used or transferred for purposes unrelated to the single purpose; not used to determine creditworthiness.

**Privacy policy:** https://chatwithwork.com/privacy-policy (its "Your browser" paragraph covers the extension, and it must also say that the extension's use of browser data follows the Chrome Web Store User Data Policy: see checklist.md).

## Test instructions for the reviewer

> Without Chat with Work Desktop, open the extension's menu, press Sign in, and approve the code with the test account in the tab that opens. With Desktop installed, the extension uses it instead.
>
> 1. Install Chat with Work Desktop (https://github.com/crmne/chatwithwork-desktop#install) and sign in with the test account below.
> 2. In a terminal, run `cww browser enable`, `cww browser allow example.com` and `cww browser allow-changes` (or use the same switches in Chat with Work Desktop's settings).
> 3. Open the extension's menu: it says Ready and lists example.com.
> 4. In Chat with Work, ask: "Open example.com in my browser and tell me what the page says." The assistant asks to open the page (approve it). A tab opens in the background in a group named "Chat with Work", and the assistant reads it.
> 5. Ask it to open a site that isn't allowed, such as wikipedia.org: it is refused.
> 6. Press Stop in the extension's menu: the next request is refused until you press Resume.
>
> Test account: (given in the dashboard's private field)

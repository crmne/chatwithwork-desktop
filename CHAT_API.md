# Chats in the terminal

Status: **built.** `cww tui` lists your chats, reads them, asks questions and follows answers as they're written, with the web's model choice, attachments, approvals, questions from connected services, and retry, branch, rename, delete and share. This page explains the design; the wire details are in [PROTOCOL.md, section 12](PROTOCOL.md#12-chats-for-the-terminal-ui) (daemon to server) and [CONTROL.md, "Chats"](CONTROL.md#chats) (terminal to daemon).

## The terminal never holds a token

The TUI asks the daemon over the control socket, which only your user can open, and the daemon calls Chat with Work with the same DPoP-bound access token its tunnel uses. A stolen token is useless without the device key, and the key never leaves the daemon's keychain entry. An earlier proposal gave the TUI its own grant and its own refresh token; relaying through the daemon keeps one credential, one network client and one place to audit.

## Chats are a separate permission

Pairing lets Chat with Work call the background agent's tools: four that read, the change tools in folders where you allow changes, and the command tools where you also allow commands (Mac and Linux), each change and run approved by you. Reading your chats is worth far more, since they quote Drive, Slack and everything else you connected, so it's asked for on its own:

- `cww login` asks for `desktop:chat` as well as `desktop:serve`. The approval page shows "Also let it use your chats", checked, and you can clear it to share folders only. `cww login --no-chats` doesn't ask.
- A computer paired without it asks the first time you open the TUI (`o`), and you allow or decline it in Chat with Work under Settings, Computers. The TUI notices by itself once you do.
- You can turn chats off there at any time without unsharing folders or unpairing. The server refuses the chat API at once, even with a live token, and closes the socket, so followed chats stop.
- The server only ever shows the chats you could see in the browser, in the organization the computer is paired with, and records every use as `desktop.chat_*` events without their contents.

## Saved chats

The terminal asks the daemon for the chat list and each conversation it
opens. The daemon always asks the server first. Only a transport failure can
give back a saved response, marked with `cached_at`. An HTTP refusal never
opens a saved copy. Offline, the sidebar offers **Reconnect** and the saved
list. The transcript is read-only. Actions have no offline queue.

The server must explicitly allow saving for that organization. The daemon
keeps the minimum navigation data and displayed transcript entries. It
leaves out queued questions, pending approvals, bot drafts, share links and
action permissions. Each pairing has its own files. A live removal, a new
list missing a previously saved chat, or a refusal drops the affected copy.
Turning off the organization's policy clears the copies as soon as the
daemon hears about it.

`chat-cache/` in each pairing's data directory holds an encrypted list and a
file per saved chat. The daemon derives the encryption key from the device
key and the server's origin using HKDF-SHA256. AES-256-GCM binds each file
to the origin, format version and chat number or list. A new pairing cannot
open an old pairing's files. File names and modification dates can still
reveal which numbered chats were opened and when. A person with access to
the unlocked sign-in can read the saved chats. See [the terminal settings](docs/terminal.md#reading-without-a-connection)
for limits and how to turn this off.

## Answers stream over the tunnel

The daemon already holds a WebSocket to the server. To follow a chat, it subscribes to one more Action Cable channel on it, `Desktop::ChatChannel`, and relays what arrives to the TUI's `chat` subscription: answer text as it's written, the running tool's progress, and "changed" for everything else, after which the TUI reads the chat again. This beats Server-Sent Events here because the socket is already authenticated and reconnects on its own, it adds no connection per open chat, and on the server it doesn't hold a web worker per watcher. A reconnect subscribes again, and the TUI catches up by reading the chat. The chat list stays current the same way, through one subscription to `Desktop::ChatsChannel` however many terminals show it: new chats appear, titles and the answering state update, deleted chats go, and the projects and the header follow.

## What the TUI shows

The layout follows the web's chat page. The sidebar is the web's: New bot (for those who make bots) and New chat side by side, Decisions with how many decisions wait for you (or "All clear"), the search (`/`, chats and bots), Pinned (your pinned chats and bots), then **Projects** as your tree, nested as on the web, each project with its newest chats and its bots, one row each (a bot's own runs and conversations are listed only on its page), a lock-like ■ on a project only you are on, and, on a closed project, the amber count of what waits for you in it or the blue dot while something in it works; "N more" under a project shows its next chats in place and "Show fewer" puts them away. **Recent** holds the chats and bots in no project. The All, Chats and Bots filter beside the heading (`f`, or a click) picks rows of both lists and is kept between runs (in `sidebar`, beside the questions' history). Rows end with the web's dots: amber with a count while decisions wait, blue while it works, red when it failed, and a bot's green count of runs since your last visit. Arrows or `j` `k` move, `→` `←` (or `l` `h`) open and close a project or step out of it, Enter opens, `[` hides the sidebar, and `g` then a letter goes where the web's `g` does (`?` lists them all). Your name is at the foot, which opens the settings: shared folders, activity, account and general, as the desktop app's pages are. **Decisions** lists everything waiting for you, as the web's home page does: the chosen one opens with its change's details and why it asks, `a` approves, `A` approves for the rest of the chat, `d` denies, and Enter opens its chat (a question is answered there). A **bot** opens as its page: its state, what starts it and what it uses, then its runs, filtered All, Waiting, You took part or Failed (`f`), each opening as a chat. The bot's page is read with the computer's own sign-in, as `cww bots` reads it, so it needs the bots permission (Settings, Computers); without it the page says where to allow it. A server from before the sidebar gets the projects as a flat list and no Decisions. **New bot** (`b`, the row at the top, or `/new-bot`) is the web's: "What should your bot do?" over a composer, whose sentence goes straight to a chat that proposes the bot, in the project New bot was opened from; the chat's card at its end shows its When, Uses and Does and what Make bot still needs, and `/make-bot` and `/try-bot` are its Make bot and Try it (a try changes nothing outside), then `/bot` opens the bot made. Or a recipe from the list under it, opened as New bot's form: its name, When (the recipe's own start, every day, every weekday or every Monday at a time you type, or when you ask), the tool for each of its slots (← →; `c` connects one in the browser, signed in as you, the way the Integrations page does), and its project; then Try it, whose answer shows under the form, and Make bot, which opens the bot's page, and the bot appears in the sidebar. Bots are made with the computer's own sign-in, as `cww bots` makes them, through the same endpoints, so the server decides what's offered and refuses what the web would. The conversation looks like the web's: your questions as bubbles on the right, the tool work as one activity line ("Searched Drive and Slack · 3 searches", live while it runs, `e` shows every step and the files it found), "Thinking" and "Writing" with the web's shimmer, answers in Markdown with bold, lists and code, and their sources and links as numbered footnotes with titles and URLs. Everything is drawn in the terminal's own colours, on its own background, never a painted one. The composer's edge wears the rainbow in ANSI colours always, as the web's does: still at rest, flowing while an answer is written (still with the desktop app's reduce motion setting), dimmed while you can't ask, and yellow while a change or a question waits for you; without colour it's plain, and bold while it works; it says why when you can't ask (out of credits, nothing connected), and the model shows on its edge. When the daemon isn't running, the computer isn't paired, or chats aren't allowed, the screen says what to do, and otherwise one word at the top right says when something needs you.

## The composer works like Claude Code's

Slash commands, listed as you type `/`, do what the web's buttons and menus do: `/model` picks from the models your plan offers (each with its rate, and the reason when one can't be used now), `/project` starts the next chat in a project, `/attach` sends a file with the next question, and `/retry`, `/branch`, `/rename`, `/delete` and `/share-chat` act on the open chat where the server's `can` allows them. Questions keep their history between runs, and the composer takes several lines.

While an answer is written, the composer stays open, as on the web: Enter sends a message the answer takes at its next step, and Alt-Enter one that waits for it to end and becomes the next question. They wait after the conversation as quiet dashed bubbles on the right, tagged "Queued" or "After this answer", under the sender's name when someone else in a project chat sent them; Alt-Up (or `/unqueue`, or a click on the ✕) takes your latest back into the composer. Stopping the answer leaves them waiting, and the next question takes them in first. The model and web search stay as they are until the answer ends. A server from before the queue still says the chat is busy.

When an answer stops for you, the chat asks right there, in place of the web's cards: approve or deny a change (with what to do instead), or fill in a connected service's question and send or decline it. Only the person who drove that turn decides; others see whose answer the chat waits for.

Files are read by the TUI, not the daemon: the daemon is sandboxed to the shared folders, so the TUI sends a file's bytes over the control socket and the daemon uploads them, once, when you attach it.

A server from before these calls answers them with a sentence saying what it can't do yet; the chats work as before.

## Left out for now

A tool's own view (MCP Apps) is still only in the browser.

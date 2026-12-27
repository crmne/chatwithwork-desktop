# Chat with Work Desktop: control API, version 1

The daemon (`cww daemon run`) listens on a local control channel. The `cww` command line, the `cww` terminal UI and the settings app all use it to read the daemon's state, pause it, manage shared folders (and whether Chat with Work may change files in them) and follow the audit log. This document is the contract for those clients. The tunnel to Chat with Work is a different protocol; see [PROTOCOL.md](PROTOCOL.md).

Nothing here is reachable from the network or from other users on the machine.

## Contents

1. [Where it listens](#1-where-it-listens)
2. [Who may connect](#2-who-may-connect)
3. [Framing](#3-framing)
4. [Requests](#4-requests)
5. [Events](#5-events)
6. [When the daemon isn't running](#6-when-the-daemon-isnt-running)
7. [Versioning](#7-versioning)
8. [Using it from Rust](#8-using-it-from-rust)

## 1. Where it listens

| Platform | Endpoint |
|---|---|
| Linux | Unix socket `$XDG_RUNTIME_DIR/cww/cww.sock`, or `~/.local/state/cww/cww.sock` without `XDG_RUNTIME_DIR` |
| macOS | Unix socket `~/.local/state/cww/cww.sock` (macOS has no `XDG_RUNTIME_DIR`) |
| Windows | Named pipe `\\.\pipe\cww-<hash>`, where `<hash>` is the first 8 bytes, in hex, of SHA-256 of the lowercased runtime directory (`%LOCALAPPDATA%\cww\run`) |

With `CWW_HOME=/dir`, the socket is `/dir/run/cww.sock` (on Windows, the pipe hash is taken from `\dir\run`). When a Unix socket path would be longer than 100 bytes, the daemon uses `/tmp/cww-<uid>-<hash>/cww.sock` (or the same name under a short `XDG_RUNTIME_DIR`) instead.

Clients shouldn't hard-code any of this. `cww status --json` doesn't print the endpoint, but the Rust function `cww::paths::Paths::from_env()?.socket_path()` computes it exactly as the daemon does, and other languages can follow the table above.

## 2. Who may connect

- **Linux and macOS:** the socket is mode `0600` inside a `0700` directory. The daemon also checks the peer's UID (`SO_PEERCRED` / `getpeereid`) and drops connections from any other user.
- **Windows:** the pipe is created owned by the current user and with a protected DACL that grants access to that SID only (`O:<SID>D:P(A;;GA;;;<SID>)`), and remote clients are rejected. The daemon identifies each client by impersonating it at identification level (`ImpersonateNamedPipeClient`) and refuses other users. Clients SHOULD check that the pipe is owned by their own SID (`GetSecurityInfo`, `OWNER_SECURITY_INFORMATION`) before sending anything, and SHOULD open the pipe with `SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION` so the server can't impersonate them. The Rust client does both.
- Only one daemon can listen at a time. A second one fails with "another cww daemon is already running".

There is no authentication beyond this: any process running as the user can drive the daemon, just as it could edit `config.toml`.

## 3. Framing

- UTF-8 JSON, one object per line, each line ending in `\n`. A request line is at most 16 KiB, except uploads and dictation (up to 25 MB of binary data), and instruction counts/edits (up to 100,000 bytes of text, with room for JSON escaping).
- The client sends a request object with a `cmd` field. The daemon answers with exactly one response line, in order. A connection can carry any number of requests.
- A successful response has `"ok": true` plus the fields listed below. A failure is `{"ok": false, "error": "<message for a person>"}`.
- A malformed request gets `{"ok": false, "error": "bad request: ..."}` and the connection stays open.
- The daemon closes a connection after 5 minutes without a request (subscriptions excepted).
- `subscribe` is different: after its response, the connection only carries events (section 5) until either side closes it.

```
→ {"cmd":"status"}
← {"ok":true,"protocol":1,"version":"0.1.0","connection":{...},"roots":[...],...}
→ {"cmd":"pause"}
← {"ok":true,"paused":true}
```

## 4. Requests

### `hello`

```json
{"cmd": "hello"}
```

```json
{"ok": true, "protocol": 1, "version": "0.1.0", "platform": "macos", "pid": 4242}
```

`platform` is `linux`, `macos` or `windows`. Clients should check `protocol` first (section 7).

### `status`

```json
{"cmd": "status"}
```

```json
{
  "ok": true,
  "protocol": 1,
  "version": "0.1.0",
  "platform": "linux",
  "pid": 4242,
  "paired": true,
  "server": "https://chatwithwork.com",
  "device_id": "42",
  "proxy": { "url": "http://alice:***@proxy.example:3128", "source": "config" },
  "paused": false,
  "sandbox": { "kind": "landlock", "state": "enforced" },
  "connection": {
    "connection": "connected",
    "since": "2026-09-25T08:14:03Z",
    "last_error": "connection reset by peer"
  },
  "config_file": "/home/carmine/.config/cww/config.toml",
  "audit_file": "/home/carmine/.local/state/cww/audit.jsonl",
  "roots": [
    {
      "id": "work-docs",
      "label": "Work docs",
      "available": true,
      "index": "ready",
      "indexed_files": 1532,
      "local_path": "/home/carmine/Documents/Work",
      "writable": false
    }
  ]
}
```

- `connection.connection` is `not_paired`, `connecting`, `connected`, `offline` or `revoked`. `since` is when it last changed. `last_error` is the most recent problem and may be absent. `revoked` also means a pairing with no credentials left to sign in with: only signing in again gets it back. A failed read of the credential store is `offline`, and retried.
- `server` and `device_id` are `null` until the computer is paired.
- `proxy` is the HTTP proxy the daemon reaches the server through, or `null` for a direct connection (or when the setting is invalid; `connection.last_error` says why). `url` never contains the password, which is replaced by `***`. `source` is `config` or the environment variable it came from, such as `HTTPS_PROXY`.
- `sandbox.kind` is `landlock`, `seatbelt` or `none`; `sandbox.state` is `enforced`, `partial` (an older kernel enforces some of the rules), `off` or `unavailable`, with a `detail` when it isn't enforced.
- `roots[].index` is `pending`, `indexing`, `ready`, `error` or `disabled`. During the first pass, `indexed_files` counts files seen so far. A folder whose first pass ended before, at the same path, is `ready` with its count from the moment the daemon starts again (allowing changes in a folder restarts it under a new sandbox), while the daemon checks it quietly for what changed meanwhile; a pass cut short is never counted, and the folder is indexed from the start. `available` is false when the folder is missing, for example on an unmounted drive.
- `local_path` is the absolute path. It is shown to the local user only and never sent to Chat with Work.
- `writable` is true when the user allowed changes in the folder (see `roots_writable`).
- `bots` lists the Chat with Work bots the folder is shared with (see `roots_bot`), empty when none.
- `allows_commands` is there when commands run in the folder (see `roots_commands`), with `network` (the internet and the local network) and `network_access`: `none`, `local` (this computer's own services) or `internet` (everything, local services included). On Windows a folder is `none` or `internet`. `reach` lists the exact local-network addresses (`ip:port`) its commands may reach besides, only here, never to the server (see `roots_reach`).
- `unattended_asks` lists the bots asking, about a folder lent to them, to run their commands unattended (`"kind": "unattended"`) or to run Claude Code with this computer's sign-in (`"kind": "claude_code"`), and Chat with Work asking to think with an agent's own sign-in (`"kind": "plan"`, `root` the agent, `bot` empty for the owner's own chats, `folder` the agent's name), waiting for the person (see `roots_unattended_answer`), empty when none: `{"root": "app", "folder": "App", "bot": "42", "kind": "unattended", "name": "Issue fixer", "asked_at": "2026-11-04T10:00:00Z", "expires_at": "2026-11-05T10:00:00Z"}`. `folder` and `name` are this computer's own names for the folder and the loan, never the server's words.
- `commands_with_changes` is `true` from 0.16.1, whose `roots_commands` takes `with_changes`; absent, a client asks for changes first.
- `read_budget` is there when the folder has a read budget of its own that counts (see `roots_read_budget`): the characters a chat may read from it per rolling hour. It's absent while no hourly read limit is set.
- `commands` is `null` except on Windows, where it says whether commands can run here: `{"available": true, "sandbox": "process_container", "drives": [{"root": "C:\\", "prepared": false}]}`, or `{"available": false, "detail": "commands need Windows 11 24H2 or later, ...", "drives": [...]}`. `drives` are the system's drive and the drives of the folders that allow commands; `prepared` is false where sandboxed programs can't see the top of the drive yet, which Node.js and cmd's `dir` need (`cww roots prepare-commands`, [docs/commands.md](docs/commands.md#windows)).

### `pause` and `resume`

```json
{"cmd": "pause"}
```

```json
{"ok": true, "paused": true}
```

While paused, every tool call from Chat with Work is refused with the `paused` error, and the commands running in shared folders (`commands`) are stopped. The state is saved in `config.toml` and survives restarts. `resume` answers `{"ok": true, "paused": false}`.

### `reload`

```json
{"cmd": "reload"}
```

Re-reads `config.toml`: roots, deny list, limits and pairing. Answers `{"ok": true, "restarting": false}`. Use it after editing the file by hand; the other requests reload on their own. `restarting: true` says the worker is restarting under a sandbox that fits the new folders: it stops the commands it runs, and the next one answers `status` with another `pid` once it's ready, usually within a second.

### Pairing

There is no pairing request: pairing stores a new device key in the user's keychain, which the sandboxed daemon shouldn't do, so clients pair on their own side and then send `reload`. `cww login`, the terminal UI and the desktop app all do it the same way, with `cww::auth::start_login`: it asks the server for a code (PROTOCOL.md section 4), `PendingLogin::browser_url` gives the approval page to open (only a page on that server), and `PendingLogin::wait` polls until approval, then saves the key, the refresh credential and the server in `config.toml`. The daemon connects after the `reload`. To forget a pairing, clients call `cww::auth::logout` (like `cww logout`) and send `reload`.

A program that isn't the `cww` binary, such as the desktop app, runs `cww login --json [--server URL] [--name NAME] [--no-browser] [--no-daemon]` instead, so the key is created by the same binary that later reads it (on macOS, a keychain item created by another program would make the daemon ask for permission). It prints one JSON object per line and never asks anything:

```json
{"event": "code", "user_code": "WDJB-MJHT", "verification_uri": "https://chatwithwork.com/device", "verification_uri_complete": "https://chatwithwork.com/device?user_code=WDJB-MJHT", "browser_url": "https://chatwithwork.com/device?user_code=WDJB-MJHT", "device_name": "carmine-mbp", "fingerprint": "3sQ2…", "opened": true}
{"event": "paired", "server": "https://chatwithwork.com", "device_id": "42", "daemon": "reloaded"}
```

or `{"event": "error", "error": "..."}` and exit status 1. `browser_url` is `null` unless the page is on the server being paired with. Like `cww login`, the command opens it in the browser unless `--no-browser` is given, and `opened` says whether it did. Killing the process cancels the pairing. On success it starts the daemon the way `cww login` does: a running daemon gets `reload`, and otherwise the per-user service is installed, which starts it now and at every login (not with `--no-daemon`). `daemon` says what happened: `reloaded`, `started`, `not_running` (with `--no-daemon`), or `failed`, with `daemon_error` saying why. The pairing is saved even then, and the exit status is 0. Whatever the service manager prints goes to stderr, so stdout only ever carries these lines. `cww logout` forgets the pairing the same way.

### Independent organization sign-ins

Desktop clients run `cww login --organization --json` (with the same server,
browser and daemon options above). Its `paired` event also includes the public
saved `organization` metadata and local sign-in ID, never credentials. Without
`--json`, this flow prints the approval instructions and organization name.
`cww logout --organization ID` forgets only that sign-in. The default `login`
and `logout` still manage the original folder pairing.

`cww::auth::start_organization_login` and `PendingLogin::wait_for_organization`
create a fresh, chat-only grant. They never edit the primary folder pairing or
its key. Saved grants live in `organizations.json`; keys and refresh credentials
have their own keychain namespaces or private files. Old servers that return a
folder scope for this flow are refused.

The service parent keeps one chat runtime per saved grant, including while no UI
is open. Resolve its control endpoint with `SavedOrganization::runtime_paths`
and `Paths::socket_path`. A connection stays bound to that grant for its whole
lifetime; switching an app's selection must create a new client, clear foreground
presence and discard old UI responses. Never redirect queued requests to a new
organization's socket.

These runtimes have separate tokens, chat subscriptions and native notification
sessions. They run in the unsandboxed service parent, with no shared roots,
filesystem RPC service or folder-management requests. The primary confined
worker continues serving only the original folder pairing. General and folder
settings still use the primary installation. `status` adds `chat_only` and,
for these runtimes, an `account` object containing its ID, name and role.

The parent notices saved-grant changes within two seconds. Forgetting a grant
stops its runtime and native notification session. Changes to the shared proxy
restart the chat runtimes with the new setting. A missing or invalid grant list
stops them until a valid list is available again.

### The order of changes

The requests that change this computer's settings are made one at a time, and a folder's changes keep the order the daemon received them in. One that would give a folder more than it has (changes, commands, a network, an address, a loan or more for a loan) and reaches its edit after a request about that folder received later was already made, even one that changed nothing, is refused with the code `stale` instead of being made after it, so a change that stalled (a client gives up after 30 seconds on Linux and macOS) can never undo a later one: an On sent before an Off never ends on. A change that gives less is always made, and requests about other folders, or a folder's name, never hold one back. A client that gets `stale` reads `status` and asks again.

### `roots_add`

```json
{"cmd": "roots_add", "path": "/home/carmine/Documents", "label": "Documents"}
```

| Field | Type | Notes |
|---|---|---|
| `path` | string, required | An absolute path to an existing folder. It is resolved to its canonical form. |
| `label` | string | Shown to Chat with Work. Defaults to the folder name. 80 characters at most. |
| `follow_symlinks` | bool | Default false. Follow links that stay inside the folder. |
| `i_know` | bool | Default false. Allow `/`, the home folder, whole drives and system folders. Clients should only set it after asking the user. |
| `writable` | bool | Default false. Allow changes in it from the start (see `roots_writable`). Clients should only set it after asking the user. |

```json
{
  "ok": true,
  "root": { "id": "documents", "label": "Documents", "path": "/home/carmine/Documents", "follow_symlinks": false, "writable": false }
}
```

The rules are the same as `cww roots add`. Errors include: the folder doesn't exist, is already shared, matches the deny list, or is too broad (the message says why and mentions `--i-know`; a GUI should phrase its own confirmation). The daemon saves `config.toml`, starts indexing the folder, and writes a `root_added` audit entry.

### `roots_remove`

```json
{"cmd": "roots_remove", "root": "documents"}
```

`root` is an ID, a path, or a label that matches exactly one root. Answers with the removed `root`. Its documents are dropped from the index, and a `root_removed` audit entry is written, with `via` when the request names where it was asked: `app` (the app's own settings), `page` (a Chat with Work page in the app's window), `cww` (the command) or `tui` (the terminal UI). The client says it; any same-user client could remove the folder anyway, so it records, never authorizes. `bots`, when given, lists the IDs of the bots the person was told it's lent to (`[]` where nobody was asked): the daemon checks it in the same config edit as the removal and refuses when the folder is lent to others by then, so a removal never stops a bot it didn't name. The app sends it from a page and from its own settings.

### `roots_writable`

```json
{"cmd": "roots_writable", "root": "documents", "writable": true}
```

Allows changes in a shared folder (`writable: true`), or makes it read-only again (`false`). `root` is an ID, a path, or a label that matches exactly one root. Allowing changes in the home folder, a folder that holds it, a whole drive or a system folder is refused (the message says why and mentions `--i-know`) unless the request has `"i_know": true`, which clients should only send after asking the user, even when the folder was shared with `i_know`. While a folder allows changes, Chat with Work can create, edit, move and delete files in it with the change tools (PROTOCOL.md section 8.7), each approved by the person in Chat with Work, with old versions and deleted files kept in the system trash. Clients should say that, and ask, before turning it on; turning it off needs no question, and takes effect at once: the daemon refuses every later change in the folder before it answers, even when it then restarts under a new sandbox. Only this channel and `config.toml` can change it, never the server.

Answers with the updated `root` and writes a `root_changes_allowed` or `root_changes_stopped` audit entry. With the sandbox on, the daemon restarts under rules that give exactly the folders that allow changes (and their trash) write rights, and reconnects within a second; without it, it reconnects so the server lists the tools again. `cww roots allow-changes <root> [--i-know]` and `cww roots deny-changes <root>` do the same from the command line.

### `roots_commands`

```json
{"cmd": "roots_commands", "root": "app", "commands": true, "network": false}
{"cmd": "roots_commands", "root": "app", "commands": true, "network": false, "local_services": false}
{"cmd": "roots_commands", "root": "app", "commands": true, "with_changes": true}
```

Allows commands in a shared folder that allows changes (`commands: true`), or stops them (`false`), and whether they may use the network. Refused in a folder that doesn't allow changes, unless `with_changes` (from 0.16.1) allows changes there too, in the same edit, for a client that asked the person for both (the app's "Let Chat with Work change files and run commands in …?"; it's audited as `root_changes_allowed` and `root_commands_allowed`), and on a Windows without the process containers commands run in (Windows 11 24H2 with the August 2026 update and later; `status` says, in `commands`). While a folder allows commands, Chat with Work can run one line of shell there with `run` (PROTOCOL.md section 8.15), in a sandbox that can change only that folder ([docs/commands.md](docs/commands.md)): each command approved by the person in Chat with Work (the web or its apps, never on this computer), or run without asking in a chat where they chose "Allow everything" as the permission mode. A compromised server could run commands in folders that allow them. Clients should say that, and ask, before turning it on, and before widening its network (to local services, or to the internet); turning it off, and narrowing its network, need no question. Stopping commands stops those running there. Making the folder read-only (`roots_writable`) stops its commands too. Only this channel and `config.toml` can change it, never the server.

`network` is the folder's internet: the internet and the local network, this computer's own services with them. `local_services` (from 0.16.0) lets its commands reach this computer's own services without the internet: its loopback, its own addresses and its containers' networks, never the ports that would let a command out of its sandbox ([docs/commands.md](docs/commands.md)). It's on by default, also for folders that allowed commands before 0.16.0; absent keeps it as it is. Together they make the folder's level, `none`, `local` or `internet` (`network_access` in `status`), which the app and `cww` call None, Local services, and Local services and the internet. Turning either on widens what commands reach, so clients ask first; turning one off needs no question.

Answers with the updated `root` and writes a `root_commands_allowed` or `root_commands_stopped` audit entry, naming the level; the daemon reconnects so the server lists the tools again. `cww roots allow-commands <root> [--network|--internet] [--no-local-services]` and `cww roots deny-commands <root>` do the same from the command line.

### `roots_local_services`

```json
{"cmd": "roots_local_services", "root": "app", "on": true}
```

Lets a folder's commands reach this computer's own services (`on: true`), or not. Refused where commands aren't allowed. Answers with the updated `root` and writes a `root_local_services_changed` audit entry. `cww roots local-services <root> on|off` does the same. Clients ask before turning it on.

### `roots_reach`

```json
{"cmd": "roots_reach", "root": "app", "address": "192.168.1.20:5432"}
{"cmd": "roots_reach", "root": "app", "address": "192.168.1.20:5432", "remove": true}
```

Lets a folder's commands reach one exact address and port on the local network besides its level (`reach` in `status`), or stops (`remove: true`). Only private, link-local, shared (100.64.0.0/10) and unique local addresses: this computer's own need local services, and an internet address the internet. Ports that would let a command out of its sandbox are refused. Adding is refused where commands aren't allowed. Answers with the updated `root` and writes `root_reach_allowed` or `root_reach_removed`. `cww roots reach <root> <ip:port> [--remove]` does the same; `cww roots` and `cww status` list the entries. Never sent to the server.

### `roots_reach_answer`

```json
{"cmd": "roots_reach_answer", "root": "app", "host": "172.17.0.4", "port": 5432, "bot": "42", "once": false, "allow": true}
```

The person's answer, in the app's own dialog, to a page's `computer.allowReach` ([docs/desktop-app.md](docs/desktop-app.md#this-computer)). The daemon places `host` itself, from this computer's own networks: this computer (its loopback, its own addresses, its containers' networks), the local network, or the internet. With `allow: true` and `once: false` it widens the folder for good: this computer turns `local_services` on, the local network adds `host:port` to `reach`, and the internet turns the folder's `network` on. With `once: true` the next command in the folder (the bot's, when `bot` is given) gets that destination alone, or the internet for an internet address, held in memory until that command ends or for 30 minutes. With `allow: false` it changes nothing. Answers `{"allowed": true}` or `{"declined": true}` and writes `root_reach_allowed` or `root_reach_declined`. Refused where commands aren't allowed, and for a port that would let a command out of its sandbox. The app also sends `device` (`status`'s `device_id` when it asked) and `path` (the folder's), and an answer for another pairing or a folder that took the ID meanwhile is refused (`stale`); a permanent answer checks again, in the same edit, that the folder still allows commands and is still lent to `bot`. On macOS and Windows a local-network address is given as the internet, and on Windows this computer's own services aren't given at all.

### `coding_look`

```json
{"cmd": "coding_look", "bot": "42", "repository": "acme/app"}
```

What the app's window shows before it asks to let a bot code here (`docs/coding-computers.md`, "One yes"): `agents`, each with `agent`, `name`, `installed`, `signed_in`, `billing` and `sign_in_hint`; `reaches`, whether the person's Git login reaches `repository`; `needs` (from 0.16.0, only when this computer has the repository's copy already), what its code reaches: `services` (`name`, `host`, `port`, `where`, `from`), `internet`, `installs` and `internet_from`; and `root`, a folder already lent to the bot with commands on. Changes nothing, and holds no token.

### `coding_allow`

```json
{"cmd": "coding_allow", "folder": "/home/ana/bots", "bot": "42", "name": "Issue fixer", "agent": "codex", "owner": "acme", "repository": "acme/app"}
```

The person's Allow in that window. With `folder` (or `root`, one already shared), it shares it with changes, commands, local services and the internet, lends it to `bot`, gives its runs `agent`'s sign-in, and records `owner` on the loan. With `repository` (from 0.16.0), it also adds each local-network address that repository's files name to the folder's `reach`, read by this computer from its copy of the repository, if it has one. Writes `root_bot_coding_allowed`. Only a same-user client reaches it, never the server.

### `coding_check`

```json
{"cmd": "coding_check", "root": "bots", "dir": "app", "command": "bin/rails test", "bot": "42"}
```

`cww coding setup`'s proof: starts one command in a shared folder that allows commands, as the bot `bot`'s run would start there, with its Claude Code sign-in where its loan allows it, and answers its status at once (as `run` does, PROTOCOL.md 8.15). Follow it with `commands` and `command_output`; stop it with `command_stop`. Refused where the folder doesn't allow commands. Writes a `coding_check` audit entry with the command line. Only a same-user client reaches the control socket, and such a client could run the command itself.

### `plans` and `plans_allow`

```json
{"cmd": "plans"}
{"cmd": "plans", "bot": "42"}
{"cmd": "plans_allow", "agent": "codex", "allow": true}
{"cmd": "plans_allow", "agent": "claude", "bot": "42", "allow": false}
```

Thinking with this computer's own ChatGPT (Codex) sign-in as a chat's model, only where `[plans] offer_codex = true` was set by hand (Claude Code only where `[plans] offer_claude = true` was) ([docs/own-plans.md](docs/own-plans.md), PROTOCOL.md 7.2.2). `plans` answers what the server's `plans` does: `{"plans": [{"agent", "name", "installed", "signed_in", "billing", "chats", "bot", "unavailable"}]}`, with `bot` the yes for the bot asked about (`null` without one). `plans_allow` gives the yes (`allow: true`) or takes it back, for this computer's owner's own chats, or with `bot` for that bot; `agent` is `codex` or `claude_code` (`claude` too). It's `[plans.<agent>]` in `config.toml`, takes effect at the next step, writes `plan_allowed` or `plan_withdrawn` when it changes something, and answers `{"agent", "bot", "allowed"}`. Taking it back also answers a request for it that waits. Clients should say what a yes gives before sending one (the app's dialog: "Let Chat with Work use your ChatGPT plan for your chats?"); taking it back needs no question. `cww plans [--json]` and `cww plans allow <codex|claude> [--bot 42] [--off]` do the same from the command line. Only a same-user client reaches it, never the server, which can only take a yes back (`withdraw_plan`, PROTOCOL.md 7.2.2).

### `roots_read_budget`

```json
{"cmd": "roots_read_budget", "root": "app", "read_budget": 5000000}
```

Gives a shared folder a read budget of its own (`read_budget`: the characters a chat may read from it per rolling hour), or puts it back on the limit every folder shares (`null`). Reading has no hourly limit by default, and then the value is kept but does nothing: it raises `[limits] read_chars_per_chat_hour` or `read_chars_per_hour`, so it counts only once one is set. `root` is an ID, a path, or a label that matches exactly one root. The budget is from the shared per-chat limit (`read_chars_per_chat_hour`, or 1 when that's off) to 20,000,000; anything else is refused. Reads from the folder (`read`, `grep`, `glob`, the diffs of dry runs of `write`, `edit` and `patch`) then count against a per-chat budget of that size and an all-chats budget of twice it, for that folder alone, instead of the shared ones (PROTOCOL.md section 10); `read_bytes` keeps its own byte limit, if one is set. It suits a folder worked in a lot, such as code. Clients can offer it as a choice (the shared limit, 10 million or 20 million characters an hour) without asking first: it only lets more of a folder already shared be read in an hour. Only this channel and `config.toml` (`read_budget` on the root) can change it, never the server.

Answers with the updated `root` and writes a `root_read_budget_set` audit entry; `roots` and `status` report the budget on the folder. `cww roots read-budget <root> <characters|default>` does the same from the command line.

### `roots_bot`

```json
{"cmd": "roots_bot", "root": "app", "bot": "42", "name": "Issue fixer", "lent": true, "unattended": false}
```

Shares a folder with a Chat with Work bot (`lent: true`), or stops sharing it (`false`), and says whether the bot's commands there may start without a person approving each one (`unattended`). `bot` is the bot's ID, the number in its address in Chat with Work (`/bots/42`); `name` is shown only here, to recognize it, and is kept when left out. Sharing again replaces the grant, so the same request changes `unattended`. `unattended: true` is refused where the folder doesn't allow commands. While a folder is shared with a bot, that bot's chats reach it as the folder allows (PROTOCOL.md 7.2.1), and no other folder: reads, changes where changes are allowed, and commands where commands are allowed, each change and command approved in Chat with Work unless the bot's own policy there, and for commands this loan, let it run. Clients should say that, and ask, before sharing a folder or turning `unattended` on; stopping needs no question, and takes effect at the next call. Only this channel and `config.toml` can change it, never the server.

Answers with the updated `root`, whose `bots` lists its loans (`id`, `name`, and `unattended` when true), and writes a `root_bot_lent` or `root_bot_withdrawn` audit entry. `status` lists each root's `bots` the same way. Stopping commands in a folder (`roots_commands`) or making it read-only (`roots_writable`) turns every loan's `unattended` off there. `cww roots share <root> <bot> [--name <name>] [--unattended]` and `cww roots unshare <root> <bot>` do the same from the command line; `cww status` lists the loans under each folder.

A loan's `claude_login` (shown when true) gives the bot's commands there this computer's own Claude Code sign-in (`~/.claude`, and `~/.claude.json` except on Windows, and on macOS the login keychain); only `cww coding setup`, `cww coding allow <root> <bot> [--off]`, and a yes to a bot's request (`roots_unattended_answer` with `"kind": "claude_code"`, `cww roots allow --claude-code`) change it, and it ends with commands or changes in the folder, as `unattended` does ([docs/coding-computers.md](docs/coding-computers.md)).

The desktop app lists these grants in Shared folders. Selection and unattended command controls live in the bot’s computer integration, in an app-owned settings pane; native confirmation is required to widen access. The old `lend` and `stop-lending` CLI names remain hidden aliases.

### `roots_unattended_answer`

```json
{"cmd": "roots_unattended_answer", "root": "app", "bot": "42", "allow": true}
{"cmd": "roots_unattended_answer", "root": "app", "bot": "42", "allow": true, "kind": "claude_code"}
```

A dialog also sends the `asked_at` of the request it showed, and the answer is refused if the request waiting now was made at another time, so it never reaches one that took its place.

With `"kind": "plan"` it answers a request to think with an agent's own sign-in (`ask_plan`, PROTOCOL.md 7.2.2): `root` is the agent (`codex` or `claude_code`) and `bot` the bot's ID, or `""` for this computer's owner's own chats. `allow: true` does what `plans_allow` does; `allow: false` writes `plan_declined`. The app's dialog says "Let Chat with Work use your ChatGPT plan for your chats?" (or "...for Issue fixer?", the name a loan here gave the bot, else "Bot 42"), with Allow and Deny.

With `"kind": "claude_code"` it answers a request for Claude Code (`ask_claude_code`): `allow: true` does what `cww coding allow <root> <bot>` does and writes `root_bot_claude_code_allowed`; `allow: false` writes `root_bot_claude_code_declined`. The app's dialog for it says "Let Issue fixer run Claude Code in App?" and what that gives the bot's runs, with Allow and Deny; `cww roots allow` and `decline` take `--claude-code`. Without `kind`, it's a request for unattended commands, as below.

The person's answer to a bot's request to run its commands unattended in a folder lent to it, which Chat with Work can make with `ask_unattended` (PROTOCOL.md 7.2.1) but never grant. `allow: true` does what `roots_bot` with `lent: true, unattended: true` does, keeping the loan's name, and answers the same way, with a `root_bot_lent` audit entry; `allow: false` drops the request and writes `root_bot_unattended_declined`, answering with the `root`. Refused when no request from that bot is waiting for that folder: requests last 24 hours, and sharing again with `unattended`, stopping, or turning the folder's commands off answers them too. `status` lists the requests waiting in `unattended_asks`.

The desktop app asks the person in a dialog of its own, one request at a time ("Issue fixer asks to run commands in App without asking each time. They still run in the folder's sandbox and are recorded. Allow?", Allow or Not now), while it's subscribed with the `asks` topic; while no client is, the daemon shows a system notification that says to open the app. `cww roots requests` lists the requests, `cww status` shows each under its loan, `cww roots allow <root> <bot>` allows one (the same request, so it's recorded) and `cww roots decline <root> <bot>` turns it down. Pairing with another server drops every request. Settings pages can't send this request.

### Printers

```json
{"cmd": "printers"}
{"cmd": "printers_add", "queue": "Office_Brother", "label": "Office Brother", "chats": true}
{"cmd": "printers_remove", "printer": "office-brother"}
{"cmd": "printers_bot", "printer": "office-brother", "bot": "42", "name": "Door list", "lent": true, "unattended": false}
```

`printers` answers `system` (what this computer's CUPS or spooler has: `queue`, `default`, `state`, `duplex`, `color`), `printers` (those Chat with Work may use: `id`, `queue`, `label`, `chats`, `bots`), `pages_left_today` and `pages_per_day`. `printers_add` allows one of the system's, for this person's chats where `chats` is true (adding it again changes `label` and `chats`), `printers_remove` stops it for chats and bots alike, and `printers_bot` lends it to a bot or stops, with `unattended` letting that bot print there without anyone approving each job. Each changes `config.toml`, writes a `printer_allowed`, `printer_removed`, `printer_bot_lent` or `printer_bot_withdrawn` audit entry, and reconnects, so the server lists the tools again. `status` lists `printers` the same way. `cww printers`, `cww printers add`, `remove`, `share` and `unshare` do the same from the command line. See docs/printing.md.

### Browser

The browser settings (docs/browser.md), and the connection the extension's native messaging host makes. Only this channel and `config.toml` change them, never the server.

```json
{"cmd": "browser"}
```

```json
{"ok": true, "browser": {"enabled": true, "changes": false, "ask_before_actions": true, "scripts": false, "stopped": false, "sites": ["github.com"], "all_sites": false, "blocked_sites": [], "bots": [],
  "connected": true, "extension": {"origin": "chrome-extension://ehjfihpogoacjodjnanclodinjnnpmcp/",
  "version": "0.1.5", "site_policy_version": 2, "engine_protocol": 1, "uploads": true, "scripts": true, "file_access": false, "browser": "Chrome 141", "stopped": false, "since": "2026-10-22T08:14:03Z"}}}
```

`status` carries the same object as `browser`. `extension` is `null` while no browser is connected; its `stopped` is true while the person pressed Stop in the extension. `uploads` says the extension can hand files to upload fields (0.1.5 and later), and `file_access` whether the browser's "Allow access to file URLs" switch for it is on, which uploads need; only the person can turn it on, at `chrome://extensions`. The extension's `scripts` says it relays `browser_script` runs through its filter.

| Request | Does |
|---|---|
| `{"cmd": "browser_enabled", "enabled": true}` | Offers the browser tools, or stops offering them, and reconnects so the server lists them again. Clients register the native messaging host first, with `cww::browsing::install::register` (as `cww browser enable` does): the confined daemon can't write the browsers' folders. Writes `browser_enabled` or `browser_disabled`. |
| `{"cmd": "browser_changes", "changes": true}` | Also offers the tools that act on pages (open, click, type, choose, close, save files), or only the reads. Clients should say what that means, and ask, before turning it on; turning it off needs no question. Reconnects for a new tool list. Writes `browser_changes_allowed` or `browser_changes_stopped`. |
| `{"cmd": "browser_scripts", "scripts": true}` | Also offers `browser_script` (docs/browser-scripts.md), off by default, or stops offering it. It's offered only while actions are allowed too, the installed browser engine ships its runner, and the attached extension relays scripts. Each script still needs the person's approval in Chat with Work, whatever `ask_before_actions` says, and is never offered to bots. Clients should say what that means, and ask, before turning it on; turning it off needs no question. Reconnects for a new tool list. Writes `browser_scripts_allowed` or `browser_scripts_stopped`. |
| `{"cmd": "browser_site", "site": "github.com", "allowed": true}` | Allows a site, or stops allowing it: a host (it and its subdomains, over HTTPS) or an origin (`http://localhost:3000`, exactly). Refused for anything else. Writes `browser_site_allowed` or `browser_site_removed` with the site. |
| `{"cmd":"browser_ask_before_actions","ask":false}` | Opts out of repeated browser-action approval locally. Missing configuration defaults to true. The app asks in its native dialog before false, explicitly including submissions, sends, purchases and deletes on permitted sites. True restores prompts immediately. Does not enable browsing or actions, change site rules, resume Stop, or change bot/file/command approvals. Writes `browser_automatic_actions_allowed` or `browser_approvals_required`, then refreshes the tool list. |
| `{"cmd":"browser_all_sites","all_sites":true}` | Selects all HTTP(S) sites except blocked entries; false returns to the existing allowed list. Preserves both lists. The app asks in its native dialog before true. Writes `browser_all_sites_allowed` or `browser_listed_sites_only`. |
| `{"cmd":"browser_blocked_site","site":"private.example.com","blocked":true}` | Adds a block, or removes it with false. Blocks win in both modes; bare blocked hosts cover HTTP(S), every port and subdomains, explicit origins match exactly. Removing a block needs native confirmation. Writes `browser_site_blocked` or `browser_site_unblocked`. |
| `{"cmd": "browser_stopped", "stopped": true}` | The kill switch: every browser call is refused (`browser_stopped`) and the extension detaches from its tabs at once, until `false`. Pausing the computer does the same. Writes `browser_stopped` or `browser_resumed`. |
| `{"cmd": "browser_bot", "bot": "42", "name": "Researcher", "lent": true}` | Shares the browser with a bot (its chats may use it on the same sites, each change still approved in Chat with Work), or stops. Writes `browser_bot_lent` or `browser_bot_withdrawn`. |

Each answers like `browser`. `cww browser enable|disable|allow-changes|deny-changes|allow-scripts|deny-scripts|allow|disallow|allow-all|allow-listed|block|unblock|ask|automatic-actions|stop|resume|share|unshare|status` edit `config.toml` the same way and send `reload`.

Local coding clients can list and call the same browser tools without
opening a tunnel or implementing the native-host protocol:

```json
{"cmd":"browser_tools"}
{"cmd":"browser_call","tool":"browser_read","arguments":{"tab":123}}
{"cmd":"browser_call","tool":"browser_click","arguments":{"tab":123,"ref":"e1","dry_run":true}}
{"cmd":"browser_call","tool":"browser_click","arguments":{"tab":123,"ref":"e1"},"approved":true}
```

`browser_tools` answers `{"ok":true,"tools":[...]}` with MCP tool schemas;
the list is empty while browsing is disabled. `browser_call` answers
`{"ok":true,"result":{...}}` with the MCP `CallToolResult`. Tool refusals
have `result.isError:true` and an error code in
`result.structuredContent.error`; unavailable or non-browser tool names
instead return `ok:false, code:"unknown_tool"`. The ordinary 16 KiB request
limit applies, so a script sent this way is shorter than the 20,000
characters `browser_script` takes from the server. Results include bounded
image content blocks when relevant, several for a script's screenshots.

`approved` defaults to false. Every action without it is refused with
`needs_approval`, except a dry run or when the person explicitly turned off
`ask_before_actions` locally. Automatic actions still run a checked dry run
and recheck that choice before executing. The client must show/review a separate
dry run and obtain authorization before acknowledging approval. The daemon
repeats the dry run before an approved action; an error stops execution.
Approval never changes settings or overrides site, tab, sensitive-field,
pause or stop restrictions. All calls share the daemon's existing limiter
and audit log, with fixed chat ID `local-browser` and generated request IDs.
Clients cannot set a budget ID, impersonate a bot or dispatch other MCP
tools. Chat-only organization runtimes refuse both requests. The socket's
same-user trust boundary is unchanged: local callers are responsible for
truthful per-action approval, not granted a new user authentication flow.
The CLI equivalents are `cww browser tools` and
`cww browser call TOOL --input FILE|- [--approve]`.

**`browser_attach`** is for the native messaging host only (`cww` started by the browser with the extension's origin as its argument):

```json
{"cmd": "browser_attach", "origin": "chrome-extension://ehjfihpogoacjodjnanclodinjnnpmcp/"}
```

The daemon answers `{"ok": true}` when the origin is the published extension's (or one of `[browser] extension_ids`) and no other browser is attached, or `{"ok": false, "code": "not_allowed" | "busy", "error": ...}`. After `ok`, the connection carries JSON lines both ways until either side closes it: to the extension, the policy (`{"method": "policy", "params": {"sites": [...], "all_sites": false, "blocked_sites": [], "stopped": false, "changes": false}}`, at once and on every change) and requests (`{"id": 7, "method": "read", "params": {...}}`); from the extension, answers (`{"id": 7, "result": {...}}` or `{"id": 7, "error": {"code": "site_not_allowed", "message": "..."}}`) and events (`{"event": "hello", "version", "site_policy_version": 2, "engine_protocol", "uploads": 1, "file_access", "browser", "stopped"}`, `{"event": "state", "stopped"}`). Lines from the extension may be up to 4 MiB.

Missing `all_sites` and `blocked_sites` mean false and empty. Missing hello capability means version 1. If All sites or any block is configured, the daemon requires capability 2 before forwarding any call, including dry runs. These controls are refused in chat-only organization runtimes. The remote page API exposes none of them; app-owned local settings revalidate the account before and after any widening confirmation. Daemon resume never clears the extension's independent Stop.

### `commands`, `command_output` and `command_stop`

```json
{"cmd": "commands"}
```

```json
{"ok": true, "commands": [
  {"id": "3f9a0c1d2e4b", "state": "running", "exit_code": null, "duration_ms": 8120, "output_bytes": 5120, "error": null,
   "root": "app", "folder": "App", "dir": "api", "command": "bin/rails test", "network": false, "started_at": 1792217040}
]}
```

The commands Chat with Work ran on this computer with `run` (PROTOCOL.md section 8.15): those running first, then the latest to end (the last 32 are kept until the daemon restarts). Each has its status as `run_status` gives it (`state` `running`, `exited`, `timed_out`, `stopped` or `failed`; `limit`, `cpu_time`, `processes` or `memory`, when a limit ended it), the folder by ID and label, the folder inside it it started in, its command line, whether it had the network, and when it started (Unix seconds). An empty list where commands can't run (an organization's own daemon, or a Windows that can't sandbox them). For this computer's windows only: the server never gets this list.

```json
{"cmd": "command_output", "run": "3f9a0c1d2e4b", "offset": 0}
```

What it printed, both streams as they came, from a byte `offset`, as `run_output` answers it: `{"ok": true, "id", "offset", "next_offset", "skipped", "text", "done"}`, at most `max` bytes (default and most 64 KiB). `not_found` for a command no longer kept.

```json
{"cmd": "command_stop", "run": "3f9a0c1d2e4b"}
```

Stops it and everything it started, and answers with its status; it says `stopped` once it has. Writes a `command_stopped` audit entry with the run's ID. The desktop app's chat page and `cww tui` follow these with `cww::commands::follow::Follow`, often while a command runs and every few seconds otherwise.

### `suggested_roots`

```json
{"cmd": "suggested_roots"}
```

```json
{
  "ok": true,
  "suggestions": [
    { "path": "/Users/carmine/Documents", "label": "Documents", "exists": true, "shared": false }
  ]
}
```

What to offer on first run: the user's Documents folder (the XDG user directory on Linux, `~/Documents` on macOS, the Documents known folder on Windows, which may be redirected to OneDrive). **Nothing is shared by this request.** Clients must ask the user and send `roots_add` only after an explicit yes.

### `roots_label`

```json
{"cmd": "roots_label", "root": "documents", "label": "Team documents"}
```

Changes the label Chat with Work sees. `root` is an ID; `label` is 1 to 80 characters after trimming. The ID stays the same, so paths the server already knows keep working. Answers with the updated `root` and writes a `root_labeled` audit entry.

### `deny`

```json
{"cmd": "deny"}
```

```json
{
  "ok": true,
  "builtin": [".ssh", ".gnupg", ".env*", "*.pem", "…"],
  "never_changed": [".git", ".bashrc", ".vscode", "…"],
  "extra": ["*.secret"],
  "removed": ["*.key"],
  "own_dirs": ["/home/carmine/.config/cww", "…"],
  "allow_hardlinks": false,
  "config_file": "/home/carmine/.config/cww/config.toml"
}
```

The deny list in effect, for clients to show: `builtin` is the built-in list minus the patterns under `[deny] remove`, `extra` the patterns under `[deny] extra`, and `own_dirs` cww's own directories, which are always denied. `never_changed` is the built-in list of paths that can be read but never changed, even in a folder that allows changes (version control internals, shell startup files, autostart, editor settings that run tasks), minus `[deny] remove`. Custom entries can be changed locally with `deny_extra` below. Built-in removals and hard-link policy still require editing `config.toml`; no request changes them.

### `deny_extra`

```json
{"cmd":"deny_extra","previous":null,"pattern":"Clients/Private"}
```

Adds a custom exclusion when `previous` is null, replaces the exact custom entry when both fields are present, or removes it when `pattern` is null. Validation and replacement are atomic; an invalid pattern or stale original leaves every rule unchanged. Patterns use the existing deny-list syntax, up to 512 bytes, without control characters. The response is the updated `deny` view. The daemon reloads its live reader before answering and records `exclusion_added`, `exclusion_changed` or `exclusion_removed` locally, without the pattern.

Only primary local control connections can use this. The desktop exposes it solely to the app-owned settings child, never the remote page API or tunnel tools. Before replacing or removing a pattern, the app asks in its OS dialog and validates the paired account before and after that confirmation. Adding a pattern only narrows sharing. This request cannot edit built-in removals, protected application directories, hard-link policy or never-changed rules.

### `audit_tail`

```json
{"cmd": "audit_tail", "lines": 50}
```

```json
{
  "ok": true,
  "entries": [
    { "ts": "2026-09-25T08:14:03Z", "event": "tool", "tool": "search", "query": "budget", "decision": "allowed", "results": 3, "bytes": 1840, "chat_id": "1234", "request_id": "7" }
  ]
}
```

The last `lines` entries (default 50, at most 1000), oldest first. See [Audit entries](#audit-entries).

### Chats

When the server can't be reached, only `chats` and `chat` may return a saved
copy, with `cached_at` (RFC 3339) at the top level. This is a reduced,
read-only response. Show the save time and disable all actions until the
server answers again. See [saved chats](CHAT_API.md#saved-chats).

The terminal UI's chats go through the daemon, which asks Chat with Work as this computer (PROTOCOL.md, section 12). No client ever holds a token. These requests work while the computer is paired and the owner lets it use their chats; otherwise they fail with a `code` (see [Failures with a code](#failures-with-a-code)).

```json
{"cmd": "chats"}
```

The server's list, as it sent it: `chats` (newest first, each with `number`, `title`, `state`, `project`, `mine`, `updated_at`, `created_at`, `url`, and from newer servers `model` (`{"id", "name"}`, the model the next question goes to, or null), `share` (`{"url", "expires_at"}` while it has a public link, only for the person who started it, else null) and `can` (`retry`, `branch`, `rename`, `delete`, `share`, `pin`, `move`, each true or false; without `can`, offer none of them)), `projects` (each `id`, `name`, and from newer servers `icon`, the Phosphor icon the web shows, `hq`, `all_access`, `people_count` and `url`), `account` and `user` (each with `name`), `locked_reason`, the sentence the composer shows when a question can't be asked, and from newer servers `credits` (`left`, `capacity`, `running_low`), `pins` (`projects` by id and `chats` by number, in pin order, as current as the list) and `links` (the web's `new_chat`, `chats` and `projects` pages, and `settings`, the tabs of the web's Settings this person may open, each `tab`, `label`, `icon` and `url`).

```json
{"cmd": "chat", "chat": "42"}
```

One chat: `chat`, `locked_reason`, `entries`, `approvals`, `questions` and, from newer servers, `queued`. Each entry has a `kind`: `user` (with `attachments`, each `filename`, `byte_size`, `content_type`), `activity` (a title such as "Searched Drive and Slack", `details`, `pending`, and `steps` with file names, `waiting` when the answer stopped there for the person and, reserved for a tool's own view, an optional `app` with `service` and `uri` that the server doesn't send yet), `assistant` (Markdown `content` and `sources`), or `notice` (a failure or running out of credits, with an optional `action`, `label` and `url`, its way out). Steps may also carry `tone` (`warning` when it failed), `details` (why it failed, or the reason a change was denied, whose `glyph` is `prohibit`), `badge` ("already done"), `account`, `link` (`label` and `url`, what a change made) and `plan` (`headline` and `items`, each `content` and `state`: `done`, `pending` or `removed`); an `assistant` entry may carry `answered_with`, whose sources answered it, and the chat `waiting_for_turn` (a free answer waiting for the free models) and `stopping`. The server doesn't send `account` yet. `approvals` lists the changes the answer stopped at, oldest first: `id`, `service`, `effect`, and either `decidable: true` with `summary`, `details` (`label` and `value` pairs) and `allow_for_rest_of_chat`, or `decidable: false` with `waiting_for`, the person who decides it. `questions` lists what the tools' servers asked the person while their tools run (MCP elicitation): `id`, `service`, and either `decidable: true` with `message`, `kind` (`form`, with `fields`, or `url`, a page to open with its `url` and `host`), and a `note` to show with it, or `decidable: false` with `waiting_for`. Each field has `name`, `title`, `description`, `type` (`string`, `integer`, `number`, `boolean`, or `array` to pick any of `choices`), `required`, `choices` (or null) and `default`. `queued` lists the messages sent while an answer runs, oldest first, until the answer takes them (then they're `user` entries): `id`, `content`, `steer` (true steers the running answer, shown as "Queued"; false waits for it to end, "After this answer"), `queued_at`, `author` when someone else in a project chat sent it, `attachments` (how many files) when there are any, and `unqueue_path` only on your own. Chat numbers are digits only.

```json
{"cmd": "chat_send", "text": "And Q4?", "chat": "42"}
```

Asks in chat 42, or in a new chat without `chat` (`project` puts a new chat in a project). `model` picks the model by its ID from `models` (an existing chat switches to it), and `attachments` lists files from `chat_upload` by `signed_id`; with files, `text` may be empty. Answers `{"chat": {...}}`. The optional boolean `web_search` turns web search on or off for the next question and keeps that choice on the chat; omit it to keep the existing choice. Follow the chat to see the answer. A model that can't be used fails with `model_unavailable`, and a file the server won't take with `attachment_refused`.

While chat 42's answer runs, the message waits in its queue and the answer also carries `queued` (the entry, as in `chat`'s `queued`). The optional boolean `steer` (true unless given) says whether it steers that answer or waits for it to end; `model` and `web_search` are ignored then. Files go with the message: a server that scans files checks them while it waits, and the answer takes it in once they've passed (servers before December 3, 2026 refused them with `attachment_refused` until the answer finished). A server from before the queue fails with `chat_busy`.

```json
{"cmd": "models"}
```

The models a question can be asked with: `{"default_model_id": 12, "models": [{"id": 12, "name": "Gemini 3.8 Flash", "provider": "vertexai", "description": "…", "rate": "About 3 credits per answer", "selectable": true, "reason": null}, ...]}`. `selectable: false` means a question to it would be refused now, for the `reason`. IDs may be numbers or strings; pass them back as strings. A server without the choice fails with `unsupported` and a sentence saying so.

```json
{"cmd": "decisions"}
```

Everything waiting for the owner in the paired organization, as Chat with Work's Decisions page lists it, in its order: `{"account": {"id", "name"}, "count": 3, "decisions": [...], "snooze_choices": {...}}`, `count` leaving out snoozed ones. Each decision has `key`, `kind`, `label` ("Approve a change"), `summary`, `origin`, `chat` (`number`, `title`, `project`, or null), `since`, `deadline`, `snoozed_until`, `someone_waiting`, `destructive`, `why` (`you`, `asks`, `if_nobody`, each absent when it has nothing), and `card`, the same JSON as the chat's `approvals` or `questions` entry for it, decided with `chat_approve`, `chat_deny`, `chat_answer` or `chat_decline`. Needs chats allowed, like `chats`. A server without it fails with `unsupported` and a sentence saying so.

```json
{"cmd":"model_preferences"}
{"cmd":"model_preferences_update","account":"482139075","model_id":"12"}
```

Reads or saves the same personal default as website Settings > Models. The reply
includes `account`, `email`, `preferred_model_id`, and the `models` catalog with
its effective `default_model_id`. The preference can be a currently credit-locked
model; `selectable` describes asking now, not saving a future default. Null resets
the preference. Updates require the displayed organization's external ID and a
current chat grant. Requests use the client's existing organization-bound socket.


```json
{"cmd": "chat_approve", "chat": "42", "tool_call": "12", "for_rest_of_chat": false}
{"cmd": "chat_deny", "chat": "42", "tool_call": "12", "reason": "Use the Web team"}
```

Approves or denies a change the answer stopped at (an entry of `approvals` with `decidable: true`), as the web's approval card does. `for_rest_of_chat` stops asking about that tool in this chat, where `allow_for_rest_of_chat` says it can; `reason`, at most 500 characters, goes back to the model. The answer carries on once nothing waits. Answers `{"chat": {...}}`; `already_decided` means someone decided it first.

```json
{"cmd": "chat_upload", "filename": "notes.pdf", "content_type": "application/pdf", "data": "<base64>"}
```

Uploads a file for a question. The daemon can only read shared folders, so the client reads the file and sends its bytes, base64-encoded, in `data`; files can be at most 25 MB, Chat with Work's limit, and uploads and dictation recordings may be longer than 16 KiB. The daemon keeps only the file's own name. Answers `{"signed_id", "filename", "byte_size", "content_type"}`; pass `signed_id` in `chat_send`'s `attachments`. The upload may take a while, so wait for the answer without a timeout.

```json
{"cmd": "chat_answer", "chat": "42", "tool_call": "32", "input": {"environment": "production", "days": 30}}
{"cmd": "chat_decline", "chat": "42", "tool_call": "32"}
```

Answers or declines a question from `questions`, as the web's question card does. `input` holds the form's values by field name (strings, numbers or booleans); leave it out for a `url` question once the person has opened the page. A missing required field fails with `invalid` and the server's sentence. Both answer `{"chat": {...}}`, and the answer carries on once nothing waits.

```json
{"cmd": "chat_retry", "chat": "42"}
{"cmd": "chat_branch", "chat": "42", "message": "5"}
{"cmd": "chat_rename", "chat": "42", "title": "Q3 budget"}
{"cmd": "chat_delete", "chat": "42"}
{"cmd": "chat_pin", "chat": "42", "pinned": true}
{"cmd": "chat_move", "chat": "42", "project": 7}
{"cmd": "chat_share", "chat": "42"}
{"cmd": "chat_unshare", "chat": "42"}
```

What the chat's `can` allows: answer a question again (`message`, or the latest; `{"chat"}`, or `chat_busy` while an answer is written), start a new chat with the conversation up to `message` (or all of it; `{"chat"}`, the new one), rename it (`{"chat"}`), delete it (`{}`), make its public link (`{"url", "expires_at", "chat"}`; again gives the same link 30 more days), and stop sharing it (`{"chat"}`). A server without one of these fails with `unsupported` and a sentence saying so.

`chat_pin` changes only this person's sidebar and returns `{ "pins": { "projects": [...], "chats": [...] } }`; false unpins. `chat_move` uses a project ID from the chat list, or null to make the chat private, and returns `{ "chat": {...} }`. The server requires active membership of the destination and ownership of the chat. Moving into a project retires any public link. Clients must explain the new audience before sending the request. The chat's `can.pin` and `can.move` advertise support; older servers omit them.

```json
{"cmd": "chat_unqueue", "chat": "42", "queued": "9"}
```

Takes back a message of yours from chat 42's queue, by its `id` in `queued` (digits only; offer it only where the entry has `unqueue_path`). Answers `{}`; `forbidden` for someone else's, `not_found` once the answer took it, and `unsupported` from a server without the queue.

```json
{"cmd": "chat_cancel", "chat": "42"}
```

Stops the answer being written.

```json
{"cmd": "chat_access"}
```

Asks the owner to let this computer use their chats: `{"granted": false, "requested": true, "approve_url": "https://…/settings?tab=connectors#computers"}`. Nothing is allowed until they say yes in Chat with Work.

### Workspace and instructions

These requests use the same device chat grant as conversations. The server
enforces organization membership, ownership, project access and edit roles.

| Command | Fields | Response |
| --- | --- | --- |
| `workspace` | Optional internal `project` ID | Connected services, suggested questions and instruction layers. |
| `instructions` | Optional internal `project` ID | `instructions` array with bodies, templates, revisions and limits, plus `memory` and optional current account/email/project `context`. |
| `instruction_count` | `text` | `tokens`: server tokenizer's count. |
| `instruction_update` | `layer`, optional `project`, `change` | Saved instruction and notice. `change` is `{"kind":"edit","body":"…"}` or `{"kind":"restore","revision_id":123}`. |
| `memory_preference` | `enabled` | Memory preference and entries. |
| `memory_forget` | `id` | Memory preference and remaining entries. |
| `service_pause` | `kind` (`connector`, `mcp`, `computer`), `key`, `paused` | Updated workspace. |
| `computer_remove` | `id` | Updated workspace after revocation. |
| `connectors` | `query`, optional `category` | Connector states, connection labels, categories and allowed access choices. |
| `connector_handoff` | `key`, `access` (`read` or `change`), optional `connection` (ID or `new`) | `path`: short-lived account-scoped browser handoff. |

Instruction `context` contains `account: {id, name}`, `email`, and an optional
`project: {id, number, name, archived}`. The account ID is its external nine-digit
number. Instruction writes keep the internal project ID; Office template requests
use its organization-local number. Older servers can omit this context. Clients
bind the response and any nested template request to the original organization.

Open a connector handoff only on the currently paired server. The browser must
sign in as the same identity in that organization and uses the existing vendor
OAuth form. Credentials never reach the desktop. Clients discard replies to
replaced screens and refresh service states after changes or browser sign-in.

### Notifications

Native delivery runs in the daemon's unsandboxed parent through a bounded helper
process, whether the desktop window or terminal UI is open or closed. The helper
belongs to the same installation. Notification titles and bodies are generic;
chat content and tool arguments never enter the OS notification service.

| Command | Fields | Response |
| --- | --- | --- |
| `notification_status` | None | `available`, `permission`, `connected`, `account`. Permission is `granted`, `not_determined`, `denied`, `unknown`, or `unavailable`. |
| `notification_permission` | `request` | With `false`, check quietly. `true` requests permission only after an explicit user action. Queue acceptance is not permission or delivery. |
| `notification_view` | `session`, `account`, `chat`, `visible` | Report a chat actually visible in a focused window or terminal. Session is an opaque printable identifier (at most 64 characters). Renew visibility every 30 seconds; it expires after 75 seconds. Clear it on blur, close, or account/chat change. |
| `notification_preferences` | None | Current account, chat push/email choices, browser preview preference, and other email choices. Requires the device chat grant. |
| `notification_preferences_update` | `preferences` | Updated preferences. Include the displayed `account` external ID; the server refuses a stale organization. |
| `notification_browser_link` | None | Short-lived `path` for explicit same-computer browser confirmation on the paired server. |

Linux reports permission as `unknown` because its notification service has no
permission-query API. Delivery can still be attempted. Only the helper's actual,
correlated `shown` event acknowledges an offer; queued requests, withdrawal and
permission never do. An unsuccessful delivery leaves browser fallback eligible.
Explicit browser linking deduplicates only that browser and organization. Actual
foreground visibility suppresses notifications globally, matching the website.

### Scans

The desktop app's scan page sends what it scanned through these (PROTOCOL.md, section 13). They need the computer paired and allowed to use the owner's chats, like the chat requests.

```json
{"cmd": "scan_destinations"}
```

Where a scan can go besides a new chat: `{"destinations": [{"id": 41, "name": "Mail scanner", "bot": "Mail scanner", "paused": false, "project": "Post"}]}`, the bots' scan triggers the owner may send to. An older server fails with `unsupported`.

```json
{"cmd": "scan_send", "destination": {"kind": "chat"}, "filename": "Scan 2026-10-22 14.05.pdf", "data": "<base64>", "pages": 2, "scan_id": "0f8d2c1e-4b7a-4c55-9e10-2a6b3c4d5e6f", "scanner": "Canon P-208II", "message": "What do I need to do?"}
{"cmd": "scan_send", "destination": {"kind": "trigger", "id": 41}, "filename": "…", "data": "<base64>", "pages": 2, "scan_id": "…"}
```

Sends a PDF the client made: into a new chat (`"kind": "chat"`, optionally with a `project`, and a `message` of at most 2,000 characters; answers `{"chat": {...}}` as `chat_send` does), or to a trigger from `scan_destinations` (answers `{"event": {"id", "state"}, "destination"}`). The daemon checks it's a PDF of at most 25 MB with 1 to 500 pages and a `scan_id` of 8 to 64 letters, digits and hyphens, and keeps nothing. Like `chat_upload`, the line may be longer than 16 KiB, and the answer may take a while.

### `asset`

```json
{"cmd": "asset", "path": "/assets/providers/slack-0c9450af.svg"}
```

An image the chats show, fetched from the paired server: a model's maker or a service's logo, or a file type's icon. Chat JSON gives each as `{"path", "monochrome"}` (`logo` on a chat's `model`, on `models`, on `approvals` and `questions`, and on each activity `step`; `logos` beside an activity's `services`, one each or null; `icon` on attachments, uploads and sources, null for a web page). `path` must be under `/assets/` and hold only letters, digits, `-`, `_`, `.` and `/`, never `..` or `//`; anything else fails with `invalid` before anything is fetched. The daemon asks the server's origin for it without its token, never follows a redirect, and takes only an image of at most 1 MiB. Answers `{"path", "content_type", "data"}`, the bytes in base64; `not_found` when the server has no such image. Paths are fingerprinted, so keep what comes back. `monochrome` logos are drawn as they are on light backgrounds and white on dark ones.

### `shutdown`

```json
{"cmd": "shutdown"}
```

Answers `{"ok": true, "stopping": true}`, then the daemon exits cleanly. systemd and launchd restart the daemon only after a failure, and the Windows Scheduled Task only at the next logon, so this really stops it. `cww daemon stop` sends it.

### `subscribe`

```json
{"cmd": "subscribe", "topics": ["audit", "status"]}
```

`topics` defaults to `audit` and `status`. The response is `{"ok": true, "topics": [...]}`, and from then on the connection carries events. Send nothing else on it.

To follow a chat, subscribe to the `chat` topic with its number:

```json
{"cmd": "subscribe", "topics": ["chat"], "chat": "42"}
```

The daemon follows the chat on the server for as long as the connection stays open, once however many clients follow it. A refusal (not paired, a bad number) comes back as a failure with a `code` instead of `ok`.

To keep the chat list current, subscribe to the `chats` topic:

```json
{"cmd": "subscribe", "topics": ["chats"]}
```

A client that answers bots' requests for unattended commands in a dialog of its own (the desktop app) adds the `asks` topic. It brings no events; while one such client is subscribed, the daemon shows no system notification for a new request. A daemon from before 0.13.0 refuses the topic: subscribe again without it.

The daemon subscribes to the server's list channel once however many clients watch it, and leaves it when the last one hangs up. List the chats (`chats`) when it says `watching`, then apply each change as it comes. A server from before live lists never says `watching`, and a daemon from before it refuses the topic (`bad request: unknown variant`): read the list again after each change instead. Hanging up ends any subscription at once.

## 5. Events

Each event is one line with an `event` field.

**`status`**: the whole `status` result (without `ok`), sent once right after subscribing and again whenever anything in it changes: connection state, pause, roots, index progress. Changes are coalesced over about 150 ms, so a burst produces one event.

```json
{"event": "status", "status": { "protocol": 1, "paused": false, "connection": {...}, "roots": [...], ... }}
```

**`audit`**: one audit entry, as it is written to the log.

```json
{"event": "audit", "entry": { "ts": "2026-09-25T08:14:05Z", "event": "tool", "tool": "read", "path": "work-docs:plans/q3.md", "decision": "denied", "code": "denied", "reason": "this path is on the deny list (.env*)" }}
```

**`chat`**: an update of the followed chat. `update.type` is `chunk` (answer text as it's written: `message_id`, `seq`, `text`), `progress` (what the running step does: `text`), `changed` (anything else: read the chat again), or a note from the daemon: `watching` (the server follows it now, so catch up), `offline` (no connection to the server; the daemon keeps trying and says `watching` again later), `refused` (the server won't let this computer follow it), or `unsupported` (the daemon's connection speaks bare MCP, which can't follow chats). Clients order chunks by `seq` per message and ignore repeated indexes; indexes can have gaps. Older servers omit `seq`. A persisted answer replaces its chunks, and late chunks for it are ignored.

```json
{"event": "chat", "chat": "42", "update": { "type": "chunk", "message_id": 5, "seq": 3, "text": "The Q3 budget is " }}
```

**`chats`**: a change to the chat list, `update.event` being one of:

- `chat`: a chat was started (here, on the web, or by someone in a project), renamed, started or stopped being answered, switched model, got or lost its public link, or moved in or out of a project. `update.chat` is the chat's JSON, as in `chats`: put it in by `number` if it's new, else replace it, and keep the list sorted by `updated_at`.
- `removed`: chat `update.number` was deleted, or the owner can't see it any more. Drop it, and close it if it's open.
- `projects`: `update.projects` is the whole list of projects again.
- `account`: the list's header again: `account`, `user`, `credits` and `locked_reason`.
- A note from the daemon: `watching` (the server keeps the list current now: list the chats once to catch up), `offline` (no connection to the server; the daemon keeps trying and says `watching` again later), `refused` (the server won't keep it current for this computer, for example while chats aren't allowed; subscribing again asks again), or `unsupported` (the daemon's connection speaks bare MCP).

```json
{"event": "chats", "update": { "event": "removed", "number": 42 }}
```

Pins aren't streamed: they are as current as the last `chats`.

**`heartbeat`**: sent every 30 seconds on a chat or `chats` subscription while nothing else happens, so a client that stopped reading is noticed and the chat is no longer followed for it.

**`lagged`**: the client read too slowly and `missed` events were dropped. Ask for `status` or `audit_tail` on another connection to catch up; a chat follower reads the chat again, and a `chats` subscriber lists the chats again.

```json
{"event": "lagged", "missed": 12}
```

The daemon never polls to produce events, and a client that waits on a subscription uses no CPU while nothing happens.

### Audit entries

| Field | Present | Meaning |
|---|---|---|
| `ts` | always | RFC 3339, UTC. |
| `event` | always | `tool` for a tool call. Daemon events: `started`, `stopped`, `connected`, `disconnected`, `revoked`, `paused`, `resumed`, `reloaded`, `root_added`, `root_removed`, `root_labeled`, `root_changes_allowed`, `root_changes_stopped`, `root_commands_allowed`, `root_commands_stopped`, `root_read_budget_set`, `command_stopped` (from `command_stop`), `shutdown_requested`, `restarting` (to fit the sandbox to a new set of folders). |
| `tool` | tool calls | `roots`, `search`, `list`, `read`, `grep`, `glob`, `read_bytes`, a change tool (`create`, `write`, `edit`, `mkdir`, `move`, `delete`, `create_document`, `patch`; a patch has one entry per file it changed), a command tool (`run`, `run_status`, `run_output`, `run_stop`), or an unknown name the server tried. |
| `decision` | tool calls | `allowed`, `denied` or `error`. |
| `path`, `query` | when given | The tool path (`root:relative`; the source, for `move`) or search query (the pattern, for `grep` and `glob`), truncated. |
| `to` | moves | Where a `move` went. |
| `effect` | changes | What a change did: `created`, `replaced`, `appended`, `edited`, `created_folder`, `moved`, `trashed`, or `unchanged` (the folder was there); for each file of a `patch`, `edited` or `created`. |
| `dry_run` | dry runs | `true` when the call only checked a change and changed nothing. |
| `written` | changes | Bytes written to disk. |
| `trash` | changes | Where the old version, the deleted item, or the file a move replaced went in the system trash, as an absolute path on this computer. Never sent to the server. |
| `code`, `reason` | refusals and errors | A PROTOCOL.md error code and its message. |
| `results`, `bytes` | answered calls | Hits or entries returned, and bytes sent to the server. |
| `duration_ms` | tool calls | How long the daemon took to answer, in milliseconds (one decimal). |
| `chat_id`, `request_id` | tool calls | The Chat with Work chat and JSON-RPC request. |
| `detail` | daemon events | A short description, such as the server URL on `connected`. |

Unknown fields may appear later; ignore them.

### Failures with a code

Some failures carry a `code` for clients to act on, with more fields where they help:

```json
{"ok": false, "error": "Allow this computer to use your chats in Settings", "code": "chat_access_required", "requested": false, "approve_url": "https://chatwithwork.com/482139075/settings?tab=connectors#computers"}
```

| `code` | Means |
|---|---|
| `not_paired` | This computer isn't paired. |
| `revoked` | The server revoked it; pair again. |
| `unreachable` | The server can't be reached right now. |
| `unsupported` | The server has no chat API for the terminal, or not this call yet (`error` says which). |
| `chat_access_required` | The owner hasn't allowed chats (yet): `requested` says whether they were asked, `approve_url` where to answer. |
| `locked` | A question can't be asked now; `error` says why (for example, out of credits). |
| `model_unavailable` | The model asked for can't be used; `error` says why. |
| `attachment_refused` | The server, or the 25 MB limit, refused a file; `error` says why. |
| `already_decided` | Someone decided that change first. |
| `chat_busy`, `not_found`, `rate_limited`, `invalid`, `forbidden`, `bad_request` | As they say. |

## 6. When the daemon isn't running

Connecting fails: `ENOENT` or `ECONNREFUSED` on Unix, "file not found" for the pipe on Windows. Clients should then:

- Show that the daemon is stopped, and offer to start it: `cww daemon install` registers and starts the per-user service (systemd, launchd or a Scheduled Task).
- Read `config.toml` directly for roots and pairing if they need them. `cww roots add|remove|allow-changes|deny-changes`, `cww pause|resume` and `cww login|logout` all work without a daemon; they edit the file and the daemon picks it up when it starts.
- Read the audit log file directly for history.

## 7. Versioning

`protocol` is 1. It changes only when an existing request, response field or event changes meaning or disappears. New requests, fields and events are added without a bump, so clients must ignore what they don't know, and should check `hello` before relying on a request added later. An unknown `cmd` gets `{"ok": false, "error": "bad request: unknown variant ..."}`.

## 8. Using it from Rust

The `cww` crate exposes a blocking client:

```rust
use cww::control::{Client, ControlRequest, Topic};
use cww::paths::Paths;

let socket = Paths::from_env()?.socket_path();
let Some(mut client) = Client::connect(&socket)? else {
    println!("the daemon is not running");
    return Ok(());
};
let status = client.call(&ControlRequest::Status)?;
println!("{}", status["connection"]["connection"]);

// A second connection for live events.
let events = Client::connect(&socket)?.unwrap().subscribe(&[Topic::Audit, Topic::Status])?;
for event in events {
    println!("{}", event?);
}
```

From a shell, for debugging:

```sh
printf '{"cmd":"status"}\n' | nc -U "$XDG_RUNTIME_DIR/cww/cww.sock"
```

### File downloads and dictation

`{"cmd":"chat_download","path":"/rails/active_storage/blobs/proxy/<signed-id>/report.csv?disposition=attachment"}` fetches a file from a transcript's attachment or step's `downloads`. It returns `{"content_type","data"}`, with bytes in base64, at most 25 MiB. Only the signed Active Storage proxy path is allowed. Requests stay on the paired server, carry no device token, and never follow redirects. The client chooses where to save; the daemon never writes it to disk.

`{"cmd":"dictation"}` returns `{"cloud":true}` when the owner can dictate, or `{"cloud":false,"reason":"..."}`. Older servers return `unsupported`.

`{"cmd":"dictate","content_type":"audio/wav","data":"<base64>"}` sends an in-memory recording to the server as a multipart `audio` part, with the device's DPoP token and chat permission. The recording can be at most 10 MiB and five minutes; the server checks the format and duration. The response is `{"text":"..."}`. Put the text in the composer for editing; never send it as a question automatically. The daemon keeps no recording. Refusals retain the server's code and sentence, including `no_credits`, `rate_limited`, and `transcription_failed`.

### Complete chat history

`{"cmd":"chat_history","query":"budget","before":null}` asks for a page
from `GET /desktop/chat_history`. It returns `items` (each with `chat`,
`group`, `age`), `total` (all visible chats) and `next_cursor`. Pass that cursor
as `before` for the next page. An empty batch with a cursor means search is
still scanning older encrypted titles, not that there are no matches. Pages
contain at most 50 matches; queries are limited to 200 characters. The desktop
serializes requests and discards responses for earlier queries, views or
organizations. An older server reports `unsupported`, without opening a
browser or claiming the sidebar's limited list is complete.

### Office templates

```json
{"cmd":"templates","request":{"action":"list","project":null}}
{"cmd":"template_upload","target":{"account":"482139075","project":null,"layer":"personal","kind":"document"},"filename":"letterhead.dotx","content_type":"application/octet-stream","data":"BASE64"}
{"cmd":"templates","request":{"action":"remove","account":"482139075","project":null,"template":91}}
```

`project` is a number within the paired organization. Replies have `account`,
`email`, optional `project`, `groups` and optional `notice`. Each group has its
`layer`, name, current `editable` permission, and rows with `kind`, `label`,
`app`, accepted `extensions` and optional `file`. A file has ID, name, byte
size, display details and a signed same-server `download_path`. Use
`chat_download` for those paths. Upload bytes are bounded to 25 MB, and the
daemon never receives or reads the original local path. Mutations carry the
organization's nine-digit `account` to reject stale UI state. The device must
have current chat access; server roles, membership, file validation and audit
are the same as website template settings.

### People and organization administration

`{"cmd":"people","request":{"action":"list"}}` reads the current device
organization's People page while chats are permitted. The typed `request` also
accepts `organization` (fields), `role` (person id and role), `remove` (person id),
`invite` (fields), `withdraw` (invitation id), and `reset_join_link`. All writes
include `account`, the displayed nine-digit organization ID. They return the
refreshed page and notice, or a confirmed own departure with account, `left: true`
and notice. Only the server decides permissions and applies membership,
invitation, revocation and organization-policy changes.

### Settings context

`{"cmd":"settings_context","bot":"42"}` reads the paired account, device ID and organization command policy through `/desktop/settings_context`. `bot` is optional; when present the server must verify a visible shared bot and its existing computer integration owned by this device’s person. This read does not require model consent and cannot grant access. It is for the native app’s mounting/authorization check, never in the local page’s generic control allow-list. A revoked device or unavailable server fails closed.

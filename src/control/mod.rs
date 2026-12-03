//! The local control channel, used by the CLI, the TUI and the settings app
//! to talk to the daemon. CONTROL.md documents it for other clients.
//!
//! - **Linux and macOS:** a Unix socket at `$XDG_RUNTIME_DIR/cww/cww.sock`
//!   (mode 0600, in a 0700 directory). Every connection's peer UID must match
//!   the daemon's.
//! - **Windows:** a named pipe, `\\.\pipe\cww-<hash>`, whose DACL grants
//!   access to the current user only. Remote clients are rejected, and each
//!   side checks that the process at the other end runs as the same user.
//!
//! One JSON request per line, one JSON response per line. A `subscribe`
//! request turns the connection into a stream of events.
//!
//! The terminal UI's chats go through here too: the daemon relays them to
//! Chat with Work with its own token, so no client ever holds one.

mod bounded;
pub use bounded::BoundedClient;

#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(unix)]
use unix as transport;
#[cfg(windows)]
use windows as transport;

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{
    AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader as TokioBufReader,
};
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

pub use transport::Listener;

/// Bumped when a request or response changes incompatibly. Additions don't
/// bump it: clients must ignore fields they don't know.
pub const PROTOCOL_VERSION: u32 = 1;

/// Longest request line accepted.
const MAX_REQUEST_BYTES: usize = 16 * 1024;

/// Longest `chat_upload` line: the largest file Chat with Work takes, in
/// base64, with room for the rest of the request.
const MAX_UPLOAD_REQUEST_BYTES: usize = crate::chats::MAX_UPLOAD_BYTES.div_ceil(3) * 4 + 4096;

/// Where a change to the shared folders was asked for, as the audit log
/// records it (`via`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeSource {
    /// The app's own settings pages.
    App,
    /// A Chat with Work page in the app's window, through its page API.
    Page,
    /// The `cww` command.
    Cww,
    /// The terminal UI.
    Tui,
}

impl ChangeSource {
    pub fn key(self) -> &'static str {
        match self {
            Self::App => "app",
            Self::Page => "page",
            Self::Cww => "cww",
            Self::Tui => "tui",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "cmd")]
pub enum ControlRequest {
    /// Protocol and daemon version.
    Hello,
    /// Connection, pairing, pause state, and roots with their index state.
    Status,
    /// Native helper readiness/permission, without prompting.
    NotificationStatus,
    /// Only `request: true` may display the OS permission prompt.
    NotificationPermission {
        #[serde(default)]
        request: bool,
    },
    /// Renew an actually foreground view every 30 seconds, clear on blur.
    /// Session IDs are local opaque tokens; stale views expire after 75s.
    NotificationView {
        session: String,
        account: String,
        chat: u64,
        visible: bool,
    },
    Pause,
    Resume,
    /// Re-read the config file (after `cww roots add`, `cww login`, ...).
    Reload,
    /// Stop the daemon. The service manager may start it again (systemd and
    /// launchd restart it only after a failure; this is a clean exit).
    Shutdown,
    /// Share a folder. Same rules as `cww roots add`.
    RootsAdd {
        path: PathBuf,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        #[serde(default)]
        follow_symlinks: bool,
        #[serde(default)]
        i_know: bool,
        /// Allow changes in it from the start.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        writable: bool,
    },
    /// Allow changes in a shared folder (by ID, label or path), or stop
    /// them. The daemon restarts under a sandbox with write rights for
    /// exactly the folders that allow changes.
    RootsWritable {
        root: String,
        writable: bool,
        /// Allow changes even in the home folder, one that holds it, a
        /// whole drive or a system folder. Only after asking the user.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        i_know: bool,
    },
    /// Allow commands in a shared folder that allows changes (`run`), or
    /// stop them, and whether they may use the network.
    RootsCommands {
        root: String,
        commands: bool,
        /// The internet (and the local network, local services with them).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        network: bool,
        /// This computer's own services; absent keeps them as they are.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        local_services: Option<bool>,
        /// Allow changes in a read-only folder too, in the same edit, when
        /// turning commands on: commands change files. Only after asking the
        /// person for both. Absent, a read-only folder refuses commands.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        with_changes: bool,
    },
    /// Let a folder's commands reach this computer's own services, or not
    /// (docs/commands.md, "Its network").
    RootsLocalServices {
        root: String,
        on: bool,
    },
    /// Let a folder's commands reach one exact local-network address
    /// (`ip:port`), or stop (`remove`).
    RootsReach {
        root: String,
        address: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        remove: bool,
    },
    /// The person's answer in the app's own dialog to a page's
    /// `computer.allowReach`: this computer places the address itself, then
    /// allows it for the next command (`once`) or for good, or records the
    /// refusal.
    RootsReachAnswer {
        root: String,
        host: String,
        port: u16,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bot: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        once: bool,
        allow: bool,
        /// The pairing the question was asked under (`status`'s
        /// `device_id`), and the folder's path it named: an answer given
        /// for another is refused.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        device: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
        /// The server it was paired with when it asked (`status`'s
        /// `server`), and what the question said a yes gives
        /// (`this_computer`, `local_network`, `internet`): a yes is never
        /// worth more than what it was asked for.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        server: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none", rename = "where")]
        place: Option<crate::reach::Where>,
    },
    /// The system's printers, and which of them Chat with Work may use.
    Printers,
    /// Let Chat with Work use a printer of the system's, for this person's
    /// chats (`chats`) or only for the bots it's lent to.
    PrintersAdd {
        queue: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        chats: bool,
    },
    /// Stop letting Chat with Work use a printer.
    PrintersRemove {
        printer: String,
    },
    /// Lend a printer to a Chat with Work bot, or stop. `unattended` lets it
    /// print there without anyone approving each job.
    PrintersBot {
        printer: String,
        bot: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        lent: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        unattended: bool,
    },
    /// Lend a shared folder to a Chat with Work bot, or stop lending it
    /// (PROTOCOL.md section 7.2.1). `unattended` lets the bot's commands
    /// there start without anyone approving each one, only where commands
    /// are allowed.
    RootsBot {
        root: String,
        bot: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        lent: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        unattended: bool,
    },
    /// The person's answer to a bot's request about a folder lent to it
    /// (`ask_unattended` or `ask_claude_code`, PROTOCOL.md 7.2.1): `allow`
    /// does what `roots_bot` with `unattended: true` does, or gives the
    /// bot's runs there Claude Code's sign-in, and otherwise the request is
    /// dropped. Refused when no request from
    /// that bot waits for that folder.
    RootsUnattendedAnswer {
        root: String,
        bot: String,
        allow: bool,
        /// What the request asks for: `unattended` (the default) or
        /// `claude_code` (`ask_claude_code`), where `allow` does what `cww
        /// coding allow` does.
        #[serde(default)]
        kind: crate::unattended_asks::AskKind,
        /// The `asked_at` of the request the person was shown, where a
        /// dialog showed one: an answer never reaches another that took its
        /// place (the computer paired again, another bot with that number).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        asked_at: Option<String>,
    },
    /// Let Chat with Work think with an agent's own sign-in on this computer
    /// (docs/own-plans.md), or stop (`allow: false`): for this computer's
    /// owner's own chats, or with `bot` for that bot. `agent` is `codex` or
    /// `claude_code` (`claude` too). Audited `plan_allowed` or
    /// `plan_withdrawn`. Only a same-user client reaches it, never the server.
    PlansAllow {
        agent: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bot: Option<String>,
        allow: bool,
    },
    /// What this computer has for that: each agent installed and signed in,
    /// who pays, and what its owner allowed (for `bot` too, with one).
    Plans {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bot: Option<String>,
    },
    /// Give a shared folder a read budget of its own: characters a chat
    /// may read from it per rolling hour (all chats together twice that),
    /// or `null` for the budget every folder shares.
    RootsReadBudget {
        root: String,
        read_budget: Option<usize>,
    },
    /// The commands this computer ran for Chat with Work (`run`): those
    /// running and the latest to end, with each one's command line, folder
    /// and state. Only for this computer's own windows.
    Commands,
    /// What one command printed, both streams as they came, from a byte
    /// offset: at most `max` bytes (default and most 64 KiB).
    CommandOutput {
        run: String,
        #[serde(default)]
        offset: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max: Option<usize>,
    },
    /// Stop one command and everything it started.
    CommandStop {
        run: String,
    },
    /// `cww coding setup`'s proof: start one command in a shared folder
    /// that allows commands, as the bot `bot`'s run would start there (with
    /// its Claude Code sign-in where its loan allows it), and answer its
    /// status at once. Follow it with `commands` and `command_output`. Only
    /// a same-user client reaches it, who could run the command anyway.
    CodingCheck {
        root: String,
        #[serde(default)]
        dir: String,
        command: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bot: Option<String>,
    },
    /// What the app's dialog shows before it asks to let a bot code here
    /// (`crate::coding::prepare::look`): each agent installed and signed in,
    /// the person's Git login reaching a repository, and the folder it would
    /// work in. Changes nothing. Only a same-user client reaches it.
    CodingLook {
        bot: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        repository: Option<String>,
    },
    /// The person's Allow in that dialog: share `folder` with changes,
    /// commands and the network (a new one is made by the client), lend it to
    /// `bot`, give its runs `agent`'s sign-in, and let its first runs prepare
    /// repositories of `owner` by themselves. Only a same-user client reaches
    /// it, never the server.
    CodingAllow {
        /// A folder already lent to it, by ID.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        root: Option<String>,
        /// Otherwise the folder to share, where it is.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        folder: Option<PathBuf>,
        bot: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        agent: crate::coding::Agent,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        owner: Option<String>,
        /// The repository the window looked at (`owner/name`): what its code
        /// reaches, read here from its mirror if this computer has one, is
        /// given with the yes.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        repository: Option<String>,
    },
    /// Stop sharing a folder, by ID, label or path. `via` says where the
    /// person asked for it, for the audit log: whoever sends it says, as a
    /// same-user client could remove the folder anyway.
    RootsRemove {
        root: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        via: Option<ChangeSource>,
        /// The bots the person was told it's lent to (none, where nobody
        /// was asked): when given, a folder lent to others by the time the
        /// daemon removes it stays, so a removal never stops a bot it didn't
        /// name.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bots: Option<Vec<String>>,
    },
    /// The last `lines` audit entries (default 50, at most 1000), oldest first.
    AuditTail {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lines: Option<usize>,
    },
    /// Folders worth offering on first run (the Documents folder), with
    /// whether they exist and are already shared. Nothing is shared until
    /// the user confirms with `roots_add`.
    SuggestedRoots,
    /// Change the label Chat with Work sees for a folder. Its ID, and so
    /// the paths the server already knows, stay the same.
    RootsLabel {
        root: String,
        label: String,
    },
    /// The deny list in effect. Local settings only.
    Deny,
    /// Add a custom exclusion (`previous: null`), replace it atomically,
    /// or remove it (`pattern: null`). Built-in protections are not editable.
    DenyExtra {
        previous: Option<String>,
        pattern: Option<String>,
    },
    /// Stream events on this connection until it closes. With the `chat`
    /// topic, `chat` names the chat to follow, which the daemon follows on
    /// the server for as long as the subscription is open; with `chats`,
    /// the daemon keeps the chat list current the same way.
    Subscribe {
        #[serde(default = "all_topics")]
        topics: Vec<Topic>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        chat: Option<String>,
    },
    /// The browser extension's native messaging host attaches: after the
    /// answer, the connection carries the extension's messages both ways
    /// (`crate::browsing::bridge`). Only the extension IDs this computer
    /// allows may attach.
    BrowserAttach {
        origin: String,
    },
    /// The browser settings and the attached browser, if any.
    Browser,
    /// Browser tools currently offered by this daemon, with their MCP schemas.
    BrowserTools,
    /// A local caller using only the normal browser tools. Approval is per
    /// action, never permission to change browser settings or shared files.
    BrowserCall {
        tool: String,
        #[serde(default)]
        arguments: serde_json::Map<String, Value>,
        #[serde(default)]
        approved: bool,
    },
    /// Offer the browser tools, or stop offering them. Clients register the
    /// native messaging host first (`cww::browsing::install`).
    BrowserEnabled {
        enabled: bool,
    },
    /// Allow actions on pages (open, click, type, choose, close, save
    /// files), or only reading.
    BrowserChanges {
        changes: bool,
    },
    /// Allow a site, or stop allowing it.
    BrowserSite {
        site: String,
        allowed: bool,
    },
    /// Use any HTTP(S) site except the blocked list, or only listed sites.
    BrowserAskBeforeActions {
        ask: bool,
    },
    /// Also offer `browser_script`, or stop offering it.
    BrowserScripts {
        scripts: bool,
    },
    BrowserAllSites {
        all_sites: bool,
    },
    /// Block a site in either mode, or remove that block.
    BrowserBlockedSite {
        site: String,
        blocked: bool,
    },
    /// The kill switch: refuse every browser call until resumed.
    BrowserStopped {
        stopped: bool,
    },
    /// Lend the browser to a Chat with Work bot, or stop.
    BrowserBot {
        bot: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        lent: bool,
    },
    /// The owner's chats, newest first, as the server lists them.
    Chats,
    /// The paired device's account and optional bot scope for app-owned
    /// settings. No chat content or chat consent is involved.
    SettingsContext {
        #[serde(default)]
        bot: Option<String>,
    },
    NotificationPreferences,
    NotificationPreferencesUpdate {
        preferences: serde_json::Value,
    },
    NotificationBrowserLink,
    /// The new-chat screen's services, suggestions and instruction layers.
    Workspace {
        project: Option<u64>,
    },
    ServicePause {
        kind: crate::workspace::ServiceKind,
        key: String,
        paused: bool,
    },
    Instructions {
        project: Option<u64>,
    },
    InstructionCount {
        text: String,
    },
    MemoryPreference {
        enabled: bool,
    },
    MemoryForget {
        id: u64,
    },
    ComputerRemove {
        id: u64,
    },
    Connectors {
        query: String,
        category: Option<String>,
    },
    ConnectorHandoff {
        key: String,
        access: String,
        connection: Option<String>,
    },
    InstructionUpdate {
        project: Option<u64>,
        layer: crate::workspace::Layer,
        change: crate::workspace::InstructionChange,
    },
    /// One chat and its transcript.
    Chat {
        chat: String,
    },
    /// Ask a question in `chat`, or in a new chat without one.
    ChatSend {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        chat: Option<String>,
        text: String,
        /// A project for a new chat.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project: Option<u64>,
        /// The model to answer with, by its ID in `models`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        web_search: Option<bool>,
        /// Files from `chat_upload`, by `signed_id`.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        attachments: Vec<String>,
        /// While an answer runs: `true` steers it, `false` waits for it to
        /// end. Absent, the server steers.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        steer: Option<bool>,
    },
    /// Take back a message waiting in `chat`'s queue, by its ID.
    ChatUnqueue {
        chat: String,
        queued: String,
    },
    /// The models a question can be asked with, and the owner's default.
    Models,
    /// Everything waiting for the owner, as the Decisions page lists it.
    Decisions,
    Templates {
        request: crate::templates::Request,
    },
    TemplateUpload {
        target: crate::templates::Target,
        filename: String,
        content_type: Option<String>,
        data: String,
    },
    ModelPreferences,
    Schedules {
        request: crate::schedules::Request,
    },
    People {
        request: crate::people::Request,
    },
    AccountSettings {
        request: crate::account_settings::Request,
    },
    ModelPreferencesUpdate {
        account: String,
        model_id: Option<String>,
    },
    /// Approve a change the answer in `chat` stopped at.
    ChatApprove {
        chat: String,
        tool_call: String,
        /// Don't ask again for this tool in this chat.
        #[serde(default)]
        for_rest_of_chat: bool,
    },
    /// Deny a change the answer in `chat` stopped at, optionally saying
    /// what to do instead.
    ChatDeny {
        chat: String,
        tool_call: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// Upload a file for a question. The client reads it (the daemon can
    /// only read shared folders) and sends its bytes as base64 in `data`.
    ChatUpload {
        filename: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        content_type: Option<String>,
        data: String,
    },
    /// Where a scan from the desktop app can go: a new chat, and the bots
    /// whose triggers take scans.
    ScanDestinations,
    /// A searchable PDF the desktop app made, sent as the device's owner
    /// to a new chat or a bot (PROTOCOL.md, section 13).
    ScanSend {
        destination: crate::scans::Destination,
        filename: String,
        /// The PDF, base64.
        data: String,
        pages: u32,
        scan_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scanner: Option<String>,
        /// Words to go with it into a new chat.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
    /// A signed file path from a transcript, fetched without the token.
    ChatDownload {
        path: String,
    },
    /// Whether the owner can dictate, and why when they cannot.
    Dictation,
    /// Recorded audio, in memory only, transcribed as the device's owner.
    Dictate {
        content_type: String,
        data: String,
    },
    /// Answer a question in `chat` again: `message`, or the latest.
    ChatRetry {
        chat: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
    /// A new chat with `chat`'s conversation up to `message`, or all of it.
    ChatBranch {
        chat: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
    ChatRename {
        chat: String,
        title: String,
    },
    ChatDelete {
        chat: String,
    },
    ChatPin {
        chat: String,
        pinned: bool,
    },
    ChatHistory {
        query: String,
        before: Option<String>,
    },
    Projects {
        request: crate::projects::Request,
    },
    ChatMove {
        chat: String,
        project: Option<u64>,
    },
    /// Share `chat` with a public link, as the web's Share does.
    ChatShare {
        chat: String,
    },
    /// Stop sharing `chat`.
    ChatUnshare {
        chat: String,
    },
    /// Answer a question the tool's server asked (MCP elicitation): the
    /// form's values in `input`, or nothing for a page to visit.
    ChatAnswer {
        chat: String,
        tool_call: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        input: Option<Value>,
    },
    /// Decline a question the tool's server asked.
    ChatDecline {
        chat: String,
        tool_call: String,
    },
    /// Stop the answer being written in `chat`.
    ChatCancel {
        chat: String,
    },
    /// Ask the owner to let this computer use their chats. Nothing is
    /// allowed until they say yes in Chat with Work.
    ChatAccess,
    /// An image the web shows (a logo, a file-type icon), from the paired
    /// server: `path` is under `/assets/`. Answers `content_type` and the
    /// bytes in base64 as `data`.
    Asset {
        path: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Topic {
    /// Every new audit log entry.
    Audit,
    /// The full `status` result, whenever something in it changes.
    Status,
    /// Updates of the chat named in `subscribe`: streamed answer text,
    /// progress, and "read it again".
    Chat,
    /// Changes to the chat list: a chat started or changed, one removed,
    /// the projects, the account.
    Chats,
    /// This subscriber answers bots' requests for unattended commands
    /// (`unattended_asks` in `status`) in a dialog of its own: while one is
    /// subscribed, the daemon shows no system notification for them. It
    /// brings no events of its own.
    Asks,
}

fn all_topics() -> Vec<Topic> {
    vec![Topic::Audit, Topic::Status]
}

/// Something a subscriber may want to know about.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum ControlEvent {
    Audit {
        entry: Box<crate::audit::AuditEntry>,
    },
    Status {
        status: Value,
    },
    /// One update of a followed chat, as the server sent it, or a note from
    /// the daemon about the subscription (`watching`, `refused`, `offline`).
    Chat {
        chat: String,
        update: Value,
    },
    /// One change to the chat list, as the server sent it, or a note from
    /// the daemon about the subscription (`watching`, `refused`, `offline`,
    /// `unsupported`), each with its `event`.
    Chats {
        update: Value,
    },
}

impl ControlEvent {
    fn topic(&self) -> Topic {
        match self {
            Self::Audit { .. } => Topic::Audit,
            Self::Status { .. } => Topic::Status,
            Self::Chat { .. } => Topic::Chat,
            Self::Chats { .. } => Topic::Chats,
        }
    }

    fn concerns(&self, followed: Option<&str>) -> bool {
        match self {
            Self::Chat { chat, .. } => followed == Some(chat.as_str()),
            _ => true,
        }
    }
}

/// A failure with a code a client can act on, such as
/// `chat_access_required`. It reaches the client as
/// `{"ok": false, "error": <message>, "code": <code>, ...details}`.
#[derive(Debug, Clone, thiserror::Error)]
#[error("{message}")]
pub struct Refusal {
    pub code: String,
    pub message: String,
    /// More fields for the response, such as `approve_url`.
    pub details: Value,
}

impl Refusal {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_string(),
            message: message.into(),
            details: json!({}),
        }
    }

    pub fn with_details(mut self, details: Value) -> Self {
        self.details = details;
        self
    }
}

/// How often a chat subscription hears from the daemon while nothing
/// happens, so a client that stopped listening is noticed.
const CHAT_HEARTBEAT: Duration = Duration::from_secs(30);

pub trait ControlHandler: Send + Sync + 'static {
    fn handle(&self, request: ControlRequest) -> impl Future<Output = Result<Value>> + Send;

    /// Events for subscribers, if the handler publishes any.
    fn events(&self) -> Option<broadcast::Receiver<ControlEvent>> {
        None
    }

    /// The first `status` event a new subscriber gets.
    fn initial_status(&self) -> impl Future<Output = Option<Value>> + Send {
        async { None }
    }

    /// Start following `chat` for a new subscriber. Every call is matched
    /// by one [`ControlHandler::unwatch_chat`] when the subscription ends.
    fn watch_chat(&self, _chat: &str) -> impl Future<Output = Result<()>> + Send {
        async { bail!("chats are not available") }
    }

    fn unwatch_chat(&self, _chat: &str) {}

    /// Start keeping the chat list current for a new subscriber, matched by
    /// one [`ControlHandler::unwatch_chats`] when the subscription ends.
    fn watch_chats(&self) -> impl Future<Output = Result<()>> + Send {
        async { bail!("chats are not available") }
    }

    fn unwatch_chats(&self) {}

    /// A subscriber started (`true`) or stopped answering bots' requests
    /// for unattended commands (the `asks` topic).
    fn answering_asks(&self, _on: bool) {}

    /// Where an attached browser extension is served, if anywhere.
    fn browser(&self) -> Option<Arc<crate::browsing::bridge::Bridge>> {
        None
    }
}

/// Bind the control endpoint, refusing if another daemon is already
/// listening.
pub fn bind(path: &Path) -> Result<Listener> {
    transport::bind(path)
}

pub async fn serve<H: ControlHandler>(
    mut listener: Listener,
    handler: Arc<H>,
    shutdown: CancellationToken,
) {
    loop {
        let stream = tokio::select! {
            () = shutdown.cancelled() => return,
            accepted = listener.accept() => match accepted {
                Ok(stream) => stream,
                Err(e) => {
                    tracing::warn!("control connection refused: {e:#}");
                    // Don't spin if accepting keeps failing.
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                }
            },
        };
        let handler = Arc::clone(&handler);
        let shutdown = shutdown.clone();
        tokio::spawn(async move {
            if let Err(e) = handle_connection(stream, handler, shutdown).await {
                tracing::debug!("control connection: {e:#}");
            }
        });
    }
}

async fn handle_connection<S, H>(
    stream: S,
    handler: Arc<H>,
    shutdown: CancellationToken,
) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Send + Unpin,
    H: ControlHandler,
{
    let (read, mut write) = tokio::io::split(stream);
    let mut lines = TokioBufReader::new(read).lines();
    loop {
        let line = tokio::select! {
            () = shutdown.cancelled() => return Ok(()),
            line = tokio::time::timeout(Duration::from_secs(300), lines.next_line()) => line??,
        };
        let Some(line) = line else { return Ok(()) };
        if line.len() > MAX_UPLOAD_REQUEST_BYTES {
            bail!("control request too long");
        }
        let request = match serde_json::from_str::<ControlRequest>(&line) {
            Ok(request)
                if line.len() > MAX_REQUEST_BYTES
                    && !match &request {
                        ControlRequest::ChatUpload { .. }
                        | ControlRequest::ScanSend { .. }
                        | ControlRequest::Dictate { .. }
                        | ControlRequest::TemplateUpload { .. } => true,
                        // Allow the server's full instruction size, including JSON escaping.
                        ControlRequest::InstructionCount { text } => {
                            text.len() <= 100_000 && line.len() <= 604_096
                        }
                        ControlRequest::InstructionUpdate {
                            change: crate::workspace::InstructionChange::Edit { body },
                            ..
                        } => body.len() <= 100_000 && line.len() <= 604_096,
                        _ => false,
                    } =>
            {
                bail!("control request too long");
            }
            Ok(request) => request,
            Err(e) => {
                write_line(
                    &mut write,
                    &json!({ "ok": false, "error": format!("bad request: {e}") }),
                )
                .await?;
                continue;
            }
        };
        if let ControlRequest::BrowserAttach { origin } = request {
            let Some(bridge) = handler.browser() else {
                write_line(
                    &mut write,
                    &json!({ "ok": false, "code": "unavailable", "error": "this daemon doesn't serve the browser" }),
                )
                .await?;
                return Ok(());
            };
            return bridge
                .serve(origin, &mut write, lines.get_mut(), shutdown)
                .await;
        }
        if let ControlRequest::Subscribe { topics, chat } = request {
            let client = Subscriber {
                write: &mut write,
                lines: &mut lines,
            };
            return stream_events(client, handler.as_ref(), &topics, chat, shutdown).await;
        }
        let response = match handler.handle(request).await {
            Ok(mut value) => {
                if !value.is_object() {
                    value = json!({ "result": value });
                }
                value["ok"] = json!(true);
                value
            }
            Err(e) => refusal_response(&e),
        };
        write_line(&mut write, &response).await?;
    }
}

fn refusal_response(e: &anyhow::Error) -> Value {
    let mut response = json!({ "ok": false, "error": format!("{e:#}") });
    if let Some(refusal) = e.downcast_ref::<Refusal>() {
        if let Some(details) = refusal.details.as_object() {
            for (key, value) in details {
                response[key] = value.clone();
            }
        }
        response["error"] = json!(refusal.message);
        response["code"] = json!(refusal.code);
    }
    response
}

/// A subscribed connection: events go out on `write`, and `lines` only
/// tells when the client hangs up, so what it watched stops at once.
struct Subscriber<'a, W, R> {
    write: &'a mut W,
    lines: &'a mut tokio::io::Lines<R>,
}

async fn stream_events<W, R, H>(
    client: Subscriber<'_, W, R>,
    handler: &H,
    topics: &[Topic],
    chat: Option<String>,
    shutdown: CancellationToken,
) -> Result<()>
where
    W: AsyncWrite + Unpin,
    R: tokio::io::AsyncBufRead + Unpin,
    H: ControlHandler,
{
    let Subscriber { write, lines } = client;
    let Some(events) = handler.events() else {
        write_line(
            write,
            &json!({ "ok": false, "error": "events are not available" }),
        )
        .await?;
        return Ok(());
    };
    let followed = match (topics.contains(&Topic::Chat), chat) {
        (false, _) => None,
        (true, None) => {
            let refusal = anyhow::Error::new(Refusal::new(
                "bad_request",
                "bad request: the chat topic needs a chat",
            ));
            return write_line(write, &refusal_response(&refusal)).await;
        }
        (true, Some(chat)) => {
            if let Err(e) = handler.watch_chat(&chat).await {
                return write_line(write, &refusal_response(&e)).await;
            }
            Some(chat)
        }
    };
    let list = topics.contains(&Topic::Chats);
    if list && let Err(e) = handler.watch_chats().await {
        if let Some(chat) = &followed {
            handler.unwatch_chat(chat);
        }
        return write_line(write, &refusal_response(&e)).await;
    }
    let answers = topics.contains(&Topic::Asks);
    if answers {
        handler.answering_asks(true);
    }
    let result = forward_events(
        Subscriber { write, lines },
        handler,
        topics,
        followed.as_deref(),
        events,
        shutdown,
    )
    .await;
    if answers {
        handler.answering_asks(false);
    }
    if let Some(chat) = &followed {
        handler.unwatch_chat(chat);
    }
    if list {
        handler.unwatch_chats();
    }
    result
}

async fn forward_events<W, R, H>(
    client: Subscriber<'_, W, R>,
    handler: &H,
    topics: &[Topic],
    followed: Option<&str>,
    mut events: broadcast::Receiver<ControlEvent>,
    shutdown: CancellationToken,
) -> Result<()>
where
    W: AsyncWrite + Unpin,
    R: tokio::io::AsyncBufRead + Unpin,
    H: ControlHandler,
{
    let Subscriber { write, lines } = client;
    write_line(write, &json!({ "ok": true, "topics": topics })).await?;
    if topics.contains(&Topic::Status)
        && let Some(status) = handler.initial_status().await
    {
        write_line(
            write,
            &serde_json::to_value(ControlEvent::Status { status })?,
        )
        .await?;
    }
    let mut heartbeat = tokio::time::interval(CHAT_HEARTBEAT);
    heartbeat.tick().await;
    let beats = followed.is_some() || topics.contains(&Topic::Chats);
    loop {
        let event = tokio::select! {
            () = shutdown.cancelled() => return Ok(()),
            event = events.recv() => event,
            // The client sends nothing more: a line ends nothing, but
            // hanging up ends the subscription now rather than at the next
            // event.
            line = lines.next_line() => match line {
                Ok(Some(_)) => continue,
                _ => return Ok(()),
            },
            _ = heartbeat.tick(), if beats => {
                write_line(write, &json!({ "event": "heartbeat" })).await?;
                continue;
            }
        };
        match event {
            Ok(event) if topics.contains(&event.topic()) && event.concerns(followed) => {
                write_line(write, &serde_json::to_value(&event)?).await?;
            }
            Ok(_) => {}
            // A slow client missed some events. Tell it, and carry on.
            Err(broadcast::error::RecvError::Lagged(n)) => {
                write_line(write, &json!({ "event": "lagged", "missed": n })).await?;
            }
            Err(broadcast::error::RecvError::Closed) => return Ok(()),
        }
    }
}

async fn write_line<W: AsyncWrite + Unpin>(write: &mut W, value: &Value) -> Result<()> {
    let mut out = serde_json::to_vec(value)?;
    out.push(b'\n');
    write.write_all(&out).await?;
    write.flush().await?;
    Ok(())
}

/// A blocking connection to the daemon, for the CLI and the TUI.
pub struct Client {
    reader: BufReader<transport::ClientStream>,
}

impl Client {
    /// Connect to the daemon. `Ok(None)` means no daemon is listening.
    pub fn connect(path: &Path) -> Result<Option<Self>> {
        Ok(transport::connect(path)?.map(|stream| Self {
            reader: BufReader::new(stream),
        }))
    }

    /// Send one request and wait for its response.
    pub fn call(&mut self, request: &ControlRequest) -> Result<Value> {
        let value = self.call_raw(request)?;
        if value["ok"] != json!(true) {
            bail!(
                "{}",
                value["error"]
                    .as_str()
                    .unwrap_or("the daemon returned an error")
            );
        }
        Ok(value)
    }

    /// Send one request and return its response as it came, `ok` or not,
    /// for callers that act on a refusal's `code`.
    pub fn call_raw(&mut self, request: &ControlRequest) -> Result<Value> {
        self.send(request)?;
        self.next_line()?
            .context("the daemon closed the connection")
    }

    /// [`Client::call_raw`] for a request that may take minutes, such as
    /// an upload: it waits as long as the daemon takes.
    pub fn call_slow(&mut self, request: &ControlRequest) -> Result<Value> {
        transport::clear_timeout(self.reader.get_ref());
        self.call_raw(request)
    }

    /// Turn this connection into an event stream. Each item is one event
    /// object (`{"event":"audit",...}` or `{"event":"status",...}`).
    pub fn subscribe(mut self, topics: &[Topic]) -> Result<Events> {
        self.call(&ControlRequest::Subscribe {
            topics: topics.to_vec(),
            chat: None,
        })?;
        transport::clear_timeout(self.reader.get_ref());
        Ok(Events::new(self))
    }

    /// Keep the chat list current: `{"event":"chats",...}` changes and
    /// heartbeats. A refusal comes back as the response's `code`.
    pub fn follow_chats(mut self) -> Result<std::result::Result<Events, Value>> {
        let response = self.call_raw(&ControlRequest::Subscribe {
            topics: vec![Topic::Chats],
            chat: None,
        })?;
        if response["ok"] != json!(true) {
            return Ok(Err(response));
        }
        transport::clear_timeout(self.reader.get_ref());
        Ok(Ok(Events::new(self)))
    }

    /// Follow one chat: `{"event":"chat",...}` updates and heartbeats. A
    /// refusal comes back as the response's `code`, like other chat calls.
    pub fn follow_chat(mut self, chat: &str) -> Result<std::result::Result<Events, Value>> {
        let response = self.call_raw(&ControlRequest::Subscribe {
            topics: vec![Topic::Chat],
            chat: Some(chat.to_string()),
        })?;
        if response["ok"] != json!(true) {
            return Ok(Err(response));
        }
        transport::clear_timeout(self.reader.get_ref());
        Ok(Ok(Events::new(self)))
    }

    fn send(&mut self, request: &ControlRequest) -> Result<()> {
        let mut line = serde_json::to_vec(request)?;
        line.push(b'\n');
        let stream = self.reader.get_mut();
        stream.write_all(&line)?;
        stream.flush()?;
        Ok(())
    }

    fn next_line(&mut self) -> Result<Option<Value>> {
        let mut line = String::new();
        if self.reader.read_line(&mut line)? == 0 {
            return Ok(None);
        }
        Ok(Some(
            serde_json::from_str(&line).context("bad response from the daemon")?,
        ))
    }
}

/// Events from [`Client::subscribe`]. Ends when the daemon stops.
pub struct Events {
    client: Client,
    /// Set by a [`Closer`], so the stream ends even if its cancel came
    /// before the next read started.
    #[cfg(windows)]
    closed: Arc<std::sync::atomic::AtomicBool>,
}

impl Events {
    fn new(client: Client) -> Self {
        Self {
            client,
            #[cfg(windows)]
            closed: Arc::default(),
        }
    }

    /// Something that ends this stream from another thread, so the daemon
    /// sees the hang-up at once rather than at the next event.
    pub fn closer(&self) -> Option<Closer> {
        let pipe = self.client.reader.get_ref().try_clone().ok()?;
        #[cfg(unix)]
        {
            Some(Closer(pipe))
        }
        #[cfg(windows)]
        {
            Some(Closer {
                pipe,
                closed: Arc::clone(&self.closed),
            })
        }
    }
}

#[cfg(unix)]
pub struct Closer(std::os::unix::net::UnixStream);

/// Pipes can't be shut down from the client's end on Windows: the closer
/// cancels the blocked read instead, which ends the stream, and the reader
/// then drops the pipe.
#[cfg(windows)]
pub struct Closer {
    pipe: std::fs::File,
    closed: Arc<std::sync::atomic::AtomicBool>,
}

impl Closer {
    pub fn close(&self) {
        #[cfg(unix)]
        let _ = self.0.shutdown(std::net::Shutdown::Both);
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            self.closed.store(true, std::sync::atomic::Ordering::SeqCst);
            // With no OVERLAPPED, every pending read on the pipe is
            // cancelled, whichever thread issued it.
            unsafe {
                windows_sys::Win32::System::IO::CancelIoEx(
                    self.pipe.as_raw_handle(),
                    std::ptr::null(),
                );
            }
        }
    }
}

impl Iterator for Events {
    type Item = Result<Value>;

    fn next(&mut self) -> Option<Self::Item> {
        #[cfg(windows)]
        if self.closed.load(std::sync::atomic::Ordering::SeqCst) {
            return None;
        }
        self.client.next_line().transpose()
    }
}

/// How attaching the browser extension went.
pub enum BrowserAttach {
    NotRunning,
    Refused {
        code: String,
        message: String,
    },
    /// The connection, to read the daemon's lines from and write the
    /// extension's to.
    Attached {
        reader: BufReader<transport::ClientStream>,
        writer: transport::ClientStream,
    },
}

/// Attach the browser extension with `origin` to the daemon, for the
/// native messaging host.
pub fn attach_browser(path: &Path, origin: &str) -> Result<BrowserAttach> {
    let Some(mut client) = Client::connect(path)? else {
        return Ok(BrowserAttach::NotRunning);
    };
    let response = client.call_raw(&ControlRequest::BrowserAttach {
        origin: origin.to_string(),
    })?;
    if response["ok"] != json!(true) {
        return Ok(BrowserAttach::Refused {
            code: response["code"].as_str().unwrap_or_default().to_string(),
            message: response["error"]
                .as_str()
                .unwrap_or("the daemon refused the browser")
                .to_string(),
        });
    }
    transport::clear_timeout(client.reader.get_ref());
    let writer = client.reader.get_ref().try_clone()?;
    Ok(BrowserAttach::Attached {
        reader: client.reader,
        writer,
    })
}

/// Send one request to the running daemon. `Ok(None)` means no daemon is
/// listening.
pub fn request(path: &Path, request: ControlRequest) -> Result<Option<Value>> {
    match Client::connect(path)? {
        Some(mut client) => client.call(&request).map(Some),
        None => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Echo {
        events: broadcast::Sender<ControlEvent>,
    }

    impl ControlHandler for Echo {
        async fn handle(&self, request: ControlRequest) -> Result<Value> {
            match request {
                ControlRequest::Pause => bail!("nope"),
                other => Ok(json!({ "got": other })),
            }
        }

        fn events(&self) -> Option<broadcast::Receiver<ControlEvent>> {
            Some(self.events.subscribe())
        }

        async fn initial_status(&self) -> Option<Value> {
            Some(json!({ "paused": false }))
        }
    }

    fn endpoint(tmp: &Path) -> PathBuf {
        crate::paths::Paths::under(tmp).socket_path()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn round_trip_subscribe_and_single_daemon() {
        let tmp = tempfile::tempdir().unwrap();
        let path = endpoint(tmp.path());
        let listener = bind(&path).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        assert!(bind(&path).is_err(), "second daemon refused");

        let (events, _) = broadcast::channel(16);
        let handler = Arc::new(Echo {
            events: events.clone(),
        });
        let shutdown = CancellationToken::new();
        let task = tokio::spawn(serve(listener, handler, shutdown.clone()));

        let p = path.clone();
        let (status, err) = tokio::task::spawn_blocking(move || {
            let mut client = Client::connect(&p).unwrap().unwrap();
            let status = client.call(&ControlRequest::Status).unwrap();
            let err = client.call(&ControlRequest::Pause).unwrap_err();
            (status, err)
        })
        .await
        .unwrap();
        assert_eq!(status["got"]["cmd"], "status");
        assert!(err.to_string().contains("nope"));

        let p = path.clone();
        let subscriber = tokio::task::spawn_blocking(move || {
            let client = Client::connect(&p).unwrap().unwrap();
            let mut events = client.subscribe(&[Topic::Audit, Topic::Status]).unwrap();
            let first = events.next().unwrap().unwrap();
            let second = events.next().unwrap().unwrap();
            (first, second)
        });
        // Wait until the subscriber is registered, then publish.
        while events.receiver_count() == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        events
            .send(ControlEvent::Audit {
                entry: Box::new(crate::audit::AuditEntry::event("connected")),
            })
            .unwrap();
        let (first, second) = subscriber.await.unwrap();
        assert_eq!(first["event"], "status");
        assert_eq!(first["status"]["paused"], false);
        assert_eq!(second["event"], "audit");
        assert_eq!(second["entry"]["event"], "connected");

        shutdown.cancel();
        task.await.unwrap();

        let missing = endpoint(&tmp.path().join("none"));
        assert!(request(&missing, ControlRequest::Status).unwrap().is_none());
    }

    #[test]
    fn requests_have_a_stable_wire_format() {
        let add: ControlRequest =
            serde_json::from_str(r#"{"cmd":"roots_add","path":"/tmp/x","label":"X"}"#).unwrap();
        assert_eq!(
            add,
            ControlRequest::RootsAdd {
                path: "/tmp/x".into(),
                label: Some("X".into()),
                follow_symlinks: false,
                i_know: false,
                writable: false,
            }
        );
        let sub: ControlRequest = serde_json::from_str(r#"{"cmd":"subscribe"}"#).unwrap();
        assert_eq!(
            sub,
            ControlRequest::Subscribe {
                topics: vec![Topic::Audit, Topic::Status],
                chat: None,
            }
        );
        let follow: ControlRequest =
            serde_json::from_str(r#"{"cmd":"subscribe","topics":["chat"],"chat":"42"}"#).unwrap();
        assert_eq!(
            follow,
            ControlRequest::Subscribe {
                topics: vec![Topic::Chat],
                chat: Some("42".into()),
            }
        );
        assert_eq!(
            serde_json::to_string(&ControlRequest::ChatSend {
                chat: None,
                text: "hi".into(),
                project: None,
                model: None,
                web_search: None,
                attachments: vec![],
                steer: None,
            })
            .unwrap(),
            r#"{"cmd":"chat_send","text":"hi"}"#
        );
        assert_eq!(
            serde_json::to_string(&ControlRequest::AuditTail { lines: Some(5) }).unwrap(),
            r#"{"cmd":"audit_tail","lines":5}"#
        );
        for (request, wire) in [
            (
                ControlRequest::RootsLabel {
                    root: "docs".into(),
                    label: "Work".into(),
                },
                r#"{"cmd":"roots_label","root":"docs","label":"Work"}"#,
            ),
            (
                ControlRequest::RootsReadBudget {
                    root: "app".into(),
                    read_budget: Some(5_000_000),
                },
                r#"{"cmd":"roots_read_budget","root":"app","read_budget":5000000}"#,
            ),
            (
                ControlRequest::RootsReadBudget {
                    root: "app".into(),
                    read_budget: None,
                },
                r#"{"cmd":"roots_read_budget","root":"app","read_budget":null}"#,
            ),
            (ControlRequest::Deny, r#"{"cmd":"deny"}"#),
            (
                ControlRequest::Asset {
                    path: "/assets/providers/slack-0c9450af.svg".into(),
                },
                r#"{"cmd":"asset","path":"/assets/providers/slack-0c9450af.svg"}"#,
            ),
            (ControlRequest::Models, r#"{"cmd":"models"}"#),
            (ControlRequest::Decisions, r#"{"cmd":"decisions"}"#),
            (
                ControlRequest::ChatSend {
                    chat: Some("42".into()),
                    text: "hi".into(),
                    project: None,
                    model: Some("7".into()),
                    web_search: None,
                    attachments: vec!["abc".into()],
                    steer: None,
                },
                r#"{"cmd":"chat_send","chat":"42","text":"hi","model":"7","attachments":["abc"]}"#,
            ),
            (
                ControlRequest::ChatSend {
                    chat: Some("42".into()),
                    text: "And Q4?".into(),
                    project: None,
                    model: None,
                    web_search: None,
                    attachments: vec![],
                    steer: Some(false),
                },
                r#"{"cmd":"chat_send","chat":"42","text":"And Q4?","steer":false}"#,
            ),
            (
                ControlRequest::ChatUnqueue {
                    chat: "42".into(),
                    queued: "9".into(),
                },
                r#"{"cmd":"chat_unqueue","chat":"42","queued":"9"}"#,
            ),
            (
                ControlRequest::ChatApprove {
                    chat: "42".into(),
                    tool_call: "9".into(),
                    for_rest_of_chat: true,
                },
                r#"{"cmd":"chat_approve","chat":"42","tool_call":"9","for_rest_of_chat":true}"#,
            ),
            (
                ControlRequest::ChatDeny {
                    chat: "42".into(),
                    tool_call: "9".into(),
                    reason: Some("Not that team".into()),
                },
                r#"{"cmd":"chat_deny","chat":"42","tool_call":"9","reason":"Not that team"}"#,
            ),
            (
                ControlRequest::ChatBranch {
                    chat: "42".into(),
                    message: Some("5".into()),
                },
                r#"{"cmd":"chat_branch","chat":"42","message":"5"}"#,
            ),
            (
                ControlRequest::ChatRetry {
                    chat: "42".into(),
                    message: None,
                },
                r#"{"cmd":"chat_retry","chat":"42"}"#,
            ),
            (
                ControlRequest::ChatAnswer {
                    chat: "42".into(),
                    tool_call: "32".into(),
                    input: Some(json!({ "days": 30 })),
                },
                r#"{"cmd":"chat_answer","chat":"42","tool_call":"32","input":{"days":30}}"#,
            ),
        ] {
            assert_eq!(serde_json::to_string(&request).unwrap(), wire);
            assert_eq!(
                serde_json::from_str::<ControlRequest>(wire).unwrap(),
                request
            );
        }
    }
}

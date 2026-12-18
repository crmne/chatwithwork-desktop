//! The TUI's state and the reducer that changes it.
//!
//! [`App::update`] takes one message (a key, something the daemon said, a
//! chat event) and returns the effects to run. It does no I/O and never reads
//! the clock, so tests can drive it directly.

use std::time::Duration;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;
use serde::Deserialize;
use time::format_description::well_known::Rfc3339;
use time::{OffsetDateTime, UtcOffset};

use super::chat::{
    AccessRequest, Approval, ChatList, ChatSummary, Entry, Failure, ListLive, Live, Model, Models,
    Project, Queued, Shared, Transcript, Uploaded,
};
use super::commands::{self, Cmd, Command};
use super::composer::{Composer, History};
use super::dictation::{self, Phase};
use super::newbot::FormRow as FormRowKind;
use crate::audit::AuditEntry;
use crate::control::PROTOCOL_VERSION;

/// Audit entries kept in memory.
const AUDIT_KEEP: usize = 1000;

/// Shown when the daemon goes away; cleared when it comes back.
const DAEMON_STOPPED: &str = "The daemon stopped.";

const LOOKING: &str = "Looking for the daemon…";

/// One animation frame, while something animates.
pub const FRAME: Duration = Duration::from_millis(120);

/// The daemon's `status`, as CONTROL.md describes it. Unknown fields are
/// ignored and state names stay strings, so a newer daemon still parses.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct DaemonStatus {
    pub protocol: u32,
    pub version: String,
    pub paired: bool,
    pub server: Option<String>,
    pub device_id: Option<String>,
    /// The proxy the daemon reaches the server through, without its password.
    pub proxy: Option<crate::proxy::ProxyInfo>,
    pub paused: bool,
    pub connection: Link,
    pub roots: Vec<RootState>,
    /// Where its settings and its activity log are.
    pub config_file: Option<String>,
    pub audit_file: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default)]
pub struct Link {
    /// `not_paired`, `connecting`, `connected`, `offline` or `revoked`.
    pub connection: String,
    pub since: Option<String>,
    pub last_error: Option<String>,
}

impl Default for Link {
    fn default() -> Self {
        Self {
            connection: "not_paired".into(),
            since: None,
            last_error: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default)]
pub struct RootState {
    pub id: String,
    pub label: String,
    pub available: bool,
    /// `pending`, `indexing`, `ready`, `error` or `disabled`; empty when the
    /// daemon isn't running.
    pub index: String,
    pub indexed_files: u64,
    pub local_path: String,
    /// The user allowed changes in it.
    pub writable: bool,
    /// The user allowed commands in it (`run`).
    pub allows_commands: bool,
    /// Those commands may reach the internet (and the local network).
    pub network: bool,
    /// How far they reach: `none`, `local` or `internet`.
    pub network_access: Option<String>,
}

impl RootState {
    /// How far its commands reach.
    pub fn level(&self) -> crate::reach::Level {
        match self.network_access.as_deref() {
            Some("internet") => crate::reach::Level::Internet,
            Some("local") => crate::reach::Level::Local,
            Some(_) => crate::reach::Level::None,
            None if self.network => crate::reach::Level::Internet,
            None => crate::reach::Level::None,
        }
    }
}

impl Default for RootState {
    fn default() -> Self {
        Self {
            id: String::new(),
            label: String::new(),
            available: true,
            index: String::new(),
            indexed_files: 0,
            local_path: String::new(),
            writable: false,
            allows_commands: false,
            network: false,
            network_access: None,
        }
    }
}

/// What `config.toml` says, when the daemon isn't there to ask.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Offline {
    pub paired: bool,
    pub server: Option<String>,
    pub device_id: Option<String>,
    pub paused: bool,
    pub roots: Vec<RootState>,
    /// Why the control channel or the config couldn't be read, if it's more
    /// than "nothing is listening".
    pub error: Option<String>,
    pub config_file: Option<String>,
    pub audit_file: Option<String>,
}

/// The deny list in effect, as the daemon (or `config.toml`) says it.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct DenyList {
    /// The built-in patterns still in effect.
    pub builtin: Vec<String>,
    /// Patterns added in `config.toml`.
    pub extra: Vec<String>,
    /// Built-in patterns dropped in `config.toml`.
    pub removed: Vec<String>,
    /// The background agent's own folders.
    pub own_dirs: Vec<String>,
    pub allow_hardlinks: bool,
    pub config_file: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Suggestion {
    pub path: String,
    pub label: String,
    pub exists: bool,
    pub shared: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Daemon {
    /// Not heard from yet.
    Unknown,
    Running(Box<DaemonStatus>),
    NotRunning(Box<Offline>),
}

impl Daemon {
    pub fn roots(&self) -> &[RootState] {
        match self {
            Self::Unknown => &[],
            Self::Running(s) => &s.roots,
            Self::NotRunning(o) => &o.roots,
        }
    }

    pub fn paused(&self) -> Option<bool> {
        match self {
            Self::Unknown => None,
            Self::Running(s) => Some(s.paused),
            Self::NotRunning(o) => Some(o.paused),
        }
    }

    pub fn server(&self) -> Option<&str> {
        match self {
            Self::Unknown => None,
            Self::Running(s) => s.server.as_deref(),
            Self::NotRunning(o) => o.server.as_deref(),
        }
    }

    /// The tunnel's state, when the daemon is running.
    pub fn connection(&self) -> Option<&str> {
        match self {
            Self::Running(s) => Some(&s.connection.connection),
            _ => None,
        }
    }

    /// Where the settings file and the activity log are.
    pub fn files(&self) -> (Option<&str>, Option<&str>) {
        match self {
            Self::Unknown => (None, None),
            Self::Running(s) => (s.config_file.as_deref(), s.audit_file.as_deref()),
            Self::NotRunning(o) => (o.config_file.as_deref(), o.audit_file.as_deref()),
        }
    }
}

/// The chats, Decisions, a bot, or the settings on one of their pages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    Chat,
    /// Everything waiting for the person, as the web's home page.
    Decisions,
    /// A bot's page: its state and its runs.
    Bot(u64),
    /// New bot: a sentence, or a recipe and its form.
    NewBot,
    Settings(Page),
}

/// A page of the terminal’s local settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Folders,
    Privacy,
    Activity,
    Account,
    General,
}

impl Page {
    /// In the order the settings list them.
    pub const ALL: [Page; 5] = [
        Page::Folders,
        Page::Privacy,
        Page::Activity,
        Page::Account,
        Page::General,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Page::Folders => "Shared folders",
            Page::Privacy => "Excluded files",
            Page::Activity => "Activity",
            Page::Account => "Account",
            Page::General => "General",
        }
    }

    pub fn about(self) -> &'static str {
        match self {
            Page::Folders => {
                "Chat with Work can search and read the files in these folders, and nothing \
                 else on this computer. It changes files only in folders where you allow it."
            }
            Page::Privacy => {
                "These files are never shared, even inside a shared folder. Chat with Work \
                 can't change this list."
            }
            Page::Activity => {
                "Every request from Chat with Work, as logged on this computer. The log never \
                 leaves it."
            }
            Page::Account => "This computer's pairing with your Chat with Work account.",
            Page::General => "The background agent that answers Chat with Work.",
        }
    }

    /// The page after this one, or before it, going round.
    fn step(self, forward: bool) -> Page {
        let at = Page::ALL.iter().position(|p| *p == self).unwrap_or(0);
        let len = Page::ALL.len();
        Page::ALL[if forward {
            (at + 1) % len
        } else {
            (at + len - 1) % len
        }]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    Chats,
    Composer,
    /// The list on Decisions or a bot's page.
    Main,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Modal {
    AddRoot {
        input: String,
    },
    ConfirmRemove {
        id: String,
        label: String,
        path: String,
    },
    /// Allow changes in a shared folder: say what that means first.
    ConfirmChanges {
        id: String,
        label: String,
    },
    /// Allow commands in a shared folder: say what that means first.
    ConfirmCommands {
        id: String,
        label: String,
    },
    /// A new label for a shared folder.
    RenameRoot {
        id: String,
        input: String,
    },
    /// The daemon refused a folder as too broad; ask before `i_know`.
    ConfirmBroad {
        path: String,
        reason: String,
    },
    /// `/delete`: deleting a chat can't be undone.
    ConfirmDelete {
        chat: u64,
        title: String,
    },
    /// `/logout`: forgetting the pairing.
    ConfirmLogout,
    /// The first run: send crash reports or not.
    CrashReports,
    /// Keys and commands, scrolled down by `scroll` lines.
    Help {
        scroll: usize,
    },
    /// The commands this computer runs for Chat with Work, with what the
    /// chosen one prints.
    Commands {
        selected: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    pub signal: super::theme::Signal,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DaemonCommand {
    Pause,
    Resume,
    AddRoot {
        path: String,
        label: Option<String>,
        i_know: bool,
    },
    RemoveRoot {
        id: String,
    },
    /// Show a shared folder to Chat with Work under another label.
    LabelRoot {
        id: String,
        label: String,
    },
    /// Allow changes in a shared folder, or make it read-only again.
    SetWritable {
        id: String,
        writable: bool,
    },
    /// Allow commands in a shared folder, or stop them, and whether they
    /// may use the network.
    SetCommands {
        id: String,
        commands: bool,
        network: bool,
        /// This computer's own services; `None` keeps them.
        local_services: Option<bool>,
    },
    /// Look for the daemon again now.
    Retry,
    /// Pair this computer (the device flow), from inside the TUI.
    Pair,
    /// Stop waiting for the pairing to be approved.
    CancelPairing,
    /// `cww daemon install`: register and start the background service.
    InstallService,
    /// `cww logout`: forget the pairing.
    Logout,
    /// Read the deny list in effect.
    LoadDeny,
}

/// A pairing started from the TUI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pairing {
    /// Asking the server for a code.
    Starting,
    /// The user has to approve this code on the server.
    Waiting {
        code: String,
        url: String,
        name: String,
        fingerprint: String,
        /// The page was opened in the browser.
        opened: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PairingMsg {
    Code {
        code: String,
        url: String,
        name: String,
        fingerprint: String,
        opened: bool,
    },
    /// Paired with this server, or why not.
    Finished(Result<String, String>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatCommand {
    Dictate(u64),
    StopDictation,
    CancelDictation,
    /// Read the list of chats.
    List,
    /// Read one chat as a transcript.
    Open(u64),
    /// Follow one chat live, or stop following.
    Follow(Option<u64>),
    /// Keep the chat list current, or stop.
    FollowList(bool),
    /// Ask in a chat, or in a new one.
    Send {
        chat: Option<u64>,
        text: String,
        /// A model picked with `/model`.
        model: Option<String>,
        web_search: Option<bool>,
        /// A project for a new chat, picked with `/project`.
        project: Option<u64>,
        /// Uploaded files, by `signed_id`.
        attachments: Vec<String>,
    },
    Cancel(u64),
    /// While an answer runs: a message that steers it, or waits for it to
    /// end (`steer: false`).
    Queue {
        chat: u64,
        text: String,
        steer: bool,
        /// Uploaded files, by `signed_id`.
        attachments: Vec<String>,
    },
    /// Take back a queued message this person sent.
    Unqueue {
        chat: u64,
        queued: Queued,
    },
    /// The models to pick from.
    Models,
    /// Approve a change the answer stopped at.
    Approve {
        chat: u64,
        tool_call: u64,
        for_rest_of_chat: bool,
    },
    /// Deny it, maybe saying what to do instead.
    Deny {
        chat: u64,
        tool_call: u64,
        reason: Option<String>,
    },
    /// Answer a question from a tool's server: the form's values, or
    /// nothing for a page that was visited.
    Answer {
        chat: u64,
        tool_call: u64,
        input: Option<serde_json::Value>,
    },
    Decline {
        chat: u64,
        tool_call: u64,
    },
    /// Read a file and upload it for the next question.
    Upload(String),
    Download {
        path: String,
        destination: String,
    },
    /// Retry, branch, rename, delete or share a chat.
    Act {
        chat: u64,
        action: ChatAction,
    },
    /// Ask the owner to allow chats, then check back until they answer.
    RequestAccess,
    /// Check back until the owner answers a request made earlier.
    WaitForAccess,
    /// Open a page of the paired server in the browser.
    OpenUrl(String),
    /// Read everything waiting for the person.
    Decisions,
    /// Read a bot's page, its runs filtered by `filter`.
    Bot {
        id: u64,
        filter: Option<String>,
    },
    /// Read a project's chats after `before` (its history's cursor), for
    /// "N more" past the chats the list holds.
    ProjectChats {
        project: u64,
        number: u64,
        before: Option<String>,
    },
    /// New bot's recipes.
    Recipes,
    /// A recipe's form, with these tools picked for its slots.
    Recipe {
        key: String,
        tools: Vec<(String, String)>,
    },
    /// New bot's sentence: start the chat that builds the bot.
    StartBotBuilder {
        sentence: String,
        project: Option<u64>,
    },
    /// Try a bot not made yet (a recipe's form, or a chat's card, `chat`),
    /// following the try until it ends.
    TryBot {
        body: serde_json::Value,
        origin: super::newbot::Origin,
    },
    MakeBot {
        body: serde_json::Value,
        origin: super::newbot::Origin,
    },
    /// Connect an integration in the browser, signed in as this person.
    Connect {
        key: String,
        server: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatAction {
    /// Pinned (true) or unpinned in the sidebar.
    Pin(bool),
    /// The latest question, answered again.
    Retry,
    /// The whole conversation, in a new chat.
    Branch,
    Rename(String),
    Delete,
    Share,
    Unshare,
}

/// What a chat action answered.
#[derive(Debug, Clone, PartialEq)]
pub enum Acted {
    Chat(ChatSummary),
    Deleted,
    Shared(Shared),
    Pins(super::chat::Pins),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    Daemon(DaemonCommand),
    Chat(ChatCommand),
    /// Put text on the clipboard (OSC 52).
    Copy(String),
    /// Ctrl-L: draw the whole screen again.
    Redraw,
    /// Keep a question in the history file.
    Remember(String),
    /// Follow what this command prints, or none.
    FollowCommand(Option<String>),
    /// Stop a command running on this computer.
    StopCommand(String),
    /// Save the crash report choice in config.toml.
    CrashReports(bool),
    /// Keep the sidebar's filter for the next run.
    RememberFilter(super::sidebar::Filter),
    /// Keep the sidebar hidden (true) or shown for the next run.
    RememberSidebar(bool),
    /// Start again in another organization: a saved sign-in by its ID, or
    /// this computer's own (`None`).
    SwitchOrganization(Option<String>),
    Quit,
}

#[derive(Debug, Clone, PartialEq)]
pub enum DaemonMsg {
    Status(Box<DaemonStatus>),
    NotRunning {
        offline: Box<Offline>,
        audit: Vec<AuditEntry>,
        suggestion: Option<Suggestion>,
    },
    Audit(Box<AuditEntry>),
    AuditHistory(Vec<AuditEntry>),
    Suggestions(Vec<Suggestion>),
    /// The deny list in effect, or why it can't be read.
    Deny(Result<DenyList, String>),
    /// The subscription ended: the daemon stopped.
    Lost,
    Pairing(PairingMsg),
    /// A command finished, with a sentence for the person or an error.
    Done {
        command: DaemonCommand,
        result: Result<String, String>,
    },
}

// A read list is the big one, and it goes through the channel once.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq)]
pub enum ChatMsg {
    Dictation(u64, dictation::Update),
    Listed(Result<ChatList, Failure>),
    Shown {
        chat: u64,
        result: Result<Transcript, Failure>,
    },
    Sent {
        chat: Option<u64>,
        result: Result<ChatSummary, Failure>,
    },
    Cancelled(Result<(), Failure>),
    /// A message sent while an answer runs went into the queue, or didn't.
    Queued {
        chat: u64,
        text: String,
        result: Result<ChatSummary, Failure>,
    },
    Unqueued {
        chat: u64,
        queued: Queued,
        result: Result<(), Failure>,
    },
    Access(Result<AccessRequest, Failure>),
    Live {
        chat: u64,
        live: Live,
    },
    /// Following a chat stopped with an error.
    FollowFailed {
        chat: u64,
        failure: Failure,
    },
    /// A change to the chat list.
    ListLive(ListLive),
    /// Keeping the list current stopped with an error.
    ListFollowFailed(Failure),
    Models(Result<Models, Failure>),
    /// A change was approved or denied.
    Decided {
        chat: u64,
        result: Result<ChatSummary, Failure>,
    },
    /// A file for the next question was uploaded, or not.
    Downloaded(Result<(), Failure>),
    Uploaded {
        path: String,
        result: Result<Uploaded, Failure>,
    },
    Acted {
        chat: u64,
        action: ChatAction,
        result: Result<Acted, Failure>,
    },
    Decisions(Result<super::chat::Decisions, Failure>),
    Bot {
        id: u64,
        /// The runs' filter it was read with.
        filter: Option<String>,
        result: Result<serde_json::Value, Failure>,
    },
    /// A page of a project's chats, and the cursor of the next.
    ProjectChats {
        project: u64,
        result: Result<(Vec<ChatSummary>, Option<String>), Failure>,
    },
    Recipes(Result<Vec<super::newbot::Recipe>, Failure>),
    Recipe {
        key: String,
        result: Result<serde_json::Value, Failure>,
    },
    BotBuilderStarted(Result<ChatSummary, Failure>),
    /// How a try stands, again each time it moves on.
    Trial {
        origin: super::newbot::Origin,
        result: Result<serde_json::Value, Failure>,
    },
    BotMade {
        origin: super::newbot::Origin,
        result: Result<serde_json::Value, Failure>,
    },
    Connected(Result<(), Failure>),
}

// One message at a time goes through the channel; a read chat is the big one.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq)]
pub enum Msg {
    /// A terminal focus report, never inferred from a daemon subscription.
    WindowFocus(bool),
    Key(KeyEvent),
    /// A click or the wheel, on what the last frame drew there.
    Mouse(MouseEvent),
    Paste(String),
    Resize,
    Daemon(DaemonMsg),
    OrganizationStatus(Result<Box<DaemonStatus>, String>),
    /// The commands running here, and what the chosen one printed.
    Commands(crate::commands::follow::Snapshot),
    /// A command was asked to stop, or couldn't be.
    CommandStopped(Result<(), String>),
    /// The crash report choice couldn't be saved.
    CrashReportsNotSaved(String),
    Chat(ChatMsg),
    /// Production worker replies are tied to the pairing that requested them.
    ScopedChat {
        generation: u64,
        message: ChatMsg,
    },
}

/// Whether chats can be used here, and if not, why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Access {
    /// Waiting for a running, paired daemon.
    Unknown,
    Loading,
    Ready,
    /// The owner hasn't allowed this computer to use their chats yet.
    NeedsApproval {
        /// They were asked, in Settings.
        requested: bool,
        url: Option<String>,
    },
    /// Chats can't be used here right now, for this reason.
    Unavailable(Failure),
}

/// How the open chat's live updates are doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Following {
    No,
    Starting,
    Live,
    /// The daemon lost Chat with Work for a moment and keeps trying.
    Offline,
    /// The server refused to follow this chat.
    Refused,
    /// The daemon's connection to the server can't follow chats.
    Unsupported,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ChatPane {
    pub access: Access,
    pub list: ChatList,
    /// The server keeps the list current, so it needn't be read again
    /// after each change made here.
    pub list_live: bool,
    /// The selected row of the sidebar, in [`ChatPane::side_items`]: New
    /// bot, New chat and Decisions, then the rows under the search.
    pub selected: usize,
    /// What's typed after `/`, while searching.
    pub search: Option<String>,
    /// What's open and shown in the projects' tree, and the filter.
    pub tree: super::sidebar::Tree,
    /// Decisions, as last read; `None` until opened.
    pub decisions: Option<super::chat::Decisions>,
    pub decisions_loading: bool,
    pub decisions_error: Option<String>,
    /// A read of the list for its sidebar is under way.
    pub relisting: bool,
    /// The sidebar changed again while it was read: read it once more.
    pub relist_again: bool,
    /// Decisions changed while they were read: read them once more.
    pub decisions_again: bool,
    /// The selected row of Decisions.
    pub decision_row: usize,
    /// The bot shown, as last read.
    pub bot_page: Option<BotPage>,
    /// New bot, while it's open.
    pub new_bot: Option<super::newbot::NewBot>,
    /// The organizations this computer is signed in to, for `/org`.
    pub orgs: Vec<OrgChoice>,
    /// The saved sign-in the chats are from; `None` is the computer's own.
    pub current_org: Option<String>,
    /// What trying or making the open chat's proposed bot said.
    pub draft_result: Vec<String>,
    pub draft_busy: Option<&'static str>,
    /// The open chat; `None` is a new one.
    pub open: Option<u64>,
    pub transcript: Option<Transcript>,
    /// A read of the open chat is under way; `stale` asks for one more.
    pub loading: bool,
    pub stale: bool,
    pub following: Following,
    /// Answer text streamed in and not read back yet, by message.
    pub streamed: super::streaming::Answers,
    /// What the running step reports doing.
    pub progress: Option<String>,
    /// The question just sent, until the chat shows it.
    pub pending_question: Option<String>,
    /// Messages sent while the answer runs, until the chat's queue (or its
    /// conversation) shows them.
    pub pending_queued: Vec<PendingQueued>,
    /// A queued message being taken back.
    pub unqueueing: Option<u64>,
    pub input: Composer,
    pub dictation: dictation::State,
    /// Questions asked before, for Up and Down.
    pub history: History,
    /// The selected row of the slash command list.
    pub menu: usize,
    /// Esc closed the list; it opens again when the text changes.
    pub menu_closed: bool,
    /// A list to pick from (`/resume`, `/model`, `/project`).
    pub picker: Option<Picker>,
    pub models: ModelList,
    /// The model picked with `/model`, for the chat it was picked in.
    pub model: Option<ModelChoice>,
    pub web_search: Option<bool>,
    pending_web: Option<String>,
    /// The project the next new chat starts in.
    pub project: Option<Project>,
    /// Files for the next question.
    pub attachments: Vec<Attached>,
    /// The selected answer to the change waiting for approval.
    pub decision: usize,
    /// Which change `decision` is for.
    pub decision_for: Option<u64>,
    /// A decision is on its way.
    pub deciding: bool,
    /// Typing what to do instead of the denied change.
    pub reason: bool,
    /// The answers to the question waiting, as they're filled in.
    pub form: Form,
    pub sending: bool,
    pub stopping: bool,
    pub error: Option<String>,
    /// Transcript lines scrolled up from the newest.
    pub scroll: usize,
    /// After sending, the newest question stays near the top with its
    /// answer growing under it, as the web scrolls, until the person
    /// scrolls themselves.
    pub pinned: bool,
    /// Where a pinned view was last drawn, in lines up from the newest,
    /// so scrolling away from it starts there.
    pub pinned_scroll: std::cell::Cell<usize>,
    /// Show every tool step under its activity line.
    pub show_steps: bool,
}

impl Default for ChatPane {
    fn default() -> Self {
        Self {
            access: Access::Unknown,
            list: ChatList::default(),
            list_live: false,
            selected: 0,
            search: None,
            tree: super::sidebar::Tree::default(),
            decisions: None,
            decisions_loading: false,
            decisions_error: None,
            relisting: false,
            relist_again: false,
            decisions_again: false,
            decision_row: 0,
            bot_page: None,
            new_bot: None,
            orgs: Vec::new(),
            current_org: None,
            draft_result: Vec::new(),
            draft_busy: None,
            open: None,
            transcript: None,
            loading: false,
            stale: false,
            following: Following::No,
            streamed: super::streaming::Answers::default(),
            progress: None,
            pending_question: None,
            pending_queued: Vec::new(),
            unqueueing: None,
            input: Composer::default(),
            dictation: dictation::State::default(),
            history: History::default(),
            menu: 0,
            menu_closed: false,
            picker: None,
            models: ModelList::Unknown,
            model: None,
            web_search: None,
            pending_web: None,
            project: None,
            attachments: Vec::new(),
            decision: 0,
            decision_for: None,
            deciding: false,
            reason: false,
            form: Form::default(),
            sending: false,
            stopping: false,
            error: None,
            scroll: 0,
            pinned: false,
            pinned_scroll: std::cell::Cell::new(0),
            show_steps: false,
        }
    }
}

/// A row of the sidebar that can be selected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SideItem {
    Reconnect,
    NewBot,
    NewChat,
    Decisions,
    /// A chat, under its project or in Recent.
    Chat(u64),
    /// A bot, one row, under its project or in Recent.
    Bot(u64),
    /// A project's header in the tree: Enter opens or closes it.
    Project(u64),
    /// A pinned chat, in Pinned (it stays in its list too, as on the web).
    PinnedChat(u64),
    PinnedBot(u64),
    /// "N more" under a project: its next chats, in place.
    More(u64),
    /// "Show fewer": back to its first few.
    Fewer(u64),
    /// "N more" under the top-level projects.
    MoreProjects,
}

/// An organization this computer is signed in to: its own pairing (`id`
/// `None`), or a saved sign-in (`cww login --organization`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrgChoice {
    pub id: Option<String>,
    pub name: String,
}

/// A bot's page: what the server said of it, and the runs listed.
#[derive(Debug, Clone, PartialEq)]
pub struct BotPage {
    pub id: u64,
    /// The runs' filter: `None` for All, or `waiting`, `yours`, ...
    pub filter: Option<String>,
    /// `{"bot": {...}, "runs": [...]}` as the server sent it.
    pub data: Option<serde_json::Value>,
    pub loading: bool,
    pub error: Option<String>,
    /// The selected run.
    pub selected: usize,
    /// It changed again while it was read: read it once more after.
    pub again: bool,
}

impl BotPage {
    pub fn bot(&self) -> Option<&serde_json::Value> {
        self.data.as_ref().map(|d| &d["bot"])
    }

    /// Its runs, newest first: under the bot, or beside it.
    pub fn runs(&self) -> Vec<&serde_json::Value> {
        let data = match &self.data {
            Some(data) => data,
            None => return Vec::new(),
        };
        data["bot"]["runs"]
            .as_array()
            .or(data["runs"].as_array())
            .map(|runs| runs.iter().collect())
            .unwrap_or_default()
    }

    /// The runs' filters as the bot's page offers them: `(key, label)`.
    pub fn filters(&self) -> Vec<(Option<String>, String)> {
        let given = self.data.as_ref().and_then(|d| {
            d["bot"]["run_filters"]
                .as_array()
                .or(d["run_filters"].as_array())
        });
        match given {
            Some(filters) => filters
                .iter()
                .map(|f| {
                    (
                        f["key"].as_str().map(str::to_string),
                        f["label"].as_str().unwrap_or_default().to_string(),
                    )
                })
                .collect(),
            None => vec![(None, "All".to_string())],
        }
    }
}

/// Whether `a` goes above `b` in the list: its latest question is newer,
/// or, asked at the same time, it's the newer chat.
fn above(a: &ChatSummary, b: &ChatSummary) -> bool {
    let (x, y) = (a.asked_at(), b.asked_at());
    match (parse_ts(x), parse_ts(y)) {
        (Some(x), Some(y)) if x != y => x > y,
        (None, _) | (_, None) if x != y => x > y,
        _ => a.number > b.number,
    }
}

/// What `g` waits for.
pub const GO_HINT: &str =
    "g then: d Decisions · s Settings · c Chats · b Bots · a All · l Activity";

/// What `/model` can offer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelList {
    Unknown,
    Loading,
    Ready(Models),
    /// This server or daemon can't offer a choice, as this sentence says.
    Unavailable(String),
}

/// A model picked with `/model`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelChoice {
    /// The chat it was picked in; `None` for the next new chat.
    pub chat: Option<u64>,
    pub id: String,
    pub name: String,
}

/// A message sent while an answer runs, on its way to the queue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingQueued {
    pub text: String,
    pub steer: bool,
    /// Its files, back to the composer if the server won't take them.
    pub attachments: Vec<Attached>,
}

/// A file for the next question.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attached {
    pub path: String,
    pub name: String,
    /// Its `signed_id` and size once uploaded.
    pub uploaded: Option<(String, u64)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picker {
    pub kind: PickerKind,
    pub query: String,
    pub selected: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickerKind {
    Chats,
    Models,
    /// The project the next new chat starts in.
    Projects,
    /// A bot to open.
    Bots,
    /// An organization to switch to.
    Orgs,
    /// A project whose chats to pick from.
    Places,
    /// The chats of the project by this id.
    ProjectChats(u64),
    /// Chats and bots by name, for `/search` and `/open`.
    Search,
}

/// One row of a picker.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PickItem<'a> {
    Chat(&'a ChatSummary),
    Model(&'a Model),
    /// `None` is "no project".
    Project(Option<&'a Project>),
    Bot(&'a super::sidebar::BotRow),
    Org(&'a OrgChoice),
    /// A project to look into.
    Place(&'a Project),
}

/// The answers to a change waiting for approval, as the prompt lists them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    Approve,
    /// Approve, and don't ask again for this tool in this chat.
    ApproveAll,
    Deny,
    /// Deny, and say what to do instead.
    DenyWithReason,
}

/// A question's form, as it's filled in.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Form {
    /// The question it answers.
    pub question: Option<u64>,
    /// Each field's value, as typed or picked; empty leaves it out.
    pub values: Vec<String>,
    /// The selected row.
    pub row: usize,
    /// The field being typed in the composer.
    pub editing: Option<usize>,
}

impl Form {
    /// The values to send, by field name, typed as the fields ask.
    pub fn input(&self, question: &super::chat::Question) -> serde_json::Value {
        let mut input = serde_json::Map::new();
        for (field, value) in question.fields.iter().zip(&self.values) {
            let value = value.trim();
            if value.is_empty() {
                continue;
            }
            let json = match field.kind.as_str() {
                "boolean" => serde_json::Value::Bool(value == "yes"),
                "array" => value
                    .split(',')
                    .map(|v| serde_json::Value::String(v.trim().to_string()))
                    .filter(|v| v.as_str() != Some(""))
                    .collect(),
                // Numbers go as typed: the server reads them as a form does.
                _ => serde_json::Value::String(value.to_string()),
            };
            input.insert(field.name.clone(), json);
        }
        serde_json::Value::Object(input)
    }
}

/// A row of a question's form.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormRow {
    Field(usize),
    /// A page to visit: open it in the browser.
    OpenPage,
    /// Send the answer (for a page: it was visited).
    Send,
    Decline,
}

/// A field picked from a list: its choices, or yes and no.
pub fn field_has_choices(field: &super::chat::Field) -> bool {
    !field_options(field).is_empty() && field.kind != "array"
}

/// What a field can be set to with Left and Right.
pub fn field_options(field: &super::chat::Field) -> Vec<String> {
    if field.kind == "boolean" {
        return vec!["yes".into(), "no".into()];
    }
    match &field.choices {
        Some(choices) if field.kind != "array" => {
            let mut options = choices.clone();
            if !field.required {
                options.push(String::new());
            }
            options
        }
        _ => Vec::new(),
    }
}

/// What the mouse can click or scroll, where the last frame drew it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Hit {
    /// A settings page in the list.
    Page(Page),
    /// Back to the chats, from the settings.
    Back,
    /// Your name, or the status indicator: the settings.
    Settings,
    /// The search row.
    Search,
    /// A row of the sidebar.
    Side(SideItem),
    /// A word of the sidebar's filter.
    Filter(super::sidebar::Filter),
    /// The chat list, for the wheel.
    Chats,
    Root(usize),
    /// A row of Decisions, or a run on a bot's page.
    Row(usize),

    /// A page of the web's settings, by its place in the list's links.
    Web(usize),
    Composer,
    /// A row of the slash command list.
    Menu(usize),
    Pick(usize),
    /// A row of the approval prompt.
    Choice(usize),
    /// A row of a question's form.
    Ask(usize),
    /// The x above a queued message this person sent.
    Unqueue(u64),
    Link(String),
    Transcript,
    Log,
}

/// Where things are on screen, from the last frame drawn.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Hits(Vec<(Rect, Hit)>);

impl Hits {
    pub fn add(&mut self, rect: Rect, hit: Hit) {
        if rect.width > 0 && rect.height > 0 {
            self.0.push((rect, hit));
        }
    }

    /// What's at a cell: the last thing drawn there wins.
    pub fn at(&self, x: u16, y: u16) -> Option<&Hit> {
        self.0
            .iter()
            .rev()
            .find(|(rect, _)| rect.contains(ratatui::layout::Position::new(x, y)))
            .map(|(_, hit)| hit)
    }
}

impl ChatPane {
    pub fn ready(&self) -> bool {
        self.access == Access::Ready
    }

    pub fn cached_at(&self) -> Option<&str> {
        self.transcript
            .as_ref()
            .and_then(|t| t.cached_at.as_deref())
            .or(self.list.cached_at.as_deref())
    }

    /// The chats the sidebar's rows show, in their order.
    pub fn visible(&self) -> Vec<&ChatSummary> {
        self.side_items()
            .into_iter()
            .filter_map(|item| match item {
                SideItem::Chat(number) => self.chat(number),
                _ => None,
            })
            .collect()
    }

    /// The sidebar's rows that can be selected, in order: New bot, New
    /// chat and Decisions, then the list under the search.
    pub fn side_items(&self) -> Vec<SideItem> {
        let mut items = self.top_items();
        items.extend(self.rows().into_iter().filter_map(|row| match row {
            super::sidebar::Row::Item { item, .. } => Some(item),
            super::sidebar::Row::Label(_) => None,
        }));
        items
    }

    pub fn selected_item(&self) -> Option<SideItem> {
        self.side_items().get(self.selected).copied()
    }

    /// The selected chat, unless something else is selected.
    pub fn selected_chat(&self) -> Option<&ChatSummary> {
        match self.selected_item()? {
            SideItem::Chat(number) | SideItem::PinnedChat(number) => self.chat(number),
            _ => None,
        }
    }

    /// Select `item`, where the sidebar shows it.
    pub fn select(&mut self, item: SideItem) -> bool {
        match self.side_items().iter().position(|i| *i == item) {
            Some(at) => {
                self.selected = at;
                true
            }
            None => false,
        }
    }

    /// The first row the search leaves, or New chat.
    fn select_first_match(&mut self) {
        let top = self.top_items().len();
        let items = self.side_items();
        self.selected = if items.len() > top {
            top
        } else {
            self.top_items()
                .iter()
                .position(|i| *i == SideItem::NewChat)
                .unwrap_or(0)
        };
    }

    /// Change the list, keeping the same row selected where it's still
    /// there. Live updates and reads of the list go through here.
    fn keep_selection(&mut self, change: impl FnOnce(&mut Self)) {
        let before = self.side_items().get(self.selected).copied();
        change(self);
        let items = self.side_items();
        self.selected = before
            .and_then(|item| items.iter().position(|i| *i == item))
            .unwrap_or(self.selected)
            .min(items.len() - 1);
    }

    /// The whole list, as read.
    pub fn set_list(&mut self, list: ChatList) {
        // Pages of a project read past the list go with the old list.
        self.keep_selection(|pane| {
            pane.list = list;
            pane.tree.limit.clear();
            pane.tree.cursors.clear();
        });
    }

    /// A chat as the server last sent it: new ones go in, others are
    /// replaced, and the list stays newest question first, as on the web.
    pub fn upsert_chat(&mut self, chat: ChatSummary) {
        self.keep_selection(|pane| {
            let chats = &mut pane.list.chats;
            chats.retain(|c| c.number != chat.number);
            let at = chats
                .iter()
                .position(|c| above(&chat, c))
                .unwrap_or(chats.len());
            chats.insert(at, chat.clone());
            if let Some(transcript) = pane
                .transcript
                .as_mut()
                .filter(|t| t.chat.number == chat.number)
            {
                transcript.chat = chat;
            }
        });
    }

    /// This person just asked in a chat: it goes to the top at once, as
    /// the server will put it, before the server's copy says so.
    pub fn asked(&mut self, number: u64, at: OffsetDateTime) {
        let Some(mut chat) = self.list.chats.iter().find(|c| c.number == number).cloned() else {
            return;
        };
        if let Ok(at) = at.format(&Rfc3339)
            && parse_ts(&at) > parse_ts(chat.asked_at())
        {
            chat.last_asked_at = at;
            self.upsert_chat(chat);
        }
    }

    /// A chat that's gone from the list.
    pub fn remove_chat(&mut self, number: u64) {
        self.keep_selection(|pane| pane.list.chats.retain(|c| c.number != number));
    }

    /// The projects, as the server last listed them.
    pub fn set_projects(&mut self, projects: Vec<Project>) {
        self.keep_selection(|pane| pane.list.projects = projects);
    }

    /// The open chat, as last read or listed.
    pub fn open_summary(&self) -> Option<&ChatSummary> {
        let number = self.open?;
        self.transcript
            .as_ref()
            .map(|t| &t.chat)
            .filter(|chat| chat.number == number)
            .or_else(|| self.list.chats.iter().find(|chat| chat.number == number))
    }

    /// An answer is on its way in the open chat.
    pub fn working(&self) -> bool {
        self.cached_at().is_none()
            && (self.sending || self.open_summary().is_some_and(ChatSummary::processing))
    }

    /// An answer runs in the open chat, so what's sent now waits in its
    /// queue: Enter steers the answer, Alt-Enter waits for it to end.
    pub fn queues(&self) -> bool {
        self.cached_at().is_none()
            && !self.sending
            && self.open.is_some()
            && self.open_summary().is_some_and(ChatSummary::processing)
    }

    /// The newest queued message this person can take back, unless it's
    /// being taken back already.
    pub fn last_unqueueable(&self) -> Option<&Queued> {
        self.transcript
            .as_ref()
            .filter(|t| Some(t.chat.number) == self.open)
            .and_then(Transcript::last_unqueueable)
            .filter(|q| self.unqueueing != Some(q.id))
    }

    /// The change this person can decide now in the open chat.
    pub fn pending_decision(&self) -> Option<&Approval> {
        if self.cached_at().is_some() {
            return None;
        }
        self.transcript
            .as_ref()
            .filter(|t| Some(t.chat.number) == self.open && !t.chat.processing())
            .and_then(Transcript::next_decision)
    }

    /// The question from a tool's server this person can answer now, once
    /// no change waits for them first.
    pub fn pending_question(&self) -> Option<&super::chat::Question> {
        if self.cached_at().is_some() || self.pending_decision().is_some() {
            return None;
        }
        self.transcript
            .as_ref()
            .filter(|t| Some(t.chat.number) == self.open && !t.chat.processing())
            .and_then(Transcript::next_question)
    }

    /// The rows of a question's form: each field, then send and decline;
    /// for a page, open it, then done and decline.
    pub fn question_rows(question: &super::chat::Question) -> Vec<FormRow> {
        let mut rows: Vec<FormRow> = if question.is_url() {
            vec![FormRow::OpenPage]
        } else {
            (0..question.fields.len()).map(FormRow::Field).collect()
        };
        rows.extend([FormRow::Send, FormRow::Decline]);
        rows
    }

    /// The answers the prompt offers for `approval`.
    pub fn choices(approval: &Approval) -> Vec<Choice> {
        let mut choices = vec![Choice::Approve];
        if approval.allow_for_rest_of_chat {
            choices.push(Choice::ApproveAll);
        }
        choices.extend([Choice::Deny, Choice::DenyWithReason]);
        choices
    }

    /// The model the next question is asked with, by name: the one picked
    /// for this chat, else the chat's own.
    pub fn model_name(&self) -> Option<&str> {
        match &self.model {
            Some(choice) if choice.chat == self.open => Some(&choice.name),
            _ => self
                .open_summary()
                .and_then(|c| c.model.as_ref())
                .map(|m| m.name.as_str()),
        }
    }

    /// The model picked for the next question here, if any.
    fn model_for_question(&self) -> Option<String> {
        self.model
            .as_ref()
            .filter(|choice| choice.chat == self.open)
            .map(|choice| choice.id.clone())
    }

    /// The rows the open picker shows, filtered by its query.
    pub fn pick_items(&self) -> Vec<PickItem<'_>> {
        let Some(picker) = &self.picker else {
            return Vec::new();
        };
        let query = picker.query.trim().to_lowercase();
        let has = |text: &str| query.is_empty() || text.to_lowercase().contains(&query);
        match picker.kind {
            PickerKind::Chats => self
                .list
                .chats
                .iter()
                .filter(|c| {
                    has(&c.title)
                        || c.number.to_string() == query.trim_start_matches('#')
                        || c.project.as_ref().is_some_and(|p| has(&p.name))
                })
                .map(PickItem::Chat)
                .collect(),
            PickerKind::Models => match &self.models {
                ModelList::Ready(models) => models
                    .models
                    .iter()
                    .filter(|m| has(&m.name) || has(&m.provider) || m.id == query)
                    .map(PickItem::Model)
                    .collect(),
                _ => Vec::new(),
            },
            PickerKind::Orgs => self
                .orgs
                .iter()
                .filter(|o| has(&o.name))
                .map(PickItem::Org)
                .collect(),
            PickerKind::Bots => self
                .sidebar()
                .map(|s| {
                    s.bots
                        .iter()
                        .filter(|b| has(&b.name))
                        .map(PickItem::Bot)
                        .collect()
                })
                .unwrap_or_default(),
            PickerKind::ProjectChats(id) => self
                .list
                .chats
                .iter()
                .filter(|c| c.project.as_ref().is_some_and(|p| p.id == id))
                .filter(|c| has(&c.title) || c.number.to_string() == query.trim_start_matches('#'))
                .map(PickItem::Chat)
                .collect(),
            PickerKind::Places => self
                .list
                .projects
                .iter()
                .filter(|p| has(&p.name))
                .map(PickItem::Place)
                .collect(),
            PickerKind::Search => {
                let mut items: Vec<PickItem> = self
                    .list
                    .chats
                    .iter()
                    .filter(|c| {
                        has(&c.title)
                            || c.number.to_string() == query.trim_start_matches('#')
                            || c.project.as_ref().is_some_and(|p| has(&p.name))
                    })
                    .map(PickItem::Chat)
                    .collect();
                if let Some(sidebar) = self.sidebar() {
                    items.extend(
                        sidebar
                            .bots
                            .iter()
                            .filter(|b| has(&b.name))
                            .map(PickItem::Bot),
                    );
                }
                items
            }
            PickerKind::Projects => {
                let mut items = Vec::new();
                if query.is_empty() || "no project".contains(&query) {
                    items.push(PickItem::Project(None));
                }
                items.extend(
                    self.list
                        .projects
                        .iter()
                        .filter(|p| has(&p.name))
                        .map(|p| PickItem::Project(Some(p))),
                );
                items
            }
        }
    }

    /// The model the open chat (or a new one) uses now, to mark it.
    pub fn current_model_id(&self) -> Option<&str> {
        match &self.model {
            Some(choice) if choice.chat == self.open => Some(&choice.id),
            _ => match self.open_summary() {
                Some(chat) => chat.model.as_ref().map(|m| m.id.as_str()),
                None if self.open.is_none() => match &self.models {
                    ModelList::Ready(models) => models.default_model_id.as_deref(),
                    _ => None,
                },
                None => None,
            },
        }
    }

    /// The last answer, as Markdown.
    pub fn last_answer(&self) -> Option<&str> {
        let read = self.transcript.as_ref().and_then(|t| {
            t.entries.iter().rev().find_map(|e| match e {
                Entry::Assistant { content, .. } if !content.trim().is_empty() => {
                    Some(content.as_str())
                }
                _ => None,
            })
        });
        let streamed = self
            .streamed
            .values()
            .next_back()
            .map(String::as_str)
            .filter(|t| !t.trim().is_empty());
        streamed.or(read)
    }

    /// Why a question can't be asked right now, as the composer says it.
    pub fn locked_reason(&self) -> Option<&str> {
        if self.cached_at().is_some() {
            return Some("Offline · reconnect to reply");
        }
        if self.open.is_some() {
            self.transcript
                .as_ref()
                .and_then(|t| t.locked_reason.as_deref())
        } else {
            self.list.locked_reason.as_deref()
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct App {
    pub daemon: Daemon,
    chat_daemon: Option<Daemon>,
    chat_account: Option<String>,
    /// Unknown initial terminal focus is treated as background.
    pub window_focused: bool,
    pub chat_generation: u64,
    chat_scope: Option<(String, String)>,
    /// Oldest first.
    pub audit: Vec<AuditEntry>,
    pub suggestions: Vec<Suggestion>,
    /// The deny list, once read for its page.
    pub deny: Option<Result<DenyList, String>>,
    pub view: View,
    pub focus: Focus,
    pub selected_root: usize,
    /// Log lines scrolled up from the newest.
    pub log_scroll: usize,
    /// The selected page of the web's settings, on the Account page.
    pub selected_link: usize,
    /// Lines the Excluded files page is scrolled down by.
    pub page_scroll: usize,
    pub modal: Option<Modal>,
    pub notice: Option<Notice>,
    pub pairing: Option<Pairing>,
    /// The first-run offer was answered.
    pub offer_dismissed: bool,
    pub chat: ChatPane,
    /// For showing times in local time.
    pub utc_offset: UtcOffset,
    pub quit: bool,
    /// Ctrl-C was pressed once with nothing to clear: again quits.
    pub quit_armed: bool,
    /// What the last frame drew where, for the mouse.
    pub hits: Hits,
    /// Effects to run after the message at hand, such as reading what a
    /// page shows when it opens.
    later: Vec<Effect>,
    /// The commands this computer runs for Chat with Work.
    pub commands: crate::commands::follow::Snapshot,
    /// Whether crash reports are sent, as the General page shows it.
    pub crash_reports: crate::crash_reports::Consent,
    /// `[` or `/sidebar` hid the sidebar; kept between runs.
    pub sidebar_hidden: bool,
    /// The desktop app's reduce motion setting: the composer's rainbow
    /// holds still while an answer is written.
    pub reduce_motion: bool,
    /// `g` was pressed: the next key says where to go.
    pub go: bool,
}

impl App {
    pub fn new(utc_offset: UtcOffset) -> Self {
        Self {
            daemon: Daemon::Unknown,
            chat_daemon: None,
            chat_account: None,
            window_focused: false,
            chat_generation: 0,
            chat_scope: None,
            audit: Vec::new(),
            suggestions: Vec::new(),
            deny: None,
            view: View::Chat,
            focus: Focus::Chats,
            selected_root: 0,
            log_scroll: 0,
            selected_link: 0,
            page_scroll: 0,
            modal: None,
            notice: None,
            pairing: None,
            offer_dismissed: false,
            chat: ChatPane::default(),
            utc_offset,
            quit: false,
            quit_armed: false,
            hits: Hits::default(),
            later: Vec::new(),
            commands: crate::commands::follow::Snapshot::default(),
            crash_reports: crate::crash_reports::Consent::default(),
            sidebar_hidden: false,
            reduce_motion: false,
            go: false,
        }
    }

    /// With the sidebar shown or hidden as the person left it, and the
    /// desktop app's reduce motion setting.
    pub fn with_layout(mut self, sidebar_hidden: bool, reduce_motion: bool) -> Self {
        self.sidebar_hidden = sidebar_hidden;
        self.reduce_motion = reduce_motion;
        self
    }

    /// With the organizations this computer is signed in to, and which one
    /// the chats are from.
    pub fn with_organizations(mut self, orgs: Vec<OrgChoice>, current: Option<String>) -> Self {
        self.chat.orgs = orgs;
        self.chat.current_org = current;
        self
    }

    /// With the sidebar's filter as the person left it.
    pub fn with_filter(mut self, filter: super::sidebar::Filter) -> Self {
        self.chat.tree.filter = filter;
        self
    }

    /// With the crash report choice, asking for it first if nobody has
    /// made one.
    pub fn with_crash_reports(mut self, consent: crate::crash_reports::Consent) -> Self {
        if consent.undecided() {
            self.modal = Some(Modal::CrashReports);
        }
        self.crash_reports = consent;
        self
    }

    /// With the questions asked in earlier runs, for Up.
    pub fn with_history(mut self, history: Vec<String>) -> Self {
        self.chat.history = History::new(history);
        self
    }

    pub fn with_organization(mut self, account: String) -> Self {
        self.chat_daemon = Some(Daemon::Unknown);
        self.chat_account = Some(account);
        self
    }

    pub fn organization_name(&self) -> Option<&str> {
        self.chat_account.as_ref().and_then(|_| {
            (!self.chat.list.account.name.is_empty())
                .then_some(self.chat.list.account.name.as_str())
        })
    }

    pub fn chat_daemon(&self) -> &Daemon {
        self.chat_daemon.as_ref().unwrap_or(&self.daemon)
    }

    fn organization_status(&mut self, status: Result<Box<DaemonStatus>, String>) -> Vec<Effect> {
        if self.chat_daemon.is_none() {
            return Vec::new();
        }
        let connected = self.chat_daemon().connection() == Some("connected");
        match status {
            Ok(status) => {
                self.chat_daemon = Some(Daemon::Running(status));
                self.notice = None;
                self.load_chats(connected)
            }
            Err(error) => {
                self.chat_daemon = Some(Daemon::Unknown);
                let effects = self.reset_chat_scope();
                self.chat.access =
                    Access::Unavailable(super::chat::Failure::new("unavailable", &error));
                self.notice(super::theme::Signal::Attention, &error);
                effects
            }
        }
    }

    /// Effects to run once, at start. Chats wait for the daemon's status.
    pub fn start(&self) -> Vec<Effect> {
        Vec::new()
    }

    pub fn update(&mut self, msg: Msg) -> Vec<Effect> {
        let mut effects = self.handle(msg);
        let reading_copy = self.chat.cached_at().is_some();
        if self.view != View::Chat || !self.chat.ready() || self.quit || reading_copy {
            effects.extend(self.cancel_dictation());
        }
        effects.append(&mut self.later);
        if reading_copy {
            // A key, mouse click or a delayed command from a live screen
            // can only navigate or revalidate a copy. Nothing queues offline.
            effects.retain(|effect| match effect {
                Effect::Chat(command) => matches!(
                    command,
                    ChatCommand::List
                        | ChatCommand::Open(_)
                        | ChatCommand::Follow(_)
                        | ChatCommand::FollowList(_)
                        | ChatCommand::CancelDictation
                ),
                _ => true,
            });
        }
        effects
    }

    fn handle(&mut self, msg: Msg) -> Vec<Effect> {
        match msg {
            Msg::WindowFocus(focused) => {
                self.window_focused = focused;
                // Back from the browser: a service may be connected now.
                let shown = self.view == View::NewBot;
                match self.chat.new_bot.as_mut().and_then(|n| n.form.as_mut()) {
                    Some(form) if focused && shown && !form.loading => {
                        form.loading = true;
                        vec![Effect::Chat(ChatCommand::Recipe {
                            key: form.key.clone(),
                            tools: form.tools(),
                        })]
                    }
                    _ => Vec::new(),
                }
            }
            Msg::Key(key) => self.key(key),
            Msg::Mouse(event) => self.mouse(event),
            Msg::Paste(text) => {
                if self.chat.cached_at().is_none() || self.view != View::Chat {
                    self.paste(&text);
                }
                Vec::new()
            }
            Msg::Resize => Vec::new(),
            Msg::Daemon(msg) => self.daemon_msg(msg),
            Msg::OrganizationStatus(status) => self.organization_status(status),
            Msg::Commands(snapshot) => {
                self.commands = snapshot;
                Vec::new()
            }
            Msg::CommandStopped(Ok(())) => {
                self.notice(super::theme::Signal::Idle, "Stopping the command…");
                Vec::new()
            }
            Msg::CommandStopped(Err(why)) => {
                self.notice(
                    super::theme::Signal::Negative,
                    &format!("Couldn't stop the command: {why}"),
                );
                Vec::new()
            }
            Msg::CrashReportsNotSaved(why) => {
                self.notice(
                    super::theme::Signal::Negative,
                    &format!("Couldn't save the crash report setting: {why}"),
                );
                Vec::new()
            }
            Msg::Chat(msg) => self.chat_msg(msg),
            Msg::ScopedChat {
                generation,
                message,
            } => {
                if generation == self.chat_generation {
                    self.chat_msg(message)
                } else {
                    Vec::new()
                }
            }
        }
    }

    /// Only the loaded transcript currently visible in a focused terminal.
    /// The account comes from that screen's list, never a daemon status.
    pub fn notification_view(&self) -> Option<crate::notification_presence::View> {
        if !self.window_focused
            || self.quit
            || self.view != View::Chat
            || !self.paired()
            || !self.chat.ready()
            || self.chat.error.is_some()
            || self.modal.is_some()
            || self.pairing.is_some()
            || self.chat.picker.is_some()
            || self.chat.list.account.id.is_empty()
        {
            return None;
        }
        let transcript = self.chat.transcript.as_ref()?;
        let chat = self.chat.open?;
        (transcript.chat.number == chat).then(|| crate::notification_presence::View {
            account: self.chat.list.account.id.clone(),
            chat,
        })
    }

    /// The first-run offer to share Documents, when it applies: nothing is
    /// shared, the folder exists, and the person hasn't answered yet.
    pub fn offer(&self) -> Option<&Suggestion> {
        if self.offer_dismissed
            || matches!(self.daemon, Daemon::Unknown)
            || !self.daemon.roots().is_empty()
        {
            return None;
        }
        self.suggestions.iter().find(|s| s.exists)
    }

    /// The folder to prefill when adding one.
    fn default_folder(&self) -> String {
        self.suggestions
            .iter()
            .find(|s| s.exists && !self.daemon.roots().iter().any(|r| r.local_path == s.path))
            .map(|s| s.path.clone())
            .unwrap_or_default()
    }

    /// Focus targets, in Tab order.
    pub fn focus_order(&self) -> Vec<Focus> {
        if matches!(self.view, View::Decisions | View::Bot(_) | View::NewBot) {
            vec![Focus::Chats, Focus::Main]
        } else if self.chat.ready() {
            vec![Focus::Chats, Focus::Composer]
        } else {
            vec![Focus::Chats]
        }
    }

    /// Whether something on screen moves, so the loop needs frames: a
    /// folder being indexed while its page shows, the connection coming
    /// up, an answer being written.
    pub fn animating(&self) -> bool {
        let indexing = self.view == View::Settings(Page::Folders)
            && matches!(self.daemon, Daemon::Running(_))
            && self
                .daemon
                .roots()
                .iter()
                .any(|r| r.index == "indexing" || r.index == "pending");
        // A chat being answered shimmers in the list, while the list is
        // current enough to say when it stops.
        let listed = self.chat.list_live && self.chat.list.chats.iter().any(|c| c.processing());
        let chat = self.view == View::Chat
            && (self.chat.working()
                || listed
                || (self.chat.loading && self.chat.transcript.is_none()));
        let connection = if self.view == View::Chat {
            self.chat_daemon()
        } else {
            &self.daemon
        };
        indexing || connection.connection() == Some("connecting") || chat
    }

    /// How long the loop may sleep before the screen goes stale: a frame
    /// while something moves, otherwise forever. Nothing on screen counts
    /// time by itself.
    pub fn next_wakeup(&self, _now: OffsetDateTime) -> Option<Duration> {
        self.animating().then_some(FRAME)
    }

    /// The settings page that helps most right now: pairing when this
    /// computer isn't paired, the daemon when it isn't running, else the
    /// shared folders.
    pub fn attention_page(&self) -> Page {
        match &self.daemon {
            Daemon::NotRunning(_) => Page::General,
            _ if self.can_pair() || self.pairing.is_some() => Page::Account,
            Daemon::Running(s) if s.paused => Page::General,
            Daemon::Running(s) if s.connection.connection == "offline" => Page::Account,
            _ => Page::Folders,
        }
    }

    /// Open the settings on `page`. The deny list is read each time its
    /// page opens, since only `config.toml` changes it.
    fn settings(&mut self, page: Page) {
        if !matches!(self.view, View::Settings(_)) {
            self.log_scroll = 0;
        }
        if page == Page::Privacy && self.view != View::Settings(Page::Privacy) {
            self.later.push(Effect::Daemon(DaemonCommand::LoadDeny));
            self.page_scroll = 0;
        }
        self.view = View::Settings(page);
        self.chat.search = None;
    }

    fn key(&mut self, key: KeyEvent) -> Vec<Effect> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && key.code == KeyCode::Char('c') {
            return self.ctrl_c();
        }
        if self.quit_armed {
            self.quit_armed = false;
            self.notice = None;
        }
        if ctrl && key.code == KeyCode::Char('l') {
            return vec![Effect::Redraw];
        }
        self.notice = None;
        if let Some(modal) = self.modal.take() {
            return self.modal_key(modal, key);
        }
        let in_chat = self.view == View::Chat;
        // The sidebar shows the chats beside the chat, Decisions or a bot.
        let side = !matches!(self.view, View::Settings(_));
        if in_chat && self.focus == Focus::Composer {
            return self.composer_key(key);
        }
        if self.view == View::NewBot
            && self.focus == Focus::Main
            && let Some(effects) = self.new_bot_key(key)
        {
            return effects;
        }
        if std::mem::take(&mut self.go) {
            return self.go_to(key);
        }
        if side && self.chat.search.is_some() {
            return self.search_key(key);
        }
        if self.focus == Focus::Main
            && let Some(effects) = self.main_key(key)
        {
            return effects;
        }
        if let View::Settings(page) = self.view
            && let Some(effects) = self.page_key(page, key)
        {
            return effects;
        }
        let offer = self.offer().map(|s| (s.path.clone(), s.label.clone()));
        match key.code {
            KeyCode::Char('q') => {
                self.quit = true;
                return vec![Effect::Quit];
            }
            KeyCode::Tab if side => self.cycle_focus(true),
            KeyCode::BackTab if side => self.cycle_focus(false),
            KeyCode::Char(',') if side => self.settings(self.attention_page()),
            KeyCode::Char(',') => self.view = View::Chat,
            KeyCode::Char('l') if self.view == View::Settings(Page::Activity) => {
                self.view = View::Chat;
            }
            KeyCode::Char('l') if !side => {
                self.settings(Page::Activity);
                self.log_scroll = 0;
            }
            KeyCode::Char('g') if side && self.chat.ready() => {
                self.go = true;
                self.notice(super::theme::Signal::Idle, GO_HINT);
            }
            KeyCode::Char('[') if side => return self.show_sidebar(self.sidebar_hidden),
            KeyCode::Char('f') if side && self.chat.ready() => return self.next_filter(),
            KeyCode::Right | KeyCode::Char('l') if side && self.chat.ready() => {
                return self.tree_right();
            }
            KeyCode::Left | KeyCode::Char('h') if side && self.chat.ready() => self.tree_left(),
            // Without chats, l is still the activity log.
            KeyCode::Char('l') => {
                self.settings(Page::Activity);
                self.log_scroll = 0;
            }
            KeyCode::Char('+') if side && self.chat.ready() => return self.new_chat_here(),
            KeyCode::Up if side && key.modifiers.contains(KeyModifiers::ALT) => {
                return self.adjacent_chat(-1);
            }
            KeyCode::Down if side && key.modifiers.contains(KeyModifiers::ALT) => {
                return self.adjacent_chat(1);
            }
            KeyCode::Esc if self.pairing.is_some() => {
                self.pairing = None;
                return vec![Effect::Daemon(DaemonCommand::CancelPairing)];
            }
            KeyCode::Esc if !in_chat => {
                self.view = View::Chat;
                if self.focus == Focus::Main {
                    self.focus = Focus::Chats;
                }
            }
            KeyCode::Char('c') if self.can_pair() && self.pairing.is_none() => {
                self.pairing = Some(Pairing::Starting);
                return vec![Effect::Daemon(DaemonCommand::Pair)];
            }
            KeyCode::Char('s') if matches!(self.daemon, Daemon::NotRunning(_)) => {
                self.notice(super::theme::Signal::Idle, "Starting the daemon…");
                return vec![Effect::Daemon(DaemonCommand::InstallService)];
            }
            KeyCode::Char('p') => return self.toggle_pause(),
            KeyCode::Char('e')
                if self.view == View::Settings(Page::General) && !self.crash_reports.from_env =>
            {
                return self.set_crash_reports(!self.crash_reports.sends());
            }
            KeyCode::Char('a') => {
                self.modal = Some(Modal::AddRoot {
                    input: self.default_folder(),
                });
            }
            KeyCode::Char('y') => {
                if let Some((path, label)) = offer {
                    self.offer_dismissed = true;
                    return self.add_root(path, Some(label), false);
                }
            }
            KeyCode::Char('n') if offer.is_some() => self.offer_dismissed = true,
            KeyCode::Char('n' | 'c' | 'b') if side && self.chat.cached_at().is_some() => {
                self.notice(
                    super::theme::Signal::Attention,
                    "Reconnect to start something new.",
                );
            }
            KeyCode::Char('n' | 'c') if side && self.chat.ready() => return self.new_chat(),
            KeyCode::Char('b') if side && self.chat.can_make_bots() => return self.open_new_bot(),
            KeyCode::Char('r') => {
                if matches!(self.daemon, Daemon::NotRunning(_)) {
                    self.notice(super::theme::Signal::Idle, LOOKING);
                }
                let mut effects = vec![Effect::Daemon(DaemonCommand::Retry)];
                if self.paired() && !matches!(self.chat.access, Access::Loading) {
                    if !self.chat.ready() {
                        self.chat.access = Access::Loading;
                        effects.push(Effect::Chat(ChatCommand::List));
                    } else {
                        if let Some(open) = self.chat.open
                            && matches!(
                                self.chat.following,
                                Following::Refused | Following::Unsupported
                            )
                        {
                            self.chat.following = Following::Starting;
                            effects.push(Effect::Chat(ChatCommand::Follow(Some(open))));
                        }
                        // The list, and whatever the screen shows.
                        effects.extend(self.refresh_view());
                    }
                }
                return effects;
            }
            KeyCode::Char('?') => self.modal = Some(Modal::Help { scroll: 0 }),
            KeyCode::Char('/') if side && self.chat.ready() => {
                self.chat.search = Some(String::new());
                self.focus = Focus::Chats;
                self.chat.select_first_match();
            }
            KeyCode::Char('o') => return self.open_in_browser(),
            KeyCode::Char('e') if in_chat => self.chat.show_steps = !self.chat.show_steps,
            KeyCode::Up | KeyCode::Char('k') if side => self.move_selection(-1),
            KeyCode::Down | KeyCode::Char('j') if side => self.move_selection(1),
            KeyCode::PageUp if in_chat => self.scroll_transcript(10),
            KeyCode::PageDown if in_chat => self.scroll_transcript(-10),
            KeyCode::End if in_chat => {
                self.chat.scroll = 0;
                self.chat.pinned = false;
            }
            KeyCode::Enter if side && self.chat.ready() => return self.open_selected(),
            KeyCode::Char('i') if in_chat && self.chat.ready() => self.focus = Focus::Composer,
            _ => {}
        }
        Vec::new()
    }

    /// Keys a settings page has of its own, or `None` for the ones every
    /// screen has.
    fn page_key(&mut self, page: Page, key: KeyEvent) -> Option<Vec<Effect>> {
        match (page, key.code) {
            (_, KeyCode::Tab | KeyCode::Right) => self.settings(page.step(true)),
            (_, KeyCode::BackTab | KeyCode::Left) => self.settings(page.step(false)),
            (_, KeyCode::Char(c @ '1'..='9')) => {
                let at = c as usize - '1' as usize;
                self.settings(*Page::ALL.get(at)?);
            }
            (Page::Folders, KeyCode::Up | KeyCode::Char('k')) => self.move_root(-1),
            (Page::Folders, KeyCode::Down | KeyCode::Char('j')) => self.move_root(1),
            (Page::Folders, KeyCode::Char('r')) => self.rename_root(),
            (Page::Folders, KeyCode::Char('w')) => return Some(self.toggle_changes()),
            (Page::Folders, KeyCode::Char('m')) => return Some(self.toggle_commands()),
            (Page::Folders, KeyCode::Char('i')) => return Some(self.toggle_network()),
            (Page::Folders, KeyCode::Char('d') | KeyCode::Char('x') | KeyCode::Delete) => {
                self.confirm_remove()
            }
            (Page::Privacy, KeyCode::Up | KeyCode::Char('k')) => {
                self.page_scroll = self.page_scroll.saturating_sub(1);
            }
            (Page::Privacy, KeyCode::Down | KeyCode::Char('j')) => self.page_scroll += 1,
            (Page::Privacy, KeyCode::PageUp) => {
                self.page_scroll = self.page_scroll.saturating_sub(10);
            }
            (Page::Privacy, KeyCode::PageDown) => self.page_scroll += 10,
            (Page::Activity, KeyCode::Up | KeyCode::Char('k')) => self.scroll_log(3),
            (Page::Activity, KeyCode::Down | KeyCode::Char('j')) => self.scroll_log(-3),
            (Page::Activity, KeyCode::PageUp) => self.scroll_log(10),
            (Page::Activity, KeyCode::PageDown) => self.scroll_log(-10),
            (Page::Activity, KeyCode::Home) => self.log_scroll = self.audit.len(),
            (Page::Activity, KeyCode::End | KeyCode::Char('G')) => self.log_scroll = 0,
            (Page::Account, KeyCode::Char('d')) if self.daemon.server().is_some() => {
                self.modal = Some(Modal::ConfirmLogout);
            }
            (Page::Account, KeyCode::Up | KeyCode::Char('k')) => {
                self.selected_link = self.selected_link.saturating_sub(1);
            }
            (Page::Account, KeyCode::Down | KeyCode::Char('j')) => {
                let len = self.chat.list.links.settings.len();
                self.selected_link = (self.selected_link + 1).min(len.saturating_sub(1));
            }
            (Page::Account, KeyCode::Enter) => return Some(self.open_web(self.selected_link)),
            _ => return None,
        }
        Some(Vec::new())
    }

    fn move_root(&mut self, delta: isize) {
        let len = self.daemon.roots().len();
        if len > 0 {
            self.selected_root = self.selected_root.saturating_add_signed(delta).min(len - 1);
        }
    }

    /// `m` on a shared folder that allows changes: allow commands in it
    /// (after saying what that means), or stop them at once.
    fn toggle_commands(&mut self) -> Vec<Effect> {
        let Some(root) = self.daemon.roots().get(self.selected_root).cloned() else {
            self.notice(super::theme::Signal::Idle, "Nothing is shared.");
            return Vec::new();
        };
        if !root.writable {
            self.notice(
                super::theme::Signal::Idle,
                &format!(
                    "Allow changes in {} first (w): a command can change anything there.",
                    root.label
                ),
            );
            return Vec::new();
        }
        if root.allows_commands {
            self.notice(
                super::theme::Signal::Idle,
                &format!("Stopping commands in {}…", root.label),
            );
            return vec![Effect::Daemon(DaemonCommand::SetCommands {
                id: root.id,
                commands: false,
                network: false,
                local_services: None,
            })];
        }
        self.modal = Some(Modal::ConfirmCommands {
            id: root.id,
            label: root.label,
        });
        Vec::new()
    }

    /// `i` on a folder that allows commands: the next of its network
    /// levels, None, Local services, Local services and the internet, and
    /// round again.
    fn toggle_network(&mut self) -> Vec<Effect> {
        let Some(root) = self.daemon.roots().get(self.selected_root).cloned() else {
            return Vec::new();
        };
        if !root.allows_commands {
            self.notice(
                super::theme::Signal::Idle,
                &format!("{} runs no commands (m to allow them).", root.label),
            );
            return Vec::new();
        }
        use crate::reach::Level;
        let next = match root.level() {
            Level::None if cfg!(windows) => Level::Internet,
            Level::None => Level::Local,
            Level::Local => Level::Internet,
            Level::Internet => Level::None,
        };
        vec![Effect::Daemon(DaemonCommand::SetCommands {
            id: root.id,
            commands: true,
            network: next == Level::Internet,
            local_services: Some(next != Level::None),
        })]
    }

    /// `w` on a shared folder: allow changes in it (after saying what that
    /// means), or make it read-only again at once.
    fn toggle_changes(&mut self) -> Vec<Effect> {
        let Some(root) = self.daemon.roots().get(self.selected_root).cloned() else {
            self.notice(super::theme::Signal::Idle, "Nothing is shared.");
            return Vec::new();
        };
        if root.writable {
            self.notice(
                super::theme::Signal::Idle,
                &format!("Making {} read-only…", root.label),
            );
            return vec![Effect::Daemon(DaemonCommand::SetWritable {
                id: root.id,
                writable: false,
            })];
        }
        self.modal = Some(Modal::ConfirmChanges {
            id: root.id,
            label: root.label,
        });
        Vec::new()
    }

    /// `r` on a shared folder: type its new label.
    fn rename_root(&mut self) {
        match self.daemon.roots().get(self.selected_root) {
            Some(root) => {
                self.modal = Some(Modal::RenameRoot {
                    id: root.id.clone(),
                    input: root.label.clone(),
                });
            }
            None => self.notice(super::theme::Signal::Idle, "Nothing is shared."),
        }
    }

    /// Typing after `/`: the list narrows as you type.
    fn search_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc => self.chat.search = None,
            KeyCode::Enter => {
                let chosen = self.chat.selected_item();
                self.chat.search = None;
                return match chosen {
                    Some(SideItem::Chat(number) | SideItem::PinnedChat(number)) => {
                        self.select_chat(number);
                        self.open_chat(number)
                    }
                    Some(SideItem::Bot(id) | SideItem::PinnedBot(id)) => {
                        self.chat.select(SideItem::Bot(id));
                        self.open_bot(id)
                    }
                    _ if self.chat.cached_at().is_some() => Vec::new(),
                    _ => self.new_chat(),
                };
            }
            KeyCode::Backspace => {
                if self.chat.search.get_or_insert_default().pop().is_none() {
                    self.chat.search = None;
                }
            }
            KeyCode::Char('u') if ctrl => self.chat.search = Some(String::new()),
            KeyCode::Char(c) if !ctrl => self.chat.search.get_or_insert_default().push(c),
            KeyCode::Up => return self.move_and(-1),
            KeyCode::Down => return self.move_and(1),
            KeyCode::Tab => self.cycle_focus(true),
            KeyCode::BackTab => self.cycle_focus(false),
            _ => return Vec::new(),
        }
        // The best match leads while typing.
        if matches!(key.code, KeyCode::Char(_) | KeyCode::Backspace) {
            self.chat.select_first_match();
        }
        let len = self.chat.side_items().len();
        self.chat.selected = self.chat.selected.min(len.saturating_sub(1));
        Vec::new()
    }

    fn move_and(&mut self, delta: isize) -> Vec<Effect> {
        self.move_selection(delta);
        Vec::new()
    }

    /// Open the commands, on the first running (or the latest).
    pub fn open_commands(&mut self) -> Vec<Effect> {
        let selected = self.commands.commands.first().map(|c| c.id().to_string());
        self.modal = Some(Modal::Commands {
            selected: selected.clone(),
        });
        vec![Effect::FollowCommand(selected)]
    }

    fn commands_key(&mut self, selected: Option<String>, key: KeyEvent) -> Vec<Effect> {
        let list = &self.commands.commands;
        let at = selected
            .as_deref()
            .and_then(|id| list.iter().position(|c| c.id() == id));
        let choose = |at: usize| list.get(at).map(|c| c.id().to_string());
        let moved = match key.code {
            KeyCode::Esc | KeyCode::Char('q') => {
                return vec![Effect::FollowCommand(None)];
            }
            KeyCode::Up | KeyCode::Char('k') => Some(choose(at.map_or(0, |i| i.saturating_sub(1)))),
            KeyCode::Down | KeyCode::Char('j') => Some(choose(
                at.map_or(0, |i| (i + 1).min(list.len().saturating_sub(1))),
            )),
            KeyCode::Char('s') => {
                let running = at.and_then(|i| list.get(i)).filter(|c| c.running());
                let effects = running
                    .map(|c| vec![Effect::StopCommand(c.id().to_string())])
                    .unwrap_or_default();
                self.modal = Some(Modal::Commands { selected });
                return effects;
            }
            _ => None,
        };
        match moved {
            Some(choice) if choice != selected => {
                self.modal = Some(Modal::Commands {
                    selected: choice.clone(),
                });
                vec![Effect::FollowCommand(choice)]
            }
            _ => {
                self.modal = Some(Modal::Commands { selected });
                Vec::new()
            }
        }
    }

    fn modal_key(&mut self, modal: Modal, key: KeyEvent) -> Vec<Effect> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match modal {
            Modal::AddRoot { mut input } => {
                match key.code {
                    KeyCode::Esc => return Vec::new(),
                    KeyCode::Enter => {
                        let path = input.trim().to_string();
                        if !path.is_empty() {
                            return self.add_root(path, None, false);
                        }
                    }
                    KeyCode::Backspace => {
                        input.pop();
                    }
                    KeyCode::Char('u') if ctrl => input.clear(),
                    KeyCode::Char('w') if ctrl => delete_word(&mut input),
                    KeyCode::Char(c) if !ctrl => input.push(c),
                    _ => {}
                }
                self.modal = Some(Modal::AddRoot { input });
            }
            Modal::RenameRoot { id, mut input } => {
                match key.code {
                    KeyCode::Esc => return Vec::new(),
                    KeyCode::Enter => {
                        let label = input.trim().to_string();
                        let same = self
                            .daemon
                            .roots()
                            .iter()
                            .any(|r| r.id == id && r.label == label);
                        if label.is_empty() || same {
                            return Vec::new();
                        }
                        self.notice(super::theme::Signal::Idle, "Renaming…");
                        return vec![Effect::Daemon(DaemonCommand::LabelRoot { id, label })];
                    }
                    KeyCode::Backspace => {
                        input.pop();
                    }
                    KeyCode::Char('u') if ctrl => input.clear(),
                    KeyCode::Char('w') if ctrl => delete_word(&mut input),
                    KeyCode::Char(c) if !ctrl => input.push(c),
                    _ => {}
                }
                self.modal = Some(Modal::RenameRoot { id, input });
            }
            Modal::ConfirmRemove { id, label, path } => match key.code {
                KeyCode::Char('y') | KeyCode::Char('Y') => {
                    self.notice(
                        super::theme::Signal::Idle,
                        &format!("Stopping sharing {label}…"),
                    );
                    return vec![Effect::Daemon(DaemonCommand::RemoveRoot { id })];
                }
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {}
                _ => self.modal = Some(Modal::ConfirmRemove { id, label, path }),
            },
            Modal::ConfirmChanges { id, label } => match key.code {
                KeyCode::Char('y') | KeyCode::Char('Y') => {
                    self.notice(
                        super::theme::Signal::Idle,
                        &format!("Allowing changes in {label}…"),
                    );
                    return vec![Effect::Daemon(DaemonCommand::SetWritable {
                        id,
                        writable: true,
                    })];
                }
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {}
                _ => self.modal = Some(Modal::ConfirmChanges { id, label }),
            },
            Modal::ConfirmCommands { id, label } => match key.code {
                KeyCode::Char('y') | KeyCode::Char('Y') => {
                    self.notice(
                        super::theme::Signal::Idle,
                        &format!("Allowing commands in {label}…"),
                    );
                    return vec![Effect::Daemon(DaemonCommand::SetCommands {
                        id,
                        commands: true,
                        network: false,
                        local_services: None,
                    })];
                }
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {}
                _ => self.modal = Some(Modal::ConfirmCommands { id, label }),
            },
            Modal::ConfirmBroad { path, reason } => match key.code {
                KeyCode::Char('y') | KeyCode::Char('Y') => return self.add_root(path, None, true),
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {}
                _ => self.modal = Some(Modal::ConfirmBroad { path, reason }),
            },
            Modal::ConfirmDelete { chat, title } => match key.code {
                KeyCode::Char('y') | KeyCode::Char('Y') => {
                    self.notice(super::theme::Signal::Idle, &format!("Deleting {title}…"));
                    return vec![Effect::Chat(ChatCommand::Act {
                        chat,
                        action: ChatAction::Delete,
                    })];
                }
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {}
                _ => self.modal = Some(Modal::ConfirmDelete { chat, title }),
            },
            Modal::CrashReports => match key.code {
                KeyCode::Char('y') | KeyCode::Char('Y') => return self.set_crash_reports(true),
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                    return self.set_crash_reports(false);
                }
                _ => self.modal = Some(Modal::CrashReports),
            },
            Modal::ConfirmLogout => match key.code {
                KeyCode::Char('y') | KeyCode::Char('Y') => {
                    self.notice(super::theme::Signal::Idle, "Forgetting the pairing…");
                    return vec![Effect::Daemon(DaemonCommand::Logout)];
                }
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {}
                _ => self.modal = Some(Modal::ConfirmLogout),
            },
            Modal::Commands { selected } => return self.commands_key(selected, key),
            Modal::Help { scroll } => match key.code {
                KeyCode::Up | KeyCode::Char('k') => {
                    self.modal = Some(Modal::Help {
                        scroll: scroll.saturating_sub(1),
                    });
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    self.modal = Some(Modal::Help { scroll: scroll + 1 });
                }
                KeyCode::PageUp => {
                    self.modal = Some(Modal::Help {
                        scroll: scroll.saturating_sub(10),
                    });
                }
                KeyCode::PageDown => {
                    self.modal = Some(Modal::Help {
                        scroll: scroll + 10,
                    })
                }
                _ => {}
            },
        }
        Vec::new()
    }

    /// Ctrl-C clears what's typed; with nothing to clear, pressing it twice
    /// in a row quits.
    fn ctrl_c(&mut self) -> Vec<Effect> {
        if self.chat.dictation.phase != Phase::Idle {
            return self.cancel_dictation();
        }
        let chat = &mut self.chat;
        let typed = !chat.input.is_empty() || chat.picker.is_some() || chat.reason;
        if self.focus == Focus::Composer && typed && self.modal.is_none() {
            chat.input.clear();
            chat.picker = None;
            chat.reason = false;
            chat.menu_closed = false;
            chat.history.reset();
            self.quit_armed = false;
            self.notice = None;
            return Vec::new();
        }
        if self.quit_armed {
            self.quit = true;
            return vec![Effect::Quit];
        }
        self.quit_armed = true;
        self.notice(super::theme::Signal::Idle, "Press ctrl-c again to quit.");
        Vec::new()
    }

    fn composer_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        if self.chat.cached_at().is_some() {
            match key.code {
                KeyCode::Esc | KeyCode::Tab | KeyCode::BackTab => self.focus = Focus::Chats,
                KeyCode::Up => self.scroll_transcript(1),
                KeyCode::Down => self.scroll_transcript(-1),
                KeyCode::PageUp => self.scroll_transcript(10),
                KeyCode::PageDown => self.scroll_transcript(-10),
                KeyCode::End => self.scroll_transcript(isize::MIN),
                _ => self.notice(
                    super::theme::Signal::Attention,
                    "Reconnect to reply or take action.",
                ),
            }
            return Vec::new();
        }
        if key.code == KeyCode::Char('r') && key.modifiers.contains(KeyModifiers::CONTROL) {
            return self.dictate();
        }
        if key.code == KeyCode::Esc && self.chat.dictation.phase != Phase::Idle {
            return self.dictate();
        }
        if self.chat.picker.is_some() {
            return self.picker_key(key);
        }
        if let Some(effects) = self.decision_key(key) {
            return effects;
        }
        if let Some(effects) = self.question_key(key) {
            return effects;
        }
        if let Some(effects) = self.menu_key(key) {
            return effects;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        let reason = self.chat.reason;
        let editing = self.chat.form.editing.is_some();
        let stop = self.chat.working() && !self.chat.stopping;
        let queues = self.chat.queues();
        let input = &mut self.chat.input;
        let before = input.text().to_string();
        match key.code {
            KeyCode::Esc if reason => {
                self.chat.reason = false;
                self.chat.input.clear();
                return Vec::new();
            }
            KeyCode::Esc if editing => {
                self.chat.form.editing = None;
                self.chat.input.clear();
                return Vec::new();
            }
            // Esc stops an answer being written, like the web's stop button.
            KeyCode::Esc if stop => {
                if let Some(chat) = self.chat.open {
                    self.chat.stopping = true;
                    self.notice(super::theme::Signal::Idle, "Stopping the answer…");
                    return vec![Effect::Chat(ChatCommand::Cancel(chat))];
                }
            }
            KeyCode::Esc => self.focus = Focus::Chats,
            KeyCode::Tab => self.cycle_focus(true),
            KeyCode::BackTab => self.cycle_focus(false),
            // While an answer runs, Alt-Enter sends after it, as on the web.
            KeyCode::Enter if alt && !shift && queues && !reason && !editing => {
                return self.submit(false);
            }
            // Take back the newest message this person queued.
            KeyCode::Up if alt => return self.unqueue_last(),
            // A new line: Shift-Enter where the terminal tells it apart,
            // Alt-Enter and Ctrl-J everywhere.
            KeyCode::Enter if shift || alt => input.insert('\n'),
            KeyCode::Char('j') if ctrl => input.insert('\n'),
            // A trailing backslash continues on a new line, as in a shell.
            KeyCode::Enter
                if input.text().ends_with('\\') && input.cursor() == input.text().len() =>
            {
                input.backspace();
                input.insert('\n');
            }
            KeyCode::Enter if reason => return self.deny_with_reason(),
            KeyCode::Enter if editing => {
                self.save_field();
                return Vec::new();
            }
            KeyCode::Enter => return self.submit(true),
            KeyCode::Up => {
                if !input.up() {
                    if let Some(earlier) = self.chat.history.back(input.text()) {
                        let earlier = earlier.to_string();
                        self.chat.input.set(earlier);
                    }
                    return Vec::new();
                }
            }
            KeyCode::Down => {
                if !input.down() {
                    if let Some(later) = self.chat.history.forward() {
                        self.chat.input.set(later);
                    }
                    return Vec::new();
                }
            }
            KeyCode::Left => input.left(),
            KeyCode::Right => input.right(),
            KeyCode::Home => input.home(),
            KeyCode::End => input.end(),
            KeyCode::Char('a') if ctrl => input.home(),
            KeyCode::Char('e') if ctrl => input.end(),
            KeyCode::Char('b') if ctrl => input.left(),
            KeyCode::Char('f') if ctrl => input.right(),
            KeyCode::Char('k') if ctrl => input.kill_after(),
            KeyCode::Char('u') if ctrl => input.kill_before(),
            KeyCode::Char('w') if ctrl => input.delete_word(),
            KeyCode::Char('h') if ctrl => input.backspace(),
            KeyCode::Char('d') if ctrl => input.delete(),
            KeyCode::PageUp => self.scroll_transcript(10),
            KeyCode::PageDown => self.scroll_transcript(-10),
            KeyCode::Backspace => input.backspace(),
            KeyCode::Delete => input.delete(),
            KeyCode::Char(c) if !ctrl => input.insert(c),
            _ => {}
        }
        if self.chat.input.text() != before {
            self.typed();
        }
        Vec::new()
    }

    /// The text changed: the slash list opens again at its top, and Up
    /// starts from the newest question again.
    fn typed(&mut self) {
        self.chat.menu = 0;
        self.chat.menu_closed = false;
        self.chat.history.reset();
    }

    /// The slash commands that match what's typed, while the list is open.
    pub fn menu(&self) -> Vec<&'static Command> {
        let chat = &self.chat;
        if self.focus != Focus::Composer
            || chat.menu_closed
            || chat.picker.is_some()
            || chat.reason
            || chat.form.editing.is_some()
            || !chat.ready()
        {
            return Vec::new();
        }
        let Some(name) = chat.input.text().strip_prefix('/') else {
            return Vec::new();
        };
        if name.starts_with('/') || name.contains(char::is_whitespace) {
            return Vec::new();
        }
        commands::matching(name, |cmd| self.offers(cmd))
    }

    /// Whether the slash list offers `cmd` here and now. Typed in full, a
    /// command it doesn't offer still runs and says why it can't.
    fn offers(&self, cmd: Cmd) -> bool {
        let open = self.chat.open_summary();
        let can = |action: fn(&super::chat::Can) -> bool| open.is_some_and(|c| c.can(action));
        match cmd {
            Cmd::Retry => can(|c| c.retry),
            Cmd::Branch => can(|c| c.branch),
            Cmd::Rename => can(|c| c.rename),
            Cmd::Delete => can(|c| c.delete),
            Cmd::ShareChat => can(|c| c.share),
            Cmd::UnshareChat => open.is_some_and(|c| c.share.is_some()),
            Cmd::Copy => open.is_some(),
            Cmd::Detach => !self.chat.attachments.is_empty(),
            Cmd::Unqueue => self.chat.last_unqueueable().is_some(),
            Cmd::Login => self.can_pair(),
            Cmd::Logout => self.daemon.server().is_some(),
            Cmd::Pause => self.daemon.paused() == Some(false),
            Cmd::ResumeSharing => self.daemon.paused() == Some(true),
            Cmd::Project => !self.chat.list.projects.is_empty(),
            Cmd::NewBot => self.chat.can_make_bots(),
            // Any bot they read, whether or not they make bots.
            Cmd::Bots => self.chat.sidebar().is_some_and(|s| !s.bots.is_empty()),
            Cmd::Org => true,
            Cmd::Decisions => self.chat.sidebar().is_some(),
            Cmd::Pin => open.is_some_and(|c| c.can(|can| can.pin)),
            Cmd::MakeBot | Cmd::TryBot => self.open_draft().is_some_and(|d| d.made.is_none()),
            Cmd::OpenBot => self.open_draft().is_some_and(|d| d.made.is_some()),
            Cmd::Commands => !self.commands.commands.is_empty(),
            _ => true,
        }
    }

    /// Keys for the open slash list, or `None` to edit as usual.
    fn menu_key(&mut self, key: KeyEvent) -> Option<Vec<Effect>> {
        let menu = self.menu();
        if menu.is_empty() {
            return None;
        }
        let len = menu.len();
        let selected = self.chat.menu.min(len - 1);
        match key.code {
            KeyCode::Up => self.chat.menu = (selected + len - 1) % len,
            KeyCode::Down => self.chat.menu = (selected + 1) % len,
            KeyCode::Tab => self.complete(menu[selected]),
            KeyCode::Enter => return Some(self.run_menu(menu[selected])),
            KeyCode::Esc => self.chat.menu_closed = true,
            _ => return None,
        }
        Some(Vec::new())
    }

    /// Put a command's name in the composer, with room for its argument.
    fn complete(&mut self, command: &Command) {
        let space = if command.args.is_empty() { "" } else { " " };
        self.chat.input.set(format!("/{}{space}", command.name));
        self.chat.menu = 0;
    }

    /// Enter on a row of the slash list: run it, or complete it when it
    /// needs something typed after it.
    fn run_menu(&mut self, command: &'static Command) -> Vec<Effect> {
        if command.needs_args {
            self.complete(command);
            return Vec::new();
        }
        self.chat.input.clear();
        self.typed();
        let mut effects = self.remember(&format!("/{}", command.name));
        effects.extend(self.run_command(command.cmd, ""));
        effects
    }

    /// Enter: run a command, or ask. While an answer runs, the message
    /// steers it, or with `steer` false waits for it to end.
    fn submit(&mut self, steer: bool) -> Vec<Effect> {
        let raw = self.chat.input.text().trim().to_string();
        if raw.is_empty() {
            return Vec::new();
        }
        let Some((name, args)) = commands::parse(&raw) else {
            // `//` asks something that starts with a slash.
            let text = raw.strip_prefix('/').unwrap_or(&raw).to_string();
            return self.send(text, raw, steer);
        };
        let Some(command) = commands::find(name) else {
            self.notice(
                super::theme::Signal::Attention,
                &format!(
                    "There's no /{name} command. /help lists them; start with // to ask \
                     something that begins with a slash."
                ),
            );
            return Vec::new();
        };
        let args = args.to_string();
        self.chat.input.clear();
        self.typed();
        let mut effects = self.remember(&raw);
        effects.extend(self.run_command(command.cmd, &args));
        effects
    }

    /// Keep what was entered for Up, here and in the history file.
    fn remember(&mut self, entry: &str) -> Vec<Effect> {
        if self.chat.history.push(entry) {
            vec![Effect::Remember(entry.to_string())]
        } else {
            Vec::new()
        }
    }

    pub fn run_command(&mut self, cmd: Cmd, args: &str) -> Vec<Effect> {
        use super::theme::Signal;
        let needs_chats = matches!(
            cmd,
            Cmd::New
                | Cmd::Resume
                | Cmd::Search
                | Cmd::Model
                | Cmd::Web
                | Cmd::Project
                | Cmd::Download
                | Cmd::Dictate
                | Cmd::Attach
                | Cmd::Copy
                | Cmd::Retry
                | Cmd::Branch
                | Cmd::Rename
                | Cmd::Delete
                | Cmd::ShareChat
                | Cmd::UnshareChat
        );
        if needs_chats && !self.chat.ready() {
            self.notice(Signal::Attention, "Chats aren't available here right now.");
            return Vec::new();
        }
        if matches!(cmd, Cmd::Model | Cmd::Web) && self.chat.queues() {
            self.notice(
                Signal::Idle,
                "The answer keeps its model and web search while it runs. Change them once it finishes.",
            );
            return Vec::new();
        }
        match cmd {
            Cmd::NewBot => {
                let effects = self.open_new_bot();
                if let Some(new_bot) = self.chat.new_bot.as_mut() {
                    new_bot.sentence = args.trim().to_string();
                }
                return effects;
            }
            Cmd::MakeBot | Cmd::TryBot => return self.draft_action(cmd == Cmd::MakeBot),
            Cmd::OpenBot => {
                let made = self
                    .chat
                    .transcript
                    .as_ref()
                    .and_then(|t| t.bot_draft.as_ref())
                    .and_then(|d| d.made.as_ref())
                    .map(|m| m.id);
                if let Some(id) = made {
                    return self.open_bot(id);
                }
            }
            Cmd::Unqueue => return self.unqueue_last(),
            Cmd::New => {
                self.chat.project = None;
                return self.new_chat();
            }
            Cmd::Resume => self.open_picker(PickerKind::Chats, args),
            Cmd::Decisions => return self.open_decisions(),
            Cmd::Bots => self.open_picker(PickerKind::Bots, args),
            Cmd::Projects => self.open_picker(PickerKind::Places, args),
            Cmd::Refresh => return self.refresh_view(),
            Cmd::Sidebar => {
                let show = match args.trim() {
                    "show" | "on" => true,
                    "hide" | "off" => false,
                    _ => self.sidebar_hidden,
                };
                return self.show_sidebar(show);
            }
            Cmd::Pin => return self.pin_open_chat(),
            Cmd::Org => return self.org(args),
            // Without the sidebar on screen, its search is a picker.
            Cmd::Search if !self.hits.0.iter().any(|(_, hit)| *hit == Hit::Search) => {
                self.open_picker(PickerKind::Search, args);
            }
            Cmd::Search => {
                self.focus = Focus::Chats;
                self.view = View::Chat;
                self.chat.search = Some(args.to_string());
                self.chat.select_first_match();
            }
            Cmd::Model => return self.pick_model(args),
            Cmd::Web => {
                if matches!(self.chat.models, ModelList::Unknown | ModelList::Loading) {
                    self.chat.pending_web = Some(args.to_string());
                    if self.chat.models == ModelList::Unknown {
                        self.chat.models = ModelList::Loading;
                        return vec![Effect::Chat(ChatCommand::Models)];
                    }
                    return Vec::new();
                }
                let enabled = match &self.chat.models {
                    ModelList::Ready(models) => self
                        .chat
                        .current_model_id()
                        .and_then(|id| models.get(id))
                        .is_some_and(|m| m.searches_web),
                    _ => false,
                };
                if !self.chat.list.web_search.allowed || !enabled {
                    self.notice(
                        Signal::Attention,
                        "Web search isn't available with this model and organization.",
                    );
                    return Vec::new();
                }
                let on = match args.trim() {
                    "on" => true,
                    "off" => false,
                    "" => !self
                        .chat
                        .web_search
                        .unwrap_or_else(|| self.chat.open_summary().is_some_and(|c| c.web_search)),
                    _ => {
                        self.notice(Signal::Attention, "Use /web on or /web off.");
                        return Vec::new();
                    }
                };
                self.chat.web_search = Some(on);
                self.notice(
                    Signal::Idle,
                    &if on {
                        format!(
                            "Web search on · {}. {}",
                            self.chat.list.web_search.rate,
                            self.chat
                                .list
                                .web_search
                                .note
                                .as_deref()
                                .unwrap_or_default()
                        )
                    } else {
                        "Web search off.".into()
                    },
                );
            }
            Cmd::Project => return self.pick_project(args),
            Cmd::Attach => return self.attach(args),
            Cmd::Download => return self.download(args),
            Cmd::Dictate => return self.dictate(),
            Cmd::Detach => {
                self.chat.attachments.clear();
                self.notice(Signal::Idle, "No files attached.");
            }
            Cmd::Copy => match self.chat.last_answer() {
                Some(answer) => {
                    let answer = answer.to_string();
                    self.notice(Signal::Positive, "Copied the last answer.");
                    return vec![Effect::Copy(answer)];
                }
                None => self.notice(Signal::Idle, "There's no answer to copy yet."),
            },
            Cmd::Open if !args.trim().is_empty() => return self.open_named(args),
            Cmd::Open => return self.open_in_browser(),
            Cmd::Retry
            | Cmd::Branch
            | Cmd::Rename
            | Cmd::Delete
            | Cmd::ShareChat
            | Cmd::UnshareChat => {
                return self.chat_action(cmd, args);
            }
            Cmd::Steps => self.chat.show_steps = !self.chat.show_steps,
            Cmd::Commands => return self.open_commands(),
            Cmd::Folders => self.settings(Page::Folders),
            Cmd::Settings => self.settings(self.attention_page()),
            Cmd::Share if args.is_empty() => {
                self.modal = Some(Modal::AddRoot {
                    input: self.default_folder(),
                });
            }
            Cmd::Share => return self.add_root(args.to_string(), None, false),
            Cmd::Unshare => return self.unshare(args),
            Cmd::Pause if self.daemon.paused() == Some(true) => {
                self.notice(
                    Signal::Idle,
                    "Already paused. /resume-sharing answers again.",
                );
            }
            Cmd::ResumeSharing if self.daemon.paused() == Some(false) => {
                self.notice(Signal::Idle, "Already answering Chat with Work.");
            }
            Cmd::Pause | Cmd::ResumeSharing => return self.toggle_pause(),
            Cmd::Log => {
                self.settings(Page::Activity);
                self.log_scroll = 0;
            }
            Cmd::Status => {
                let status = self.status_sentence();
                self.notice(Signal::Idle, &status);
            }
            Cmd::Login if self.can_pair() && self.pairing.is_none() => {
                self.pairing = Some(Pairing::Starting);
                return vec![Effect::Daemon(DaemonCommand::Pair)];
            }
            Cmd::Login if self.pairing.is_some() => {
                self.notice(Signal::Idle, "Pairing already: approve it in the browser.");
            }
            Cmd::Login => match self.daemon.server() {
                Some(server) => {
                    let host = host(server);
                    self.notice(
                        Signal::Idle,
                        &format!("Paired with {host} already. /logout first to pair again."),
                    );
                }
                None => self.notice(Signal::Idle, "Start the daemon first: press s."),
            },
            Cmd::Logout if self.daemon.server().is_none() => {
                self.notice(Signal::Idle, "This computer isn't paired.");
            }
            Cmd::Logout => self.modal = Some(Modal::ConfirmLogout),
            Cmd::Help => self.modal = Some(Modal::Help { scroll: 0 }),
            Cmd::Exit => {
                self.quit = true;
                return vec![Effect::Quit];
            }
        }
        Vec::new()
    }

    /// `/status`: how this computer is connected, in a sentence.
    fn status_sentence(&self) -> String {
        let roots = self.daemon.roots().len();
        let shared = match roots {
            0 => "nothing shared".to_string(),
            1 => "1 folder shared".to_string(),
            n => format!("{n} folders shared"),
        };
        match &self.daemon {
            Daemon::Unknown => "Still looking for the daemon.".into(),
            Daemon::NotRunning(offline) => {
                let paired = match &offline.server {
                    Some(server) => format!("paired with {}", host(server)),
                    None => "not paired".into(),
                };
                format!("The daemon isn't running ({paired}, {shared}).")
            }
            Daemon::Running(status) => {
                let link = match status.connection.connection.as_str() {
                    "connected" => "Connected to",
                    "connecting" => "Connecting to",
                    "offline" => "Can't reach",
                    "revoked" => "Needs to reconnect to",
                    _ => "Not paired with",
                };
                let server = status.server.as_deref().map(host).unwrap_or_default();
                let mut text = if server.is_empty() {
                    "Not paired".to_string()
                } else {
                    format!("{link} {server}")
                };
                if let Some(device) = &status.device_id {
                    text.push_str(&format!(" as device {device}"));
                }
                let answering = if status.paused { "paused" } else { "answering" };
                format!("{text} · {shared} · {answering} · cww {}", status.version)
            }
        }
    }

    fn open_picker(&mut self, kind: PickerKind, query: &str) {
        self.view = View::Chat;
        self.focus = Focus::Composer;
        self.chat.picker = Some(Picker {
            kind,
            query: query.to_string(),
            selected: 0,
        });
    }

    /// `/model`: the list of models, loaded the first time.
    fn pick_model(&mut self, query: &str) -> Vec<Effect> {
        use super::theme::Signal;
        match &self.chat.models {
            ModelList::Unavailable(why) => {
                let why = why.clone();
                self.notice(Signal::Idle, &why);
                return Vec::new();
            }
            ModelList::Ready(models) if !query.is_empty() => {
                let q = query.to_lowercase();
                let found: Vec<&Model> = models
                    .models
                    .iter()
                    .filter(|m| m.id == query || m.name.to_lowercase().contains(&q))
                    .collect();
                if let [model] = found[..] {
                    let model = model.clone();
                    self.choose_model(&model);
                    return Vec::new();
                }
            }
            _ => {}
        }
        self.open_picker(PickerKind::Models, query);
        if matches!(self.chat.models, ModelList::Unknown) {
            self.chat.models = ModelList::Loading;
            return vec![Effect::Chat(ChatCommand::Models)];
        }
        Vec::new()
    }

    fn choose_model(&mut self, model: &Model) {
        use super::theme::Signal;
        if !model.selectable {
            let why = model
                .reason
                .clone()
                .unwrap_or_else(|| format!("{} can't be used right now.", model.name));
            self.notice(Signal::Attention, &why);
            return;
        }
        self.chat.picker = None;
        self.chat.model = Some(ModelChoice {
            chat: self.chat.open,
            id: model.id.clone(),
            name: model.name.clone(),
        });
        let what = if self.chat.open.is_some() {
            "your next question here"
        } else {
            "the new chat"
        };
        self.notice(Signal::Positive, &format!("{} answers {what}.", model.name));
    }

    /// `/project`: the next new chat starts in a project.
    fn pick_project(&mut self, query: &str) -> Vec<Effect> {
        use super::theme::Signal;
        if self.chat.list.projects.is_empty() {
            self.notice(Signal::Idle, "You aren't in any projects.");
            return Vec::new();
        }
        let q = query.to_lowercase();
        if q == "none" {
            self.chat.project = None;
            self.notice(Signal::Idle, "New chats start outside projects.");
            return Vec::new();
        }
        if !q.is_empty() {
            let found: Vec<Project> = self
                .chat
                .list
                .projects
                .iter()
                .filter(|p| p.name.to_lowercase().contains(&q))
                .cloned()
                .collect();
            if let [project] = &found[..] {
                return self.choose_project(Some(project.clone()));
            }
        }
        self.open_picker(PickerKind::Projects, query);
        Vec::new()
    }

    fn choose_project(&mut self, project: Option<Project>) -> Vec<Effect> {
        use super::theme::Signal;
        self.chat.picker = None;
        let effects = if self.chat.open.is_some() {
            self.new_chat()
        } else {
            Vec::new()
        };
        match &project {
            Some(p) => self.notice(
                Signal::Positive,
                &format!("Your next question starts a chat in {}.", p.name),
            ),
            None => self.notice(Signal::Idle, "New chats start outside projects."),
        }
        self.chat.project = project;
        effects
    }

    /// Keys while a picker is open: typing filters it.
    fn picker_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let len = self.chat.pick_items().len();
        if key.code == KeyCode::Enter {
            let selected = self.chat.picker.as_ref().map_or(0, |p| p.selected);
            return self.pick(selected);
        }
        // Down on a project's last chat reads its next page, which joins
        // the list below, rather than wrapping round.
        if key.code == KeyCode::Down
            && let Some(Picker {
                kind: PickerKind::ProjectChats(id),
                selected,
                ..
            }) = self.chat.picker.as_ref()
            && *selected + 1 >= len
            && let Some(before) = self.chat.tree.cursors.get(id).cloned()
            && let Some(number) = self
                .chat
                .list
                .projects
                .iter()
                .find(|p| p.id == *id)
                .and_then(|p| p.number)
        {
            return vec![Effect::Chat(ChatCommand::ProjectChats {
                project: *id,
                number,
                before: Some(before),
            })];
        }
        let Some(picker) = self.chat.picker.as_mut() else {
            return Vec::new();
        };
        match key.code {
            KeyCode::Esc => self.chat.picker = None,
            KeyCode::Up if len > 0 => picker.selected = (picker.selected + len - 1) % len,
            KeyCode::Down if len > 0 => picker.selected = (picker.selected + 1) % len,
            KeyCode::Backspace => {
                picker.query.pop();
                picker.selected = 0;
            }
            KeyCode::Char('u') if ctrl => {
                picker.query.clear();
                picker.selected = 0;
            }
            KeyCode::Char(c) if !ctrl => {
                picker.query.push(c);
                picker.selected = 0;
            }
            KeyCode::PageUp => self.scroll_transcript(10),
            KeyCode::PageDown => self.scroll_transcript(-10),
            _ => {}
        }
        Vec::new()
    }

    /// Pick row `index` of the open picker.
    fn pick(&mut self, index: usize) -> Vec<Effect> {
        let item = self.chat.pick_items().get(index).copied();
        let kind = self.chat.picker.as_ref().map(|p| p.kind);
        match item {
            Some(PickItem::Chat(chat)) => {
                let number = chat.number;
                self.chat.picker = None;
                self.select_chat(number);
                self.open_chat(number)
            }
            Some(PickItem::Model(model)) => {
                let model = model.clone();
                self.choose_model(&model);
                Vec::new()
            }
            Some(PickItem::Project(project)) => {
                let project = project.cloned();
                self.choose_project(project)
            }
            Some(PickItem::Org(org)) => {
                let org = org.clone();
                self.chat.picker = None;
                self.switch_organization(org)
            }
            Some(PickItem::Bot(bot)) => {
                let id = bot.id;
                self.chat.picker = None;
                self.chat.select(SideItem::Bot(id));
                self.open_bot(id)
            }
            // Its chats next, that project's alone.
            Some(PickItem::Place(project)) => {
                let (id, number) = (project.id, project.number);
                self.open_picker(PickerKind::ProjectChats(id), "");
                // Its older chats too, past those the list holds.
                match number {
                    Some(number) => vec![Effect::Chat(ChatCommand::ProjectChats {
                        project: id,
                        number,
                        before: None,
                    })],
                    None => Vec::new(),
                }
            }
            None => {
                if kind != Some(PickerKind::Models)
                    || !matches!(self.chat.models, ModelList::Loading)
                {
                    self.chat.picker = None;
                }
                Vec::new()
            }
        }
    }

    /// `/attach <path>`: upload a file for the next question.
    fn download(&mut self, args: &str) -> Vec<Effect> {
        use super::theme::Signal;
        let files = self
            .chat
            .transcript
            .as_ref()
            .map(|t| t.downloads())
            .unwrap_or_default();
        if args.trim().is_empty() {
            let text = if files.is_empty() {
                "This chat has no files to download.".into()
            } else {
                format!(
                    "{}\nUse /download <number> <path> to save a file.",
                    files
                        .iter()
                        .enumerate()
                        .map(|(i, f)| format!("{}. {}", i + 1, f.filename))
                        .collect::<Vec<_>>()
                        .join("\n")
                )
            };
            self.notice(Signal::Idle, &text);
            return vec![];
        }
        let choice = args
            .trim()
            .split_once(char::is_whitespace)
            .and_then(|(number, path)| {
                number
                    .parse::<usize>()
                    .ok()
                    .and_then(|n| n.checked_sub(1))
                    .and_then(|n| files.get(n))
                    .filter(|_| !path.trim().is_empty())
                    .map(|file| (file.path.clone().unwrap(), path.trim().to_string()))
            });
        if let Some((path, destination)) = choice {
            self.notice(Signal::Live, "Saving the file…");
            vec![Effect::Chat(ChatCommand::Download { path, destination })]
        } else {
            self.notice(
                Signal::Attention,
                "Use /download to list files, then /download <number> <path>.",
            );
            vec![]
        }
    }

    fn attach(&mut self, path: &str) -> Vec<Effect> {
        use super::theme::Signal;
        let path = path.trim().trim_matches(['"', '\'']).to_string();
        if path.is_empty() {
            self.notice(
                Signal::Idle,
                "Say which file: /attach ~/Documents/notes.pdf",
            );
            return Vec::new();
        }
        if self.chat.attachments.iter().any(|a| a.path == path) {
            self.notice(Signal::Idle, "That file is attached already.");
            return Vec::new();
        }
        let name = std::path::Path::new(&path)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.clone());
        self.chat.attachments.push(Attached {
            path: path.clone(),
            name,
            uploaded: None,
        });
        vec![Effect::Chat(ChatCommand::Upload(path))]
    }

    /// `/unshare [folder]`: by ID, label or path, else the selected one.
    fn unshare(&mut self, which: &str) -> Vec<Effect> {
        if which.is_empty() {
            self.confirm_remove();
            return Vec::new();
        }
        let found = self.daemon.roots().iter().find(|r| {
            r.id == which || r.label.eq_ignore_ascii_case(which) || r.local_path == which
        });
        match found {
            Some(root) => {
                self.modal = Some(Modal::ConfirmRemove {
                    id: root.id.clone(),
                    label: root.label.clone(),
                    path: root.local_path.clone(),
                });
            }
            None => self.notice(
                super::theme::Signal::Attention,
                &format!("No shared folder is called {which}."),
            ),
        }
        Vec::new()
    }

    /// `/retry`, `/branch`, `/rename`, `/delete` and `/share-chat`, where
    /// the server allows them for the open chat.
    fn chat_action(&mut self, cmd: Cmd, args: &str) -> Vec<Effect> {
        use super::theme::Signal;
        let verb = match cmd {
            Cmd::Retry => "retry",
            Cmd::Branch => "branch",
            Cmd::Rename => "rename",
            Cmd::Delete => "delete",
            _ => "share",
        };
        let Some(chat) = self.chat.open_summary().cloned() else {
            self.notice(Signal::Idle, &format!("Open a chat to {verb} it."));
            return Vec::new();
        };
        let allowed = match (cmd, chat.can) {
            // Stopping works on any chat with a link, whatever else it allows.
            (Cmd::UnshareChat, _) => Some(chat.share.is_some()),
            (_, None) => None,
            (Cmd::Retry, Some(can)) => Some(can.retry),
            (Cmd::Branch, Some(can)) => Some(can.branch),
            (Cmd::Rename, Some(can)) => Some(can.rename),
            (Cmd::Delete, Some(can)) => Some(can.delete),
            (_, Some(can)) => Some(can.share),
        };
        match allowed {
            None => {
                self.notice(
                    Signal::Idle,
                    &format!("This Chat with Work server can't {verb} chats from here yet."),
                );
                return Vec::new();
            }
            Some(false) if cmd == Cmd::UnshareChat => {
                self.notice(Signal::Idle, "This chat has no public link.");
                return Vec::new();
            }
            Some(false) => {
                self.notice(Signal::Idle, &format!("You can't {verb} this chat."));
                return Vec::new();
            }
            Some(true) => {}
        }
        let number = chat.number;
        let action = match cmd {
            Cmd::Retry if self.chat.working() => {
                self.notice(Signal::Idle, "Wait for the answer to finish first.");
                return Vec::new();
            }
            Cmd::Retry => {
                self.notice(Signal::Idle, "Answering again…");
                ChatAction::Retry
            }
            Cmd::Branch => {
                self.notice(Signal::Idle, "Branching…");
                ChatAction::Branch
            }
            Cmd::Rename if args.trim().is_empty() => {
                // Edit the title where it's typed.
                self.chat.input.set(format!("/rename {}", chat.title));
                return Vec::new();
            }
            Cmd::Rename => ChatAction::Rename(args.trim().to_string()),
            Cmd::Delete => {
                self.modal = Some(Modal::ConfirmDelete {
                    chat: number,
                    title: chat.title.clone(),
                });
                return Vec::new();
            }
            Cmd::UnshareChat => {
                self.notice(Signal::Idle, "Stopping sharing…");
                ChatAction::Unshare
            }
            _ => {
                self.notice(Signal::Idle, "Sharing…");
                ChatAction::Share
            }
        };
        vec![Effect::Chat(ChatCommand::Act {
            chat: number,
            action,
        })]
    }

    /// Keys for the change waiting for approval, or `None` when there's
    /// none or the key isn't the prompt's.
    fn decision_key(&mut self, key: KeyEvent) -> Option<Vec<Effect>> {
        // A slash command can still be typed and run.
        if self.chat.reason || !self.chat.input.is_empty() || key.code == KeyCode::Char('/') {
            return None;
        }
        let approval = self.chat.pending_decision()?.clone();
        let choices = ChatPane::choices(&approval);
        let len = choices.len();
        let selected = self.chat.decision.min(len - 1);
        let choice = match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                self.chat.decision = (selected + len - 1) % len;
                return Some(Vec::new());
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.chat.decision = (selected + 1) % len;
                return Some(Vec::new());
            }
            KeyCode::Enter => choices[selected],
            KeyCode::Char('y') => Choice::Approve,
            KeyCode::Char('a') if approval.allow_for_rest_of_chat => Choice::ApproveAll,
            KeyCode::Char('n') => Choice::Deny,
            KeyCode::Char(c @ '1'..='9') => *choices.get(c as usize - '1' as usize)?,
            KeyCode::Esc
            | KeyCode::Tab
            | KeyCode::BackTab
            | KeyCode::PageUp
            | KeyCode::PageDown => return None,
            // Nothing else is typed while the prompt waits.
            _ => return Some(Vec::new()),
        };
        Some(self.decide(choice))
    }

    /// Answer the change waiting for approval.
    pub fn decide(&mut self, choice: Choice) -> Vec<Effect> {
        let (Some(chat), Some(approval)) = (self.chat.open, self.chat.pending_decision()) else {
            return Vec::new();
        };
        if self.chat.deciding {
            return Vec::new();
        }
        let tool_call = approval.id;
        let command = match choice {
            Choice::Approve | Choice::ApproveAll => ChatCommand::Approve {
                chat,
                tool_call,
                for_rest_of_chat: choice == Choice::ApproveAll,
            },
            Choice::Deny => ChatCommand::Deny {
                chat,
                tool_call,
                reason: None,
            },
            Choice::DenyWithReason => {
                self.chat.reason = true;
                self.chat.input.clear();
                return Vec::new();
            }
        };
        self.chat.deciding = true;
        vec![Effect::Chat(command)]
    }

    /// Enter while saying what to do instead: deny with it.
    fn deny_with_reason(&mut self) -> Vec<Effect> {
        let (Some(chat), Some(approval)) = (self.chat.open, self.chat.pending_decision()) else {
            self.chat.reason = false;
            return Vec::new();
        };
        if self.chat.deciding {
            return Vec::new();
        }
        let tool_call = approval.id;
        let reason = self.chat.input.take().trim().to_string();
        self.chat.reason = false;
        self.chat.deciding = true;
        vec![Effect::Chat(ChatCommand::Deny {
            chat,
            tool_call,
            reason: (!reason.is_empty()).then_some(reason),
        })]
    }

    /// Keys for a question from a tool's server, or `None` when there's
    /// none or the key isn't the form's.
    fn question_key(&mut self, key: KeyEvent) -> Option<Vec<Effect>> {
        if self.chat.reason
            || self.chat.form.editing.is_some()
            || !self.chat.input.is_empty()
            || key.code == KeyCode::Char('/')
        {
            return None;
        }
        let question = self.chat.pending_question()?.clone();
        let rows = ChatPane::question_rows(&question);
        let len = rows.len();
        let row = self.chat.form.row.min(len - 1);
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => self.chat.form.row = (row + len - 1) % len,
            KeyCode::Down | KeyCode::Char('j') => self.chat.form.row = (row + 1) % len,
            KeyCode::Left => self.step_field(&question, row, -1),
            KeyCode::Right | KeyCode::Char(' ') => self.step_field(&question, row, 1),
            KeyCode::Enter => return Some(self.activate_row(rows[row])),
            KeyCode::Esc
            | KeyCode::Tab
            | KeyCode::BackTab
            | KeyCode::PageUp
            | KeyCode::PageDown => return None,
            _ => {}
        }
        Some(Vec::new())
    }

    /// Enter on a row of the question's form.
    pub fn activate_row(&mut self, row: FormRow) -> Vec<Effect> {
        let (Some(chat), Some(question)) = (self.chat.open, self.chat.pending_question().cloned())
        else {
            return Vec::new();
        };
        if self.chat.deciding {
            return Vec::new();
        }
        self.focus = Focus::Composer;
        match row {
            FormRow::Field(i) => {
                let Some(field) = question.fields.get(i) else {
                    return Vec::new();
                };
                if field_has_choices(field) {
                    self.step_field(&question, i, 1);
                } else {
                    // Type it in the composer; Enter keeps it.
                    let value = self.chat.form.values.get(i).cloned().unwrap_or_default();
                    self.chat.form.editing = Some(i);
                    self.chat.input.set(value);
                }
                Vec::new()
            }
            FormRow::OpenPage => match question
                .url
                .filter(|u| u.starts_with("https://") || u.starts_with("http://"))
            {
                Some(url) => vec![Effect::Chat(ChatCommand::OpenUrl(url))],
                None => Vec::new(),
            },
            FormRow::Send => {
                let input = if question.is_url() {
                    None
                } else {
                    Some(self.chat.form.input(&question))
                };
                self.chat.deciding = true;
                vec![Effect::Chat(ChatCommand::Answer {
                    chat,
                    tool_call: question.id,
                    input,
                })]
            }
            FormRow::Decline => {
                self.chat.deciding = true;
                vec![Effect::Chat(ChatCommand::Decline {
                    chat,
                    tool_call: question.id,
                })]
            }
        }
    }

    /// Left and Right go through a field's choices (yes and no for a
    /// yes-or-no field).
    fn step_field(&mut self, question: &super::chat::Question, row: usize, delta: isize) {
        let Some(FormRow::Field(i)) = ChatPane::question_rows(question).get(row).copied() else {
            return;
        };
        let field = &question.fields[i];
        let options = field_options(field);
        if options.is_empty() {
            return;
        }
        let form = &mut self.chat.form;
        if form.values.len() < question.fields.len() {
            form.values.resize(question.fields.len(), String::new());
        }
        let at = options.iter().position(|o| *o == form.values[i]);
        let next = match at {
            None if delta > 0 => 0,
            None => options.len() - 1,
            Some(at) => (at as isize + delta).rem_euclid(options.len() as isize) as usize,
        };
        form.values[i] = options[next].clone();
    }

    /// Enter after typing a field's value: keep it.
    fn save_field(&mut self) {
        let Some(i) = self.chat.form.editing.take() else {
            return;
        };
        let value = self.chat.input.take().trim().to_string();
        let len = self.chat.pending_question().map_or(0, |q| q.fields.len());
        let form = &mut self.chat.form;
        if form.values.len() < len {
            form.values.resize(len, String::new());
        }
        if let Some(slot) = form.values.get_mut(i) {
            *slot = value;
        }
        // On to the next row.
        form.row = i + 1;
    }

    fn send(&mut self, text: String, entered: String, steer: bool) -> Vec<Effect> {
        use super::theme::Signal;
        let files = !self.chat.attachments.is_empty();
        let queues = self.chat.queues();
        if (text.is_empty() && !files) || !self.chat.ready() || (self.chat.working() && !queues) {
            return Vec::new();
        }
        if let Some(reason) = self.chat.locked_reason().map(str::to_string) {
            self.notice(Signal::Attention, &reason);
            return Vec::new();
        }
        if let Some(waiting) = self.chat.attachments.iter().find(|a| a.uploaded.is_none()) {
            let name = waiting.name.clone();
            self.notice(
                Signal::Idle,
                &format!("Wait a moment: {name} is still uploading."),
            );
            return Vec::new();
        }
        if queues && let Some(chat) = self.chat.open {
            // The answer keeps its model and web search while it runs.
            let mut effects = self.remember(&entered);
            effects.extend(self.cancel_dictation());
            self.chat.input.clear();
            self.typed();
            self.chat.error = None;
            self.chat.scroll = 0;
            let attachments = std::mem::take(&mut self.chat.attachments);
            let signed = attachments
                .iter()
                .filter_map(|a| a.uploaded.as_ref().map(|(id, _)| id.clone()))
                .collect();
            self.chat.pending_queued.push(PendingQueued {
                text: text.clone(),
                steer,
                attachments,
            });
            effects.push(Effect::Chat(ChatCommand::Queue {
                chat,
                text,
                steer,
                attachments: signed,
            }));
            return effects;
        }
        let mut effects = self.remember(&entered);
        effects.extend(self.cancel_dictation());
        self.chat.input.clear();
        self.typed();
        self.chat.error = None;
        self.chat.sending = true;
        self.chat.pending_question = Some(text.clone());
        self.chat.scroll = 0;
        self.chat.pinned = true;
        if let Some(chat) = self.chat.open {
            self.chat.asked(chat, OffsetDateTime::now_utc());
        }
        let attachments = std::mem::take(&mut self.chat.attachments)
            .into_iter()
            .filter_map(|a| a.uploaded.map(|(id, _)| id))
            .collect();
        effects.push(Effect::Chat(ChatCommand::Send {
            chat: self.chat.open,
            text,
            model: self.chat.model_for_question(),
            web_search: self
                .chat
                .list
                .web_search
                .allowed
                .then_some(self.chat.web_search)
                .flatten(),
            project: if self.chat.open.is_none() {
                self.chat.project.as_ref().map(|p| p.id)
            } else {
                None
            },
            attachments,
        }));
        effects
    }

    /// Alt-Up or `/unqueue`: take back the newest message this person
    /// queued. Its words come back to an empty composer, to edit.
    fn unqueue_last(&mut self) -> Vec<Effect> {
        match (self.chat.open, self.chat.last_unqueueable().cloned()) {
            (Some(chat), Some(queued)) => self.unqueue(chat, queued),
            _ => {
                self.notice(
                    super::theme::Signal::Idle,
                    "You have no queued message to take back.",
                );
                Vec::new()
            }
        }
    }

    fn unqueue(&mut self, chat: u64, queued: Queued) -> Vec<Effect> {
        if self.chat.unqueueing.is_some() || !queued.unqueueable() {
            return Vec::new();
        }
        self.chat.unqueueing = Some(queued.id);
        vec![Effect::Chat(ChatCommand::Unqueue { chat, queued })]
    }

    fn paste(&mut self, text: &str) {
        match &mut self.modal {
            Some(Modal::AddRoot { input } | Modal::RenameRoot { input, .. }) => {
                input.push_str(text.replace(['\r', '\n'], " ").trim())
            }
            Some(_) => {}
            None if self.view == View::NewBot && self.focus == Focus::Main => {
                let text = text.replace(['\r', '\n'], " ");
                if let Some(new_bot) = self.chat.new_bot.as_mut() {
                    match new_bot.form.as_mut() {
                        Some(form) => match form.current() {
                            FormRowKind::Name => form.name.push_str(text.trim()),
                            FormRowKind::When => form.at = text.trim().chars().take(5).collect(),
                            _ => {}
                        },
                        None if new_bot.row == 0 => new_bot.sentence.push_str(&text),
                        None => {}
                    }
                }
            }
            None if self.view == View::Chat && self.focus == Focus::Composer => {
                if let Some(picker) = self.chat.picker.as_mut() {
                    picker
                        .query
                        .push_str(text.replace(['\r', '\n'], " ").trim());
                    picker.selected = 0;
                } else {
                    // Pasted lines stay lines.
                    self.chat
                        .input
                        .insert_str(&text.replace("\r\n", "\n").replace('\r', "\n"));
                    self.typed();
                }
            }
            None if self.view == View::Chat && self.chat.search.is_some() => {
                self.chat
                    .search
                    .get_or_insert_default()
                    .push_str(text.replace(['\r', '\n'], " ").trim());
            }
            None => {}
        }
    }

    /// A click or the wheel, on what the last frame drew there.
    fn mouse(&mut self, event: MouseEvent) -> Vec<Effect> {
        let up = match event.kind {
            MouseEventKind::ScrollUp => true,
            MouseEventKind::ScrollDown => false,
            MouseEventKind::Down(MouseButton::Left) => {
                return self.click(event.column, event.row);
            }
            _ => return Vec::new(),
        };
        let delta: isize = if up { -1 } else { 1 };
        if self.view == View::NewBot
            && let Some(form) = self.chat.new_bot.as_mut().and_then(|n| n.form.as_mut())
        {
            form.scroll = form.scroll.saturating_add_signed(-delta * 3).min(1_000);
            return Vec::new();
        }
        if let Some(Modal::Help { scroll }) = self.modal {
            self.modal = Some(Modal::Help {
                scroll: scroll.saturating_add_signed(delta * 3),
            });
            return Vec::new();
        }
        if self.modal.is_some() {
            return Vec::new();
        }
        match self.hits.at(event.column, event.row).cloned() {
            Some(
                Hit::Transcript | Hit::Choice(_) | Hit::Ask(_) | Hit::Unqueue(_) | Hit::Link(_),
            ) => {
                self.scroll_transcript(-delta * 3);
            }
            Some(Hit::Log) => self.scroll_log(-delta * 3),
            Some(Hit::Chats | Hit::Side(_)) => self.move_selection(delta),
            Some(Hit::Root(_)) => self.move_root(delta),
            Some(Hit::Menu(_)) => {
                let len = self.menu().len();
                if len > 0 {
                    self.chat.menu = self.chat.menu.saturating_add_signed(delta).min(len - 1);
                }
            }
            Some(Hit::Pick(_)) => {
                let len = self.chat.pick_items().len();
                if let Some(picker) = self.chat.picker.as_mut()
                    && len > 0
                {
                    picker.selected = picker.selected.saturating_add_signed(delta).min(len - 1);
                }
            }
            _ => {}
        }
        Vec::new()
    }

    fn click(&mut self, x: u16, y: u16) -> Vec<Effect> {
        if self.modal.is_some() {
            return Vec::new();
        }
        self.quit_armed = false;
        let Some(hit) = self.hits.at(x, y).cloned() else {
            return Vec::new();
        };
        self.notice = None;
        match hit {
            Hit::Page(page) => self.settings(page),
            Hit::Back => self.view = View::Chat,
            Hit::Settings => self.settings(self.attention_page()),
            Hit::Search if self.chat.ready() => {
                self.focus = Focus::Chats;
                if self.chat.search.is_none() {
                    self.chat.search = Some(String::new());
                }
            }
            Hit::Side(item) if self.chat.ready() => {
                self.chat.search = None;
                self.focus = Focus::Chats;
                self.chat.select(item);
                return self.open_item(item);
            }
            Hit::Filter(filter) if self.chat.ready() => return self.set_filter(filter),
            Hit::Row(i) if self.view == View::NewBot => {
                self.focus = Focus::Main;
                let Some(new_bot) = self.chat.new_bot.as_mut() else {
                    return Vec::new();
                };
                match new_bot.form.as_mut() {
                    Some(form) => {
                        form.row = i;
                        if matches!(form.current(), FormRowKind::Try | FormRowKind::Make) {
                            return self
                                .new_bot_key(KeyEvent::from(KeyCode::Enter))
                                .unwrap_or_default();
                        }
                    }
                    None => {
                        new_bot.row = i;
                        if i > 0 {
                            return self
                                .new_bot_key(KeyEvent::from(KeyCode::Enter))
                                .unwrap_or_default();
                        }
                    }
                }
            }
            Hit::Row(i) => match self.view {
                View::Decisions => {
                    self.focus = Focus::Main;
                    self.chat.decision_row = i;
                    return self
                        .decisions_key(KeyEvent::from(KeyCode::Enter))
                        .unwrap_or_default();
                }
                View::Bot(_) => {
                    self.focus = Focus::Main;
                    if let Some(page) = self.chat.bot_page.as_mut() {
                        page.selected = i;
                    }
                    return self
                        .bot_key(KeyEvent::from(KeyCode::Enter))
                        .unwrap_or_default();
                }
                _ => {}
            },
            Hit::Web(i) => {
                self.selected_link = i;
                return self.open_web(i);
            }
            Hit::Root(i) => self.selected_root = i,
            Hit::Composer if self.chat.ready() => self.focus = Focus::Composer,
            Hit::Menu(i) => {
                if let Some(command) = self.menu().get(i).copied() {
                    self.chat.menu = i;
                    return self.run_menu(command);
                }
            }
            Hit::Pick(i) => {
                if let Some(picker) = self.chat.picker.as_mut() {
                    picker.selected = i;
                }
                return self.pick(i);
            }
            Hit::Ask(i) => {
                if let Some(question) = self.chat.pending_question() {
                    let rows = ChatPane::question_rows(question);
                    if let Some(row) = rows.get(i).copied() {
                        self.chat.form.row = i;
                        return self.activate_row(row);
                    }
                }
            }
            Hit::Choice(i) => {
                if let Some(approval) = self.chat.pending_decision() {
                    let choices = ChatPane::choices(approval);
                    if let Some(choice) = choices.get(i).copied() {
                        self.focus = Focus::Composer;
                        self.chat.decision = i;
                        return self.decide(choice);
                    }
                }
            }
            Hit::Unqueue(id) => {
                let queued = self
                    .chat
                    .transcript
                    .as_ref()
                    .and_then(|t| t.queued.iter().find(|q| q.id == id))
                    .cloned();
                if let (Some(chat), Some(queued)) = (self.chat.open, queued) {
                    return self.unqueue(chat, queued);
                }
            }
            // A link the answer shows: only web pages open.
            Hit::Link(url) if url.starts_with("https://") || url.starts_with("http://") => {
                return vec![Effect::Chat(ChatCommand::OpenUrl(url))];
            }
            _ => {}
        }
        Vec::new()
    }

    fn cycle_focus(&mut self, forward: bool) {
        let order = self.focus_order();
        let at = order.iter().position(|f| *f == self.focus).unwrap_or(0);
        let next = if forward {
            (at + 1) % order.len()
        } else {
            (at + order.len() - 1) % order.len()
        };
        self.focus = order[next];
    }

    fn move_selection(&mut self, delta: isize) {
        let len = self.chat.side_items().len();
        self.chat.selected = self.chat.selected.saturating_add_signed(delta).min(len - 1);
    }

    fn scroll_transcript(&mut self, delta: isize) {
        if std::mem::take(&mut self.chat.pinned) {
            self.chat.scroll = self.chat.pinned_scroll.get();
        }
        self.chat.scroll = self.chat.scroll.saturating_add_signed(delta).min(10_000);
    }

    fn open_selected(&mut self) -> Vec<Effect> {
        match self.chat.selected_item() {
            Some(item) => self.open_item(item),
            None => self.new_chat(),
        }
    }

    /// What a row of the sidebar does when it's opened: a chat or a bot
    /// opens, a project opens or closes, "N more" shows more in place.
    fn open_item(&mut self, item: SideItem) -> Vec<Effect> {
        if self.chat.cached_at().is_some()
            && matches!(
                item,
                SideItem::NewBot
                    | SideItem::NewChat
                    | SideItem::Decisions
                    | SideItem::Bot(_)
                    | SideItem::PinnedBot(_)
                    | SideItem::More(_)
            )
        {
            self.notice(
                super::theme::Signal::Attention,
                "Reconnect to open this. Saved chats are available offline.",
            );
            return Vec::new();
        }
        match item {
            SideItem::Reconnect => {
                let mut effects = vec![Effect::Daemon(DaemonCommand::Retry)];
                effects.extend(self.refresh_view());
                effects
            }
            SideItem::NewBot => self.open_new_bot(),
            SideItem::NewChat => self.new_chat(),
            SideItem::Decisions => self.open_decisions(),
            SideItem::Chat(number) | SideItem::PinnedChat(number) => self.open_chat(number),
            SideItem::Bot(id) | SideItem::PinnedBot(id) => self.open_bot(id),
            SideItem::Project(id) => {
                self.toggle_project(id);
                Vec::new()
            }
            SideItem::More(id) => self.more(id),
            SideItem::Fewer(id) => {
                self.chat.tree.limit.remove(&id);
                self.chat.select(SideItem::More(id));
                Vec::new()
            }
            SideItem::MoreProjects => {
                self.chat
                    .keep_selection(|pane| pane.tree.all_projects = !pane.tree.all_projects);
                Vec::new()
            }
        }
    }

    fn toggle_project(&mut self, id: u64) {
        if let Some(node) = self.chat.node(id) {
            let open = self.chat.is_open(&node);
            self.chat.keep_selection(|pane| {
                pane.tree.open.insert(id, !open);
            });
        }
    }

    /// Right, or `l`: opens a closed project, or steps into an open one.
    fn tree_right(&mut self) -> Vec<Effect> {
        if let Some(SideItem::Project(id)) = self.chat.selected_item()
            && let Some(node) = self.chat.node(id)
        {
            if self.chat.is_open(&node) {
                self.move_selection(1);
            } else {
                self.toggle_project(id);
            }
        }
        Vec::new()
    }

    /// Left, or `h`: closes an open project, or steps up to the one the
    /// row is inside.
    fn tree_left(&mut self) {
        let selected = self.chat.selected_item();
        if let Some(SideItem::Project(id)) = selected
            && let Some(node) = self.chat.node(id)
            && self.chat.is_open(&node)
        {
            self.toggle_project(id);
            return;
        }
        let rows: Vec<(SideItem, u16)> = self
            .chat
            .rows()
            .into_iter()
            .filter_map(|row| match row {
                super::sidebar::Row::Item { item, depth } => Some((item, depth)),
                super::sidebar::Row::Label(_) => None,
            })
            .collect();
        let Some(at) = rows.iter().position(|(item, _)| Some(*item) == selected) else {
            return;
        };
        let depth = rows[at].1;
        if let Some((parent, _)) = rows[..at]
            .iter()
            .rev()
            .find(|(item, d)| matches!(item, SideItem::Project(_)) && *d < depth)
        {
            self.chat.select(*parent);
        }
    }

    /// "N more": the next page of a project's chats, from the list, then
    /// from the server once the list runs out.
    fn more(&mut self, id: u64) -> Vec<Effect> {
        let loaded = self
            .chat
            .list
            .chats
            .iter()
            .filter(|c| c.project.as_ref().is_some_and(|p| p.id == id))
            .count();
        let limit = self
            .chat
            .tree
            .limit
            .get(&id)
            .copied()
            .unwrap_or(super::sidebar::ROWS)
            + super::sidebar::PAGE;
        let more = self.chat.more_in(id);
        self.chat.tree.limit.insert(id, limit);
        // Back on the first of the new rows, as the web moves the focus.
        let first_new = self
            .chat
            .side_items()
            .iter()
            .position(|i| *i == SideItem::More(id))
            .or_else(|| {
                self.chat
                    .side_items()
                    .iter()
                    .position(|i| *i == SideItem::Fewer(id))
            });
        if let Some(at) = first_new {
            self.chat.selected = at;
        }
        let number = self.chat.node(id).and_then(|_| {
            self.chat
                .sidebar()
                .and_then(|s| s.projects.iter().find(|p| p.id == id))
                .and_then(|p| p.number)
        });
        match number {
            Some(number) if limit > loaded && more > 0 => {
                vec![Effect::Chat(ChatCommand::ProjectChats {
                    project: id,
                    number,
                    before: self.chat.tree.cursors.get(&id).cloned(),
                })]
            }
            _ => Vec::new(),
        }
    }

    /// The next of All, Chats and Bots, kept for the next run.
    fn next_filter(&mut self) -> Vec<Effect> {
        let filter = self.chat.tree.filter.next();
        self.set_filter(filter)
    }

    fn set_filter(&mut self, filter: super::sidebar::Filter) -> Vec<Effect> {
        self.chat.keep_selection(|pane| pane.tree.filter = filter);
        vec![Effect::RememberFilter(filter)]
    }

    /// `+` on a project's row: a new chat in it, as the web's + does.
    fn new_chat_here(&mut self) -> Vec<Effect> {
        let Some(SideItem::Project(id)) = self.chat.selected_item() else {
            return self.new_chat();
        };
        let project = self.chat.list.projects.iter().find(|p| p.id == id).cloned();
        let effects = self.new_chat();
        self.chat.project = project;
        effects
    }

    /// Alt-Up and Alt-Down: the previous or next chat in the sidebar,
    /// opened.
    fn adjacent_chat(&mut self, delta: isize) -> Vec<Effect> {
        let items = self.chat.side_items();
        let mut at = self.chat.selected as isize;
        loop {
            at += delta;
            let Some(item) = usize::try_from(at).ok().and_then(|i| items.get(i)) else {
                return Vec::new();
            };
            if let SideItem::Chat(number) | SideItem::PinnedChat(number) = *item {
                self.chat.selected = at as usize;
                let effects = self.open_chat(number);
                self.focus = Focus::Chats;
                return effects;
            }
        }
    }

    /// `g` then a letter, as the web's: Decisions, Settings, the Chats or
    /// Bots filter, or the activity log.
    fn go_to(&mut self, key: KeyEvent) -> Vec<Effect> {
        self.notice = None;
        match key.code {
            KeyCode::Char('d') => self.open_decisions(),
            KeyCode::Char('s') => {
                self.settings(self.attention_page());
                Vec::new()
            }
            KeyCode::Char('c') => self.set_filter(super::sidebar::Filter::Chats),
            KeyCode::Char('b') => self.set_filter(super::sidebar::Filter::Bots),
            KeyCode::Char('a') => self.set_filter(super::sidebar::Filter::All),
            KeyCode::Char('l') => {
                self.settings(Page::Activity);
                self.log_scroll = 0;
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    /// New bot: its sentence, and its recipes to start from.
    fn open_new_bot(&mut self) -> Vec<Effect> {
        let (project, project_id) = match self.chat.selected_item() {
            Some(SideItem::Project(id)) => (
                self.chat
                    .sidebar()
                    .and_then(|s| s.projects.iter().find(|p| p.id == id))
                    .and_then(|p| p.number),
                Some(id),
            ),
            // From a chat in a project, New bot starts there, as the web's
            // New bot pressed in a project does.
            _ => match self.chat.open_summary().and_then(|c| c.project.as_ref()) {
                Some(project) => (
                    project.number.or_else(|| {
                        self.chat
                            .sidebar()
                            .and_then(|s| s.projects.iter().find(|p| p.id == project.id))
                            .and_then(|p| p.number)
                    }),
                    Some(project.id),
                ),
                None => (None, None),
            },
        };
        self.view = View::NewBot;
        self.focus = Focus::Main;
        self.chat.select(SideItem::NewBot);
        let recipes = self
            .chat
            .new_bot
            .take()
            .and_then(|n| n.recipes)
            .filter(Result::is_ok);
        let loaded = recipes.is_some();
        self.chat.new_bot = Some(super::newbot::NewBot {
            recipes,
            project,
            project_id,
            ..Default::default()
        });
        if loaded {
            Vec::new()
        } else {
            vec![Effect::Chat(ChatCommand::Recipes)]
        }
    }

    /// The bot the open chat proposes, or made.
    pub fn open_draft(&self) -> Option<&super::newbot::BotDraft> {
        self.chat
            .transcript
            .as_ref()
            .filter(|t| Some(t.chat.number) == self.chat.open)
            .and_then(|t| t.bot_draft.as_ref())
    }

    /// `/make-bot` and `/try-bot`: the open chat's card's Make bot and Try it.
    fn draft_action(&mut self, make: bool) -> Vec<Effect> {
        use super::theme::Signal;
        let (Some(chat), Some(draft)) = (self.chat.open, self.open_draft()) else {
            self.notice(Signal::Idle, "This chat doesn't propose a bot.");
            return Vec::new();
        };
        if draft.made.is_some() {
            self.notice(Signal::Idle, "It's made already: /bot opens it.");
            return Vec::new();
        }
        if make && !draft.ready {
            let needs = if draft.needs.is_empty() {
                "more details".to_string()
            } else {
                draft.needs.join(", ")
            };
            self.notice(Signal::Attention, &format!("Make bot needs {needs} first."));
            return Vec::new();
        }
        if !make && let Some(refusal) = draft.try_refusal.clone() {
            self.notice(Signal::Attention, &refusal);
            return Vec::new();
        }
        let body = super::newbot::builder_body(chat);
        self.chat.draft_result.clear();
        if make {
            self.chat.draft_busy = Some("Making the bot…");
            vec![Effect::Chat(ChatCommand::MakeBot {
                body,
                origin: super::newbot::Origin::Chat(chat),
            })]
        } else {
            self.chat.draft_busy = Some("Trying it…");
            vec![Effect::Chat(ChatCommand::TryBot {
                body,
                origin: super::newbot::Origin::Chat(chat),
            })]
        }
    }

    /// Keys of New bot; `None` for the ones every screen has.
    fn new_bot_key(&mut self, key: KeyEvent) -> Option<Vec<Effect>> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let server = self.chat_daemon().server().map(str::to_string);
        let new_bot = self.chat.new_bot.as_mut()?;
        if let Some(form) = new_bot.form.as_mut() {
            let current = form.current();
            let rows = form.rows().len();
            return Some(match key.code {
                KeyCode::Esc => {
                    new_bot.form = None;
                    Vec::new()
                }
                KeyCode::Tab | KeyCode::BackTab => return None,
                KeyCode::Up => {
                    form.row = form.row.saturating_sub(1);
                    Vec::new()
                }
                KeyCode::Down => {
                    form.row = (form.row + 1).min(rows - 1);
                    Vec::new()
                }
                KeyCode::Left | KeyCode::Right => {
                    if form.step(key.code == KeyCode::Right) {
                        form.loading = true;
                        vec![Effect::Chat(ChatCommand::Recipe {
                            key: form.key.clone(),
                            tools: form.tools(),
                        })]
                    } else {
                        Vec::new()
                    }
                }
                KeyCode::Enter if matches!(current, FormRowKind::Try | FormRowKind::Make) => {
                    if form.busy.is_some() {
                        return Some(Vec::new());
                    }
                    let make = current == FormRowKind::Make;
                    match form.body() {
                        Ok(body) => {
                            form.error = None;
                            form.result.clear();
                            form.busy = Some(if make {
                                "Making the bot…"
                            } else {
                                "Trying it…"
                            });
                            let origin = super::newbot::Origin::Form(form.id);
                            form.scroll = 0;
                            vec![Effect::Chat(if make {
                                ChatCommand::MakeBot { body, origin }
                            } else {
                                ChatCommand::TryBot { body, origin }
                            })]
                        }
                        Err(e) => {
                            form.error = Some(format!("{e:#}"));
                            Vec::new()
                        }
                    }
                }
                KeyCode::Enter => {
                    form.row = (form.row + 1).min(rows - 1);
                    Vec::new()
                }
                KeyCode::PageUp => {
                    form.scroll = form.scroll.saturating_add(5).min(1_000);
                    Vec::new()
                }
                KeyCode::PageDown => {
                    form.scroll = form.scroll.saturating_sub(5);
                    Vec::new()
                }
                KeyCode::Char('r') if !matches!(current, FormRowKind::Name) => {
                    form.loading = true;
                    vec![Effect::Chat(ChatCommand::Recipe {
                        key: form.key.clone(),
                        tools: form.tools(),
                    })]
                }
                KeyCode::Char('c') if matches!(current, FormRowKind::Slot(_)) => {
                    let FormRowKind::Slot(kind) = current else {
                        return Some(Vec::new());
                    };
                    let slot = form
                        .slots()
                        .into_iter()
                        .find(|s| s["kind"] == kind.as_str())
                        .cloned()
                        .unwrap_or_default();
                    match (form.picked(&slot), server) {
                        (Some((key, _, false)), Some(server)) => {
                            vec![Effect::Chat(ChatCommand::Connect { key, server })]
                        }
                        _ => Vec::new(),
                    }
                }
                KeyCode::Backspace if current == FormRowKind::Name => {
                    form.name.pop();
                    Vec::new()
                }
                KeyCode::Char('u') if ctrl && current == FormRowKind::Name => {
                    form.name.clear();
                    Vec::new()
                }
                KeyCode::Char(c) if !ctrl && current == FormRowKind::Name => {
                    form.name.push(c);
                    Vec::new()
                }
                KeyCode::Backspace if current == FormRowKind::When => {
                    form.at.pop();
                    Vec::new()
                }
                KeyCode::Char(c @ ('0'..='9' | ':')) if current == FormRowKind::When => {
                    if form.at.chars().count() >= 5 {
                        form.at.clear();
                    }
                    form.at.push(c);
                    Vec::new()
                }
                KeyCode::Char('j') => {
                    form.row = (form.row + 1).min(rows - 1);
                    Vec::new()
                }
                KeyCode::Char('k') => {
                    form.row = form.row.saturating_sub(1);
                    Vec::new()
                }
                _ => return None,
            });
        }
        let recipes = new_bot.recipe_list().len();
        Some(match key.code {
            KeyCode::Esc => {
                self.view = View::Chat;
                self.focus = Focus::Chats;
                Vec::new()
            }
            KeyCode::Tab | KeyCode::BackTab => return None,
            KeyCode::Up => {
                new_bot.row = new_bot.row.saturating_sub(1);
                Vec::new()
            }
            KeyCode::Down => {
                new_bot.row = (new_bot.row + 1).min(recipes);
                Vec::new()
            }
            KeyCode::Enter if new_bot.row == 0 => {
                let sentence = new_bot.sentence.trim().to_string();
                if sentence.is_empty() || new_bot.sending {
                    return Some(Vec::new());
                }
                new_bot.sending = true;
                new_bot.error = None;
                vec![Effect::Chat(ChatCommand::StartBotBuilder {
                    sentence,
                    project: new_bot.project_id,
                })]
            }
            KeyCode::Enter => {
                let Some(recipe) = new_bot.recipe_list().get(new_bot.row - 1) else {
                    return Some(Vec::new());
                };
                let key = recipe.key.clone();
                new_bot.forms += 1;
                let mut form = super::newbot::RecipeForm::opened(&key, new_bot.forms);
                form.project = new_bot.project;
                new_bot.form = Some(form);
                vec![Effect::Chat(ChatCommand::Recipe {
                    key,
                    tools: Vec::new(),
                })]
            }
            KeyCode::Backspace if new_bot.row == 0 => {
                new_bot.sentence.pop();
                Vec::new()
            }
            KeyCode::Char('u') if ctrl && new_bot.row == 0 => {
                new_bot.sentence.clear();
                Vec::new()
            }
            KeyCode::Char(c) if !ctrl && new_bot.row == 0 => {
                new_bot.sentence.push(c);
                Vec::new()
            }
            KeyCode::Char('j') => {
                new_bot.row = (new_bot.row + 1).min(recipes);
                Vec::new()
            }
            KeyCode::Char('k') => {
                new_bot.row = new_bot.row.saturating_sub(1);
                Vec::new()
            }
            _ => return None,
        })
    }

    /// Decisions: everything waiting for the person, read again.
    fn open_decisions(&mut self) -> Vec<Effect> {
        self.view = View::Decisions;
        self.focus = Focus::Main;
        self.chat.select(SideItem::Decisions);
        self.read_decisions()
    }

    /// A bot's page, read again.
    fn open_bot(&mut self, id: u64) -> Vec<Effect> {
        self.view = View::Bot(id);
        self.focus = Focus::Main;
        let filter = self
            .chat
            .bot_page
            .as_ref()
            .filter(|page| page.id == id)
            .and_then(|page| page.filter.clone());
        self.chat.bot_page = Some(BotPage {
            id,
            filter: filter.clone(),
            data: self
                .chat
                .bot_page
                .take()
                .filter(|page| page.id == id)
                .and_then(|page| page.data),
            loading: true,
            error: None,
            selected: 0,
            again: false,
        });
        vec![Effect::Chat(ChatCommand::Bot { id, filter })]
    }

    /// Keys of the list on Decisions or a bot's page; `None` for the keys
    /// every screen has.
    fn main_key(&mut self, key: KeyEvent) -> Option<Vec<Effect>> {
        match self.view {
            View::Decisions => self.decisions_key(key),
            View::Bot(_) => self.bot_key(key),
            _ => None,
        }
    }

    fn decisions_key(&mut self, key: KeyEvent) -> Option<Vec<Effect>> {
        let decisions: Vec<super::chat::Decision> = self
            .chat
            .decisions
            .as_ref()
            .map(|d| d.decisions.clone())
            .unwrap_or_default();
        let len = decisions.len();
        let row = self.chat.decision_row.min(len.saturating_sub(1));
        let chosen = decisions.get(row);
        let decide = |chat: u64, card: &Approval| (chat, card.id);
        let target = chosen.and_then(|d| {
            let chat = d.chat.as_ref()?.number;
            let card = d.card.as_ref().filter(|c| c.decidable)?;
            Some((decide(chat, card), card.allow_for_rest_of_chat))
        });
        Some(match key.code {
            KeyCode::Down | KeyCode::Char('j') => {
                self.chat.decision_row = (row + 1).min(len.saturating_sub(1));
                Vec::new()
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.chat.decision_row = row.saturating_sub(1);
                Vec::new()
            }
            KeyCode::Enter | KeyCode::Char('o') => match chosen.and_then(|d| d.chat.as_ref()) {
                Some(chat) => {
                    let number = chat.number;
                    self.chat.select(SideItem::Chat(number));
                    self.open_chat(number)
                }
                None => Vec::new(),
            },
            KeyCode::Char('a') => match target {
                Some(((chat, tool_call), _)) => vec![Effect::Chat(ChatCommand::Approve {
                    chat,
                    tool_call,
                    for_rest_of_chat: false,
                })],
                None => Vec::new(),
            },
            KeyCode::Char('A') => match target {
                Some(((chat, tool_call), true)) => vec![Effect::Chat(ChatCommand::Approve {
                    chat,
                    tool_call,
                    for_rest_of_chat: true,
                })],
                _ => Vec::new(),
            },
            KeyCode::Char('d') => match target {
                Some(((chat, tool_call), _)) => vec![Effect::Chat(ChatCommand::Deny {
                    chat,
                    tool_call,
                    reason: None,
                })],
                None => Vec::new(),
            },
            KeyCode::Char('r') => self.refresh_view(),
            _ => return None,
        })
    }

    fn bot_key(&mut self, key: KeyEvent) -> Option<Vec<Effect>> {
        let page = self.chat.bot_page.as_ref()?;
        let runs: Vec<u64> = page
            .runs()
            .iter()
            .filter_map(|run| run["number"].as_u64())
            .collect();
        let len = runs.len();
        let row = page.selected.min(len.saturating_sub(1));
        let id = page.id;
        Some(match key.code {
            KeyCode::Down | KeyCode::Char('j') => {
                if let Some(page) = self.chat.bot_page.as_mut() {
                    page.selected = (row + 1).min(len.saturating_sub(1));
                }
                Vec::new()
            }
            KeyCode::Up | KeyCode::Char('k') => {
                if let Some(page) = self.chat.bot_page.as_mut() {
                    page.selected = row.saturating_sub(1);
                }
                Vec::new()
            }
            KeyCode::Enter => match runs.get(row) {
                Some(number) => self.open_chat(*number),
                None => Vec::new(),
            },
            KeyCode::Char('f') => {
                let filters = page.filters();
                let at = filters
                    .iter()
                    .position(|(key, _)| *key == page.filter)
                    .unwrap_or(0);
                let next = filters
                    .get((at + 1) % filters.len().max(1))
                    .and_then(|(key, _)| key.clone());
                self.bot_filter(next)
            }
            KeyCode::Char('o') => {
                let url = page
                    .bot()
                    .and_then(|b| b["url"].as_str())
                    .map(str::to_string)
                    .or_else(|| self.chat.bot(id).and_then(|b| b.url.clone()));
                self.open_page(url)
            }
            KeyCode::Char('r') => self.refresh_view(),
            _ => return None,
        })
    }

    /// Show only the bot's runs of `filter` (`None` for all of them).
    fn bot_filter(&mut self, filter: Option<String>) -> Vec<Effect> {
        let Some(page) = self.chat.bot_page.as_mut() else {
            return Vec::new();
        };
        page.filter = filter.clone();
        page.loading = true;
        page.selected = 0;
        vec![Effect::Chat(ChatCommand::Bot {
            id: page.id,
            filter,
        })]
    }

    /// Show a chat, read it, and follow it live.
    fn open_chat(&mut self, number: u64) -> Vec<Effect> {
        self.chat.web_search = None;
        self.chat.pending_web = None;
        self.view = View::Chat;
        self.focus = Focus::Composer;
        if self.chat.open == Some(number) && self.chat.transcript.is_some() {
            return Vec::new();
        }
        let mut effects = self.cancel_dictation();
        let chat = &mut self.chat;
        chat.open = Some(number);
        chat.transcript = None;
        chat.draft_result.clear();
        chat.draft_busy = None;
        chat.streamed.clear();
        chat.progress = None;
        chat.pending_question = None;
        chat.pending_queued.clear();
        chat.unqueueing = None;
        chat.error = None;
        chat.scroll = 0;
        chat.pinned = false;
        chat.stopping = false;
        chat.loading = true;
        chat.stale = false;
        chat.following = Following::Starting;
        chat.picker = None;
        chat.reason = false;
        chat.deciding = false;
        chat.decision_for = None;
        chat.form = Form::default();
        effects.extend([
            Effect::Chat(ChatCommand::Open(number)),
            Effect::Chat(ChatCommand::Follow(Some(number))),
        ]);
        effects
    }

    /// An empty conversation: the first question starts the chat.
    fn new_chat(&mut self) -> Vec<Effect> {
        let mut effects = self.cancel_dictation();
        self.chat.web_search = None;
        self.chat.pending_web = None;
        let followed = self.chat.open.is_some();
        let chat = &mut self.chat;
        chat.open = None;
        chat.transcript = None;
        chat.streamed.clear();
        chat.progress = None;
        chat.pending_question = None;
        chat.pending_queued.clear();
        chat.unqueueing = None;
        chat.error = None;
        chat.scroll = 0;
        chat.pinned = false;
        chat.loading = false;
        chat.stale = false;
        chat.stopping = false;
        chat.following = Following::No;
        chat.select(SideItem::NewChat);
        chat.picker = None;
        chat.reason = false;
        chat.deciding = false;
        chat.decision_for = None;
        chat.form = Form::default();
        self.view = View::Chat;
        self.focus = Focus::Composer;
        if followed {
            effects.push(Effect::Chat(ChatCommand::Follow(None)));
        }
        effects
    }

    fn cancel_dictation(&mut self) -> Vec<Effect> {
        if self.chat.dictation.phase == Phase::Idle {
            return Vec::new();
        }
        self.chat.dictation.cancel();
        self.notice = None;
        vec![Effect::Chat(ChatCommand::CancelDictation)]
    }

    fn dictate(&mut self) -> Vec<Effect> {
        match self.chat.dictation.phase {
            Phase::Idle
                if self.chat.ready()
                    && self.chat.locked_reason().is_none()
                    && !self.chat.reason
                    && self.chat.form.editing.is_none() =>
            {
                let generation = self.chat.dictation.start();
                self.notice(super::theme::Signal::Idle, dictation::HELP);
                vec![Effect::Chat(ChatCommand::Dictate(generation))]
            }
            Phase::Recording => {
                self.chat.dictation.phase = Phase::Transcribing;
                vec![Effect::Chat(ChatCommand::StopDictation)]
            }
            Phase::Starting | Phase::Transcribing => self.cancel_dictation(),
            _ => Vec::new(),
        }
    }

    /// Point the sidebar at `number`, outside any search.
    fn select_chat(&mut self, number: u64) {
        if let Some(i) = self
            .chat
            .side_items()
            .iter()
            .position(|item| *item == SideItem::Chat(number))
        {
            self.chat.selected = i;
        }
    }

    /// Read the open chat again, or once more after the read under way.
    fn refresh_chat(&mut self, number: u64) -> Vec<Effect> {
        if self.chat.open != Some(number) {
            Vec::new()
        } else if self.chat.loading {
            self.chat.stale = true;
            Vec::new()
        } else {
            self.chat.loading = true;
            vec![Effect::Chat(ChatCommand::Open(number))]
        }
    }

    /// `o`: the page that helps right now, in the browser. Asking for chat
    /// access comes first when nobody asked yet.
    fn open_in_browser(&mut self) -> Vec<Effect> {
        let url = match &self.chat.access {
            Access::NeedsApproval {
                requested: false, ..
            } => {
                self.notice(super::theme::Signal::Idle, "Asking to use your chats…");
                return vec![Effect::Chat(ChatCommand::RequestAccess)];
            }
            Access::NeedsApproval { url, .. } => url.clone(),
            Access::Ready => match (self.focus, self.chat.selected_item()) {
                (Focus::Chats, Some(SideItem::Bot(id) | SideItem::PinnedBot(id))) => {
                    self.chat.bot(id).and_then(|b| b.url.clone())
                }
                _ => self
                    .chat
                    .open_summary()
                    .or_else(|| self.chat.selected_chat())
                    .map(|c| c.url.clone()),
            },
            _ => None,
        };
        match url.filter(|url| self.on_server(url)) {
            Some(url) => vec![Effect::Chat(ChatCommand::OpenUrl(url))],
            None => Vec::new(),
        }
    }

    /// A page of the web's settings, in the browser.
    fn open_web(&mut self, index: usize) -> Vec<Effect> {
        let url = self
            .chat
            .list
            .links
            .settings
            .get(index)
            .map(|l| l.url.clone());
        self.open_page(url)
    }

    /// A page of the paired server, in the browser; any other is ignored.
    fn open_page(&self, url: Option<String>) -> Vec<Effect> {
        match url.filter(|url| self.on_server(url)) {
            Some(url) => vec![Effect::Chat(ChatCommand::OpenUrl(url))],
            None => Vec::new(),
        }
    }

    /// Whether `url` is a page of the paired server, the only kind the TUI
    /// opens, so a server can't send the browser anywhere else.
    fn on_server(&self, url: &str) -> bool {
        self.chat_daemon().server().is_some_and(|server| {
            let origin = format!("{}/", server.trim_end_matches('/'));
            url.starts_with(&origin)
        })
    }

    /// A running daemon, paired and not revoked: chats can be asked for.
    fn paired(&self) -> bool {
        match self.chat_daemon() {
            Daemon::Running(status) => status.paired && status.connection.connection != "revoked",
            _ => false,
        }
    }

    fn scroll_log(&mut self, delta: isize) {
        if self.view == View::Settings(Page::Activity) {
            self.log_scroll = self
                .log_scroll
                .saturating_add_signed(delta)
                .min(self.audit.len().saturating_sub(1));
        }
    }

    fn set_crash_reports(&mut self, on: bool) -> Vec<Effect> {
        self.crash_reports.enabled = Some(on);
        self.notice(
            super::theme::Signal::Idle,
            if on {
                "Crash reports are on. Change this in settings, General."
            } else {
                "Crash reports are off. Change this in settings, General."
            },
        );
        vec![Effect::CrashReports(on)]
    }

    fn toggle_pause(&mut self) -> Vec<Effect> {
        match self.daemon.paused() {
            Some(true) => {
                self.notice(super::theme::Signal::Idle, "Resuming…");
                vec![Effect::Daemon(DaemonCommand::Resume)]
            }
            Some(false) => {
                self.notice(super::theme::Signal::Idle, "Pausing…");
                vec![Effect::Daemon(DaemonCommand::Pause)]
            }
            None => {
                self.notice(super::theme::Signal::Idle, "Still looking for the daemon.");
                Vec::new()
            }
        }
    }

    fn confirm_remove(&mut self) {
        match self.daemon.roots().get(self.selected_root) {
            Some(root) => {
                self.modal = Some(Modal::ConfirmRemove {
                    id: root.id.clone(),
                    label: root.label.clone(),
                    path: root.local_path.clone(),
                });
            }
            None => self.notice(super::theme::Signal::Idle, "Nothing is shared."),
        }
    }

    fn add_root(&mut self, path: String, label: Option<String>, i_know: bool) -> Vec<Effect> {
        self.notice(super::theme::Signal::Idle, &format!("Sharing {path}…"));
        vec![Effect::Daemon(DaemonCommand::AddRoot {
            path,
            label,
            i_know,
        })]
    }

    /// Whether this computer needs pairing: not paired yet, or revoked.
    pub fn can_pair(&self) -> bool {
        match &self.daemon {
            Daemon::Running(status) => {
                matches!(
                    status.connection.connection.as_str(),
                    "not_paired" | "revoked"
                )
            }
            Daemon::NotRunning(offline) => !offline.paired,
            Daemon::Unknown => false,
        }
    }

    fn notice(&mut self, signal: super::theme::Signal, text: &str) {
        self.notice = Some(Notice {
            signal,
            text: text.to_string(),
        });
    }

    fn daemon_msg(&mut self, msg: DaemonMsg) -> Vec<Effect> {
        let mut effects = Vec::new();
        let was_connected = self.daemon.connection() == Some("connected");
        // A re-pair can keep the same chat number in a different organization.
        // Clear the old screen and invalidate even replies already queued by
        // its workers before loading the new organization's list.
        let scope = match &msg {
            DaemonMsg::Status(status) => Some((status.paired, &status.server, &status.device_id)),
            DaemonMsg::NotRunning { offline, .. } => {
                Some((offline.paired, &offline.server, &offline.device_id))
            }
            _ => None,
        };
        if let Some((paired, server, device)) = scope
            && self.chat_daemon.is_none()
        {
            let scope = paired.then(|| server.clone().zip(device.clone())).flatten();
            if self.chat_scope.is_some() && self.chat_scope != scope {
                effects.extend(self.reset_chat_scope());
            }
            self.chat_scope = scope;
        }
        use super::theme::Signal;
        if matches!(msg, DaemonMsg::Status(_) | DaemonMsg::NotRunning { .. })
            && self.notice.as_ref().is_some_and(|n| n.text == LOOKING)
        {
            self.notice = None;
        }
        match msg {
            DaemonMsg::Status(status) => {
                // Back after a restart (a new sandbox, an upgrade): the
                // "stopped" notice no longer holds.
                if self
                    .notice
                    .as_ref()
                    .is_some_and(|n| n.text == DAEMON_STOPPED)
                {
                    self.notice = None;
                }
                if status.protocol > PROTOCOL_VERSION {
                    self.notice(
                        Signal::Attention,
                        &format!(
                            "The daemon speaks control protocol {}; this cww knows {PROTOCOL_VERSION}. \
                             Update cww.",
                            status.protocol
                        ),
                    );
                }
                self.daemon = Daemon::Running(status);
            }
            DaemonMsg::NotRunning {
                offline,
                audit,
                suggestion,
            } => {
                self.daemon = Daemon::NotRunning(offline);
                self.audit = audit;
                self.suggestions = suggestion.into_iter().collect();
            }
            DaemonMsg::Audit(entry) => {
                self.audit.push(*entry);
                if self.log_scroll > 0 {
                    // Keep the same lines in view while scrolled up.
                    self.log_scroll += 1;
                }
            }
            DaemonMsg::AuditHistory(history) => {
                // Entries that arrived live before the history came in may
                // be in it already.
                let live: Vec<AuditEntry> = std::mem::take(&mut self.audit)
                    .into_iter()
                    .filter(|e| !history.contains(e))
                    .collect();
                self.audit = history;
                self.audit.extend(live);
            }
            DaemonMsg::Suggestions(suggestions) => self.suggestions = suggestions,
            DaemonMsg::Deny(deny) => self.deny = Some(deny),
            DaemonMsg::Lost => {
                self.daemon = Daemon::Unknown;
                self.notice(Signal::Attention, DAEMON_STOPPED);
            }
            DaemonMsg::Pairing(PairingMsg::Code {
                code,
                url,
                name,
                fingerprint,
                opened,
            }) => {
                if self.pairing.is_some() {
                    self.pairing = Some(Pairing::Waiting {
                        code,
                        url,
                        name,
                        fingerprint,
                        opened,
                    });
                }
            }
            DaemonMsg::Pairing(PairingMsg::Finished(result)) => {
                let cancelled = self.pairing.is_none();
                self.pairing = None;
                match result {
                    Ok(server) => {
                        self.notice(Signal::Positive, &format!("Paired with {server}."));
                        effects.push(Effect::Daemon(DaemonCommand::Retry));
                    }
                    Err(_) if cancelled => {}
                    Err(e) => self.notice(Signal::Negative, &capitalize(&e)),
                }
            }
            DaemonMsg::Done {
                command: DaemonCommand::InstallService,
                result,
            } => {
                match result {
                    Ok(text) => self.notice(Signal::Positive, &text),
                    Err(e) => self.notice(Signal::Negative, &e),
                }
                effects.push(Effect::Daemon(DaemonCommand::Retry));
            }
            DaemonMsg::Done { command, result } => match (command, result) {
                (_, Ok(text)) if !text.is_empty() => self.notice(Signal::Positive, &text),
                (_, Ok(_)) => self.notice = None,
                (
                    DaemonCommand::AddRoot {
                        path,
                        i_know: false,
                        ..
                    },
                    Err(e),
                ) if e.contains("--i-know") => {
                    // "refusing to share <path>: <reason>. Share a narrower
                    // folder, or pass --i-know ..." (see roots.rs).
                    let reason = e.split(". Share a narrower").next().unwrap_or(&e);
                    let reason = reason
                        .split_once(": ")
                        .filter(|(head, _)| head.contains("refusing to share"))
                        .map_or(reason, |(_, r)| r);
                    self.notice = None;
                    self.modal = Some(Modal::ConfirmBroad {
                        path,
                        reason: capitalize(reason),
                    });
                }
                (_, Err(e)) => self.notice(Signal::Negative, &e),
            },
        }
        if self.audit.len() > AUDIT_KEEP {
            self.audit.drain(..self.audit.len() - AUDIT_KEEP);
        }
        let roots = self.daemon.roots().len();
        self.selected_root = self.selected_root.min(roots.saturating_sub(1));
        if self.chat_daemon.is_none() {
            effects.extend(self.load_chats(was_connected));
        }
        effects
    }

    fn reset_chat_scope(&mut self) -> Vec<Effect> {
        let mut effects = self.cancel_dictation();
        // The sign-ins on this computer, and which one the chats come
        // from, don't change with what the chats say.
        self.chat = ChatPane {
            history: self.chat.history.clone(),
            orgs: std::mem::take(&mut self.chat.orgs),
            current_org: self.chat.current_org.take(),
            ..ChatPane::default()
        };
        self.chat_generation = self.chat_generation.wrapping_add(1);
        effects.push(Effect::Chat(ChatCommand::Follow(None)));
        effects.push(Effect::Chat(ChatCommand::FollowList(false)));
        effects
    }

    fn account_changed(&self, account: &str) -> bool {
        !self.chat.list.account.id.is_empty() && self.chat.list.account.id != account
    }

    /// Chats are asked for once a running daemon says it's paired, and
    /// again when the connection comes back after a failure. They're
    /// forgotten when the daemon goes away or the pairing ends.
    fn load_chats(&mut self, was_connected: bool) -> Vec<Effect> {
        if !self.paired() {
            if self.chat.access != Access::Unknown {
                self.chat.access = Access::Unknown;
                self.chat.following = Following::No;
                self.chat.list_live = false;
            }
            return Vec::new();
        }
        let reconnected = !was_connected && self.chat_daemon().connection() == Some("connected");
        let retry = match &self.chat.access {
            Access::Unknown => true,
            Access::Unavailable(_) | Access::NeedsApproval { .. } => reconnected,
            Access::Loading => false,
            Access::Ready => reconnected && self.chat.cached_at().is_some(),
        };
        if !retry {
            return Vec::new();
        }
        let first = self.chat.access == Access::Unknown;
        self.chat.access = Access::Loading;
        let mut effects = vec![Effect::Chat(ChatCommand::List)];
        if first {
            // A daemon (new, or back) keeps the list current from now on.
            effects.push(Effect::Chat(ChatCommand::FollowList(true)));
        }
        if let Some(open) = self.chat.open {
            // A restarted daemon forgot what this TUI followed.
            self.chat.following = Following::Starting;
            effects.push(Effect::Chat(ChatCommand::Follow(Some(open))));
            effects.extend(self.refresh_chat(open));
        }
        effects
    }

    fn chat_msg(&mut self, msg: ChatMsg) -> Vec<Effect> {
        use super::theme::Signal;
        let account = match &msg {
            ChatMsg::Listed(Ok(list)) => Some(&list.account.id),
            ChatMsg::ListLive(super::chat::ListLive::Account(update)) => Some(&update.account.id),
            _ => None,
        };
        if let Some(expected) = &self.chat_account
            && account.is_some_and(|account| account != expected)
        {
            let effects = self.reset_chat_scope();
            self.chat.access = Access::Unavailable(super::chat::Failure::new(
                "wrong_account",
                "This connection belongs to a different organization. Sign in again.",
            ));
            return effects;
        }
        match msg {
            ChatMsg::Dictation(generation, update) => {
                if let Some(result) = self.chat.dictation.update(generation, update) {
                    match result {
                        Ok(text) if !text.is_empty() => {
                            let cursor = self.chat.input.cursor();
                            if cursor > 0
                                && !self.chat.input[..cursor].ends_with(char::is_whitespace)
                            {
                                self.chat.input.insert(' ');
                            }
                            self.chat.input.insert_str(&text);
                            self.typed();
                            self.notice = None;
                        }
                        Ok(_) => self.notice(Signal::Idle, "No speech detected. Try again."),
                        Err(failure) => self.notice(Signal::Attention, &failure.message),
                    }
                }
                return Vec::new();
            }
            ChatMsg::Listed(Ok(list)) => {
                self.chat.relisting = false;
                if std::mem::take(&mut self.chat.relist_again) {
                    self.chat.relisting = true;
                    self.later.push(Effect::Chat(ChatCommand::List));
                }
                // Decisions read before this list are older than its count.
                if self.view != View::Decisions {
                    self.chat.decisions = None;
                }
                // The new account's HTTP response may beat its daemon status
                // onto the UI queue. Never relabel an old transcript with it.
                let mut effects = if self.account_changed(&list.account.id) {
                    self.reset_chat_scope()
                } else {
                    Vec::new()
                };
                let was_ready = self.chat.ready();
                self.chat.access = Access::Ready;
                if list.cached_at.is_none()
                    && let Some(number) = self.chat.open
                    && self.chat.cached_at().is_some()
                    && !list.chats.iter().any(|chat| chat.number == number)
                {
                    self.chat.transcript = None;
                    self.chat.streamed.clear();
                    self.chat.error = Some(
                        "This chat is no longer in the list. Open it again to check access.".into(),
                    );
                }
                self.chat.set_list(list);
                // Allowed again (or for the first time): the server may have
                // refused to keep the list current until now.
                let follow_list = (!was_ready && !self.chat.list_live)
                    .then_some(Effect::Chat(ChatCommand::FollowList(true)));
                // Chats are back (allowed again, say): follow the open one
                // again, unless that's already underway. A list that works
                // after a refusal leaves it be: the refusal was about the
                // chat, and following again would only be refused again.
                effects.extend(follow_list);
                if let Some(open) = self.chat.open
                    && !was_ready
                    && self.chat.following != Following::Starting
                {
                    self.chat.following = Following::Starting;
                    effects.push(Effect::Chat(ChatCommand::Follow(Some(open))));
                    effects.extend(self.refresh_chat(open));
                }
                return effects;
            }
            ChatMsg::Listed(Err(failure)) => {
                self.chat.relisting = false;
                self.chat_failure(failure);
                // Asked already, maybe from another terminal: check back
                // until the owner answers, as if asked from here.
                if matches!(
                    self.chat.access,
                    Access::NeedsApproval {
                        requested: true,
                        ..
                    }
                ) {
                    return vec![Effect::Chat(ChatCommand::WaitForAccess)];
                }
            }
            ChatMsg::Shown { chat, result } => {
                if self.chat.open != Some(chat) {
                    return Vec::new();
                }
                self.chat.loading = false;
                match result {
                    Ok(transcript) => self.take_transcript(transcript),
                    Err(failure) if failure.code == "not_found" => {
                        self.chat.remove_chat(chat);
                        self.chat.transcript = None;
                        self.chat.streamed.clear();
                        self.chat.error =
                            Some("This chat is gone, or you can't see it anymore.".into());
                    }
                    Err(failure)
                        if failure.code == "unreachable" && self.chat.cached_at().is_some() =>
                    {
                        self.chat.error = Some("This chat hasn't been saved on this computer. Open it when you're online.".into());
                    }
                    Err(failure) if is_access_failure(&failure) => self.chat_failure(failure),
                    Err(failure) => self.chat.error = Some(failure.message),
                }
                if self.chat.stale {
                    self.chat.stale = false;
                    return self.refresh_chat(chat);
                }
            }
            ChatMsg::Sent { chat, result } => {
                self.chat.sending = false;
                match result {
                    Ok(summary) => {
                        let number = summary.number;
                        self.chat.upsert_chat(summary);
                        let mut effects = self.list_again();
                        if chat.is_none() && self.chat.open.is_none() {
                            // The first question made the chat: follow it,
                            // and the model picked for it goes with it.
                            if let Some(choice) =
                                self.chat.model.as_mut().filter(|c| c.chat.is_none())
                            {
                                choice.chat = Some(number);
                            }
                            self.chat.project = None;
                            self.chat.open = Some(number);
                            self.chat.following = Following::Starting;
                            self.chat.loading = true;
                            self.select_chat(number);
                            effects.push(Effect::Chat(ChatCommand::Follow(Some(number))));
                            effects.push(Effect::Chat(ChatCommand::Open(number)));
                        } else {
                            effects.extend(self.refresh_chat(number));
                        }
                        return effects;
                    }
                    Err(failure) => {
                        // Give the question back, to try again.
                        if let Some(question) = self.chat.pending_question.take()
                            && self.chat.input.is_empty()
                        {
                            self.chat.input.set(question);
                        }
                        // A model that can't be used: back to the chat's own.
                        if failure.code == "model_unavailable" {
                            self.chat.model = None;
                        }
                        if is_access_failure(&failure) {
                            self.chat_failure(failure);
                        } else {
                            self.notice(Signal::Negative, &failure.message);
                        }
                    }
                }
            }
            ChatMsg::Queued { chat, text, result } => {
                let at = self.chat.pending_queued.iter().position(|p| p.text == text);
                match result {
                    Ok(summary) => {
                        let number = summary.number;
                        self.chat.upsert_chat(summary);
                        return self.refresh_chat(number);
                    }
                    Err(failure) => {
                        // Give the message and its files back, to try again.
                        if let Some(pending) = at.map(|at| self.chat.pending_queued.remove(at))
                            && self.chat.open == Some(chat)
                        {
                            if self.chat.input.is_empty() {
                                self.chat.input.set(pending.text);
                            }
                            if self.chat.attachments.is_empty() {
                                self.chat.attachments = pending.attachments;
                            }
                        }
                        if is_access_failure(&failure) {
                            self.chat_failure(failure);
                        } else {
                            self.notice(Signal::Negative, &failure.message);
                        }
                        // An answer that ended meanwhile: catch up.
                        return self.refresh_chat(chat);
                    }
                }
            }
            ChatMsg::Unqueued {
                chat,
                queued,
                result,
            } => {
                if self.chat.unqueueing == Some(queued.id) {
                    self.chat.unqueueing = None;
                }
                match result {
                    Ok(()) => {
                        if let Some(transcript) = self
                            .chat
                            .transcript
                            .as_mut()
                            .filter(|t| t.chat.number == chat)
                        {
                            transcript.queued.retain(|q| q.id != queued.id);
                        }
                        if self.chat.open == Some(chat) && self.chat.input.is_empty() {
                            self.chat.input.set(queued.content);
                            self.typed();
                            self.notice(
                                Signal::Idle,
                                "Took it back. It's in the composer to edit.",
                            );
                        } else {
                            self.notice(Signal::Idle, "Took back your queued message.");
                        }
                    }
                    Err(failure) if failure.code == "not_found" => {
                        self.notice(Signal::Idle, "The answer already took that message.");
                    }
                    Err(failure) if is_access_failure(&failure) => self.chat_failure(failure),
                    Err(failure) => self.notice(Signal::Negative, &failure.message),
                }
                return self.refresh_chat(chat);
            }
            ChatMsg::Cancelled(Ok(())) => {}
            ChatMsg::Cancelled(Err(failure)) => {
                self.chat.stopping = false;
                self.notice(Signal::Negative, &failure.message);
            }
            ChatMsg::Access(Ok(request)) if request.granted => {
                self.chat.access = Access::Loading;
                return vec![Effect::Chat(ChatCommand::List)];
            }
            ChatMsg::Access(Ok(request)) => {
                self.notice(
                    Signal::Idle,
                    "Asked. Allow it in Chat with Work: Settings, Computers.",
                );
                let url = request.approve_url.clone();
                self.chat.access = Access::NeedsApproval {
                    requested: true,
                    url: url.clone(),
                };
                if let Some(url) = url.filter(|url| self.on_server(url)) {
                    return vec![Effect::Chat(ChatCommand::OpenUrl(url))];
                }
            }
            ChatMsg::Access(Err(failure)) => self.chat_failure(failure),
            ChatMsg::Live { chat, live } => {
                if self.chat.open != Some(chat) {
                    return Vec::new();
                }
                match live {
                    Live::Chunk {
                        message_id,
                        seq,
                        text,
                    } => {
                        self.chat.following = Following::Live;
                        self.chat.progress = None;
                        self.chat.streamed.push(message_id, seq, text);
                    }
                    Live::Progress(text) => self.chat.progress = Some(text),
                    Live::Changed | Live::Watching => {
                        self.chat.following = Following::Live;
                        return self.refresh_chat(chat);
                    }
                    Live::Offline => self.chat.following = Following::Offline,
                    // Maybe chats were taken back: the list says.
                    Live::Refused => {
                        self.chat.following = Following::Refused;
                        if self.chat.ready() {
                            return vec![Effect::Chat(ChatCommand::List)];
                        }
                    }
                    // Not a refusal, just a connection that can't follow:
                    // nothing the list would explain.
                    Live::Unsupported => self.chat.following = Following::Unsupported,
                }
            }
            ChatMsg::ListLive(live) => return self.list_live(live),
            // A daemon from before live lists, say: the list is read after
            // each change instead, as before.
            ChatMsg::ListFollowFailed(_) => self.chat.list_live = false,
            ChatMsg::FollowFailed { chat, failure } => {
                if self.chat.open == Some(chat) {
                    self.chat.following = Following::Refused;
                    if is_access_failure(&failure) {
                        self.chat_failure(failure);
                    }
                }
            }
            ChatMsg::Models(Ok(models)) => {
                self.chat.models = ModelList::Ready(models);
                if let Some(args) = self.chat.pending_web.take() {
                    return self.run_command(Cmd::Web, &args);
                }
                if let Some(picker) = self.chat.picker.as_mut() {
                    picker.selected = 0;
                }
            }
            ChatMsg::Models(Err(failure)) => {
                self.chat.pending_web = None;
                let why = match failure.code.as_str() {
                    "unsupported" => Some(failure.message.clone()),
                    "daemon_outdated" => Some(
                        "The daemon running now is older than this cww and can't list models. \
                         Restart it with this version of cww."
                            .to_string(),
                    ),
                    _ => None,
                };
                if self.chat.picker.as_ref().map(|p| p.kind) == Some(PickerKind::Models) {
                    self.chat.picker = None;
                }
                match why {
                    // Chats go on with their models; only the choice is missing.
                    Some(why) => {
                        self.notice(Signal::Idle, &why);
                        self.chat.models = ModelList::Unavailable(why);
                    }
                    None => {
                        self.chat.models = ModelList::Unknown;
                        self.notice(Signal::Negative, &failure.message);
                    }
                }
            }
            ChatMsg::Decided { chat, result } => {
                self.chat.deciding = false;
                let decided = self.chat.decision_for;
                match result {
                    Ok(summary) => {
                        self.chat.form = Form::default();
                        self.chat.decision = 0;
                        self.settle(decided);
                        self.update_summary(summary);
                        let mut effects = self.refresh_chat(chat);
                        effects.extend(self.decisions_again());
                        return effects;
                    }
                    // Decided already (a second press, or someone else first):
                    // settled, not an error. The read shows how.
                    Err(failure)
                        if failure.code == "already_decided" || failure.code == "not_found" =>
                    {
                        self.settle(decided);
                        let mut effects = self.refresh_chat(chat);
                        effects.extend(self.decisions_again());
                        return effects;
                    }
                    Err(failure) => self.notice(Signal::Negative, &failure.message),
                }
            }
            ChatMsg::Decisions(result) => {
                self.chat.decisions_loading = false;
                if std::mem::take(&mut self.chat.decisions_again) {
                    return self.read_decisions();
                }
                match result {
                    Ok(decisions) => {
                        self.chat.decision_row = self
                            .chat
                            .decision_row
                            .min(decisions.decisions.len().saturating_sub(1));
                        self.chat.decisions = Some(decisions);
                        self.chat.decisions_error = None;
                    }
                    Err(failure) => self.chat.decisions_error = Some(failure.message),
                }
            }
            ChatMsg::Bot { id, filter, result } => {
                // Only the read of the filter shown, if the person moved on.
                if let Some(page) = self
                    .chat
                    .bot_page
                    .as_mut()
                    .filter(|p| p.id == id && p.filter == filter)
                {
                    page.loading = false;
                    match result {
                        Ok(data) => {
                            // The same run stays chosen when a newer one
                            // arrives above it.
                            let chosen = page
                                .runs()
                                .get(page.selected)
                                .and_then(|run| run["number"].as_u64());
                            page.data = Some(data);
                            page.error = None;
                            let runs = page.runs();
                            page.selected = chosen
                                .and_then(|n| {
                                    runs.iter().position(|r| r["number"].as_u64() == Some(n))
                                })
                                .unwrap_or(page.selected)
                                .min(runs.len().saturating_sub(1));
                        }
                        Err(failure) => page.error = Some(failure.message),
                    }
                    // Shown, then read once more for what changed meanwhile.
                    if std::mem::take(&mut page.again) {
                        return self.bot_again();
                    }
                }
            }
            ChatMsg::ProjectChats { project, result } => match result {
                Ok((chats, cursor)) => {
                    match cursor {
                        Some(cursor) => self.chat.tree.cursors.insert(project, cursor),
                        None => self.chat.tree.cursors.remove(&project),
                    };
                    for chat in chats {
                        if self.chat.chat(chat.number).is_none() {
                            self.chat.upsert_chat(chat);
                        }
                    }
                }
                Err(failure) => self.notice(Signal::Negative, &failure.message),
            },
            ChatMsg::Recipes(result) => {
                if let Some(new_bot) = self.chat.new_bot.as_mut() {
                    new_bot.recipes = Some(result.map_err(|f| f.message));
                }
            }
            ChatMsg::Recipe { key, result } => {
                if let Some(form) = self
                    .chat
                    .new_bot
                    .as_mut()
                    .and_then(|n| n.form.as_mut())
                    .filter(|f| f.key == key)
                {
                    match result {
                        Ok(data) => form.take(data),
                        Err(failure) => {
                            form.loading = false;
                            form.error = Some(failure.message);
                        }
                    }
                }
            }
            ChatMsg::BotBuilderStarted(result) => match result {
                Ok(chat) => {
                    self.chat.new_bot = None;
                    let number = chat.number;
                    self.chat.upsert_chat(chat);
                    self.chat.select(SideItem::Chat(number));
                    return self.open_chat(number);
                }
                Err(failure) => {
                    if let Some(new_bot) = self.chat.new_bot.as_mut() {
                        new_bot.sending = false;
                        new_bot.error = Some(failure.message);
                    }
                }
            },
            ChatMsg::Trial { origin, result } => {
                let running = result
                    .as_ref()
                    .is_ok_and(|v| v["trial"]["state"] == "running");
                let (lines, error) = match &result {
                    Ok(answer) => (super::newbot::trial_lines(answer), None),
                    Err(failure) => (Vec::new(), Some(failure.message.clone())),
                };
                // Only where it was started, if that's still on screen.
                match origin {
                    super::newbot::Origin::Chat(number) if self.chat.open == Some(number) => {
                        self.chat.draft_busy = running.then_some("Trying it…");
                        self.chat.draft_result = match error {
                            Some(error) => vec![error],
                            None => lines,
                        };
                    }
                    super::newbot::Origin::Form(id) => {
                        if let Some(form) = self
                            .chat
                            .new_bot
                            .as_mut()
                            .and_then(|n| n.form.as_mut())
                            .filter(|f| f.id == id)
                        {
                            form.busy = running.then_some("Trying it…");
                            form.error = error;
                            form.result = lines;
                        }
                    }
                    super::newbot::Origin::Chat(_) => {}
                }
            }
            ChatMsg::BotMade { origin, result } => {
                use super::newbot::Origin;
                let mut effects = vec![Effect::Chat(ChatCommand::List)];
                let form_shown = |app: &Self, id: u64| {
                    app.view == View::NewBot
                        && app
                            .chat
                            .new_bot
                            .as_ref()
                            .and_then(|n| n.form.as_ref())
                            .is_some_and(|f| f.id == id)
                };
                match (origin, result) {
                    (Origin::Chat(number), result) => {
                        if self.chat.open == Some(number) {
                            self.chat.draft_busy = None;
                            self.chat.draft_result = match result {
                                Ok(answer) => super::newbot::made_lines(&answer),
                                Err(failure) => vec![failure.message],
                            };
                        }
                        effects.extend(self.refresh_chat(number));
                    }
                    (Origin::Form(id), Ok(answer)) => {
                        let lines = super::newbot::made_lines(&answer);
                        // Made either way; only a form still shown moves on.
                        if form_shown(self, id) {
                            self.chat.new_bot = None;
                            if let Some(bot) = answer["bot"]["id"].as_u64() {
                                effects.extend(self.open_bot(bot));
                            }
                        }
                        self.notice(Signal::Positive, &lines.join(" "));
                    }
                    (Origin::Form(id), Err(failure)) => {
                        if let Some(form) = self
                            .chat
                            .new_bot
                            .as_mut()
                            .and_then(|n| n.form.as_mut())
                            .filter(|f| f.id == id)
                        {
                            form.busy = None;
                            form.error = Some(failure.message);
                        }
                    }
                }
                return effects;
            }
            ChatMsg::Connected(result) => match result {
                Ok(()) => self.notice(
                    Signal::Idle,
                    "Finish connecting in the browser, then come back here.",
                ),
                Err(failure) => self.notice(Signal::Negative, &failure.message),
            },
            ChatMsg::Downloaded(result) => match result {
                Ok(()) => self.notice(Signal::Positive, "File saved."),
                Err(e) => self.notice(Signal::Negative, &e.message),
            },
            ChatMsg::Uploaded { path, result } => {
                let at = self
                    .chat
                    .attachments
                    .iter()
                    .position(|a| a.path == path && a.uploaded.is_none());
                match (at, result) {
                    (Some(at), Ok(uploaded)) => {
                        let attached = &mut self.chat.attachments[at];
                        attached.name = uploaded.filename.clone();
                        attached.uploaded = Some((uploaded.signed_id, uploaded.byte_size));
                    }
                    (Some(at), Err(failure)) => {
                        self.chat.attachments.remove(at);
                        self.notice(Signal::Negative, &failure.message);
                    }
                    // Detached while it uploaded.
                    (None, _) => {}
                }
            }
            ChatMsg::Acted {
                chat,
                action,
                result,
            } => return self.acted(chat, action, result),
        }
        Vec::new()
    }

    /// Read the list again after a change made here, unless the server
    /// keeps it current anyway.
    /// The list read again for its sidebar, once for a burst of changes,
    /// and Decisions with it while they show.
    fn sidebar_again(&mut self) -> Vec<Effect> {
        let mut effects = Vec::new();
        if std::mem::replace(&mut self.chat.relisting, true) {
            self.chat.relist_again = true;
        } else {
            effects.push(Effect::Chat(ChatCommand::List));
        }
        effects.extend(self.decisions_again());
        effects.extend(self.bot_again());
        effects
    }

    /// Changes may have been missed (a reconnect, waking up): the list read
    /// whatever reads are out, and the page shown with it.
    fn catch_up(&mut self) -> Vec<Effect> {
        let mut effects = self.relist();
        effects.extend(self.decisions_again());
        effects.extend(self.bot_again());
        effects
    }

    /// The bot shown read again, keeping its filter and selection: a run
    /// started, ended or asks something. One read at a time.
    fn bot_again(&mut self) -> Vec<Effect> {
        let View::Bot(id) = self.view else {
            return Vec::new();
        };
        let Some(page) = self.chat.bot_page.as_mut().filter(|p| p.id == id) else {
            return Vec::new();
        };
        if std::mem::replace(&mut page.loading, true) {
            page.again = true;
            Vec::new()
        } else {
            vec![Effect::Chat(ChatCommand::Bot {
                id,
                filter: page.filter.clone(),
            })]
        }
    }

    /// `r` and `/refresh`: the view shown, read again from the server, for
    /// when live updates didn't reach it.
    pub fn refresh_view(&mut self) -> Vec<Effect> {
        if !self.chat.ready() {
            return Vec::new();
        }
        let mut effects = self.relist();
        match self.view {
            View::Decisions => effects.extend(self.read_decisions()),
            View::Bot(_) => effects.extend(self.bot_again()),
            View::NewBot => {
                if let Some(new_bot) = self.chat.new_bot.as_mut() {
                    match new_bot.form.as_mut() {
                        Some(form) => {
                            form.loading = true;
                            effects.push(Effect::Chat(ChatCommand::Recipe {
                                key: form.key.clone(),
                                tools: form.tools(),
                            }));
                        }
                        None => effects.push(Effect::Chat(ChatCommand::Recipes)),
                    }
                }
            }
            View::Chat | View::Settings(_) => {
                if let Some(open) = self.chat.open {
                    effects.extend(self.refresh_chat(open));
                }
            }
        }
        effects
    }

    /// `/org`: the organizations this computer is signed in to, or the one
    /// named (or numbered, as the picker lists them) switched to at once.
    fn org(&mut self, args: &str) -> Vec<Effect> {
        use super::theme::Signal;
        // The one open now, by the name its chats came with.
        let current = self.current_org_name();
        let open = self.chat.current_org.clone();
        if let Some(choice) = self.chat.orgs.iter_mut().find(|o| o.id == open) {
            choice.name = current;
        }
        if self.chat.orgs.len() < 2 {
            let name = self.current_org_name();
            self.notice(Signal::Idle, &format!("You're only in {name}."));
            return Vec::new();
        }
        let query = args.trim();
        if query.is_empty() {
            self.open_picker(PickerKind::Orgs, "");
            return Vec::new();
        }
        let lower = query.to_lowercase();
        let chosen = match query.parse::<usize>() {
            Ok(n) if (1..=self.chat.orgs.len()).contains(&n) => Some(self.chat.orgs[n - 1].clone()),
            _ => {
                let fits: Vec<&OrgChoice> = self
                    .chat
                    .orgs
                    .iter()
                    .filter(|o| {
                        o.name.to_lowercase().contains(&lower) || o.id.as_deref() == Some(query)
                    })
                    .collect();
                match fits[..] {
                    [one] => Some(one.clone()),
                    _ => None,
                }
            }
        };
        match chosen {
            Some(org) => self.switch_organization(org),
            None => {
                self.open_picker(PickerKind::Orgs, query);
                Vec::new()
            }
        }
    }

    fn switch_organization(&mut self, org: OrgChoice) -> Vec<Effect> {
        use super::theme::Signal;
        if org.id == self.chat.current_org {
            self.notice(Signal::Idle, &format!("You're in {} already.", org.name));
            return Vec::new();
        }
        vec![Effect::SwitchOrganization(org.id)]
    }

    /// The organization the chats are from, by name.
    pub fn current_org_name(&self) -> String {
        let listed = self.chat.list.account.name.trim();
        if !listed.is_empty() {
            return listed.to_string();
        }
        self.chat
            .orgs
            .iter()
            .find(|o| o.id == self.chat.current_org)
            .map(|o| o.name.clone())
            .unwrap_or_else(|| "this organization".into())
    }

    /// `/pin`: the open chat pinned in the sidebar, or unpinned.
    fn pin_open_chat(&mut self) -> Vec<Effect> {
        use super::theme::Signal;
        let Some(chat) = self.chat.open else {
            self.notice(Signal::Idle, "Open a chat to pin it.");
            return Vec::new();
        };
        let pinned = !self.chat.list.pins.chats.contains(&chat);
        vec![Effect::Chat(ChatCommand::Act {
            chat,
            action: ChatAction::Pin(pinned),
        })]
    }

    /// `/open 42` or `/open budget`: that chat or bot here; a name that
    /// fits several opens the picker on them.
    fn open_named(&mut self, args: &str) -> Vec<Effect> {
        let query = args.trim().trim_start_matches('#');
        if let Ok(number) = query.parse::<u64>()
            && self.chat.chat(number).is_some()
        {
            self.select_chat(number);
            return self.open_chat(number);
        }
        self.open_picker(PickerKind::Search, query);
        if self.chat.pick_items().len() == 1 {
            return self.pick(0);
        }
        Vec::new()
    }

    /// Show or hide the sidebar, the chat taking the whole width; kept for
    /// the next run.
    fn show_sidebar(&mut self, show: bool) -> Vec<Effect> {
        self.sidebar_hidden = !show;
        vec![Effect::RememberSidebar(!show)]
    }

    /// The list read again, one read at a time: with one out, once more
    /// after it, so an older answer never lands last.
    fn relist(&mut self) -> Vec<Effect> {
        if std::mem::replace(&mut self.chat.relisting, true) {
            self.chat.relist_again = true;
            Vec::new()
        } else {
            vec![Effect::Chat(ChatCommand::List)]
        }
    }

    /// Decisions read again while they show.
    fn decisions_again(&mut self) -> Vec<Effect> {
        if self.view == View::Decisions {
            self.read_decisions()
        } else {
            Vec::new()
        }
    }

    /// One read of Decisions at a time, so an older one can't land last;
    /// a change meanwhile reads them once more after it.
    fn read_decisions(&mut self) -> Vec<Effect> {
        if std::mem::replace(&mut self.chat.decisions_loading, true) {
            self.chat.decisions_again = true;
            Vec::new()
        } else {
            vec![Effect::Chat(ChatCommand::Decisions)]
        }
    }

    fn list_again(&self) -> Vec<Effect> {
        if self.chat.list_live {
            Vec::new()
        } else {
            vec![Effect::Chat(ChatCommand::List)]
        }
    }

    /// A change to the chat list, as the server keeps it current.
    fn list_live(&mut self, live: ListLive) -> Vec<Effect> {
        use super::theme::Signal;
        match live {
            ListLive::Watching => {
                self.chat.list_live = true;
                // Catch up on what changed before the subscription (a
                // reconnect, or waking from sleep): the list, and the page
                // that shows.
                if !matches!(self.chat.access, Access::Unknown | Access::Loading) {
                    return self.catch_up();
                }
            }
            ListLive::Missed => return self.catch_up(),
            ListLive::Refused | ListLive::Unsupported if self.chat.cached_at().is_some() => {
                let mut effects = self.reset_chat_scope();
                effects.extend(self.load_chats(false));
                return effects;
            }
            ListLive::Refused | ListLive::Unsupported | ListLive::Offline => {
                self.chat.list_live = false;
            }
            // Changes only apply to a list that was read.
            _ if !self.chat.ready() => {}
            ListLive::Chat(chat) => {
                let reread = self.chat.open == Some(chat.number)
                    && self
                        .chat
                        .open_summary()
                        .is_some_and(|open| open.state != chat.state);
                // A turn that starts or stops changes what waits: the
                // sidebar's counts and Decisions are read again.
                let turned = self
                    .chat
                    .chat(chat.number)
                    .is_none_or(|known| known.state != chat.state)
                    && self.chat.sidebar().is_some();
                let number = chat.number;
                self.chat.upsert_chat(chat);
                let mut effects = Vec::new();
                if turned {
                    effects.extend(self.sidebar_again());
                }
                // The open chat's follower says what changed, unless it
                // can't follow it.
                if reread && self.chat.following != Following::Live {
                    effects.extend(self.refresh_chat(number));
                }
                return effects;
            }
            ListLive::Removed(number) => {
                self.chat.remove_chat(number);
                if self.chat.open == Some(number) {
                    self.notice(
                        Signal::Attention,
                        "This chat was deleted, or you can't see it anymore.",
                    );
                    return self.new_chat();
                }
            }
            ListLive::Schedules => {}
            ListLive::Sidebar => return self.sidebar_again(),
            ListLive::Projects(projects) => {
                self.chat.set_projects(projects);
                // The tree comes with the list.
                if self.chat.sidebar().is_some() {
                    return vec![Effect::Chat(ChatCommand::List)];
                }
            }
            ListLive::Account(account) => {
                if self.account_changed(&account.account.id)
                    || (!account.offline_copies && self.chat.cached_at().is_some())
                {
                    let mut effects = self.reset_chat_scope();
                    effects.extend(self.load_chats(false));
                    return effects;
                }
                self.chat.list.set_account(account);
            }
        }
        Vec::new()
    }

    /// A chat action finished.
    fn acted(
        &mut self,
        chat: u64,
        action: ChatAction,
        result: Result<Acted, Failure>,
    ) -> Vec<Effect> {
        use super::theme::Signal;
        let acted = match result {
            Ok(acted) => acted,
            Err(failure) => {
                self.notice(Signal::Negative, &failure.message);
                return Vec::new();
            }
        };
        match (action, acted) {
            (ChatAction::Branch, Acted::Chat(branch)) => {
                let number = branch.number;
                self.chat.upsert_chat(branch);
                self.notice(Signal::Positive, "Branched into a new chat.");
                self.select_chat(number);
                let mut effects = self.open_chat(number);
                effects.extend(self.list_again());
                effects
            }
            (ChatAction::Delete, _) => {
                let title = self
                    .chat
                    .list
                    .chats
                    .iter()
                    .find(|c| c.number == chat)
                    .map(|c| c.title.clone())
                    .unwrap_or_else(|| format!("#{chat}"));
                self.chat.remove_chat(chat);
                self.notice(Signal::Positive, &format!("Deleted {title}."));
                if self.chat.open == Some(chat) {
                    return self.new_chat();
                }
                Vec::new()
            }
            (action, Acted::Pins(pins)) => {
                let pinned = action == ChatAction::Pin(true);
                self.chat.keep_selection(|pane| pane.list.pins = pins);
                self.notice(
                    Signal::Positive,
                    if pinned { "Pinned." } else { "Unpinned." },
                );
                Vec::new()
            }
            (_, Acted::Shared(shared)) => {
                let url = shared.url.clone();
                self.update_summary(shared.chat);
                self.notice(
                    Signal::Positive,
                    &format!("Anyone with the link can read this chat for 30 days. Copied: {url}"),
                );
                vec![Effect::Copy(url)]
            }
            (action, Acted::Chat(summary)) => {
                let text = match action {
                    ChatAction::Retry => "",
                    ChatAction::Rename(_) => "Renamed.",
                    ChatAction::Unshare => "The link stopped working.",
                    _ => "",
                };
                if !text.is_empty() {
                    self.notice(Signal::Positive, text);
                } else if action == ChatAction::Retry {
                    self.notice = None;
                }
                self.update_summary(summary);
                self.refresh_chat(chat)
            }
            (_, Acted::Deleted) => Vec::new(),
        }
    }

    /// A chat as the server last answered with it, in the list and the
    /// open transcript.
    /// A decided change or answered question leaves its card at once, in
    /// place; the read that follows fills in what came of it.
    fn settle(&mut self, decided: Option<u64>) {
        let Some(id) = decided else { return };
        if let Some(transcript) = self.chat.transcript.as_mut() {
            transcript.approvals.retain(|a| a.id != id);
            transcript.questions.retain(|q| q.id != id);
        }
        self.chat.decision_for = None;
    }

    fn update_summary(&mut self, summary: ChatSummary) {
        if let Some(listed) = self
            .chat
            .list
            .chats
            .iter_mut()
            .find(|c| c.number == summary.number)
        {
            *listed = summary.clone();
        }
        if let Some(transcript) = self
            .chat
            .transcript
            .as_mut()
            .filter(|t| t.chat.number == summary.number)
        {
            transcript.chat = summary;
        }
    }

    /// A chat read back: it replaces what streamed in, once it has it.
    fn take_transcript(&mut self, transcript: Transcript) {
        let chat = &mut self.chat;
        for entry in &transcript.entries {
            if let Entry::Assistant { id, content, .. } = entry
                && !content.trim().is_empty()
            {
                chat.streamed.settle(*id);
            }
        }
        if !transcript.chat.processing() {
            chat.streamed.finish();
            chat.progress = None;
            chat.stopping = false;
        }
        let asked = transcript.entries.iter().rev().find_map(|e| match e {
            Entry::User { content, .. } => Some(content.trim()),
            _ => None,
        });
        if chat.pending_question.as_deref().map(str::trim) == asked {
            chat.pending_question = None;
        }
        // Queued messages, once the queue or the conversation has them.
        chat.pending_queued.retain(|pending| {
            let text = pending.text.trim();
            !transcript.queued.iter().any(|q| q.content.trim() == text)
                && !transcript
                    .entries
                    .iter()
                    .any(|e| matches!(e, Entry::User { content, .. } if content.trim() == text))
        });
        if let Some(listed) = chat
            .list
            .chats
            .iter_mut()
            .find(|c| c.number == transcript.chat.number)
        {
            *listed = transcript.chat.clone();
        }
        chat.error = None;
        let waiting = transcript
            .next_decision()
            .map(|a| a.id)
            .or_else(|| transcript.next_question().map(|q| q.id));
        if chat.decision_for != waiting {
            chat.decision_for = waiting;
            chat.decision = 0;
            chat.reason = false;
            chat.form = Form {
                question: transcript.next_question().map(|q| q.id),
                values: transcript
                    .next_question()
                    .map(|q| q.fields.iter().map(default_value).collect())
                    .unwrap_or_default(),
                ..Form::default()
            };
        }
        chat.transcript = Some(transcript);
    }

    fn chat_failure(&mut self, failure: Failure) {
        if is_access_failure(&failure) {
            self.chat.list = ChatList::default();
            self.chat.transcript = None;
            self.chat.streamed.clear();
        }
        self.chat.access = match failure.code.as_str() {
            "chat_access_required" => Access::NeedsApproval {
                requested: failure.requested,
                url: failure.approve_url,
            },
            "daemon_stopped" | "not_paired" => Access::Unknown,
            _ => Access::Unavailable(failure),
        };
        self.chat.search = None;
        self.focus = Focus::Chats;
    }
}

/// A field's default, as the form shows it.
fn default_value(field: &super::chat::Field) -> String {
    match &field.default {
        Some(serde_json::Value::String(s)) => s.clone(),
        Some(serde_json::Value::Bool(b)) => if *b { "yes" } else { "no" }.into(),
        Some(serde_json::Value::Number(n)) => n.to_string(),
        Some(serde_json::Value::Array(items)) => items
            .iter()
            .filter_map(|i| i.as_str())
            .collect::<Vec<_>>()
            .join(", "),
        _ => String::new(),
    }
}

/// `chatwithwork.com`, from `https://chatwithwork.com/`.
fn host(url: &str) -> String {
    url.split_once("://")
        .map_or(url, |(_, rest)| rest)
        .trim_end_matches('/')
        .to_string()
}

/// Failures that are about using chats here at all, rather than one call.
fn is_access_failure(failure: &Failure) -> bool {
    matches!(
        failure.code.as_str(),
        "chat_access_required"
            | "daemon_stopped"
            | "not_paired"
            | "revoked"
            | "unsupported"
            | "forbidden"
            | "insufficient_scope"
            | "invalid_token"
    )
}

fn delete_word(input: &mut String) {
    let trimmed = input.trim_end_matches([' ', '/', '\\']);
    let cut = trimmed.rfind([' ', '/', '\\']).map_or(0, |i| i + 1);
    input.truncate(cut);
}

fn capitalize(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

pub fn parse_ts(ts: &str) -> Option<OffsetDateTime> {
    OffsetDateTime::parse(ts, &Rfc3339).ok()
}

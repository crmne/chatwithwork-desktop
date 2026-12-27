//! `cww daemon run`: the reader, the control socket and the tunnel.

mod organizations;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use tokio::sync::{Mutex, Notify, broadcast};
use tokio_util::sync::CancellationToken;

use crate::audit::{AuditEntry, AuditLog};
use crate::auth::load_credentials;
use crate::auth::organizations::SavedOrganization;
use crate::chat_cache::ChatCache;

use crate::chats::{ChatClient, ChatHub, MAX_UPLOAD_BYTES, Question, Upload, chat_number};
use crate::config::Config;
use crate::control::{
    self, ControlEvent, ControlHandler, ControlRequest, PROTOCOL_VERSION, Refusal,
};
use crate::limits::Limiter;
use crate::paths::Paths;
use crate::policy::DEFAULT_DENY;
use crate::reader::Reader;
use crate::roots::{NewRoot, add_root, remove_root, set_writable};
use crate::status::{Changes, Connection, SharedStatus};
use crate::tools::LocalFiles;
use crate::tunnel::{Tunnel, TunnelExit, TunnelSettings};
use crate::writer::Writer;

#[derive(Clone)]
struct OrganizationContext {
    primary: Paths,
    profile: SavedOrganization,
    proxy: Option<String>,
}

/// What a reach question named, which its answer must still match
/// (`roots_reach_answer`).
struct Asked {
    device: Option<String>,
    path: Option<String>,
    server: Option<String>,
    place: Option<crate::reach::Where>,
}

struct Daemon {
    organization: Option<OrganizationContext>,
    /// Where `run` starts commands.
    runner: crate::commands::Runner,
    /// "Allow once" answers waiting for their command (`reach.rs`).
    once: crate::reach::OnceGrants,
    paths: Paths,
    config: Mutex<Config>,
    reader: Arc<Reader>,
    writer: Arc<Writer>,
    limiter: Arc<Limiter>,
    audit: Arc<AuditLog>,
    paused: Arc<AtomicBool>,
    status: SharedStatus,
    /// Cancelled to restart the tunnel with new credentials.
    tunnel_token: Mutex<CancellationToken>,
    /// Wakes the supervisor after a reload.
    reloaded: Notify,
    /// Held while a request edits config.toml, so concurrent edits don't
    /// save over each other.
    config_edits: Mutex<()>,
    /// The order the control requests editing shared folders were asked
    /// in, which their edits keep (`crate::roots::ChangeOrder`).
    change_order: Arc<crate::roots::ChangeOrder>,
    /// Held through a reload, from reading config.toml to applying it, so a
    /// reload that read an older config can't apply it over a newer one.
    reloads: Mutex<()>,
    /// Events for control-channel subscribers.
    events: broadcast::Sender<ControlEvent>,
    /// Bumped whenever something in `status` changes.
    changes: Changes,
    /// The browser extension, when one is attached (docs/browser.md).
    browser: Arc<crate::browsing::bridge::Bridge>,
    /// Cancelled by a `shutdown` request.
    shutdown: CancellationToken,
    /// The chats terminal UIs follow over the tunnel.
    chats: Arc<ChatHub>,
    /// The chat API as this device, while it's paired.
    chat_client: Mutex<Option<Arc<ChatClient>>>,
    /// The tunnel's tokens for `copy_from_chat`, while it's up.
    chat_files: crate::chat_files::ChatFiles,
    notifications: Arc<crate::notification_delivery::Client>,
    /// Bots' requests for unattended commands, waiting for the person here.
    asks: Arc<crate::unattended_asks::Asks>,
    /// Always allow pressed on a bot's command card (`allow_unattended`).
    unattended_grants: tokio::sync::mpsc::UnboundedSender<crate::tools::UnattendedGrant>,
    /// Subscribers that answer those requests in a dialog of their own (the
    /// desktop app). While there are none, a system notification tells
    /// the person instead.
    answering: std::sync::atomic::AtomicUsize,
}

/// The longest question the terminal may send, as the server allows.
const MAX_QUESTION_CHARS: usize = 20_000;

/// The longest reason for denying a change, as the server keeps it.
const MAX_REASON_CHARS: usize = 500;

/// The most files one question carries.
const MAX_ATTACHMENTS: usize = 10;

const MAX_TITLE_CHARS: usize = 200;

/// An ID or type passed through to the server: printable ASCII without
/// spaces, at most `max` bytes.
fn plain_token<'a>(value: &'a str, max: usize, what: &str) -> Result<&'a str, Refusal> {
    if !value.is_empty() && value.len() <= max && value.bytes().all(|b| b.is_ascii_graphic()) {
        Ok(value)
    } else {
        Err(Refusal::new(
            "bad_request",
            format!("bad request: that {what} isn't valid"),
        ))
    }
}

/// A file's name as the server sees it: its last component, without
/// control characters or quotes, at most 255 characters.
fn upload_filename(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let clean: String = base
        .chars()
        .filter(|c| !c.is_control() && *c != '"')
        .take(255)
        .collect();
    let clean = clean.trim();
    if clean.is_empty() || clean == "." || clean == ".." {
        "file".into()
    } else {
        clean.to_string()
    }
}

/// Set when a newly shared folder is outside the sandbox: the worker exits
/// with `sandbox::RESTART_CODE` and its supervisor starts it again.
static RESTART_FOR_SANDBOX: AtomicBool = AtomicBool::new(false);

/// How often a shared folder whose folder was missing is looked for again.
const ROOT_RECHECK: Duration = Duration::from_secs(15);

/// A package upgrade can replace the executable while its supervisor remains
/// alive. Its command broker still parses settings using the old schema.
const SUPERVISOR_VERSION: &str = "CWW_SUPERVISOR_VERSION";

fn check_supervisor_version(version: Option<&str>) -> Result<()> {
    if version != Some(env!("CARGO_PKG_VERSION")) {
        bail!(
            "the background agent was upgraded; restart the full background agent before starting its worker"
        );
    }
    Ok(())
}

/// How `cww daemon run` (or `cww-agent` on Windows) was started.
pub struct Foreground {
    pub log_file: Option<std::path::PathBuf>,
    /// Confine the daemon, unless the config turns the sandbox off.
    pub sandbox: bool,
    /// This process is the confined worker of a supervisor.
    pub worker: bool,
}

/// `cww daemon run`: set up logging, then run the daemon until a signal or
/// a `shutdown` request. With the sandbox on (Linux, macOS), this process
/// supervises a confined worker instead of running the daemon itself.
pub fn run_foreground(paths: Paths, options: &Foreground) -> Result<()> {
    crate::logging::init(options.log_file.as_deref())?;
    crate::crash_reports::install(crate::crash_reports::Component::Daemon, &paths);
    if options.worker {
        // Fail before loading possibly newer settings, taking private pipes,
        // or binding control. An older supervisor exits on this failure; its
        // existing service manager restarts the complete installed version.
        check_supervisor_version(std::env::var(SUPERVISOR_VERSION).ok().as_deref())?;
    }
    let config = Config::load(&paths)?;
    crate::browsing::engine::initialize(&config, &paths);
    let sandboxed = options.sandbox
        && config.sandbox.enabled
        && cfg!(any(target_os = "linux", target_os = "macos"));
    if sandboxed && !options.worker {
        return supervise_worker(&paths, options);
    }
    #[cfg(unix)]
    let notification_pipes = options
        .worker
        .then(crate::notification_delivery::Inherited::take)
        .transpose()?;
    // The supervisor's channel for commands, taken before confinement.
    #[cfg(unix)]
    let run_channel = options
        .worker
        .then(crate::commands::channel::inherited)
        .flatten();
    let notification_helper = (!options.worker)
        .then(crate::notifications::helper::installed_helper)
        .flatten();
    // Trash records use local times; `time` only finds the offset while
    // the process has one thread.
    crate::trash::remember_local_offset();
    if sandboxed {
        confine(&config, &paths);
    } else {
        crate::sandbox::disabled(if options.sandbox && config.sandbox.enabled {
            "no sandbox on this platform yet"
        } else {
            "turned off"
        });
    }
    let runtime = tokio::runtime::Runtime::new()?;
    runtime.block_on(async {
        let shutdown = CancellationToken::new();
        #[cfg(unix)]
        let notifications = match notification_pipes {
            Some(pipes) => pipes.connect(shutdown.child_token())?,
            None => {
                crate::notification_delivery::spawn(notification_helper, shutdown.child_token())
            }
        };
        #[cfg(not(unix))]
        let notifications =
            crate::notification_delivery::spawn(notification_helper, shutdown.child_token());
        let profiles = (!options.worker).then(|| {
            organizations::spawn(
                paths.clone(),
                crate::notifications::helper::installed_helper(),
                shutdown.child_token(),
            )
        });
        #[cfg(unix)]
        let runner = match run_channel {
            Some(fd) => crate::commands::channel::Client::new(fd)
                .map(crate::commands::Runner::Supervisor)
                .unwrap_or_else(|e| {
                    crate::commands::Runner::Off(format!("no channel to run commands: {e}"))
                }),
            None if options.worker => {
                crate::commands::Runner::Off("this daemon's supervisor doesn't run commands".into())
            }
            None => crate::commands::Runner::local(&paths),
        };
        #[cfg(not(unix))]
        let runner = crate::commands::Runner::local(&paths);
        let result =
            run_with_notifications(paths, shutdown.clone(), true, notifications, None, runner)
                .await;
        shutdown.cancel();
        if let Some(task) = profiles {
            let _ = task.await;
        }
        result
    })?;
    drop(runtime);
    if RESTART_FOR_SANDBOX.load(Ordering::SeqCst) {
        std::process::exit(crate::sandbox::RESTART_CODE);
    }
    Ok(())
}

/// Confine this process as the daemon would, for `cww debug`. `keychain`
/// overrides whether the plan allows the OS keychain.
pub fn confine_for_check(paths: &Paths, keychain: Option<bool>) -> Result<crate::sandbox::Status> {
    let mut config = Config::load(paths)?;
    if let Some(keychain) = keychain {
        config.secret_store = Some(if keychain { "keyring" } else { "file" }.into());
    }
    confine(&config, paths);
    Ok(crate::sandbox::status())
}

/// Make one change as the daemon would, for `cww debug change`, after
/// [`confine_for_check`].
pub fn change_for_check(
    paths: &Paths,
    tool: &str,
    arguments: Value,
) -> Result<Result<crate::writer::ChangeResult, crate::error::ToolError>> {
    let mut config = Config::load(paths)?;
    config.index.enabled = false;
    let reader = Arc::new(Reader::new(&config, paths, Changes::default())?);
    let writer = Writer::new(
        reader,
        Arc::new(Limiter::new(config.limits.clone())),
        crate::trash::Trash::new(paths.home_trash.clone()),
    );
    Ok(crate::tools::run_change(&writer, tool, arguments))
}

/// Apply the sandbox for the configured roots. Runs before any thread
/// starts: Landlock only confines the calling thread and its children.
fn confine(config: &Config, paths: &Paths) {
    // Everything the sandbox would block later has to happen now: the OS
    // certificate store is read once, here, and cww's directories must exist
    // for rules to attach to them.
    let _ = crate::tls::root_certificates();
    let _ = crate::paths::documents_dir();
    let _ = paths.ensure();
    if let Some(dir) = paths.socket_path().parent() {
        let _ = crate::paths::ensure_private_dir(dir);
    }
    let keychain = crate::auth::secrets::SecretStore::for_config(config, paths).in_keychain();
    // Folders that allow changes, and the trash their files go to: made
    // now, since the sandbox won't let the daemon make them later.
    let writable = writable_roots(config);
    let trash = crate::trash::prepare(
        &crate::trash::Trash::new(paths.home_trash.clone()),
        &writable,
    );
    crate::browsing::engine::initialize(config, paths);
    let mut plan =
        crate::sandbox::Plan::new(config.roots.iter().map(|r| r.path.clone()), paths, keychain)
            .with_changes(writable, trash);
    if let Some(engine) = crate::browsing::engine::installed() {
        plan = plan.with_helper(engine.executable.clone(), engine.root.clone());
    }
    let status = crate::sandbox::confine(plan);
    match status.state {
        "enforced" => tracing::info!("sandbox: {} enforced", status.kind),
        _ => tracing::warn!(
            "sandbox: {} {}{}",
            status.kind,
            status.state,
            status.detail.map(|d| format!(" ({d})")).unwrap_or_default()
        ),
    }
}

/// Whether this computer can run commands, for its own windows: on Windows,
/// where that depends on the version of Windows and on the session the
/// daemon runs in, with the drives commands may need to see the root of
/// (`windows::DRIVE_ROOT_MASK`). Elsewhere `null`: the sandbox is checked
/// at each run.
fn commands_host(config: &Config) -> Value {
    #[cfg(windows)]
    {
        use crate::commands::windows;
        let folders: Vec<PathBuf> = config
            .roots
            .iter()
            .filter(|r| r.runs_commands())
            .map(|r| r.path.clone())
            .collect();
        let drives: Vec<Value> = windows::drive_roots(&windows::system_root(), &folders)
            .into_iter()
            .map(|root| json!({ "prepared": windows::drive_prepared(&root), "root": root }))
            .collect();
        match windows::sandbox() {
            Ok(sandbox) => {
                json!({ "available": true, "sandbox": sandbox.name(), "drives": drives })
            }
            Err(e) => json!({ "available": false, "detail": e.message, "drives": drives }),
        }
    }
    #[cfg(not(windows))]
    {
        let _ = config;
        Value::Null
    }
}

/// A command call the runner refused, as the control channel says it.
fn command_refusal(e: crate::commands::RunError) -> anyhow::Error {
    Refusal::new(&e.code, e.message).into()
}

/// The folders that allow commands, and how far their commands reach.
fn command_roots(config: &Config) -> Vec<(String, String, crate::reach::Level)> {
    config
        .roots
        .iter()
        .filter(|r| r.runs_commands())
        .map(|r| {
            (
                r.id.clone(),
                r.label.clone(),
                crate::commands::network_access(r),
            )
        })
        .collect()
}

/// The command tools for `config`'s folders.
fn command_tools(
    config: &Config,
    runner: &crate::commands::Runner,
    once: &crate::reach::OnceGrants,
) -> crate::commands::tools::CommandTools {
    crate::commands::tools::CommandTools {
        runner: runner.clone(),
        once: once.clone(),
        roots: command_roots(config)
            .into_iter()
            .map(|(id, label, access)| crate::commands::tools::CommandRoot {
                id,
                label,
                network: access == crate::reach::Level::Internet,
                access,
            })
            .collect(),
        limits: crate::commands::Limits::from_config(&config.limits),
    }
}

/// The shared folders, by id and label: what `roots` lists, in any order.
fn shared_roots(config: &Config) -> Vec<(&str, &str)> {
    let mut shared: Vec<_> = config
        .roots
        .iter()
        .map(|r| (r.id.as_str(), r.label.as_str()))
        .collect();
    shared.sort_unstable();
    shared
}

/// The folders that allow changes.
fn writable_roots(config: &Config) -> Vec<PathBuf> {
    config
        .roots
        .iter()
        .filter(|r| r.writable)
        .map(|r| r.path.clone())
        .collect()
}

/// Run the confined worker, starting it again whenever it asks to be (to
/// apply a new sandbox), and pass signals on to it.
fn supervise_worker(paths: &Paths, options: &Foreground) -> Result<()> {
    let exe = std::env::current_exe().context("finding the cww binary")?;
    let helper = crate::notifications::helper::installed_helper();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let parent_shutdown = CancellationToken::new();
        let profiles = organizations::spawn(paths.clone(), helper.clone(), parent_shutdown.child_token());
        let mut notifications = crate::notification_delivery::spawn(helper, parent_shutdown.child_token());
        crate::commands::think::sweep(paths);
        loop {
            // Each worker's commands, stopped when it ends.
            #[cfg(unix)]
            let runs = crate::commands::Runs::new(paths.clone());
            let mut command = tokio::process::Command::new(&exe);
            command.args(["daemon", "run", "--worker"]);
            command.env(SUPERVISOR_VERSION, env!("CARGO_PKG_VERSION"));
            // Commands the worker runs start here, outside its sandbox,
            // each in one of their own (`commands::channel`).
            #[cfg(unix)]
            let run_channel = match crate::commands::channel::Pair::new() {
                Ok(pair) => {
                    command.env(crate::commands::channel::ENV, pair.worker_fd().to_string());
                    Some(pair)
                }
                Err(e) => {
                    tracing::warn!("no channel for commands: {e}");
                    None
                }
            };
            command.stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).kill_on_drop(true);
            if let Some(log) = &options.log_file {
                command.arg("--log-file").arg(log);
            }
            let mut child = command.spawn().context("starting the daemon")?;
            #[cfg(unix)]
            if let Some(pair) = run_channel {
                // The worker has its end now; this process keeps only its
                // own, so the channel closes when the worker goes.
                let crate::commands::channel::Pair { supervisor, worker } = pair;
                drop(worker);
                let (runs, paths) = (runs.clone(), paths.clone());
                let _ = std::thread::Builder::new()
                    .name("cww-runs".into())
                    .spawn(move || crate::commands::channel::serve(supervisor, runs, paths));
            }
            let child_input = child.stdin.take().context("opening private notification input")?;
            let child_output = child.stdout.take().context("opening private notification output")?;
            let worker_shutdown = CancellationToken::new();
            let (status, stopping) = {
                let relay = crate::notification_delivery::serve_worker(child_output, child_input, &mut notifications, worker_shutdown.clone());
                tokio::pin!(relay);
                let mut relay_finished = false;
                let result = tokio::select! {
                    status = child.wait() => (status?, false),
                    result = &mut relay => {
                        relay_finished = true;
                        if result.is_err() { tracing::warn!("private notification channel stopped"); }
                        let status = match tokio::time::timeout(Duration::from_secs(1), child.wait()).await {
                            Ok(status) => status?,
                            Err(_) => { child.kill().await?; child.wait().await? },
                        };
                        (status, false)
                    }
                    () = wait_for_signal() => {
                        parent_shutdown.cancel();
                        #[cfg(unix)]
                        if let Some(pid) = child.id().and_then(|id| rustix::process::Pid::from_raw(id as i32)) {
                            let _ = rustix::process::kill_process(pid, rustix::process::Signal::TERM);
                        }
                        let status = match tokio::time::timeout(Duration::from_secs(5), child.wait()).await {
                            Ok(status) => status?,
                            Err(_) => { child.kill().await?; child.wait().await? },
                        };
                        (status, true)
                    }
                };
                worker_shutdown.cancel();
                // The relay's cleanup withdraws observations before a worker
                // can restart and reuse its local connection generations.
                if !relay_finished { let _ = (&mut relay).await; }
                result
            };
            // Nothing a worker started outlives it.
            #[cfg(unix)]
            runs.stop_all_and_wait(Duration::from_secs(5));
            if stopping || status.code() != Some(crate::sandbox::RESTART_CODE) {
                parent_shutdown.cancel();
                let _ = notifications.task.await;
                let _ = profiles.await;
                if stopping || status.success() { return Ok(()); }
                anyhow::bail!("the daemon stopped ({status})");
            }
            tracing::info!("restarting the daemon with a sandbox for the new folders");
        }
    })
}

/// Run the daemon until `shutdown` is cancelled (or SIGINT/SIGTERM when
/// `handle_signals` is set).
pub async fn run(paths: Paths, shutdown: CancellationToken, handle_signals: bool) -> Result<()> {
    // Embedders and tests opt in explicitly to a native helper. Merely
    // constructing a daemon must not open OS notification connections.
    let notifications = crate::notification_delivery::spawn(None, shutdown.child_token());
    let runner = crate::commands::Runner::local(&paths);
    run_with_notifications(paths, shutdown, handle_signals, notifications, None, runner).await
}

/// Run an independent chat control socket without any file RPC capability.
/// Like `run`, embedders opt into native notifications separately.
pub async fn run_organization(
    primary: Paths,
    profile: SavedOrganization,
    shutdown: CancellationToken,
) -> Result<()> {
    let paths = profile.runtime_paths(&primary)?;
    let proxy = Config::load(&primary)?.proxy;
    let notifications = crate::notification_delivery::spawn(None, shutdown.child_token());
    run_with_notifications(
        paths,
        shutdown,
        false,
        notifications,
        Some(OrganizationContext {
            primary,
            profile,
            proxy,
        }),
        crate::commands::Runner::Off("an organization's chats run no commands".into()),
    )
    .await
}

async fn run_with_notifications(
    paths: Paths,
    shutdown: CancellationToken,
    handle_signals: bool,
    notifications: crate::notification_delivery::Endpoint,
    organization: Option<OrganizationContext>,
    runner: crate::commands::Runner,
) -> Result<()> {
    #[cfg(unix)]
    {
        if organization.is_none() {
            let previous = rustix::process::umask(rustix::fs::Mode::from_raw_mode(0o077));
            crate::writer::remember_umask(previous.bits() as u32);
        }
    }
    paths.ensure()?;
    let config = match &organization {
        Some(context) => {
            let mut config = Config {
                server: Some(context.profile.server.clone()),
                ..Config::default()
            };
            config.proxy = context.proxy.clone();
            config.index.enabled = false;
            config
        }
        None => Config::load(&paths)?,
    };
    let (events, _) = broadcast::channel(256);
    let audit = Arc::new(AuditLog::open(&paths.audit_file())?.with_events(events.clone()));
    // Bind first: a second daemon must fail before it touches the index.
    let listener = control::bind(&paths.socket_path())?;

    let changes = Changes::default();
    let reader = {
        let (config, paths, changes) = (config.clone(), paths.clone(), changes.clone());
        tokio::task::spawn_blocking(move || Reader::new(&config, &paths, changes))
            .await
            .context("starting the reader")??
    };
    let reader = Arc::new(reader);
    let (unattended_grants, granted) = tokio::sync::mpsc::unbounded_channel();
    let asks = {
        let file = paths.state_dir.join("unattended-asks.json");
        let pairing = crate::unattended_asks::pairing(&config);
        tokio::task::spawn_blocking(move || crate::unattended_asks::Asks::load(file, pairing))
            .await
            .context("loading the bots' requests")?
    };
    let limiter = Arc::new(Limiter::new(config.limits.clone()));
    let writer = Arc::new(Writer::new(
        Arc::clone(&reader),
        Arc::clone(&limiter),
        crate::trash::Trash::new(paths.home_trash.clone()),
    ));
    let browser = Arc::new(crate::browsing::bridge::Bridge::new(
        crate::browsing::settings::policy(&config),
        crate::browsing::bridge::origins(&config.browser.extension_ids),
        {
            let changes = changes.clone();
            move || changes.bump()
        },
    ));
    browser.configure(
        crate::browsing::settings::policy(&config),
        crate::browsing::bridge::origins(&config.browser.extension_ids),
        config
            .browser
            .bots
            .iter()
            .map(|loan| loan.id.clone())
            .collect(),
    );
    if organization.is_none() && config.browser.enabled {
        crate::browsing::engine::prewarm(shutdown.clone());
    }
    // Reading the keychain can take a moment, and the control channel answers
    // before it has: a computer with a pairing starts out connecting.
    let status = SharedStatus::new(changes.clone());
    if organization.is_some() || config.server.is_some() {
        status.set(Connection::Connecting, None);
    }
    let daemon = Arc::new(Daemon {
        organization,
        runner,
        once: Default::default(),
        limiter,
        writer,
        paused: Arc::new(AtomicBool::new(config.paused)),
        config: Mutex::new(config),
        reader,
        audit,
        status,
        browser,
        tunnel_token: Mutex::new(shutdown.child_token()),
        reloaded: Notify::new(),
        chats: Arc::new(ChatHub::new(events.clone())),
        chat_client: Mutex::new(None),
        chat_files: crate::chat_files::ChatFiles::default(),
        notifications: crate::notification_delivery::Client::new(
            notifications,
            shutdown.child_token(),
        ),
        config_edits: Mutex::new(()),
        change_order: Arc::default(),
        reloads: Mutex::new(()),
        events,
        changes,
        shutdown: shutdown.clone(),
        asks: Arc::new(asks),
        unattended_grants,
        answering: std::sync::atomic::AtomicUsize::new(0),
        paths,
    });
    tokio::spawn(Arc::clone(&daemon).tell_of_asks(shutdown.clone()));
    tokio::spawn(Arc::clone(&daemon).apply_unattended_grants(granted, shutdown.clone()));
    tokio::spawn(Arc::clone(&daemon).publish_status(shutdown.clone()));
    tokio::spawn(Arc::clone(&daemon).open_appeared_roots(shutdown.clone()));
    tokio::spawn(crate::printing::purge_print_files(
        daemon.paths.state_dir.join("printing"),
    ));

    if handle_signals {
        let shutdown = shutdown.clone();
        tokio::spawn(async move {
            wait_for_signal().await;
            shutdown.cancel();
        });
    }
    tokio::spawn(control::serve(
        listener,
        Arc::clone(&daemon),
        shutdown.clone(),
    ));

    let mut entry = AuditEntry::event("started");
    entry.detail = Some(format!("cww {}", env!("CARGO_PKG_VERSION")));
    daemon.audit.append(&entry);

    daemon.supervise(&shutdown).await;
    daemon.reader.stop_indexing();

    let runner = daemon.runner.clone();
    let _ = tokio::task::spawn_blocking(move || runner.stop_all()).await;
    daemon.audit.append(&AuditEntry::event("stopped"));
    Ok(())
}

impl Daemon {
    /// Every entry point uses the same reader, writer, limiter, audit log,
    /// pause switch and browser bridge owned by this confined daemon.
    async fn tool_server(&self) -> LocalFiles {
        let config = self.config.lock().await;
        LocalFiles::new(
            Arc::clone(&self.reader),
            Arc::clone(&self.writer),
            Arc::clone(&self.limiter),
            Arc::clone(&self.audit),
            Arc::clone(&self.paused),
            config.limits.max_message_bytes,
        )
        .with_commands(command_tools(&config, &self.runner, &self.once))
        .with_runner(self.runner.clone())
        .with_chat_files(
            self.chat_files.clone(),
            self.paths.state_dir.join("upload-snapshots"),
        )
        .with_asks(Arc::clone(&self.asks))
        .with_unattended_grants(self.unattended_grants.clone())
        .with_printing(crate::printing::tools::PrintTools {
            runner: self.runner.clone(),
            printers: crate::printing::settings::offered(&config),
            dir: self.paths.state_dir.join("printing"),
        })
        .with_browser(
            (self.organization.is_none() && config.browser.enabled).then(|| {
                crate::browsing::tools::BrowserTools::new(
                    Arc::clone(&self.browser),
                    Some(Arc::clone(&self.writer)),
                    Arc::clone(&self.limiter),
                    config.browser.changes,
                )
                .with_scripts(config.browser.scripts)
                .with_reader(
                    Arc::clone(&self.reader),
                    self.paths.state_dir.join("upload-snapshots"),
                )
            }),
        )
    }

    /// Always allow pressed on a bot's command card, one at a time.
    async fn apply_unattended_grants(
        self: Arc<Self>,
        mut granted: tokio::sync::mpsc::UnboundedReceiver<crate::tools::UnattendedGrant>,
        shutdown: CancellationToken,
    ) {
        loop {
            let grant = tokio::select! {
                () = shutdown.cancelled() => return,
                grant = granted.recv() => grant,
            };
            let Some(grant) = grant else { return };
            let answer = self
                .allow_unattended_from_server(grant.root, grant.bot)
                .await
                .map_err(|e| format!("{e:#}"));
            let _ = grant.done.send(answer);
        }
    }

    /// Its commands in that folder start unattended: audited here, and a
    /// passive notice, no question. Everything it needs is checked again in the
    /// same edit.
    async fn allow_unattended_from_server(&self, which: String, bot: String) -> Result<()> {
        let (id, folder) = (bot.clone(), which.clone());
        let root = self
            .edit_config(move |config, _| {
                crate::roots::allow_bot_unattended_from_server(config, &folder, &bot)
            })
            .await?;
        let mut entry = AuditEntry::event("root_bot_unattended_from_card");
        entry.detail = Some(format!("{} ({}) for bot {id}", root.id, root.label));
        self.audit.append(&entry);
        let name = root
            .loan(&id)
            .map(|loan| loan.name.trim().to_string())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| format!("Bot {id}"));
        let body = format!(
            "You chose Always allow in Chat with Work: {name}'s commands in {} now run without \
             asking. Turn it off in this computer's Shared folders.",
            root.label
        );
        if let Err(e) = self.notifications.notice(
            &format!("unattended:{}:{id}", root.id),
            "A bot's commands run without asking",
            &body,
        ) {
            tracing::warn!("couldn't show that a bot's commands run unattended: {e:#}");
        }
        self.reload().await
    }

    /// When a bot asks for unattended commands: the status changes, so the
    /// desktop app asks the person in its own dialog, and when no app
    /// answers, a system notification says to open it.
    async fn tell_of_asks(self: Arc<Self>, shutdown: CancellationToken) {
        // Each request is told of once.
        let mut told = std::collections::HashSet::new();
        loop {
            tokio::select! {
                () = shutdown.cancelled() => return,
                () = self.asks.asked() => {}
            }
            self.changes.bump();
            if self.answering.load(Ordering::SeqCst) > 0 {
                continue;
            }
            let config = self.config.lock().await.clone();
            let shown = self.asks.list(&config);
            let pending = self.with_asks(|asks| asks.pending()).await;
            told.retain(|ask| pending.contains(ask));
            for ask in pending {
                if told.contains(&ask) {
                    continue;
                }
                let Some(view) = shown.iter().find(|view| {
                    view.root == ask.root && view.bot == ask.bot && view.kind == ask.kind
                }) else {
                    continue;
                };
                let claude_code = ask.kind == crate::unattended_asks::AskKind::ClaudeCode;
                if ask.kind == crate::unattended_asks::AskKind::Plan {
                    let body = format!(
                        "{} Open Chat with Work Desktop to answer.",
                        crate::unattended_asks::question(view)
                    );
                    match self
                        .notifications
                        .notice(&ask.notice_id(), "Use your plan?", &body)
                    {
                        Ok(()) => {
                            told.insert(ask);
                        }
                        Err(e) => tracing::warn!("couldn't show a request: {e:#}"),
                    }
                    continue;
                }
                let body = format!(
                    "{} asks to {} {}. Open Chat with Work Desktop to answer, or run `cww roots \
                     requests`.",
                    crate::unattended_asks::bot_name(view),
                    if claude_code {
                        "run Claude Code in"
                    } else {
                        "run commands without asking each time in"
                    },
                    view.folder
                );
                let title = if claude_code {
                    "A bot asks to run Claude Code"
                } else {
                    "A bot asks to run commands unattended"
                };
                // Told once its notice is on its way; one that couldn't be
                // sent is tried again with the next change.
                match self.notifications.notice(&ask.notice_id(), title, &body) {
                    Ok(()) => {
                        told.insert(ask);
                    }
                    Err(e) => tracing::warn!("couldn't show a bot's request: {e:#}"),
                }
            }
        }
    }

    /// Run `f` on the bots' requests on the blocking pool: changing them
    /// writes their file, which never holds up the runtime's workers.
    async fn with_asks<T: Send + 'static>(
        &self,
        f: impl FnOnce(&crate::unattended_asks::Asks) -> T + Send + 'static,
    ) -> T {
        let asks = Arc::clone(&self.asks);
        tokio::task::spawn_blocking(move || f(&asks))
            .await
            .unwrap_or_else(|e| std::panic::resume_unwind(e.into_panic()))
    }

    /// The requests waiting, named from `config`, after dropping those
    /// nothing is left to answer for and withdrawing their notifications.
    async fn asks_json(&self) -> Value {
        // The config as it is now, not as it was before the status awaited
        // anything: a request made meanwhile is never pruned by an old one.
        let config = Arc::new(self.config.lock().await.clone());
        let pruning = Arc::clone(&config);
        for stale in self.with_asks(move |asks| asks.prune(&pruning)).await {
            let _ = self.notifications.withdraw_notice(&stale.notice_id());
        }
        json!(self.asks.list(&config))
    }

    /// The person's answer, on this computer, to a request to think with an
    /// agent's own sign-in (`ask_plan`): allowing does what `plans_allow`
    /// does.
    async fn answer_plan_ask(
        &self,
        which: String,
        bot: String,
        asked_at: Option<String>,
        allow: bool,
    ) -> Result<Value> {
        use crate::unattended_asks::AskKind;
        let agent = crate::plans::agent(&which)
            .with_context(|| format!("{which:?} isn't codex or claude_code"))?;
        let ask = {
            let config = self.config.lock().await.clone();
            let (root, asker) = (agent.key().to_string(), bot.clone());
            self.with_asks(move |asks| {
                asks.take(&root, &asker, AskKind::Plan, asked_at.as_deref(), &config)
            })
            .await
        }
        .with_context(|| "no request to use that plan is waiting".to_string())?;
        let _ = self.notifications.withdraw_notice(&ask.notice_id());
        let whom = (!bot.is_empty()).then_some(bot);
        if allow {
            let allowed = self.plans_allow(agent, whom.clone(), true).await;
            if allowed.is_err() {
                // Still waiting, so the person can answer again.
                let (root, asker) = (agent.key().to_string(), whom.unwrap_or_default());
                let _ = self
                    .with_asks(move |asks| asks.ask(&root, &asker, AskKind::Plan))
                    .await;
                self.changes.bump();
            }
            return allowed;
        }
        let mut entry = AuditEntry::event("plan_declined");
        entry.detail = Some(format!(
            "{} for {}",
            agent.key(),
            crate::plans::for_whom(whom.as_deref())
        ));
        self.audit.append(&entry);
        self.changes.bump();
        Ok(json!({ "agent": agent.key(), "allowed": false }))
    }

    /// Let a chat think with an agent's own sign-in, or stop: this
    /// computer's owner's own chats (`bot` is `None`), or a bot's. Audited.
    async fn plans_allow(
        &self,
        agent: crate::coding::Agent,
        bot: Option<String>,
        allow: bool,
    ) -> Result<Value> {
        if let Some(bot) = &bot
            && !crate::plans::valid_bot(bot)
        {
            anyhow::bail!("{bot:?} isn't a bot's ID");
        }
        if allow && !crate::plans::offered(&*self.config.lock().await, agent) {
            anyhow::bail!(
                "{} isn't offered on this computer",
                crate::plans::name(agent)
            );
        }
        let whom = bot.clone();
        let changed = self
            .edit_config(move |config, _| {
                Ok(crate::plans::set(config, agent, whom.as_deref(), allow))
            })
            .await?;
        if !allow {
            // A request waiting for this one is answered by it.
            let config = self.config.lock().await.clone();
            let (root, asker) = (agent.key().to_string(), bot.clone().unwrap_or_default());
            let taken = self
                .with_asks(move |asks| {
                    asks.take(
                        &root,
                        &asker,
                        crate::unattended_asks::AskKind::Plan,
                        None,
                        &config,
                    )
                })
                .await;
            if let Some(ask) = taken {
                let _ = self.notifications.withdraw_notice(&ask.notice_id());
            }
        }
        if changed {
            let mut entry = AuditEntry::event(if allow {
                "plan_allowed"
            } else {
                "plan_withdrawn"
            });
            entry.detail = Some(format!(
                "{} for {}",
                agent.key(),
                crate::plans::for_whom(bot.as_deref())
            ));
            self.audit.append(&entry);
            self.reload().await?;
        }
        self.changes.bump();
        Ok(json!({ "agent": agent.key(), "bot": bot, "allowed": allow }))
    }

    /// The person's answer to a bot's request, from this computer: allowing
    /// does what `roots_bot` with `unattended: true` does.
    async fn answer_ask(
        &self,
        which: String,
        bot: String,
        kind: crate::unattended_asks::AskKind,
        asked_at: Option<String>,
        allow: bool,
    ) -> Result<Value> {
        use crate::unattended_asks::AskKind;
        if kind == AskKind::Plan {
            return self.answer_plan_ask(which, bot, asked_at, allow).await;
        }
        let (root, label) = {
            let config = self.config.lock().await;
            // An ID first: the app sends one, and a label can be another
            // folder's ID.
            let root = config
                .roots
                .iter()
                .find(|r| r.id == which)
                .or_else(|| config.roots.iter().find(|r| r.label == which))
                .with_context(|| format!("no shared folder {which:?}"))?;
            (root.id.clone(), root.label.clone())
        };
        // Only a request the config still leaves open: a loan withdrawn
        // meanwhile is never lent again by an old request.
        let ask = {
            let config = self.config.lock().await.clone();
            let (root, bot) = (root.clone(), bot.clone());
            self.with_asks(move |asks| asks.take(&root, &bot, kind, asked_at.as_deref(), &config))
                .await
        }
        .with_context(|| format!("bot {bot} isn't waiting for an answer about {label}"))?;
        if allow {
            let answered = match kind {
                AskKind::Unattended => {
                    self.set_bot(root, bot, None, true, true, Some(ask.clone()))
                        .await
                }
                AskKind::ClaudeCode => self.give_claude_code(root, bot, ask.clone()).await,
                AskKind::Plan => unreachable!("answered above"),
            };
            return match answered {
                Ok(answer) => {
                    let _ = self.notifications.withdraw_notice(&ask.notice_id());
                    Ok(answer)
                }
                Err(e) => {
                    // Still waiting, if the config leaves it open: the
                    // person can try again, and the apps hear of it.
                    let config = self.config.lock().await.clone();
                    if crate::unattended_asks::open(&config, &ask) {
                        self.with_asks(move |asks| asks.restore(ask)).await;
                        self.changes.bump();
                    }
                    Err(e)
                }
            };
        }
        let _ = self.notifications.withdraw_notice(&ask.notice_id());
        let mut entry = AuditEntry::event(match kind {
            AskKind::Unattended => "root_bot_unattended_declined",
            AskKind::ClaudeCode => "root_bot_claude_code_declined",
            AskKind::Plan => "plan_declined",
        });
        entry.detail = Some(format!("{root} ({label}) for bot {bot}"));
        self.audit.append(&entry);
        self.changes.bump();
        let config = self.config.lock().await;
        Ok(json!({ "root": config.root(&root) }))
    }

    /// Push a fresh status to subscribers whenever something changes. Sleeps
    /// until then; bursts of changes are coalesced.
    async fn publish_status(self: Arc<Self>, shutdown: CancellationToken) {
        loop {
            tokio::select! {
                () = shutdown.cancelled() => return,
                () = self.changes.wait() => {}
            }
            tokio::select! {
                () = shutdown.cancelled() => return,
                () = tokio::time::sleep(Duration::from_millis(150)) => {}
            }
            if self.events.receiver_count() > 0 {
                let status = self.status_json().await;
                let _ = self.events.send(ControlEvent::Status { status });
            }
        }
    }

    /// Keep a tunnel running whenever the computer is paired.
    async fn supervise(self: &Arc<Self>, shutdown: &CancellationToken) {
        let mut unreadable = 0;
        while !shutdown.is_cancelled() {
            let config = self.config.lock().await.clone();
            let paths = self.paths.clone();
            let organization = self.organization.clone();
            let configured = organization.is_some() || config.server.is_some();
            // A pairing made while running comes back here connecting: it
            // isn't unpaired, which the app asks people about.
            if configured && self.status.get().connection == Connection::NotPaired {
                self.status.set(Connection::Connecting, None);
            }
            let credentials = tokio::task::spawn_blocking(move || match organization {
                Some(context) => context.profile.saved_credentials(&context.primary),
                None => load_credentials(&config, &paths),
            })
            .await;
            let credentials = match credentials
                .map_err(anyhow::Error::from)
                .and_then(|answer| answer)
            {
                Ok(c) => c,
                Err(e) => {
                    // The store couldn't answer, a locked keychain say, or
                    // the read itself failed. That says nothing of the
                    // pairing, and nothing else would try again: retry,
                    // quietly.
                    tracing::error!("can't load credentials: {e:#}");
                    self.status.set(Connection::Offline, Some(format!("{e:#}")));
                    let wait = credentials_retry(unreadable);
                    unreadable += 1;
                    tokio::select! {
                        () = shutdown.cancelled() => return,
                        () = self.reloaded.notified() => {}
                        () = tokio::time::sleep(wait) => {}
                    }
                    continue;
                }
            };
            unreadable = 0;
            let Some(credentials) = credentials else {
                self.close_chat_cache(true).await;
                *self.chat_client.lock().await = None;
                self.chat_files.set(None);
                if configured {
                    // Paired once, with nothing left to sign in with: the
                    // keychain was reset, or something deleted its entries.
                    // Only signing in again gets it back, so this says what
                    // a refused sign-in says, and the app asks.
                    tracing::warn!("this computer's pairing has no credentials");
                    self.runner.stop_everything().await;
                    self.status.set(
                        Connection::Revoked,
                        Some(crate::auth::client::SIGN_IN_AGAIN.into()),
                    );
                } else if self.status.get().connection != Connection::NotPaired {
                    self.status.set(Connection::NotPaired, None);
                }
                self.wait_for_reload(shutdown).await;
                continue;
            };

            let token = shutdown.child_token();
            *self.tunnel_token.lock().await = token.clone();
            let max_message_bytes = self.config.lock().await.limits.max_message_bytes;
            let files = self.tool_server().await;
            let proxy_setting = self.config.lock().await.proxy.clone();
            let origin = credentials.server.origin();
            let tunnel = crate::proxy::for_server(proxy_setting.as_deref(), &credentials.server)
                .and_then(|proxy| {
                    if let Some(proxy) = &proxy {
                        tracing::info!(
                            "reaching the server through the proxy {}",
                            proxy.redacted()
                        );
                    }
                    Tunnel::new(
                        TunnelSettings {
                            server: credentials.server,
                            device_id: credentials.device_id,
                            key: Arc::new(credentials.key),
                            store: credentials.store,
                            max_message_bytes,
                            proxy,
                            chats: Some(Arc::clone(&self.chats)),
                            notifications: Some(Arc::clone(&self.notifications)),
                        },
                        self.organization.is_none().then_some(files),
                        Arc::clone(&self.audit),
                        self.status.clone(),
                    )
                });
            let tunnel = match tunnel {
                Ok(tunnel) => {
                    let client = ChatClient::new(tunnel.tokens());
                    let cache = self
                        .open_chat_cache(Arc::clone(tunnel.tokens().key()), origin)
                        .await;
                    self.chats.set_cache(cache.clone());
                    *self.chat_client.lock().await = Some(Arc::new(client.with_cache(cache)));
                    self.chat_files.set(Some(tunnel.tokens()));
                    tunnel
                }
                Err(e) => {
                    *self.chat_client.lock().await = None;
                    self.chat_files.set(None);
                    // A proxy setting that can't work: wait for a fixed config.
                    tracing::error!("can't reach the server: {e:#}");
                    self.status.set(Connection::Offline, Some(format!("{e:#}")));
                    self.wait_for_reload(shutdown).await;
                    continue;
                }
            };
            let revoked = tunnel.run(token).await == TunnelExit::Revoked;
            *self.chat_client.lock().await = None;
            self.chat_files.set(None);
            self.close_chat_cache(revoked).await;
            if revoked {
                // Nothing runs for a device that's gone.
                self.runner.stop_everything().await;
                self.wait_for_reload(shutdown).await;
            }
        }
    }

    async fn wait_for_reload(&self, shutdown: &CancellationToken) {
        tokio::select! {
            () = shutdown.cancelled() => {}
            () = self.reloaded.notified() => {}
        }
    }

    /// Exit and let the supervisor start a worker whose sandbox fits,
    /// unless the daemon is already stopping: a stop asked for before
    /// this, or while it decides, is never turned into a restart.
    fn restart_for_sandbox(&self, why: &str) {
        // Already restarting: asking again changes nothing.
        if RESTART_FOR_SANDBOX.swap(true, Ordering::SeqCst) {
            return;
        }
        if self.shutdown.is_cancelled() {
            RESTART_FOR_SANDBOX.store(false, Ordering::SeqCst);
            return;
        }
        let mut entry = AuditEntry::event("restarting");
        entry.detail = Some(why.into());
        self.audit.append(&entry);
        self.reader.stop_indexing();
        self.shutdown.cancel();
    }

    /// A shared folder whose folder didn't exist yet is opened once it
    /// does: checked every so often here, and before every file tool call
    /// (`Reader::open_appeared`). Where this worker's sandbox can't give
    /// it its rights, a new worker starts. Commands, which start in a
    /// sandbox of their own, already found it; file tools now do too.
    async fn open_appeared_roots(self: Arc<Self>, shutdown: CancellationToken) {
        loop {
            tokio::select! {
                () = shutdown.cancelled() => return,
                () = tokio::time::sleep(ROOT_RECHECK) => {}
                () = self.reader.restart_wanted.notified() => {}
            }
            let _reloading = self.reloads.lock().await;
            let reader = Arc::clone(&self.reader);
            if tokio::task::spawn_blocking(move || reader.open_appeared())
                .await
                .unwrap_or(false)
            {
                self.restart_for_sandbox("to reach a shared folder made since it started");
                return;
            }
        }
    }

    async fn reload(&self) -> Result<()> {
        let _reloading = self.reloads.lock().await;
        if self.organization.is_some() {
            self.tunnel_token.lock().await.cancel();
            self.reloaded.notify_one();
            return Ok(());
        }
        let paths = self.paths.clone();
        let new = Config::load(&paths)?;
        let roots: Vec<std::path::PathBuf> = new.roots.iter().map(|r| r.path.clone()).collect();
        // A folder that no longer allows changes is read-only from now on,
        // not only once the daemon has restarted under a new sandbox.
        let still_writable: Vec<String> = new
            .roots
            .iter()
            .filter(|r| r.writable)
            .map(|r| r.id.clone())
            .collect();
        let writer = Arc::clone(&self.writer);
        tokio::task::spawn_blocking(move || writer.stop_changes(&still_writable)).await?;
        if crate::sandbox::plan().is_some_and(|plan| !plan.covers(&roots, &writable_roots(&new)))
            || crate::browsing::engine::requires_restart(&new, &paths)
        {
            // The kernel won't let this process read the new folder, or
            // its write rights don't match the folders that allow changes.
            self.restart_for_sandbox("to confine the daemon to the new set of folders");
            return Ok(());
        }
        let reader = Arc::clone(&self.reader);
        let (cfg, p) = (new.clone(), paths.clone());
        tokio::task::spawn_blocking(move || reader.reload(&cfg, &p)).await??;
        self.limiter.set_limits(new.limits.clone());
        self.paused.store(new.paused, Ordering::SeqCst);
        let mut config = self.config.lock().await;
        // A new set of folders that allow changes changes the tools offered:
        // reconnect, so the server lists them again. A new set of shared
        // folders reconnects too, so the server asks what this computer
        // shares (its guide to connecting a computer ticks by it).
        let pairing_changed = config.server != new.server
            || config.secret_store != new.secret_store
            || config.proxy != new.proxy
            || shared_roots(&config) != shared_roots(&new)
            || writable_roots(&config) != writable_roots(&new)
            || command_roots(&config) != command_roots(&new)
            || crate::printing::settings::offered(&config)
                != crate::printing::settings::offered(&new)
            || config.chat_cache != new.chat_cache
            || config.browser.enabled != new.browser.enabled
            || config.browser.changes != new.browser.changes
            || config.browser.scripts != new.browser.scripts
            || config.browser.ask_before_actions != new.browser.ask_before_actions;
        self.configure_browser(&new);
        let pairing = crate::unattended_asks::pairing(&new);
        let paired_again = crate::unattended_asks::pairing(&config) != pairing;
        if paired_again {
            // An "Allow once" was the person's answer for this pairing's bots.
            self.once.clear();
        }
        // ...and for a folder as it was: one that stopped commands, or that
        // another took the place of, keeps none (`cww roots` edits the
        // config and asks for this reload).
        for old in config.roots.iter().filter(|r| r.runs_commands()) {
            let kept = new
                .roots
                .iter()
                .any(|r| r.id == old.id && r.path == old.path && r.runs_commands());
            if !kept {
                self.once.forget(&old.id);
            }
        }
        let drop_copies = paired_again || (pairing_changed && new.chat_cache.limits().is_none());
        *config = new;
        drop(config);
        if drop_copies {
            *self.chat_client.lock().await = None;
            self.close_chat_cache(true).await;
        }
        // Runs in folders that no longer allow commands stop now.
        self.runner.prune().await;
        if pairing_changed {
            self.tunnel_token.lock().await.cancel();
        }
        // Another server's bots have other numbers: a request from the old
        // pairing must not be allowed for the new one's bot. Only a new
        // pairing drops them, never another reconnect.
        if paired_again {
            for ask in self.with_asks(move |asks| asks.clear(pairing)).await {
                let _ = self.notifications.withdraw_notice(&ask.notice_id());
            }
        }
        self.reloaded.notify_one();
        self.audit.append(&AuditEntry::event("reloaded"));
        self.changes.bump();
        Ok(())
    }

    async fn add_root(&self, new: ControlRequest) -> Result<Value> {
        let ControlRequest::RootsAdd {
            path,
            label,
            follow_symlinks,
            i_know,
            writable,
        } = new
        else {
            unreachable!("only called for roots_add");
        };
        let root = self
            .edit_config(move |config, paths| {
                add_root(
                    config,
                    paths,
                    NewRoot {
                        path: &path,
                        label,
                        i_know,
                        follow_symlinks,
                        writable,
                    },
                )
            })
            .await?;
        let mut entry = AuditEntry::event("root_added");
        entry.detail = Some(format!(
            "{} ({}){}",
            root.id,
            root.label,
            if root.writable {
                ", changes allowed"
            } else {
                ""
            }
        ));
        self.audit.append(&entry);
        self.reload().await?;
        Ok(json!({ "root": root }))
    }

    /// Allow or stop changes in a folder. Only this computer's user can:
    /// the request comes over the control channel, never the tunnel.
    async fn set_writable(&self, which: String, writable: bool, i_know: bool) -> Result<Value> {
        let root = self
            .edit_config(move |config, _| set_writable(config, &which, writable, i_know))
            .await?;
        if !writable {
            // Its commands stopped with its changes: so did any Allow once.
            self.once.forget(&root.id);
        }
        let mut entry = AuditEntry::event(if writable {
            "root_changes_allowed"
        } else {
            "root_changes_stopped"
        });
        entry.detail = Some(format!("{} ({})", root.id, root.label));
        self.audit.append(&entry);
        self.reload().await?;
        Ok(json!({ "root": root }))
    }

    async fn set_commands(
        &self,
        which: String,
        commands: bool,
        network: bool,
        local_services: Option<bool>,
        with_changes: bool,
    ) -> Result<Value> {
        let (root, changes_allowed) = self
            .edit_config(move |config, _| {
                // Changes too, in the same edit, when the person allowed both
                // (`with_changes`): one restart under the new sandbox.
                let changes_allowed = commands
                    && with_changes
                    && crate::roots::find(config, &which).is_ok_and(|root| !root.writable);
                if changes_allowed {
                    set_writable(config, &which, true, false)?;
                }
                let root = crate::roots::set_commands_reaching(
                    config,
                    &which,
                    commands,
                    network,
                    local_services,
                )?;
                Ok((root, changes_allowed))
            })
            .await?;
        if changes_allowed {
            let mut entry = AuditEntry::event("root_changes_allowed");
            entry.detail = Some(format!("{} ({})", root.id, root.label));
            self.audit.append(&entry);
        }
        if !commands {
            self.once.forget(&root.id);
        }
        let mut entry = AuditEntry::event(if commands {
            "root_commands_allowed"
        } else {
            "root_commands_stopped"
        });
        entry.detail = Some(format!(
            "{} ({}), {}",
            root.id,
            root.label,
            crate::commands::network_access(&root)
                .words()
                .to_lowercase()
        ));
        self.audit.append(&entry);
        self.reload().await?;
        Ok(json!({ "root": root }))
    }

    async fn set_local_services(&self, which: String, on: bool) -> Result<Value> {
        let root = self
            .edit_config(move |config, _| crate::roots::set_local_services(config, &which, on))
            .await?;
        let mut entry = AuditEntry::event("root_local_services_changed");
        entry.detail = Some(format!(
            "{} ({}), {}",
            root.id,
            root.label,
            if on { "on" } else { "off" }
        ));
        self.audit.append(&entry);
        self.reload().await?;
        Ok(json!({ "root": root }))
    }

    async fn set_reach(&self, which: String, address: String, remove: bool) -> Result<Value> {
        let root = self
            .edit_config(move |config, _| {
                crate::roots::set_reach(config, &which, &address, !remove)
            })
            .await?;
        let mut entry = AuditEntry::event(if remove {
            "root_reach_removed"
        } else {
            "root_reach_allowed"
        });
        entry.detail = Some(format!("{} ({})", root.id, root.label));
        self.audit.append(&entry);
        self.reload().await?;
        Ok(json!({ "root": root }))
    }

    /// The person's answer to `computer.allowReach`, from the app's own
    /// dialog. The address is placed here, from this computer's own
    /// networks: this computer turns local services on, the local network
    /// adds the exact address to `reach`, and the internet turns the
    /// folder's internet on; "once" gives the next command in the folder (the
    /// bot's, when named) that destination, or the internet for an internet
    /// address. Answers `{ "allowed": true }` or `{ "declined": true }`.
    #[allow(clippy::too_many_arguments)]
    async fn answer_reach(
        &self,
        which: String,
        host: String,
        port: u16,
        bot: Option<String>,
        once: bool,
        allow: bool,
        asked: Asked,
    ) -> Result<Value> {
        let Asked {
            device,
            path,
            server,
            place: shown,
        } = asked;
        let address = crate::reach::resolve(&host, port).ok_or_else(|| {
            Refusal::new("invalid", "that isn't an address this computer can find")
        })?;
        if port == 0 || crate::reach::excluded(port) {
            return Err(Refusal::new(
                "not_allowed",
                format!("port {port} is never reachable from commands"),
            )
            .into());
        }
        let place = crate::reach::HostNetwork::current().classify(address);
        let generation;
        let root = {
            let config = self.config.lock().await;
            // The question was for this pairing and this folder, not one
            // that took its place while it was open.
            let paired = config.server.as_ref().map(|s| s.device_id.clone());
            let origin = config.server.as_ref().map(|s| s.url.clone());
            if (device.is_some() && device != paired) || (server.is_some() && server != origin) {
                return Err(Refusal::new(
                    "stale",
                    "this computer was paired again since it asked: ask again",
                )
                .into());
            }
            let index = crate::roots::find_root(&config, &which)?;
            let root = config.roots[index].clone();
            // Read under the settings' lock, which a reload holds while it
            // drops grants: one that comes after this makes an "Allow once"
            // below stale.
            generation = self.once.generation(&root.id);
            if path.is_some_and(|p| std::path::Path::new(&p) != root.path) {
                return Err(
                    Refusal::new("stale", "that folder changed since it asked: ask again").into(),
                );
            }
            root
        };
        if !root.runs_commands() {
            return Err(Refusal::new(
                "not_allowed",
                format!("{} doesn't allow commands", root.label),
            )
            .into());
        }
        // The dialog named the bot from the folder's loans: one that's gone
        // since gets nothing.
        if let Some(bot) = bot.as_deref()
            && root.loan(bot).is_none()
        {
            return Err(Refusal::new(
                "not_allowed",
                format!("{} isn't lent to that bot", root.label),
            )
            .into());
        }
        // What this computer's sandbox can give: an address on the local
        // network only with the internet on macOS and Windows, and none of
        // this computer's own services on Windows.
        let Some(place) = crate::reach::grantable(place) else {
            return Err(Refusal::new(
                "not_allowed",
                "commands can't reach this computer's own services on this system",
            )
            .into());
        };
        // A sandbox's network is IPv4: an exact IPv6 address can't be given.
        // (On macOS this Mac's own address goes through `localhost:<port>`,
        // which Seatbelt reads as every address of this machine.)
        let mac_own = cfg!(target_os = "macos") && place == crate::reach::Where::ThisComputer;
        if address.is_ipv6()
            && !address.is_loopback()
            && place != crate::reach::Where::Internet
            && !mac_own
        {
            return Err(Refusal::new(
                "not_allowed",
                "an IPv6 address can't be given on its own: allow the internet instead",
            )
            .into());
        }
        // The address may have moved since the question was asked (a local
        // address now this computer's, say): a yes gives only what it said.
        if shown.is_some_and(|shown| shown != place) {
            return Err(Refusal::new(
                "stale",
                "that address is somewhere else now than when it asked: ask again",
            )
            .into());
        }
        let mut entry = AuditEntry::event(if allow {
            "root_reach_allowed"
        } else {
            "root_reach_declined"
        });
        entry.detail = Some(format!(
            "{} ({}), {}{}{}",
            root.id,
            root.label,
            place.as_str(),
            if once { ", once" } else { "" },
            bot.as_deref()
                .map(|b| format!(", for bot {b}"))
                .unwrap_or_default()
        ));
        if !allow {
            self.audit.append(&entry);
            return Ok(json!({ "declined": true }));
        }
        if once {
            let kept = self.once.add_since(
                generation,
                &root.id,
                bot.as_deref(),
                crate::reach::Grant {
                    host: address,
                    port,
                    internet: place == crate::reach::Where::Internet,
                },
            );
            if !kept {
                return Err(Refusal::new(
                    "stale",
                    "this computer or that folder changed since it asked: ask again",
                )
                .into());
            }
            self.audit.append(&entry);
            return Ok(json!({ "allowed": true }));
        }
        let id = root.id.clone();
        let root_path = root.path.clone();
        // The pairing the question was asked under, when the app named it,
        // else the one checked above: the edit refuses any other.
        let paired_now = match device.clone() {
            Some(device) => Some(device),
            None => self
                .config
                .lock()
                .await
                .server
                .as_ref()
                .map(|s| s.device_id.clone()),
        };
        self.edit_config(move |config, _| {
            // Checked again in the same edit: commands stopped or the loan
            // withdrawn meanwhile are never given back by this answer.
            if config.server.as_ref().map(|s| s.device_id.clone()) != paired_now {
                anyhow::bail!("this computer was paired again since it asked: ask again");
            }
            let index = crate::roots::find_root(config, &id)?;
            let current = &config.roots[index];
            if current.path != root_path
                || !current.runs_commands()
                || bot.as_deref().is_some_and(|b| current.loan(b).is_none())
            {
                anyhow::bail!("that folder changed since it asked: ask again");
            }
            match place {
                crate::reach::Where::ThisComputer => {
                    crate::roots::set_local_services(config, &id, true)
                }
                crate::reach::Where::LocalNetwork => {
                    crate::roots::set_reach(config, &id, &format!("{address}:{port}"), true)
                }
                crate::reach::Where::Internet => {
                    crate::roots::set_commands_reaching(config, &id, true, true, None)
                }
            }
        })
        .await?;
        self.audit.append(&entry);
        self.reload().await?;
        Ok(json!({ "allowed": true }))
    }

    async fn set_bot(
        &self,
        which: String,
        bot: String,
        name: Option<String>,
        lent: bool,
        unattended: bool,
        // A bot's request this answers: it still needs the loan it asked
        // about, checked in the same edit, so a loan withdrawn meanwhile
        // is never lent again by it.
        answering: Option<crate::unattended_asks::Ask>,
    ) -> Result<Value> {
        let id = bot.clone();
        let root = self
            .edit_config(move |config, _| {
                if let Some(ask) = &answering
                    && !crate::unattended_asks::open(config, ask)
                {
                    anyhow::bail!(
                        "bot {} isn't waiting for an answer about {} any more",
                        ask.bot,
                        ask.root
                    );
                }
                crate::roots::set_bot(config, &which, &bot, name.as_deref(), lent, unattended)
            })
            .await?;
        let mut entry = AuditEntry::event(if lent {
            "root_bot_lent"
        } else {
            "root_bot_withdrawn"
        });
        let unattended = root.loan(&id).is_some_and(|loan| loan.unattended);
        entry.detail = Some(format!(
            "{} ({}) to bot {id}{}",
            root.id,
            root.label,
            if unattended {
                ", its commands unattended"
            } else {
                ""
            }
        ));
        self.audit.append(&entry);
        self.reload().await?;
        Ok(json!({ "root": root }))
    }

    /// The person's yes to a bot's request for Claude Code in a folder lent
    /// to it: what `cww coding allow` does, if the request is still open.
    async fn give_claude_code(
        &self,
        which: String,
        bot: String,
        answering: crate::unattended_asks::Ask,
    ) -> Result<Value> {
        let id = bot.clone();
        let root = self
            .edit_config(move |config, _| {
                if !crate::unattended_asks::open(config, &answering) {
                    anyhow::bail!(
                        "bot {} isn't waiting for an answer about {} any more",
                        answering.bot,
                        answering.root
                    );
                }
                crate::roots::set_bot_claude_code(config, &which, &bot, true)
            })
            .await?;
        let mut entry = AuditEntry::event("root_bot_claude_code_allowed");
        entry.detail = Some(format!("{} ({}) for bot {id}", root.id, root.label));
        self.audit.append(&entry);
        self.reload().await?;
        Ok(json!({ "root": root }))
    }

    /// The person's Allow in the app's dialog (docs/coding-computers.md, "One
    /// yes"): each thing `cww coding setup` asks one by one, at once.
    #[allow(clippy::too_many_arguments)]
    async fn coding_allow(
        &self,
        root: Option<String>,
        folder: Option<PathBuf>,
        bot: String,
        name: Option<String>,
        agent: crate::coding::Agent,
        owner: Option<String>,
        repository: Option<String>,
    ) -> Result<Value> {
        let (id, audited) = (bot.clone(), owner.clone());
        // What the repository's code reaches, read by the runner from its
        // mirror (never the window's word): the yes gives it.
        let needs = match repository {
            Some(repository) => self
                .runner
                .coding_look(Some(repository))
                .await
                .ok()
                .and_then(|look| look.needs),
            None => None,
        };
        let reach = needs
            .as_ref()
            .map(crate::coding::needs::reach_entries)
            .unwrap_or_default();
        let root = self
            .edit_config(move |config, paths| {
                let which = match (root, folder) {
                    (Some(root), _) => root,
                    (None, Some(folder)) => {
                        let canonical = crate::roots::canonical(&folder)?;
                        match config.roots.iter().find(|r| r.path == canonical) {
                            Some(found) => found.id.clone(),
                            None => {
                                crate::roots::add_root(
                                    config,
                                    paths,
                                    crate::roots::NewRoot {
                                        path: &canonical,
                                        label: None,
                                        i_know: false,
                                        follow_symlinks: false,
                                        writable: false,
                                    },
                                )?
                                .id
                            }
                        }
                    }
                    (None, None) => anyhow::bail!("no folder to share"),
                };
                crate::roots::set_writable(config, &which, true, false)?;
                // Local services always, and the internet, which the coding
                // agents need to reach their own service (and installs).
                crate::roots::set_commands_reaching(config, &which, true, true, Some(true))?;
                for address in &reach {
                    crate::roots::set_reach(config, &which, address, true)?;
                }
                let unattended = config
                    .root(&which)
                    .and_then(|r| r.loan(&bot))
                    .is_some_and(|loan| loan.unattended);
                crate::roots::set_bot(config, &which, &bot, name.as_deref(), true, unattended)?;
                crate::roots::set_bot_agent(config, &which, &bot, agent, true)?;
                if let Some(owner) = &owner {
                    crate::roots::add_bot_owner(config, &which, &bot, owner)?;
                }
                config.root(&which).cloned().context("the folder")
            })
            .await?;
        let mut entry = AuditEntry::event("root_bot_coding_allowed");
        entry.detail = Some(format!(
            "{} ({}) for bot {id}: {}{}",
            root.id,
            root.label,
            agent.key(),
            audited
                .map(|owner| format!(", repositories of {owner}"))
                .unwrap_or_default()
        ));
        self.audit.append(&entry);
        self.reload().await?;
        Ok(json!({ "root": { "id": root.id, "label": root.label } }))
    }

    /// The system's printers beside what's allowed on each, and the pages
    /// left today, for this computer's own windows.
    async fn printers(&self) -> Result<Value> {
        let (system, pages_left) = self.runner.printers().await.map_err(command_refusal)?;
        let config = self.config.lock().await;
        Ok(json!({
            "system": system,
            "printers": config.printers,
            "pages_left_today": pages_left,
            "pages_per_day": config.limits.print_pages_per_day,
        }))
    }

    async fn add_printer(
        &self,
        queue: String,
        label: Option<String>,
        chats: bool,
    ) -> Result<Value> {
        let (system, _) = self.runner.printers().await.map_err(command_refusal)?;
        let printer = self
            .edit_config(move |config, _| {
                crate::printing::settings::add(config, &system, &queue, label.as_deref(), chats)
            })
            .await?;
        let mut entry = AuditEntry::event("printer_allowed");
        entry.detail = Some(format!(
            "{} ({}){}",
            printer.id,
            printer.label,
            if printer.chats { ", for chats" } else { "" }
        ));
        self.audit.append(&entry);
        self.reload().await?;
        Ok(json!({ "printer": printer }))
    }

    async fn remove_printer(&self, which: String) -> Result<Value> {
        let printer = self
            .edit_config(move |config, _| crate::printing::settings::remove(config, &which))
            .await?;
        let mut entry = AuditEntry::event("printer_removed");
        entry.detail = Some(format!("{} ({})", printer.id, printer.label));
        self.audit.append(&entry);
        self.reload().await?;
        Ok(json!({ "printer": printer }))
    }

    async fn set_printer_bot(
        &self,
        which: String,
        bot: String,
        name: Option<String>,
        lent: bool,
        unattended: bool,
    ) -> Result<Value> {
        let id = bot.clone();
        let printer = self
            .edit_config(move |config, _| {
                crate::printing::settings::set_bot(
                    config,
                    &which,
                    &bot,
                    name.as_deref(),
                    lent,
                    unattended,
                )
            })
            .await?;
        let mut entry = AuditEntry::event(if lent {
            "printer_bot_lent"
        } else {
            "printer_bot_withdrawn"
        });
        let unattended = printer.loan(&id).is_some_and(|loan| loan.unattended);
        entry.detail = Some(format!(
            "{} ({}) to bot {id}{}",
            printer.id,
            printer.label,
            if unattended { ", unattended" } else { "" }
        ));
        self.audit.append(&entry);
        self.reload().await?;
        Ok(json!({ "printer": printer }))
    }

    /// Give a folder a read budget of its own, or take it away. Only this
    /// computer's user can: the request comes over the control channel.
    async fn set_read_budget(&self, which: String, budget: Option<usize>) -> Result<Value> {
        let root = self
            .edit_config(move |config, _| crate::roots::set_read_budget(config, &which, budget))
            .await?;
        let mut entry = AuditEntry::event("root_read_budget_set");
        entry.detail = Some(match root.read_budget {
            Some(budget) => format!(
                "{} ({}) to {budget} characters an hour",
                root.id, root.label
            ),
            None => format!("{} ({}) to the shared budget", root.id, root.label),
        });
        self.audit.append(&entry);
        self.reload().await?;
        Ok(json!({ "root": root }))
    }

    async fn remove_root(
        &self,
        which: String,
        via: Option<crate::control::ChangeSource>,
        bots: Option<Vec<String>>,
    ) -> Result<Value> {
        // The removal is saved first, then the folder's list deleted.
        let (root, config) = self
            .edit_config(move |config, _| {
                // In the same edit as the removal: a bot lent it after the
                // person was asked keeps it.
                if let Some(expected) = bots {
                    let lent = crate::roots::find(config, &which)?;
                    if !crate::roots::lent_to_exactly(lent, &expected) {
                        anyhow::bail!(
                            "the bots this folder is lent to changed since you were asked; ask again"
                        );
                    }
                }
                let root = remove_root(config, &which)?;
                config.folder_env.retain(|id| id != &root.id);
                Ok((root, config.clone()))
            })
            .await?;
        {
            let (paths, id) = (self.paths.clone(), root.id.clone());
            let _ = tokio::task::spawn_blocking(move || {
                crate::commands::env::delete_logged(&config, &paths, &id);
            })
            .await;
        }
        let mut entry = AuditEntry::event("root_removed");
        entry.detail = Some(format!("{} ({})", root.id, root.label));
        entry.via = via.map(|via| via.key().to_string());
        self.audit.append(&entry);
        self.reload().await?;
        Ok(json!({ "root": root }))
    }

    async fn suggested_roots(&self) -> Value {
        let config = self.config.lock().await.clone();
        let suggestions: Vec<Value> = crate::paths::documents_dir()
            .into_iter()
            .map(|path| {
                let real = path.canonicalize().ok();
                let shared = config
                    .roots
                    .iter()
                    .any(|r| Some(&r.path) == real.as_ref() || r.path == path);
                json!({
                    "path": path,
                    "label": "Documents",
                    "exists": path.is_dir(),
                    "shared": shared,
                })
            })
            .collect();
        json!({ "suggestions": suggestions })
    }

    /// Cache failures never stop a live read. The device key is used
    /// only to derive a separate key for this pairing and server.
    async fn open_chat_cache(
        &self,
        key: Arc<crate::auth::key::DeviceKey>,
        origin: String,
    ) -> Option<Arc<ChatCache>> {
        let Some(limits) = self.config.lock().await.chat_cache.limits() else {
            self.close_chat_cache(true).await;
            return None;
        };
        let dir = crate::chat_cache::dir(&self.paths);
        let opened =
            tokio::task::spawn_blocking(move || ChatCache::open(&dir, &key, &origin, limits)).await;
        match opened {
            Ok(Ok(cache)) => Some(Arc::new(cache)),
            Ok(Err(e)) => {
                tracing::warn!("can't open the chat cache: {e:#}");
                None
            }
            Err(e) => {
                tracing::warn!("chat cache task failed: {e}");
                None
            }
        }
    }

    async fn close_chat_cache(&self, delete: bool) {
        let cache = self.chats.cache();
        self.chats.set_cache(None);
        let paths = self.paths.clone();
        let _ = tokio::task::spawn_blocking(move || {
            if let Some(cache) = cache {
                if delete {
                    cache.purge();
                } else {
                    cache.close();
                }
            } else if delete && let Err(e) = crate::chat_cache::purge_dir(&paths) {
                tracing::warn!("can't remove offline copies: {e}");
            }
        })
        .await;
    }

    /// Run one chat API call on a blocking thread, as this device.
    async fn chat<F>(&self, call: F) -> Result<Value>
    where
        F: FnOnce(&ChatClient) -> Result<Value> + Send + 'static,
    {
        let client = self.chat_client.lock().await.clone().ok_or_else(|| {
            Refusal::new(
                "not_paired",
                "This computer isn't paired with Chat with Work. Pair it with cww login.",
            )
        })?;
        tokio::task::spawn_blocking(move || call(&client)).await?
    }

    async fn send_question(&self, question: Question) -> Result<Value> {
        let mut question = question;
        question.text = question.text.trim().to_string();
        // Files can go without a word, as in the composer.
        if question.text.is_empty() && question.attachments.is_empty() {
            return Err(Refusal::new("invalid", "Write a question first").into());
        }
        if question.text.chars().count() > MAX_QUESTION_CHARS {
            return Err(Refusal::new(
                "invalid",
                format!("Questions can be at most {MAX_QUESTION_CHARS} characters"),
            )
            .into());
        }
        if let Some(chat) = &question.chat {
            chat_number(chat)?;
        }
        if let Some(model) = &question.model {
            plain_token(model, 200, "model")?;
        }
        if question.attachments.len() > MAX_ATTACHMENTS {
            return Err(Refusal::new(
                "invalid",
                format!("A question can carry at most {MAX_ATTACHMENTS} files"),
            )
            .into());
        }
        for attachment in &question.attachments {
            plain_token(attachment, 2048, "attachment")?;
        }
        self.chat(move |client| client.send(&question)).await
    }

    /// Sends a scan the desktop app made: into a new chat (an upload, then
    /// the chat), or to a bot's trigger.
    #[allow(clippy::too_many_arguments)]
    async fn send_scan(
        &self,
        destination: crate::scans::Destination,
        filename: String,
        data: String,
        pages: u32,
        scan_id: String,
        scanner: Option<String>,
        message: Option<String>,
    ) -> Result<Value> {
        use crate::scans::{Destination, MAX_MESSAGE_CHARS, Scan};
        let upload = decode_upload(filename, Some("application/pdf".into()), data)?;
        let scan = Scan {
            filename: upload.filename,
            pdf: upload.data,
            pages,
            scan_id,
            scanner,
        }
        .check()?;
        match destination {
            Destination::Chat { project } => {
                let text = message.unwrap_or_default().trim().to_string();
                if text.chars().count() > MAX_MESSAGE_CHARS {
                    return Err(Refusal::new(
                        "invalid",
                        format!("Say it in at most {MAX_MESSAGE_CHARS} characters"),
                    )
                    .into());
                }
                self.chat(move |client| {
                    let uploaded = client.upload(&Upload {
                        filename: scan.filename,
                        content_type: "application/pdf".into(),
                        data: scan.pdf,
                    })?;
                    let signed_id = uploaded["signed_id"]
                        .as_str()
                        .ok_or_else(|| {
                            Refusal::new("unsupported", "The server didn't take the scan")
                        })?
                        .to_string();
                    client.send(&Question {
                        text,
                        project,
                        attachments: vec![signed_id],
                        ..Question::default()
                    })
                })
                .await
            }
            Destination::Trigger { id } => {
                self.chat(move |client| client.send_scan(id, &scan)).await
            }
        }
    }

    /// Upload a file a client read for a question.
    async fn upload(
        &self,
        filename: String,
        content_type: Option<String>,
        data: String,
    ) -> Result<Value> {
        let upload = decode_upload(filename, content_type, data)?;
        self.chat(move |client| client.upload(&upload)).await
    }

    /// Load config.toml, change it with `edit`, and save it, one request at
    /// a time: two requests editing at once would each save over the
    /// other's change.
    ///
    /// A control request's edit keeps the order it was asked in (its
    /// [`ASKED`] ticket): one that would widen a shared folder that a
    /// request asked after it already changed, or named, is refused
    /// (`stale`). Any other edit counts as asked now, about no folder.
    async fn edit_config<T: Send + 'static>(
        &self,
        edit: impl FnOnce(&mut Config, &Paths) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let (asked, folder) = ASKED
            .try_with(Clone::clone)
            .unwrap_or_else(|_| (self.change_order.ticket(), None));
        let _editing = self.config_edits.lock().await;
        let paths = self.paths.clone();
        let order = Arc::clone(&self.change_order);
        tokio::task::spawn_blocking(move || {
            order.edit(&paths, asked, folder.as_deref(), |config| {
                edit(config, &paths)
            })
        })
        .await?
        .map_err(|e| match e.downcast::<crate::roots::Stale>() {
            Ok(stale) => Refusal::new("stale", stale.to_string()).into(),
            Err(e) => e,
        })
    }

    fn configure_browser(&self, config: &Config) {
        if self.organization.is_none() && config.browser.enabled {
            crate::browsing::engine::prewarm(self.shutdown.clone());
        }
        self.browser.configure(
            crate::browsing::settings::policy(config),
            crate::browsing::bridge::origins(&config.browser.extension_ids),
            config
                .browser
                .bots
                .iter()
                .map(|loan| loan.id.clone())
                .collect(),
        );
    }

    /// Change the browser settings in `config.toml`, write `event` to the
    /// audit log, and reload: the extension hears the new rules at once,
    /// and turning the browser on or off reconnects for a new tool list.
    async fn edit_browser(
        &self,
        event: &str,
        detail: Option<String>,
        edit: impl FnOnce(&mut Config) -> Result<()> + Send + 'static,
    ) -> Result<Value> {
        self.edit_config(move |config, _| edit(config)).await?;
        let mut entry = AuditEntry::event(event);
        entry.detail = detail;
        self.audit.append(&entry);
        self.reload().await?;
        Ok(self.browser_json().await)
    }

    async fn browser_json(&self) -> Value {
        let config = self.config.lock().await.browser.clone();
        json!({ "browser": crate::browsing::settings::status(&config, self.browser.extension()) })
    }

    async fn set_paused(&self, paused: bool) -> Result<()> {
        self.paused.store(paused, Ordering::SeqCst);
        // Edited on disk, not saved from memory: a folder just added may
        // not be in memory until its reload.
        self.edit_config(move |config, _| {
            config.paused = paused;
            Ok(())
        })
        .await?;
        self.config.lock().await.paused = paused;
        let config = self.config.lock().await.clone();
        self.configure_browser(&config);
        // Commands stop with the computer.
        if paused {
            self.runner.prune().await;
        }
        self.audit.append(&AuditEntry::event(if paused {
            "paused"
        } else {
            "resumed"
        }));
        self.changes.bump();
        Ok(())
    }

    /// The commands this computer ran, each with its folder's label.
    async fn commands_json(&self) -> Result<Value> {
        let list = self.runner.list().await.map_err(command_refusal)?;
        let config = self.config.lock().await.clone();
        let commands: Vec<Value> = list
            .into_iter()
            .map(|summary| {
                let folder = config
                    .roots
                    .iter()
                    .find(|r| r.id == summary.root)
                    .map_or_else(|| summary.root.clone(), |r| r.label.clone());
                let mut value = serde_json::to_value(&summary).unwrap_or_default();
                value["folder"] = Value::String(folder);
                value
            })
            .collect();
        Ok(json!({ "commands": commands }))
    }

    async fn status_json(&self) -> Value {
        let config = self.config.lock().await.clone();
        let reader = Arc::clone(&self.reader);
        let roots = tokio::task::spawn_blocking(move || reader.roots())
            .await
            .unwrap_or_default();
        let roots: Vec<Value> = roots
            .into_iter()
            .map(|r| {
                let configured = config.root(&r.id);
                let path = configured.map(|c| c.path.display().to_string());
                let mut v = serde_json::to_value(&r).unwrap_or_default();
                v["local_path"] = json!(path);
                v["bots"] = json!(configured.map(|c| c.bots.clone()).unwrap_or_default());
                // This computer's own clients only: never in `roots`.
                v["reach"] = json!(configured.map(|c| c.reach.clone()).unwrap_or_default());
                v
            })
            .collect();
        json!({
            "protocol": PROTOCOL_VERSION,
            "version": env!("CARGO_PKG_VERSION"),
            "platform": std::env::consts::OS,
            "pid": std::process::id(),
            "connection": self.status.get(),
            "paired": config.server.is_some(),
            "chat_only": self.organization.is_some(),
            "account": self.organization.as_ref().map(|context| &context.profile.account),
            "sandbox": crate::sandbox::status(),
            "config_file": self.paths.config_file(),
            "audit_file": self.paths.audit_file(),
            "server": config.server.as_ref().map(|s| &s.url),
            "device_id": config.server.as_ref().map(|s| &s.device_id),
            "proxy": proxy_info(&config),
            "paused": self.paused.load(Ordering::SeqCst),
            "roots": roots,
            "printers": config.printers,
            "browser": crate::browsing::settings::status(&config.browser, self.browser.extension()),
            "commands": commands_host(&config),
            "unattended_asks": self.asks_json().await,
            // `roots_commands` takes `with_changes` (CONTROL.md).
            "commands_with_changes": true,
        })
    }

    async fn label_root(&self, which: String, label: String) -> Result<Value> {
        let label = label.trim().to_string();
        if label.is_empty() {
            bail!("the label can't be empty");
        }
        if label.chars().count() > 80 {
            bail!("the label is longer than 80 characters");
        }
        let root = self
            .edit_config(move |config, _| {
                let root = config
                    .roots
                    .iter_mut()
                    .find(|r| r.id == which)
                    .with_context(|| format!("no shared folder has the ID {which:?}"))?;
                root.label = label;
                Ok(root.clone())
            })
            .await?;
        let mut entry = AuditEntry::event("root_labeled");
        entry.detail = Some(format!("{} ({})", root.id, root.label));
        self.audit.append(&entry);
        self.reload().await?;
        Ok(json!({ "root": root }))
    }

    async fn edit_exclusion(
        &self,
        previous: Option<String>,
        pattern: Option<String>,
    ) -> Result<Value> {
        let event = match (&previous, &pattern) {
            (None, _) => "exclusion_added",
            (_, None) => "exclusion_removed",
            _ => "exclusion_changed",
        };
        self.edit_config(move |config, _| {
            crate::exclusions::edit(&mut config.deny, previous.as_deref(), pattern.as_deref())
        })
        .await?;
        // No patterns in the event: the local settings show the resulting list.
        self.audit.append(&AuditEntry::event(event));
        self.reload().await?;
        Ok(self.deny().await)
    }

    async fn deny(&self) -> Value {
        let config = self.config.lock().await.clone();
        let removed = &config.deny.remove;
        let builtin: Vec<&str> = DEFAULT_DENY
            .iter()
            .copied()
            .filter(|p| {
                !removed
                    .iter()
                    .any(|r| r.eq_ignore_ascii_case(p.trim_end_matches('/')))
            })
            .collect();
        let own: Vec<PathBuf> = self
            .paths
            .all_dirs()
            .iter()
            .map(|p| p.to_path_buf())
            .collect();
        let never_changed = crate::policy::never_changed(&config.deny.remove);
        json!({
            "builtin": builtin,
            "never_changed": never_changed,
            "extra": config.deny.extra,
            "removed": removed,
            "own_dirs": own,
            "allow_hardlinks": config.deny.allow_hardlinks,
            "config_file": self.paths.config_file(),
        })
    }
}

/// The proxy the tunnel uses for the paired server, without its password.
/// `null` for a direct connection, or when the setting is invalid (the
/// connection's `last_error` says why).
fn proxy_info(config: &Config) -> Option<crate::proxy::ProxyInfo> {
    let server = crate::auth::client::ServerUrl::parse(&config.server.as_ref()?.url).ok()?;
    crate::proxy::for_server(config.proxy.as_deref(), &server)
        .ok()
        .flatten()
        .map(|p| p.info())
}

tokio::task_local! {
    /// When the control request being answered arrived, and the folder it
    /// names, if any: its edits of config.toml keep that order
    /// (`Daemon::edit_config`).
    static ASKED: (crate::roots::Ticket, Option<String>);
}

impl ControlHandler for Daemon {
    fn events(&self) -> Option<broadcast::Receiver<ControlEvent>> {
        Some(self.events.subscribe())
    }

    fn browser(&self) -> Option<Arc<crate::browsing::bridge::Bridge>> {
        self.organization
            .is_none()
            .then(|| Arc::clone(&self.browser))
    }

    async fn initial_status(&self) -> Option<Value> {
        Some(self.status_json().await)
    }

    fn answering_asks(&self, on: bool) {
        if on {
            self.answering.fetch_add(1, Ordering::SeqCst);
        } else if self.answering.fetch_sub(1, Ordering::SeqCst) == 1 {
            // The last app went: a request it didn't answer gets a notice.
            self.asks.wake();
        }
    }

    async fn watch_chat(&self, chat: &str) -> Result<()> {
        chat_number(chat)?;
        if self.chat_client.lock().await.is_none() {
            return Err(Refusal::new(
                "not_paired",
                "This computer isn't paired with Chat with Work. Pair it with cww login.",
            )
            .into());
        }
        self.chats.watch(chat);
        Ok(())
    }

    fn unwatch_chat(&self, chat: &str) {
        self.chats.unwatch(chat);
    }

    async fn watch_chats(&self) -> Result<()> {
        if self.chat_client.lock().await.is_none() {
            return Err(Refusal::new(
                "not_paired",
                "This computer isn't paired with Chat with Work. Pair it with cww login.",
            )
            .into());
        }
        self.chats.watch_list();
        Ok(())
    }

    fn unwatch_chats(&self) {
        self.chats.unwatch_list();
    }

    async fn handle(&self, request: ControlRequest) -> Result<Value> {
        // Taken as it arrives, before anything it does can stall.
        let asked = self.change_order.ticket();
        let folder = match &request {
            ControlRequest::RootsRemove { root, .. }
            | ControlRequest::RootsWritable { root, .. }
            | ControlRequest::RootsCommands { root, .. }
            | ControlRequest::RootsLocalServices { root, .. }
            | ControlRequest::RootsReach { root, .. }
            | ControlRequest::RootsReachAnswer { root, .. }
            | ControlRequest::RootsBot { root, .. }
            | ControlRequest::RootsUnattendedAnswer { root, .. } => Some(root.clone()),
            ControlRequest::CodingAllow { root, folder, .. } => root
                .clone()
                .or_else(|| folder.as_ref().map(|f| f.to_string_lossy().into_owned())),
            _ => None,
        };
        ASKED
            .scope((asked, folder), self.answer_control(request))
            .await
    }
}

impl Daemon {
    async fn answer_control(&self, request: ControlRequest) -> Result<Value> {
        if self.organization.is_some()
            && matches!(
                request,
                ControlRequest::RootsAdd { .. }
                    | ControlRequest::RootsRemove { .. }
                    | ControlRequest::RootsWritable { .. }
                    | ControlRequest::RootsCommands { .. }
                    | ControlRequest::RootsLocalServices { .. }
                    | ControlRequest::RootsReach { .. }
                    | ControlRequest::RootsReachAnswer { .. }
                    | ControlRequest::RootsBot { .. }
                    | ControlRequest::CodingAllow { .. }
                    | ControlRequest::CodingLook { .. }
                    | ControlRequest::PlansAllow { .. }
                    | ControlRequest::Plans { .. }
                    | ControlRequest::Printers
                    | ControlRequest::PrintersAdd { .. }
                    | ControlRequest::PrintersRemove { .. }
                    | ControlRequest::PrintersBot { .. }
                    | ControlRequest::RootsReadBudget { .. }
                    | ControlRequest::RootsLabel { .. }
                    | ControlRequest::Pause
                    | ControlRequest::Resume
                    | ControlRequest::SuggestedRoots
                    | ControlRequest::Deny
                    | ControlRequest::DenyExtra { .. }
                    | ControlRequest::Browser
                    | ControlRequest::BrowserTools
                    | ControlRequest::BrowserCall { .. }
                    | ControlRequest::BrowserEnabled { .. }
                    | ControlRequest::BrowserSite { .. }
                    | ControlRequest::BrowserAskBeforeActions { .. }
                    | ControlRequest::BrowserAllSites { .. }
                    | ControlRequest::BrowserBlockedSite { .. }
                    | ControlRequest::BrowserChanges { .. }
                    | ControlRequest::BrowserScripts { .. }
                    | ControlRequest::BrowserStopped { .. }
                    | ControlRequest::BrowserBot { .. }
            )
        {
            return Err(Refusal::new(
                "chat_only",
                "Manage shared folders from this computer's folder settings.",
            )
            .into());
        }
        match request {
            ControlRequest::Hello => Ok(json!({
                "protocol": PROTOCOL_VERSION,
                "version": env!("CARGO_PKG_VERSION"),
                "platform": std::env::consts::OS,
                "pid": std::process::id(),
            })),
            ControlRequest::Status => Ok(self.status_json().await),
            ControlRequest::NotificationStatus => {
                Ok(serde_json::to_value(self.notifications.status())?)
            }
            ControlRequest::NotificationPermission { request } => {
                self.notifications.permission(request)?;
                Ok(serde_json::to_value(self.notifications.status())?)
            }
            ControlRequest::NotificationView {
                session,
                account,
                chat,
                visible,
            } => {
                self.notifications.view(session, account, chat, visible)?;
                Ok(json!({}))
            }
            ControlRequest::Pause => {
                self.set_paused(true).await?;
                Ok(json!({ "paused": true }))
            }
            ControlRequest::Resume => {
                self.set_paused(false).await?;
                Ok(json!({ "paused": false }))
            }
            ControlRequest::Reload => {
                self.reload().await?;
                // A worker restarting for a new sandbox stops what it runs,
                // and answers nothing until the next one is up: say so, so a
                // client waits for it (`cww coding setup` does).
                Ok(json!({ "restarting": RESTART_FOR_SANDBOX.load(Ordering::SeqCst) }))
            }
            ControlRequest::Shutdown => {
                let mut entry = AuditEntry::event("shutdown_requested");
                entry.detail = Some("over the control channel".into());
                self.audit.append(&entry);
                // Answer first, then stop.
                let shutdown = self.shutdown.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    shutdown.cancel();
                });
                Ok(json!({ "stopping": true }))
            }
            request @ ControlRequest::RootsAdd { .. } => self.add_root(request).await,
            ControlRequest::RootsRemove { root, via, bots } => {
                self.remove_root(root, via, bots).await
            }
            ControlRequest::RootsWritable {
                root,
                writable,
                i_know,
            } => self.set_writable(root, writable, i_know).await,
            ControlRequest::RootsCommands {
                root,
                commands,
                network,
                local_services,
                with_changes,
            } => {
                self.set_commands(root, commands, network, local_services, with_changes)
                    .await
            }
            ControlRequest::RootsLocalServices { root, on } => {
                self.set_local_services(root, on).await
            }
            ControlRequest::RootsReach {
                root,
                address,
                remove,
            } => self.set_reach(root, address, remove).await,
            ControlRequest::RootsReachAnswer {
                root,
                host,
                port,
                bot,
                once,
                allow,
                device,
                path,
                server,
                place,
            } => {
                self.answer_reach(
                    root,
                    host,
                    port,
                    bot,
                    once,
                    allow,
                    Asked {
                        device,
                        path,
                        server,
                        place,
                    },
                )
                .await
            }
            ControlRequest::Printers => self.printers().await,
            ControlRequest::PrintersAdd {
                queue,
                label,
                chats,
            } => self.add_printer(queue, label, chats).await,
            ControlRequest::PrintersRemove { printer } => self.remove_printer(printer).await,
            ControlRequest::PrintersBot {
                printer,
                bot,
                name,
                lent,
                unattended,
            } => {
                self.set_printer_bot(printer, bot, name, lent, unattended)
                    .await
            }
            ControlRequest::RootsBot {
                root,
                bot,
                name,
                lent,
                unattended,
            } => self.set_bot(root, bot, name, lent, unattended, None).await,
            ControlRequest::RootsUnattendedAnswer {
                root,
                bot,
                allow,
                kind,
                asked_at,
            } => self.answer_ask(root, bot, kind, asked_at, allow).await,
            ControlRequest::PlansAllow { agent, bot, allow } => {
                let agent = crate::plans::agent(&agent)
                    .with_context(|| format!("{agent:?} isn't codex or claude"))?;
                self.plans_allow(agent, bot, allow).await
            }
            ControlRequest::Plans { bot } => {
                let plans = self.runner.plans(bot).await.map_err(command_refusal)?;
                Ok(json!({ "plans": plans }))
            }
            ControlRequest::RootsReadBudget { root, read_budget } => {
                self.set_read_budget(root, read_budget).await
            }
            ControlRequest::Browser => Ok(self.browser_json().await),
            ControlRequest::BrowserTools => Ok(json!({
                "tools": self.tool_server().await.local_browser_tools()
            })),
            ControlRequest::BrowserCall {
                tool,
                arguments,
                approved,
            } => {
                let result = self.tool_server().await.call_local_browser(
                    &tool, arguments, approved, crate::auth::key::random_token(16)
                ).await.ok_or_else(|| Refusal::new(
                    "unknown_tool", "This daemon does not offer that browser tool. Use cww browser tools to list available tools."
                ))?;
                Ok(json!({ "result": result }))
            }
            ControlRequest::BrowserEnabled { enabled } => {
                self.edit_browser(
                    if enabled {
                        "browser_enabled"
                    } else {
                        "browser_disabled"
                    },
                    None,
                    move |config| {
                        config.browser.enabled = enabled;
                        Ok(())
                    },
                )
                .await
            }
            ControlRequest::BrowserChanges { changes } => {
                self.edit_browser(
                    if changes {
                        "browser_changes_allowed"
                    } else {
                        "browser_changes_stopped"
                    },
                    None,
                    move |config| {
                        config.browser.changes = changes;
                        Ok(())
                    },
                )
                .await
            }
            ControlRequest::BrowserSite { site, allowed } => {
                let saved = {
                    let mut probe = self.config.lock().await.clone();
                    if allowed {
                        crate::browsing::settings::allow_site(&mut probe, &site)?
                    } else {
                        crate::browsing::settings::disallow_site(&mut probe, &site)?
                    }
                };
                self.edit_browser(
                    if allowed {
                        "browser_site_allowed"
                    } else {
                        "browser_site_removed"
                    },
                    Some(saved),
                    move |config| {
                        if allowed {
                            crate::browsing::settings::allow_site(config, &site).map(drop)
                        } else {
                            crate::browsing::settings::disallow_site(config, &site).map(drop)
                        }
                    },
                )
                .await
            }
            ControlRequest::BrowserAskBeforeActions { ask } => {
                self.edit_browser(
                    if ask {
                        "browser_approvals_required"
                    } else {
                        "browser_automatic_actions_allowed"
                    },
                    None,
                    move |config| {
                        config.browser.ask_before_actions = ask;
                        Ok(())
                    },
                )
                .await
            }
            ControlRequest::BrowserScripts { scripts } => {
                self.edit_browser(
                    if scripts {
                        "browser_scripts_allowed"
                    } else {
                        "browser_scripts_stopped"
                    },
                    None,
                    move |config| {
                        config.browser.scripts = scripts;
                        Ok(())
                    },
                )
                .await
            }
            ControlRequest::BrowserAllSites { all_sites } => {
                self.edit_browser(
                    if all_sites {
                        "browser_all_sites_allowed"
                    } else {
                        "browser_listed_sites_only"
                    },
                    None,
                    move |config| {
                        config.browser.all_sites = all_sites;
                        Ok(())
                    },
                )
                .await
            }
            ControlRequest::BrowserBlockedSite { site, blocked } => {
                let saved = {
                    let mut probe = self.config.lock().await.clone();
                    crate::browsing::settings::block_site(&mut probe, &site, blocked)?
                };
                self.edit_browser(
                    if blocked {
                        "browser_site_blocked"
                    } else {
                        "browser_site_unblocked"
                    },
                    Some(saved),
                    move |config| {
                        crate::browsing::settings::block_site(config, &site, blocked).map(drop)
                    },
                )
                .await
            }
            ControlRequest::BrowserStopped { stopped } => {
                self.edit_browser(
                    if stopped {
                        "browser_stopped"
                    } else {
                        "browser_resumed"
                    },
                    None,
                    move |config| {
                        config.browser.stopped = stopped;
                        Ok(())
                    },
                )
                .await
            }
            ControlRequest::BrowserBot { bot, name, lent } => {
                let detail = Some(format!("bot {bot}"));
                self.edit_browser(
                    if lent {
                        "browser_bot_lent"
                    } else {
                        "browser_bot_withdrawn"
                    },
                    detail,
                    move |config| {
                        crate::browsing::settings::set_bot(config, &bot, name.as_deref(), lent)
                    },
                )
                .await
            }
            ControlRequest::BrowserAttach { .. } => {
                bail!("bad request: browser_attach takes over its connection")
            }
            ControlRequest::Commands => self.commands_json().await,
            ControlRequest::CommandOutput { run, offset, max } => {
                let max = max.unwrap_or(crate::commands::MAX_OUTPUT_CHUNK);
                let output = self
                    .runner
                    .output(&run, offset, max)
                    .await
                    .map_err(command_refusal)?;
                Ok(serde_json::to_value(output)?)
            }
            ControlRequest::CommandStop { run } => {
                let status = self.runner.stop(&run).await.map_err(command_refusal)?;
                let mut entry = AuditEntry::event("command_stopped");
                entry.detail = Some(format!("run {}", status.id));
                self.audit.append(&entry);
                Ok(serde_json::to_value(status)?)
            }
            ControlRequest::CodingCheck {
                root,
                dir,
                command,
                bot,
            } => {
                let mut entry = AuditEntry::event("coding_check");
                entry.path = Some(format!("{root}:{dir}"));
                entry.detail = Some(match &bot {
                    Some(bot) => format!("{command}, for bot {bot}"),
                    None => command.clone(),
                });
                self.audit.append(&entry);
                let taken = self.once.take(&root, bot.as_deref());
                let once = taken.grants();
                let started = self
                    .runner
                    .start(crate::commands::Request {
                        root,
                        dir,
                        command,
                        bot,
                        once,
                    })
                    .await;
                if started.is_err() {
                    self.once.restore(taken);
                }
                let status = match started {
                    Ok(status) => status,
                    Err(refused) => {
                        let mut entry = AuditEntry::event("coding_check");
                        entry.decision = Some(crate::audit::Decision::Denied);
                        entry.code = Some(refused.code.clone());
                        self.audit.append(&entry);
                        return Err(command_refusal(refused));
                    }
                };
                Ok(serde_json::to_value(status)?)
            }
            ControlRequest::CodingLook { bot, repository } => {
                let look = self
                    .runner
                    .coding_look(repository)
                    .await
                    .map_err(command_refusal)?;
                let config = self.config.lock().await;
                let lent = config
                    .roots
                    .iter()
                    .find(|root| root.loan(&bot).is_some() && root.runs_commands());
                let commands = crate::commands::Sandbox::for_host().is_ok();
                Ok(json!({
                    "agents": look.agents,
                    "reaches": look.reaches,
                    "needs": look.needs,
                    "commands": commands,
                    "root": lent.map(|root| json!({
                        "id": root.id,
                        "label": root.label,
                        "unattended": root.loan(&bot).is_some_and(|loan| loan.unattended),
                    })),
                }))
            }
            ControlRequest::CodingAllow {
                root,
                folder,
                bot,
                name,
                agent,
                owner,
                repository,
            } => {
                self.coding_allow(root, folder, bot, name, agent, owner, repository)
                    .await
            }
            ControlRequest::AuditTail { lines } => {
                let path = self.audit.path().to_path_buf();
                let n = lines.unwrap_or(50).min(1000);
                let entries =
                    tokio::task::spawn_blocking(move || crate::audit::tail(&path, n)).await??;
                Ok(json!({ "entries": entries }))
            }
            ControlRequest::SuggestedRoots => Ok(self.suggested_roots().await),
            ControlRequest::Chats => self.chat(|client| client.list()).await,
            ControlRequest::SettingsContext { bot } => {
                self.chat(move |client| client.settings_context(bot.as_deref()))
                    .await
            }
            ControlRequest::NotificationPreferences => {
                self.chat(|client| client.notification_preferences()).await
            }
            ControlRequest::NotificationPreferencesUpdate { preferences } => {
                self.chat(move |client| client.update_notification_preferences(preferences))
                    .await
            }
            ControlRequest::NotificationBrowserLink => {
                self.chat(|client| client.notification_browser_link()).await
            }
            ControlRequest::Workspace { project } => {
                self.chat(move |client| client.workspace(project)).await
            }
            ControlRequest::ServicePause { kind, key, paused } => {
                self.chat(move |client| client.service_pause(kind, &key, paused))
                    .await
            }
            ControlRequest::Instructions { project } => {
                self.chat(move |client| client.instructions(project)).await
            }
            ControlRequest::MemoryPreference { enabled } => {
                self.chat(move |client| client.memory_preference(enabled))
                    .await
            }
            ControlRequest::MemoryForget { id } => {
                self.chat(move |client| client.memory_forget(id)).await
            }
            ControlRequest::InstructionCount { text } => {
                self.chat(move |client| client.instruction_count(&text))
                    .await
            }
            ControlRequest::ComputerRemove { id } => {
                self.chat(move |client| client.computer_remove(id)).await
            }
            ControlRequest::Connectors { query, category } => {
                self.chat(move |client| client.connectors(&query, category.as_deref()))
                    .await
            }
            ControlRequest::ConnectorHandoff {
                key,
                access,
                connection,
            } => {
                self.chat(move |client| {
                    client.connector_handoff(&key, &access, connection.as_deref())
                })
                .await
            }
            ControlRequest::InstructionUpdate {
                project,
                layer,
                change,
            } => {
                self.chat(move |client| client.instruction_update(project, layer, change))
                    .await
            }
            ControlRequest::Chat { chat } => self.chat(move |client| client.show(&chat)).await,
            ControlRequest::ChatSend {
                chat,
                text,
                project,
                model,
                web_search,
                attachments,
                steer,
            } => {
                self.send_question(Question {
                    chat,
                    text,
                    project,
                    model,
                    web_search,
                    attachments,
                    steer,
                })
                .await
            }
            ControlRequest::ChatUnqueue { chat, queued } => {
                self.chat(move |client| client.unqueue(&chat, &queued))
                    .await
            }
            ControlRequest::Models => self.chat(|client| client.models()).await,
            ControlRequest::Decisions => self.chat(|client| client.decisions()).await,
            ControlRequest::Templates { request } => {
                self.chat(move |client| client.templates(&request)).await
            }
            ControlRequest::TemplateUpload {
                target,
                filename,
                content_type,
                data,
            } => {
                let upload = decode_upload(filename, content_type, data)?;
                self.chat(move |client| client.upload_template(&target, &upload))
                    .await
            }
            ControlRequest::ModelPreferences => {
                self.chat(|client| client.model_preferences()).await
            }
            ControlRequest::Schedules { request } => {
                self.chat(move |client| client.schedules(&request)).await
            }
            ControlRequest::People { request } => {
                self.chat(move |client| client.people(&request)).await
            }
            ControlRequest::AccountSettings { request } => {
                self.chat(move |client| client.account_settings(&request))
                    .await
            }
            ControlRequest::ModelPreferencesUpdate { account, model_id } => {
                self.chat(move |client| {
                    client.update_model_preferences(&account, model_id.as_deref())
                })
                .await
            }
            ControlRequest::ChatApprove {
                chat,
                tool_call,
                for_rest_of_chat,
            } => {
                self.chat(move |client| client.approve(&chat, &tool_call, for_rest_of_chat))
                    .await
            }
            ControlRequest::ChatDeny {
                chat,
                tool_call,
                reason,
            } => {
                if reason
                    .as_ref()
                    .is_some_and(|r| r.chars().count() > MAX_REASON_CHARS)
                {
                    return Err(Refusal::new(
                        "invalid",
                        format!("Say it in at most {MAX_REASON_CHARS} characters"),
                    )
                    .into());
                }
                self.chat(move |client| client.deny(&chat, &tool_call, reason.as_deref()))
                    .await
            }
            ControlRequest::ChatUpload {
                filename,
                content_type,
                data,
            } => self.upload(filename, content_type, data).await,
            ControlRequest::ScanDestinations => {
                self.chat(|client| client.scan_destinations()).await
            }
            ControlRequest::ScanSend {
                destination,
                filename,
                data,
                pages,
                scan_id,
                scanner,
                message,
            } => {
                self.send_scan(
                    destination,
                    filename,
                    data,
                    pages,
                    scan_id,
                    scanner,
                    message,
                )
                .await
            }
            ControlRequest::ChatDownload { path } => {
                self.chat(move |client| client.download(&path)).await
            }
            ControlRequest::Dictation => self.chat(|client| client.dictation()).await,
            ControlRequest::Dictate { content_type, data } => {
                use base64::Engine;
                if data.len() > crate::chats::MAX_AUDIO_BYTES.div_ceil(3) * 4 {
                    return Err(Refusal::new("too_large", "Record at most five minutes").into());
                }
                let data = base64::engine::general_purpose::STANDARD
                    .decode(data)
                    .map_err(|_| Refusal::new("invalid", "The recording isn't valid base64"))?;
                let content_type = plain_token(&content_type, 200, "content type")?.to_string();
                self.chat(move |client| {
                    client.dictate(&Upload {
                        filename: "recording".into(),
                        content_type,
                        data,
                    })
                })
                .await
            }
            ControlRequest::ChatRetry { chat, message } => {
                self.chat(move |client| client.retry(&chat, message.as_deref()))
                    .await
            }
            ControlRequest::ChatBranch { chat, message } => {
                self.chat(move |client| client.branch(&chat, message.as_deref()))
                    .await
            }
            ControlRequest::ChatRename { chat, title } => {
                let title = title.trim().to_string();
                if title.is_empty() || title.chars().count() > MAX_TITLE_CHARS {
                    return Err(Refusal::new(
                        "invalid",
                        format!("A title needs 1 to {MAX_TITLE_CHARS} characters"),
                    )
                    .into());
                }
                self.chat(move |client| client.rename(&chat, &title)).await
            }
            ControlRequest::ChatDelete { chat } => {
                self.chat(move |client| client.delete(&chat)).await
            }
            ControlRequest::ChatPin { chat, pinned } => {
                self.chat(move |client| client.pin(&chat, pinned)).await
            }
            ControlRequest::ChatHistory { query, before } => {
                self.chat(move |client| client.history(&query, before.as_deref()))
                    .await
            }
            ControlRequest::ChatMove { chat, project } => {
                self.chat(move |client| client.move_to(&chat, project))
                    .await
            }
            ControlRequest::Projects { request } => {
                self.chat(move |client| client.projects(&request)).await
            }
            ControlRequest::ChatShare { chat } => {
                self.chat(move |client| client.share(&chat)).await
            }
            ControlRequest::ChatUnshare { chat } => {
                self.chat(move |client| client.unshare(&chat)).await
            }
            ControlRequest::ChatAnswer {
                chat,
                tool_call,
                input,
            } => {
                if input.as_ref().is_some_and(|i| !i.is_object()) {
                    return Err(Refusal::new(
                        "bad_request",
                        "bad request: input is the form's fields, by name",
                    )
                    .into());
                }
                self.chat(move |client| client.answer(&chat, &tool_call, input.as_ref()))
                    .await
            }
            ControlRequest::ChatDecline { chat, tool_call } => {
                self.chat(move |client| client.decline(&chat, &tool_call))
                    .await
            }
            ControlRequest::ChatCancel { chat } => {
                self.chat(move |client| client.cancel(&chat)).await
            }
            ControlRequest::ChatAccess => self.chat(|client| client.request_access()).await,
            ControlRequest::Asset { path } => self.chat(move |client| client.asset(&path)).await,
            ControlRequest::RootsLabel { root, label } => self.label_root(root, label).await,
            ControlRequest::Deny => Ok(self.deny().await),
            ControlRequest::DenyExtra { previous, pattern } => {
                self.edit_exclusion(previous, pattern).await
            }
            ControlRequest::Subscribe { .. } => {
                anyhow::bail!("subscribe is handled by the control channel")
            }
        }
    }
}

fn decode_upload(filename: String, content_type: Option<String>, data: String) -> Result<Upload> {
    if data.len() > MAX_UPLOAD_BYTES.div_ceil(3) * 4 {
        return Err(Refusal::new("attachment_refused", "Files can be at most 25 MB").into());
    }
    use base64::Engine;
    let data = base64::engine::general_purpose::STANDARD
        .decode(data.as_bytes())
        .map_err(|_| Refusal::new("bad_request", "bad request: data is not base64"))?;
    if data.is_empty() {
        return Err(Refusal::new("attachment_refused", "That file is empty").into());
    }
    if data.len() > MAX_UPLOAD_BYTES {
        return Err(Refusal::new(
            "attachment_refused",
            format!(
                "Files can be at most {} MB",
                MAX_UPLOAD_BYTES / (1024 * 1024)
            ),
        )
        .into());
    }
    Ok(Upload {
        filename: upload_filename(&filename),
        content_type: match content_type {
            Some(t) => plain_token(&t, 200, "content type")?.to_string(),
            None => "application/octet-stream".into(),
        },
        data,
    })
}

#[cfg(windows)]
async fn wait_for_signal() {
    use tokio::signal::windows::{ctrl_break, ctrl_c, ctrl_close, ctrl_logoff, ctrl_shutdown};
    let (Ok(mut c), Ok(mut brk), Ok(mut close), Ok(mut logoff), Ok(mut shutdown)) = (
        ctrl_c(),
        ctrl_break(),
        ctrl_close(),
        ctrl_logoff(),
        ctrl_shutdown(),
    ) else {
        std::future::pending::<()>().await;
        return;
    };
    tokio::select! {
        _ = c.recv() => {}
        _ = brk.recv() => {}
        _ = close.recv() => {}
        _ = logoff.recv() => {}
        _ = shutdown.recv() => {}
    }
}

#[cfg(unix)]
async fn wait_for_signal() {
    use tokio::signal::unix::{SignalKind, signal};
    let (Ok(mut term), Ok(mut int)) = (
        signal(SignalKind::terminate()),
        signal(SignalKind::interrupt()),
    ) else {
        std::future::pending::<()>().await;
        return;
    };
    tokio::select! {
        _ = term.recv() => {}
        _ = int.recv() => {}
    }
}

/// How long to wait before reading credentials again after the store failed
/// `failures` times in a row: from five seconds up to five minutes, so a
/// keychain that asks the person doesn't ask every few seconds.
fn credentials_retry(failures: u32) -> Duration {
    Duration::from_secs(5u64.saturating_mul(1 << failures.min(6)).min(300))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adding_removing_or_renaming_a_shared_folder_changes_what_roots_lists_reordering_doesnt() {
        let root = |id: &str, label: &str| crate::config::Root {
            bots: Vec::new(),
            id: id.into(),
            label: label.into(),
            path: format!("/tmp/{id}").into(),
            follow_symlinks: false,
            writable: false,
            commands: false,
            network: false,
            local_services: true,
            reach: Vec::new(),
            read_budget: None,
        };
        let config = |roots| Config {
            roots,
            ..Config::default()
        };
        let before = config(vec![root("code", "Code")]);
        for after in [
            config(vec![root("code", "Code"), root("docs", "Docs")]),
            config(Vec::new()),
            config(vec![root("code", "Projects")]),
        ] {
            assert_ne!(shared_roots(&before), shared_roots(&after));
        }
        let both = config(vec![root("code", "Code"), root("docs", "Docs")]);
        let reordered = config(vec![root("docs", "Docs"), root("code", "Code")]);
        assert_eq!(shared_roots(&both), shared_roots(&reordered));
    }

    #[test]
    fn unreadable_credentials_are_retried_ever_more_slowly() {
        assert_eq!(credentials_retry(0), Duration::from_secs(5));
        assert_eq!(credentials_retry(1), Duration::from_secs(10));
        assert_eq!(credentials_retry(5), Duration::from_secs(160));
        assert_eq!(credentials_retry(6), Duration::from_secs(300));
        assert_eq!(credentials_retry(40), Duration::from_secs(300));
    }

    #[test]
    fn uploaded_names_lose_their_directories_and_control_characters() {
        assert_eq!(upload_filename("/home/me/Q3 plan.pdf"), "Q3 plan.pdf");
        assert_eq!(upload_filename(r"C:\Users\me\notes.txt"), "notes.txt");
        assert_eq!(upload_filename("a\r\nb\".txt"), "ab.txt");
        for empty in ["", "..", "/", "\n"] {
            assert_eq!(upload_filename(empty), "file", "{empty:?}");
        }
    }

    #[test]
    fn ids_passed_to_the_server_are_plain() {
        assert!(plain_token("claude-sonnet-4.5", 200, "model").is_ok());
        assert!(plain_token("text/plain", 200, "content type").is_ok());
        for bad in ["", "a b", "a\nb", "x\r\nHost: evil"] {
            assert!(plain_token(bad, 200, "model").is_err(), "{bad:?}");
        }
    }
}

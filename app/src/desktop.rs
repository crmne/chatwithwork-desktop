//! The app: one Tauri event loop for the tray, the web app's window and the
//! settings window, asleep until something happens.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use tauri::ipc::CapabilityBuilder;
use tauri::webview::{PermissionKind, PermissionResponse};
use tauri::{AppHandle, Manager, RunEvent};

use crate::args::{Open, Options};
use crate::control::Client;
use crate::loopback::Callbacks;
use crate::model::{Status, TrayView};
use crate::paths::Paths;
use crate::server::Server;
use crate::tray::{Action, Tray};
use crate::windows::{self, MAIN};

/// What every part of the app shares.
pub struct Desktop {
    app: OnceLock<AppHandle>,
    pub paths: Paths,
    pub client: Client,
    server: Mutex<Server>,
    /// `--server` was given: pairing doesn't move the window elsewhere.
    server_fixed: bool,
    pub callbacks: Callbacks,
    pub account: Arc<dyn crate::pairing::Account>,
    pub pairing: Mutex<Option<crate::pairing::Cancel>>,
    pub download: crate::local::Download,
    /// Where the Chat with Work window was headed when the server couldn't
    /// be reached; the offline page goes there once it can.
    wanted: Mutex<Option<tauri::Url>>,
    status: Mutex<Option<Status>>,
    /// The watcher has reported at least once.
    status_known: AtomicBool,
    tray: Mutex<Option<Tray>>,
    quitting: AtomicBool,
    /// One of the app's questions to the person is showing (computer.rs).
    pub asking: crate::computer::Asking,
    pub preferences: crate::preferences::Panels,
    /// One launch's opening at a time: a link that starts the app on macOS
    /// arrives beside the launch itself, and both would make the window.
    opening: Mutex<()>,
    /// What the web app's pages last heard of this computer, so an audit
    /// entry that changes nothing they see sends them nothing.
    computer_view: Mutex<Option<serde_json::Value>>,
    /// Updating the app by itself (update.rs).
    pub updates: Arc<crate::update::Updates>,
    /// A thread is asking about bots' requests for unattended commands.
    answering_asks: AtomicBool,
    /// Whether the person was asked to connect since the connection was
    /// last fine.
    connect_asked: AtomicBool,
    /// Counts each time the connection is fine again, so a question waiting
    /// from before knows it's out of date.
    connect_episode: std::sync::atomic::AtomicU64,
    /// Not asking, until this computer is connected: the welcome page offers
    /// pairing itself, and a person who disconnected it meant to.
    connect_quiet: AtomicBool,
    /// The requests answered here, kept until the daemon stops listing
    /// them, so a late status that still does never asks again.
    answered_asks: Mutex<std::collections::HashSet<crate::model::UnattendedAsk>>,
}

impl Desktop {
    pub fn app(&self) -> AppHandle {
        self.app.get().expect("the app is running").clone()
    }

    /// The server whose pages the web app's windows show.
    pub fn server(&self) -> Server {
        self.server.lock().expect("server lock").clone()
    }

    /// The daemon's latest status, `None` while it isn't running.
    pub fn status(&self) -> Option<Status> {
        self.status.lock().expect("status lock").clone()
    }

    /// Tells the web app's pages what changed on this computer, if anything
    /// they see did.
    fn tell_pages(&self, app: &AppHandle, status: Option<&Status>) {
        let view = crate::computer::view(status);
        {
            let mut last = self.computer_view.lock().expect("computer view lock");
            if last.as_ref() == Some(&view) {
                return;
            }
            *last = Some(view.clone());
        }
        let script = crate::computer::event(&view);
        let server = self.server();
        for (label, window) in app.webviews() {
            if windows::is_remote_label(&label) && window.url().is_ok_and(|url| server.owns(&url)) {
                let _ = window.eval(&script);
            }
        }
    }

    /// What the settings pages show of the daemon: its status, and its
    /// health as the tray words it.
    pub fn status_json(&self) -> serde_json::Value {
        let status = self.status.lock().expect("status lock");
        let health = crate::model::Health::of(status.as_ref());
        serde_json::json!({
            "known": self.status_known.load(Ordering::SeqCst),
            "status": &*status,
            "health": { "label": health.label(), "tone": health.tone(), "serving": health.is_serving() },
        })
    }

    /// Hands a loopback callback to the page that asked for it, if that
    /// window still shows a page of the server.
    pub fn deliver_callback(&self, label: &str, detail: serde_json::Value) {
        let Some(window) = self.app().get_webview(label) else {
            return;
        };
        if window.url().is_ok_and(|url| self.server().owns(&url)) {
            let _ = window.eval(crate::bridge::callback_event(&detail));
            let _ = window.window().set_focus();
        }
    }

    pub fn set_wanted(&self, url: tauri::Url) {
        *self.wanted.lock().expect("wanted lock") = Some(url);
    }

    pub fn take_wanted(&self) -> Option<tauri::Url> {
        self.wanted.lock().expect("wanted lock").take()
    }

    /// An update's state changed: the settings hear it, and the tray
    /// offers Restart to Update while one is ready, or Update to X.Y.Z…
    /// while a package manager has one this copy hasn't dismissed.
    pub fn update_changed(&self) {
        let app = self.app();
        crate::windows::tell_settings(&app, "update", self.updates.view());
        let ready = self.updates.ready();
        // For end-to-end tests on machines driven over SSH, where nobody
        // clicks: install a downloaded, verified update at once.
        if ready.is_some() && std::env::var_os("CWW_UPDATE_INSTALL_WHEN_READY").is_some() {
            let desktop = app.state::<Arc<Desktop>>().inner().clone();
            std::thread::spawn(move || desktop.restart_to_update());
        }
        let banner_app = app.clone();
        std::thread::spawn(move || crate::banner::sync(&banner_app));
        let tray_app = app.clone();
        let _ = app.run_on_main_thread(move || {
            let desktop = tray_app.state::<Arc<Desktop>>();
            // Read here, on the main thread, so a later change always wins.
            let entry = desktop
                .updates
                .ready()
                .map(crate::tray::UpdateEntry::Restart)
                .or_else(|| {
                    desktop
                        .updates
                        .available()
                        .map(crate::tray::UpdateEntry::Available)
                });
            if let Some(tray) = desktop.tray.lock().expect("tray lock").as_mut() {
                tray.set_update(&tray_app, entry);
            }
        });
    }

    /// Turns installing updates by themselves on or off (app.json).
    pub fn set_installs_updates(&self, on: bool) -> std::io::Result<()> {
        crate::state::AppState::update(&self.paths, |state| state.automatic_updates = Some(on))?;
        self.updates.set_installs_updates(on);
        self.update_changed();
        Ok(())
    }

    /// Hides the notice and banner of the release they show until the next
    /// version, remembered in app.json.
    pub fn dismiss_update(&self, shown: &str) {
        // The version on the card, and only while it's still the one shown;
        // saved first, so a failed save doesn't hide it for this session only.
        if self.updates.banner_version().as_deref() != Some(shown) {
            return;
        }
        let shown = shown.to_owned();
        let saved = crate::state::AppState::update(&self.paths, |state| {
            state.dismissed_update = Some(shown.clone());
        });
        if let Err(e) = saved {
            log::warn!("couldn't save the dismissed update: {e}");
            return;
        }
        self.updates.dismiss(&shown);
        self.update_changed();
    }

    /// Installs the downloaded update: its helper waits for the app to
    /// quit, installs it and starts the new version.
    pub fn restart_to_update(&self) -> Result<(), String> {
        let relaunch = crate::update::relaunch_arguments(windows::any_open(&self.app()));
        let result = self.updates.restart(relaunch);
        match &result {
            Ok(()) => self.quit(),
            Err(e) => {
                log::warn!("{e}");
                self.update_changed();
            }
        }
        result
    }

    /// Asks the person about each bot's request to run its commands
    /// unattended (PROTOCOL.md 7.2.1, `ask_unattended`), one at a time and
    /// after any other question of the app's, in a dialog the app draws.
    /// Its words come from this computer's names for the bot and the
    /// folder. Allow does what sharing with unattended commands does; Not
    /// now drops the request. Only this dialog, the CLI and the control
    /// channel answer; pages can't.
    fn answer_asks(self: &Arc<Self>) {
        if self.answering_asks.swap(true, Ordering::SeqCst) {
            return;
        }
        let desktop = Arc::clone(self);
        let spawned = std::thread::Builder::new()
            .name("cww-unattended-asks".into())
            .spawn(move || {
                loop {
                    let next = desktop.status().and_then(|status| {
                        let mut answered = desktop.answered_asks.lock().expect("answered asks");
                        // Forget those the daemon no longer lists.
                        answered.retain(|ask| status.unattended_asks.contains(ask));
                        status
                            .unattended_asks
                            .into_iter()
                            .find(|ask| !answered.contains(ask))
                    });
                    let Some(ask) = next else {
                        desktop.answering_asks.store(false, Ordering::SeqCst);
                        // One that came in while this thread was stopping.
                        let more = desktop.status().is_some_and(|status| {
                            let answered = desktop.answered_asks.lock().expect("answered asks");
                            status.unattended_asks.iter().any(|a| !answered.contains(a))
                        });
                        if more && !desktop.answering_asks.swap(true, Ordering::SeqCst) {
                            continue;
                        }
                        return;
                    };
                    // After any question of the app's own, and of a page's.
                    let free = !desktop.preferences.confirming();
                    let Some(_asking) = desktop.asking.start().filter(|_| free) else {
                        // Another question is showing: this one waits.
                        std::thread::sleep(std::time::Duration::from_millis(500));
                        continue;
                    };
                    let name = if ask.name.trim().is_empty() {
                        format!("Bot {}", ask.bot)
                    } else {
                        ask.name.clone()
                    };
                    let view = cww::unattended_asks::AskView {
                        root: ask.root.clone(),
                        folder: ask.folder.clone(),
                        bot: ask.bot.clone(),
                        kind: ask.kind,
                        name: name.clone(),
                        asked_at: String::new(),
                        expires_at: String::new(),
                    };
                    let claude_code = matches!(
                        ask.kind,
                        cww::unattended_asks::AskKind::ClaudeCode
                            | cww::unattended_asks::AskKind::Plan
                    );
                    let question = crate::computer::Question {
                        title: cww::unattended_asks::title(ask.kind).into(),
                        message: cww::unattended_asks::question(&view),
                        yes: "Allow".into(),
                    };
                    let no = if claude_code { "Deny" } else { "Not now" };
                    let allow = crate::bridge::confirm_or(&desktop.app(), "", &question, no);
                    let answer = cww::control::ControlRequest::RootsUnattendedAnswer {
                        root: ask.root.clone(),
                        bot: ask.bot.clone(),
                        allow,
                        kind: ask.kind,
                        asked_at: Some(ask.asked_at.clone()),
                    };
                    if let Err(e) = desktop.client.request(&answer) {
                        // Not answered: asked again when a status lists it
                        // still (the daemon keeps one an allow failed for),
                        // never if it was answered elsewhere or withdrawn.
                        log::info!("a bot's request wasn't answered here: {e}");
                        // Looked at again a little later, whatever status
                        // came meanwhile: one still listed asks again, never
                        // at once, so an error that lasts can't keep a
                        // dialog coming back.
                        std::thread::sleep(std::time::Duration::from_secs(10));
                        continue;
                    }
                    desktop
                        .answered_asks
                        .lock()
                        .expect("answered asks")
                        .insert(ask);
                }
            });
        if spawned.is_err() {
            self.answering_asks.store(false, Ordering::SeqCst);
        }
    }

    pub fn quit(&self) {
        self.quitting.store(true, Ordering::SeqCst);
        self.app().exit(0);
    }

    /// Asks the person to connect once a connection is lost for good: once
    /// each time it's lost, and again at the next launch whatever they said
    /// (docs/desktop-app.md, "Never silently not connected").
    fn ask_to_connect(&self, status: Option<&Status>) {
        use crate::model::ConnectionPrompt;
        let Some(prompt) = ConnectionPrompt::of(status) else {
            self.connect_asked.store(false, Ordering::SeqCst);
            self.connect_episode.fetch_add(1, Ordering::SeqCst);
            // Connecting doesn't count: it can pass and come back refused.
            if status.is_some_and(|s| s.connection.connection == "connected") {
                self.connect_quiet.store(false, Ordering::SeqCst);
            }
            return;
        };
        if !asks_to_connect()
            || self.connect_quiet.load(Ordering::SeqCst)
            || self.connect_asked.swap(true, Ordering::SeqCst)
        {
            return;
        }
        let episode = self.connect_episode.load(Ordering::SeqCst);
        let app = self.app();
        std::thread::spawn(move || {
            std::thread::sleep(prompt.patience());
            let desktop = app.state::<Arc<Desktop>>().inner().clone();
            // What to ask now, unless it has passed or the person has just
            // disconnected this computer.
            let wanted = || {
                if desktop.connect_episode.load(Ordering::SeqCst) != episode
                    || desktop.connect_quiet.load(Ordering::SeqCst)
                {
                    return None;
                }
                ConnectionPrompt::of(desktop.status().as_ref())
            };
            // After whichever question is open: one at a time.
            let _asking = loop {
                wanted()?;
                if let Some(asking) = desktop.asking.start() {
                    break asking;
                }
                std::thread::sleep(std::time::Duration::from_secs(1));
            };
            let prompt = wanted()?;
            if crate::bridge::confirm_or(&app, MAIN, &prompt.question(), "Not Now") {
                let _ = windows::show_settings(&app, Some(prompt.page()));
            }
            Some(())
        });
    }

    /// The person is disconnecting this computer themselves: nothing to ask
    /// until it's connected again, or the next launch.
    pub fn stop_asking_to_connect(&self) {
        self.connect_quiet.store(true, Ordering::SeqCst);
    }

    /// A new status from the daemon (`None` while it isn't running).
    fn status_changed(&self, status: Option<Status>) {
        let app = self.app();
        let view = TrayView::new(status.as_ref());
        // Tauri's menu and tray setters, called from another thread, wait for
        // the main thread; on it, they don't, so the tray's lock is never held
        // while waiting for a thread that may want it.
        let tray_app = app.clone();
        let _ = app.run_on_main_thread(move || {
            let desktop = tray_app.state::<Arc<Desktop>>();
            if let Some(tray) = desktop.tray.lock().expect("tray lock").as_mut() {
                tray.update(&view);
            }
        });
        let paired = status.as_ref().and_then(|s| s.server.clone());
        let asks = status
            .as_ref()
            .is_some_and(|s| !s.unattended_asks.is_empty());
        self.tell_pages(&app, status.as_ref());
        self.ask_to_connect(status.as_ref());
        *self.status.lock().expect("status lock") = status;
        self.status_known.store(true, Ordering::SeqCst);
        crate::windows::tell_settings(&app, "status", self.status_json());
        if asks && let Some(desktop) = app.try_state::<Arc<Desktop>>() {
            desktop.inner().answer_asks();
        }
        // Paired with another server: the web app follows.
        if !self.server_fixed
            && let Some(paired) = paired
            && let Ok(server) = Server::parse(&paired)
            && server != self.server()
        {
            log::info!("now paired with {}", server.origin());
            *self.server.lock().expect("server lock") = server.clone();
            if let Err(e) = add_remote_capability(&app, &server) {
                log::warn!("couldn't allow the bridge on the new server: {e}");
            }
            // The window's bridge script names its server, so the window is
            // made again for the new one.
            if let Some(window) = app.get_webview(MAIN) {
                let _ = window.window().destroy();
                let app = app.clone();
                std::thread::spawn(move || {
                    let _ = windows::show_main(&app, None);
                });
            }
        }
    }
}

/// The bridge's commands, for pages of `server` in the web app's windows
/// only. Remote pages get nothing else: no core APIs, no events.
/// Whether this run asks people to connect. Pictures and checks of a demo
/// don't, unless they answer it (`CWW_DEMO_CONFIRM`).
fn asks_to_connect() -> bool {
    #[cfg(feature = "demo")]
    return std::env::var_os("CWW_DEMO_CONFIRM").is_some();
    #[cfg(not(feature = "demo"))]
    true
}

fn add_remote_capability(app: &AppHandle, server: &Server) -> tauri::Result<()> {
    let identifier = format!("remote-{}", server.origin());
    app.add_capability(
        CapabilityBuilder::new(identifier)
            .remote(server.capability_pattern())
            .windows([MAIN.to_string(), format!("{}*", windows::POPUP_PREFIX)])
            .permission("allow-open-external")
            .permission("allow-open-preferences")
            .permission("allow-settings-present")
            .permission("allow-settings-hide")
            .permission("allow-listen")
            .permission("allow-computer")
            .permission("allow-computer-change")
            .permission("allow-computer-add-folder")
            .permission("allow-computer-notifications")
            .permission("allow-computer-set-up-coding")
            .permission("allow-computer-allow-reach")
            .permission("allow-scan")
            .permission("allow-scan-file")
            .permission("allow-scan-pending")
            .permission("allow-page-dialog"),
    )
}

/// What a tray entry asks of the app.
pub fn tray_action(app: &AppHandle, id: &str) {
    let desktop = app.state::<Arc<Desktop>>().inner().clone();
    match crate::tray::action(id) {
        Some(Action::Open) => {
            let app = app.clone();
            std::thread::spawn(move || {
                let _ = windows::show_main(&app, None);
            });
        }
        Some(Action::Reconnect) => {
            // The page starts the sign-in once it knows this computer's
            // server.
            let app = app.clone();
            let status = desktop.status();
            std::thread::spawn(move || {
                let page = crate::model::ConnectionPrompt::of(status.as_ref())
                    .unwrap_or(crate::model::ConnectionPrompt::Reconnect)
                    .page();
                let _ = windows::show_settings(&app, Some(page));
            });
        }
        Some(Action::Settings) => {
            let app = app.clone();
            std::thread::spawn(move || {
                let _ = windows::show_computer_settings(&app);
            });
        }
        Some(Action::Scan) => {
            let app = app.clone();
            std::thread::spawn(move || {
                let _ = windows::show_scan(&app);
            });
        }
        Some(Action::TogglePause) => {
            let paused = desktop
                .status
                .lock()
                .expect("status lock")
                .as_ref()
                .is_some_and(|s| s.paused);
            let client = desktop.client.clone();
            std::thread::spawn(move || {
                if let Err(e) = client.set_paused(!paused) {
                    log::warn!("{e}");
                }
            });
        }
        Some(Action::ToggleBrowser) => {
            let stopped = desktop
                .status
                .lock()
                .expect("status lock")
                .as_ref()
                .is_some_and(|s| s.browser.stopped);
            let client = desktop.client.clone();
            std::thread::spawn(move || {
                if let Err(e) = client.set_browser_stopped(!stopped) {
                    log::warn!("{e}");
                }
            });
        }
        Some(Action::RestartToUpdate) => {
            let desktop = desktop.clone();
            std::thread::spawn(move || desktop.restart_to_update());
        }
        Some(Action::ShowUpdate) => {
            let app = app.clone();
            std::thread::spawn(move || {
                let _ = windows::show_settings(&app, Some("general"));
            });
        }
        Some(Action::Quit) => desktop.quit(),
        None => {}
    }
}

/// Checks for updates, and finishes the one this launch installed.
fn start_updates(desktop: &Arc<Desktop>, receipt: Option<fastframe_update::Receipt>) {
    let told = desktop.clone();
    desktop.updates.spawn(move || told.update_changed());
    // An update that didn't start was rolled back: say so once.
    if let Some(problem) = desktop.updates.view()["problem"].as_str() {
        use tauri_plugin_dialog::{DialogExt, MessageDialogKind};
        log::warn!("the last update was rolled back");
        desktop
            .app()
            .dialog()
            .message(problem)
            .title("Chat with Work")
            .kind(MessageDialogKind::Warning)
            .show(|_| {});
    }
    let waiting = desktop.clone();
    let _ = std::thread::Builder::new()
        .name("cww-updated".into())
        .spawn(move || {
            let agent_version = || {
                // The agent's status, once the watcher has heard.
                for _ in 0..50 {
                    if waiting.status_known.load(Ordering::SeqCst) {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(200));
                }
                waiting.status().map(|status| status.version)
            };
            match receipt {
                Some(receipt) => crate::update::finish(receipt, agent_version, &waiting.client),
                None => crate::update::reconcile_agent(agent_version(), &waiting.client),
            }
        });
}

/// Opens what a launch asked for.
fn open(app: &AppHandle, open: &Open) {
    let desktop = app.state::<Arc<Desktop>>().inner().clone();
    let _opening = desktop.opening.lock().expect("opening lock");
    let result = match open {
        Open::Main => windows::show_main(app, None),
        Open::Chat(target) => match desktop.server().notification_url(target) {
            Some(url) => windows::show_main(app, Some(url)),
            None => {
                log::info!("a notification for another server; ignored");
                Ok(())
            }
        },
        // Never logged: a link is whatever a web page wrote.
        Open::Link(link) => match crate::links::page(&desktop.server(), link) {
            Some(url) => windows::show_main(app, Some(url)),
            None => {
                log::info!("refused a link");
                Ok(())
            }
        },
        Open::Settings(page) => windows::show_settings(app, *page),
        Open::Scan => windows::show_scan(app),
        Open::Nothing => Ok(()),
    };
    if let Err(e) = result {
        log::error!("couldn't open a window: {e}");
    }
}

pub fn run(
    options: Options,
    receipt: Option<fastframe_update::Receipt>,
    update_error: Option<String>,
) -> anyhow::Result<()> {
    #[cfg(feature = "demo")]
    let demo = match options.demo {
        Some(fresh) => {
            let scenario = if fresh {
                crate::demo::Scenario::Fresh
            } else {
                crate::demo::Scenario::Sample
            };
            let server = crate::demo::start(scenario)?;
            if scenario == crate::demo::Scenario::Sample {
                server.script_live_events();
            }
            Some(server)
        }
        None => None,
    };
    #[cfg(feature = "demo")]
    let (paths, account): (Paths, Arc<dyn crate::pairing::Account>) = match &demo {
        Some(server) => (server.paths.clone(), server.account()),
        None => (Paths::from_env()?, Arc::new(crate::pairing::Cli)),
    };
    #[cfg(not(feature = "demo"))]
    let (paths, account): (Paths, Arc<dyn crate::pairing::Account>) =
        (Paths::from_env()?, Arc::new(crate::pairing::Cli));

    let server = Server::resolve(options.server.as_deref(), Some(&paths.daemon))?;
    // Moves an earlier version's login agent onto the bundled one. It asks
    // SMAppService, so not on the thread that runs the windows.
    #[cfg(target_os = "macos")]
    if let Err(e) = std::thread::Builder::new()
        .name("cww-autostart".into())
        .spawn(crate::autostart::migrate)
    {
        log::warn!("can't move start at login: {e}");
    }
    // Until the welcome page is done, the app opens on it.
    let first_open = match &options.open {
        Open::Main if !crate::state::AppState::load(&paths).onboarded => {
            Open::Settings(Some("welcome"))
        }
        other => other.clone(),
    };
    let newest_run = crate::update::remember_run(&paths);
    // A newer release's notice, dismissed once per version.
    let app_state = crate::state::AppState::load(&paths);
    let dismissed_update = app_state.dismissed_update.clone();
    let installs_updates = app_state.installs_updates();
    let desktop = Arc::new(Desktop {
        app: OnceLock::new(),
        client: Client::new(paths.socket_path()),
        paths,
        server: Mutex::new(server),
        server_fixed: options.server.is_some(),
        callbacks: Callbacks::default(),
        account,
        pairing: Mutex::new(None),
        download: Default::default(),
        wanted: Mutex::new(None),
        status: Mutex::new(None),
        status_known: AtomicBool::new(false),
        tray: Mutex::new(None),
        quitting: AtomicBool::new(false),
        asking: Default::default(),
        preferences: Default::default(),
        opening: Mutex::new(()),
        computer_view: Mutex::new(None),
        answering_asks: AtomicBool::new(false),
        connect_asked: AtomicBool::new(false),
        connect_episode: Default::default(),
        connect_quiet: AtomicBool::new(matches!(first_open, Open::Settings(Some("welcome")))),
        answered_asks: Mutex::new(std::collections::HashSet::new()),
        updates: Arc::new(
            crate::update::Updates::new(update_error, dismissed_update, installs_updates)
                .with_newest_run(newest_run),
        ),
    });

    let mut builder = tauri::Builder::default();
    #[cfg(feature = "demo")]
    let single = demo.is_none();
    #[cfg(not(feature = "demo"))]
    let single = true;
    if single {
        // First, so a second launch hands over before anything else starts.
        builder = builder.plugin(tauri_plugin_single_instance::init(|app, argv, _cwd| {
            match crate::args::parse(argv.into_iter().skip(1)) {
                // A start at login while the app runs changes nothing.
                Ok(crate::args::Parsed::Run(options)) if options.background => {}
                Ok(crate::args::Parsed::Run(options)) => {
                    let app = app.clone();
                    std::thread::spawn(move || open(&app, &options.open));
                }
                _ => {}
            }
        }));
    }
    let scans = Arc::new(crate::scan::Scans::new(&desktop.paths));
    let startup_scans = scans.clone();
    let setup_desktop = desktop.clone();
    let app = builder
        .plugin(
            tauri_plugin_window_state::Builder::default()
                .with_state_flags(
                    tauri_plugin_window_state::StateFlags::all()
                        - tauri_plugin_window_state::StateFlags::VISIBLE,
                )
                .build(),
        )
        .plugin(tauri_plugin_dialog::init())
        .manage(desktop.clone())
        .manage(scans.clone())
        .manage(Arc::new(crate::coding_setup::CodingSetups::default()))
        // The microphone, for the composer's dictation, only for the
        // server's pages; the bundled pages and other sites ask nothing.
        .on_permission_request(|webview, kind| {
            let desktop = webview.state::<Arc<Desktop>>();
            let ours = crate::windows::is_remote_label(webview.label())
                && webview.url().is_ok_and(|url| desktop.server().owns(&url));
            match kind {
                PermissionKind::Microphone if ours => PermissionResponse::Allow,
                _ => PermissionResponse::Deny,
            }
        })
        .invoke_handler(tauri::generate_handler![
            crate::bridge::open_external,
            crate::bridge::open_preferences,
            crate::preferences::settings_present,
            crate::preferences::settings_hide,
            crate::bridge::listen,
            crate::bridge::computer,
            crate::bridge::computer_change,
            crate::bridge::computer_add_folder,
            crate::bridge::computer_notifications,
            crate::bridge::computer_set_up_coding,
            crate::bridge::computer_allow_reach,
            crate::coding_setup::coding_setup_state,
            crate::coding_setup::coding_setup_answer,
            crate::bridge::scan,
            crate::bridge::scan_file,
            crate::bridge::scan_pending,
            crate::bridge::page_dialog,
            crate::local::control,
            crate::local::prepare_control,
            crate::local::cancel_control,
            crate::local::activity,
            crate::local::app_info,
            crate::local::set_onboarded,
            crate::local::pick_folder,
            crate::local::pair,
            crate::local::cancel_pairing,
            crate::local::logout,
            crate::local::start_agent,
            crate::local::prepare_command_drives,
            crate::local::browser_enable,
            crate::local::autostart,
            crate::local::set_autostart,
            crate::local::crash_reports,
            crate::local::set_crash_reports,
            crate::local::open_file,
            crate::local::open_url,
            crate::local::show_main,
            crate::local::quit,
            crate::local::dictation,
            crate::local::set_dictation,
            crate::local::download_model,
            crate::local::cancel_download,
            crate::local::remove_model,
            crate::local::update_status,
            crate::local::update_check,
            crate::local::update_restart,
            crate::local::update_dismiss,
            crate::local::set_automatic_updates,
            crate::banner::banner_state,
            crate::banner::banner_restart,
            crate::banner::banner_dismiss,
            crate::banner::banner_open,
            crate::banner::banner_fit,
            crate::scan::scan_info,
            crate::scan::scan_devices,
            crate::scan::scan_capabilities,
            crate::scan::scan_save_settings,
            crate::scan::scan_start,
            crate::scan::scan_cancel,
            crate::scan::scan_page,
            crate::scan::scan_edit,
            crate::scan::scan_arrange,
            crate::scan::scan_discard,
            crate::scan::scan_destinations,
            crate::scan::scan_send,
            crate::scan::scan_attach,
            crate::scan::scan_open,
            crate::scan::scan_save,
            crate::scan::scan_reveal,
            crate::scan::scan_open_account,
            crate::scan::scan_add_language,
            crate::scan::scan_language_packs,
            crate::scan::scan_download_language,
            crate::scan::scan_cancel_language,
            crate::offline::offline_info,
            crate::offline::offline_retry,
            crate::offline::offline_open_anyway,
            crate::offline::offline_settings,
        ])
        .setup(move |app| {
            let desktop = setup_desktop;
            // Pages a scan left behind when the app last stopped are deleted,
            // here, where only the instance that keeps running gets: a second
            // launch hands its arguments over without touching them.
            startup_scans.clear_left_behind(&desktop.paths);
            // An update an earlier run downloaded installs now, before any
            // window opens (update.rs, fastframe-update's policy), and the
            // new version starts in its place. Only this instance gets here,
            // and never right after an update was installed or rolled back.
            if receipt.is_none()
                && !desktop.updates.rolled_back()
                && crate::update::install_kept(
                    &desktop.paths,
                    &desktop.client,
                    !matches!(first_open, Open::Nothing),
                    desktop.updates.newest_run().as_deref(),
                )
            {
                std::process::exit(0);
            }
            let handle = app.handle().clone();
            let _ = desktop.app.set(handle.clone());
            add_remote_capability(&handle, &desktop.server())?;
            crate::preferences::watch(handle.clone());
            #[cfg(target_os = "macos")]
            app.set_activation_policy(tauri::ActivationPolicy::Accessory);
            if !tray_library_loads() {
                log::warn!("no tray item: no AppIndicator library");
            } else {
                match Tray::new(&handle, &TrayView::new(None)) {
                    Ok(tray) => *desktop.tray.lock().expect("tray lock") = Some(tray),
                    Err(e) => log::warn!("no tray item: {e}"),
                }
            }
            let watcher = desktop.clone();
            desktop
                .client
                .spawn_watch(move |status| watcher.status_changed(status));
            let opener = handle.clone();
            std::thread::spawn(move || open(&opener, &first_open));
            if single {
                crate::first_launch::check_at_launch(desktop.paths.clone());
            }
            start_updates(&desktop, receipt);
            #[cfg(all(any(target_os = "linux", target_os = "macos"), feature = "demo"))]
            if let Some(dir) = crate::snapshot::requested() {
                std::thread::spawn(move || crate::snapshot::run(handle, dir));
            }
            Ok(())
        })
        .build(tauri::generate_context!())?;

    app.run(move |app, event| match event {
        // macOS hands links over as an event, to the running app or to the
        // one it just started, never on the command line.
        #[cfg(target_os = "macos")]
        RunEvent::Opened { urls } => {
            for url in urls {
                let app = app.clone();
                std::thread::spawn(move || open(&app, &Open::Link(url.to_string())));
            }
        }
        // Closing the last window leaves the tray item running, and the
        // web views' processes with the windows. Quit (or a tray-less
        // desktop) ends the app.
        RunEvent::ExitRequested {
            code: None, api, ..
        } => {
            let desktop = app.state::<Arc<Desktop>>();
            let has_tray = desktop.tray.lock().expect("tray lock").is_some();
            if has_tray && !desktop.quitting.load(Ordering::SeqCst) {
                api.prevent_exit();
            }
        }
        RunEvent::WindowEvent {
            event: tauri::WindowEvent::CloseRequested { .. },
            ..
        } => {
            use tauri_plugin_window_state::AppHandleExt;
            let _ = app.save_window_state(tauri_plugin_window_state::StateFlags::all());
        }
        RunEvent::WindowEvent {
            event: tauri::WindowEvent::Destroyed,
            ..
        } => {
            // A menu bar app again: no Dock icon while no window is open.
            #[cfg(target_os = "macos")]
            if !windows::any_open(app) {
                let _ = app.set_activation_policy(tauri::ActivationPolicy::Accessory);
            }
            let _ = app;
        }
        _ => {}
    });
    #[cfg(feature = "demo")]
    drop(demo);
    Ok(())
}

/// Whether the tray can start. On Linux the tray loads AppIndicator at run
/// time and libappindicator-sys panics when it can't, which the packages
/// prevent by depending on it but an AppImage or a bare build can't: try the
/// names it tries, so a system without it gets the app without a tray.
#[cfg(target_os = "linux")]
fn tray_library_loads() -> bool {
    [
        "libayatana-appindicator3.so.1",
        "libappindicator3.so.1",
        "libayatana-appindicator3.so",
        "libappindicator3.so",
    ]
    .iter()
    // SAFETY: these libraries run no initialization code beyond what loading
    // them for the tray already would.
    .any(|name| unsafe { libloading::Library::new(*name) }.is_ok())
}

#[cfg(not(target_os = "linux"))]
fn tray_library_loads() -> bool {
    true
}

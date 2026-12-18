//! Snapshot tests for the screens, and tests for the reducer.
//!
//! Each snapshot renders the app at 100x30 with a fixed clock into
//! `src/tui/snapshots/<name>.txt`. Run with `UPDATE_SNAPSHOTS=1` to rewrite
//! them after a deliberate change, then read the diff.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use time::macros::datetime;
use time::{OffsetDateTime, UtcOffset};

use super::app::*;
use super::chat::{
    AccessRequest, ChatList, ChatSummary, Entry, Failure, ListLive, Live, Named, Project, Source,
    Step, Transcript,
};
use super::commands::Cmd;
use super::theme::{Depth, Signal, Theme};
use super::ui::render;
use crate::audit::{AuditEntry, Decision};
use crate::commands::follow::{Listed, Printed, Snapshot};
use crate::commands::{Status as RunStatus, Summary};

const NOW: OffsetDateTime = datetime!(2026-09-25 08:20:00 UTC);

#[test]
fn notification_presence_requires_focus_and_the_loaded_chat_screen() {
    let mut app = app();
    budget_open(&mut app, every_action());
    app.chat.list.account.id = "482139075".into();
    assert_eq!(app.notification_view(), None, "initial focus is unknown");
    app.update(Msg::WindowFocus(true));
    let shown = crate::notification_presence::View {
        account: "482139075".into(),
        chat: 42,
    };
    assert_eq!(app.notification_view(), Some(shown.clone()));
    app.update(Msg::WindowFocus(false));
    assert_eq!(app.notification_view(), None);
    app.update(Msg::WindowFocus(true));
    app.view = View::Settings(Page::Account);
    assert_eq!(app.notification_view(), None);
    app.view = View::Chat;
    app.chat.open = Some(43);
    assert_eq!(
        app.notification_view(),
        None,
        "old transcript while loading"
    );
    app.chat.open = Some(42);
    app.chat.error = Some("No longer readable".into());
    assert_eq!(app.notification_view(), None);
    app.chat.error = None;
    app.chat.list.account.id.clear();
    assert_eq!(
        app.notification_view(),
        None,
        "no account inferred from the daemon"
    );
    app.chat.list.account.id = shown.account.clone();
    assert_eq!(app.notification_view(), Some(shown));
    app.quit = true;
    assert_eq!(app.notification_view(), None);
}

#[test]
fn notification_presence_cannot_restore_a_chat_from_an_old_pairing() {
    let mut app = app();
    budget_open(&mut app, every_action());
    app.chat.list.account.id = "482139075".into();
    app.update(Msg::WindowFocus(true));
    let old_generation = app.chat_generation;
    let old_list = app.chat.list.clone();
    let old_transcript = app.chat.transcript.clone().unwrap();
    let mut next = status("connected", vec![]);
    next.device_id = Some("99".into());
    let effects = app.update(Msg::Daemon(DaemonMsg::Status(Box::new(next))));
    assert!(effects.contains(&Effect::Chat(ChatCommand::Follow(None))));
    assert!(effects.contains(&Effect::Chat(ChatCommand::List)));
    assert_ne!(app.chat_generation, old_generation);
    assert_eq!(app.chat.open, None);
    assert_eq!(app.notification_view(), None);
    for message in [
        ChatMsg::Listed(Ok(old_list)),
        ChatMsg::Shown {
            chat: 42,
            result: Ok(old_transcript),
        },
    ] {
        assert!(
            app.update(Msg::ScopedChat {
                generation: old_generation,
                message
            })
            .is_empty()
        );
    }
    assert!(app.chat.list.account.id.is_empty());
    assert!(app.chat.transcript.is_none());
    let mut list = chat_list();
    list.account.id = "987654321".into();
    app.update(Msg::ScopedChat {
        generation: app.chat_generation,
        message: ChatMsg::Listed(Ok(list)),
    });
    assert_eq!(
        app.notification_view(),
        None,
        "new list is not an open chat"
    );
    app.chat.open = Some(42);
    app.update(Msg::ScopedChat {
        generation: app.chat_generation,
        message: ChatMsg::Shown {
            chat: 42,
            result: Ok(budget_transcript("idle")),
        },
    });
    assert_eq!(
        app.notification_view(),
        Some(crate::notification_presence::View {
            account: "987654321".into(),
            chat: 42,
        })
    );
}

#[test]
fn notification_presence_clears_when_daemon_or_chat_permission_goes_away() {
    let mut app = app();
    budget_open(&mut app, every_action());
    app.chat.list.account.id = "482139075".into();
    app.update(Msg::WindowFocus(true));
    assert!(app.notification_view().is_some());
    app.update(Msg::Daemon(DaemonMsg::Lost));
    assert_eq!(app.notification_view(), None);
    running(&mut app, status("connected", vec![]));
    assert_eq!(app.notification_view(), None, "waiting for fresh access");
    app.update(Msg::Chat(ChatMsg::Listed(Err(Failure {
        code: "chat_access_required".into(),
        message: "Allow chats".into(),
        ..Failure::default()
    }))));
    assert_eq!(app.notification_view(), None);
}

#[test]
fn notification_presence_cannot_relabel_an_old_transcript_with_a_new_account() {
    for live_header in [false, true] {
        let mut app = app();
        budget_open(&mut app, every_action());
        app.chat.list.account.id = "482139075".into();
        app.update(Msg::WindowFocus(true));
        let old_generation = app.chat_generation;
        let mut list = chat_list();
        list.account.id = "987654321".into();
        let message = if live_header {
            ChatMsg::ListLive(ListLive::Account(super::chat::AccountUpdate {
                account: list.account,
                ..Default::default()
            }))
        } else {
            ChatMsg::Listed(Ok(list))
        };
        app.update(Msg::ScopedChat {
            generation: old_generation,
            message,
        });
        assert_ne!(app.chat_generation, old_generation);
        assert!(app.chat.transcript.is_none());
        assert_eq!(app.notification_view(), None);
    }
}

#[test]
fn dictation_puts_words_at_the_cursor_and_never_sends_them() {
    use super::dictation::{Phase, Update};
    let mut app = app();
    budget_open(&mut app, every_action());
    app.chat.input.set("Please today");
    for _ in 0..5 {
        app.chat.input.left();
    }
    let Effect::Chat(ChatCommand::Dictate(generation)) = app.run_command(Cmd::Dictate, "")[0]
    else {
        panic!("dictate")
    };
    app.update(Msg::Chat(ChatMsg::Dictation(generation, Update::Recording)));
    assert_eq!(app.chat.dictation.phase, Phase::Recording);
    type_text(&mut app, "");
    assert!(render_to_string(&app, 100, 30).contains("Listening"));
    assert_eq!(
        app.update(key(KeyCode::Esc)),
        vec![Effect::Chat(ChatCommand::StopDictation)]
    );
    assert!(
        app.update(Msg::Chat(ChatMsg::Dictation(
            generation,
            Update::Finished(Ok("make a plan ".into()))
        )))
        .is_empty()
    );
    assert_eq!(app.chat.input, "Please make a plan today");
    assert!(!app.chat.sending);
}

#[test]
fn the_first_local_dictation_shows_its_model_downloading() {
    use super::dictation::{Phase, Update};
    let mut app = app();
    budget_open(&mut app, every_action());
    let Effect::Chat(ChatCommand::Dictate(generation)) = app.run_command(Cmd::Dictate, "")[0]
    else {
        panic!("dictate")
    };
    app.update(Msg::Chat(ChatMsg::Dictation(generation, Update::Recording)));
    app.update(Msg::Chat(ChatMsg::Dictation(
        generation,
        Update::Downloading {
            bytes: 74_000_000,
            total: 147_951_465,
        },
    )));
    let screen = render_to_string(&app, 160, 30);
    assert!(screen.contains("Listening"), "{screen}");
    assert!(
        screen.contains("Getting Whisper for its first use (148 MB): 50%"),
        "{screen}"
    );
    app.update(Msg::Chat(ChatMsg::Dictation(
        generation,
        Update::Transcribing,
    )));
    assert_eq!(app.chat.dictation.phase, Phase::Transcribing);
    assert!(render_to_string(&app, 160, 30).contains("50%. Escape to discard."));
    app.update(Msg::Chat(ChatMsg::Dictation(
        generation,
        Update::Downloading {
            bytes: 147_951_465,
            total: 147_951_465,
        },
    )));
    assert!(render_to_string(&app, 160, 30).contains("Transcribing"));
}

#[test]
fn dictation_is_cancelled_by_navigation_and_ignores_old_words() {
    use super::dictation::Update;
    let mut app = app();
    budget_open(&mut app, every_action());
    let Effect::Chat(ChatCommand::Dictate(generation)) = app.run_command(Cmd::Dictate, "")[0]
    else {
        panic!("dictate")
    };
    assert!(
        app.run_command(Cmd::New, "")
            .contains(&Effect::Chat(ChatCommand::CancelDictation))
    );
    app.chat.input.set("Another draft");
    app.update(Msg::Chat(ChatMsg::Dictation(
        generation,
        Update::Finished(Ok("old words".into())),
    )));
    assert_eq!(app.chat.input, "Another draft");
    let Effect::Chat(ChatCommand::Dictate(generation)) = app.run_command(Cmd::Dictate, "")[0]
    else {
        panic!("dictate")
    };
    app.update(Msg::Chat(ChatMsg::Dictation(
        generation,
        Update::Transcribing,
    )));
    assert_eq!(
        app.update(key(KeyCode::Esc)),
        vec![Effect::Chat(ChatCommand::CancelDictation)]
    );
    app.update(Msg::Chat(ChatMsg::Dictation(
        generation,
        Update::Finished(Ok("discard".into())),
    )));
    assert_eq!(app.chat.input, "Another draft");
}

fn render_to_string(app: &App, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| render(frame, app, &Theme::new(Depth::Ansi), NOW))
        .unwrap();
    let buffer = terminal.backend().buffer();
    assert_terminal_colours(buffer);
    let mut out = String::new();
    for y in 0..buffer.area.height {
        let mut line = String::new();
        for x in 0..buffer.area.width {
            line.push_str(buffer[(x, y)].symbol());
        }
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

/// Every cell keeps the terminal's background and uses its palette: no
/// painted surface, no fixed RGB or 256-colour index anywhere.
fn assert_terminal_colours(buffer: &ratatui::buffer::Buffer) {
    for y in 0..buffer.area.height {
        for x in 0..buffer.area.width {
            let cell = &buffer[(x, y)];
            assert!(
                super::theme::terminal_colours_only(cell.fg, cell.bg),
                "({x}, {y}) {:?} has fg {:?} and bg {:?}",
                cell.symbol(),
                cell.fg,
                cell.bg
            );
        }
    }
}

/// Compare with `src/tui/snapshots/<name>.txt`, or write it when
/// `UPDATE_SNAPSHOTS=1`.
fn assert_snapshot(name: &str, app: &App) {
    let actual = render_to_string(app, 100, 30);
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src/tui/snapshots")
        .join(format!("{name}.txt"));
    if std::env::var_os("UPDATE_SNAPSHOTS").is_some_and(|v| v == "1") {
        std::fs::write(&path, &actual).unwrap();
        return;
    }
    let expected = std::fs::read_to_string(&path)
        .unwrap_or_else(|_| {
            panic!(
                "no snapshot at {}; run with UPDATE_SNAPSHOTS=1",
                path.display()
            )
        })
        // Git may check text files out with CRLF on Windows.
        .replace("\r\n", "\n");
    assert!(
        actual == expected,
        "snapshot {name} changed; run with UPDATE_SNAPSHOTS=1 to accept.\n\
         --- expected\n{expected}\n--- actual\n{actual}"
    );
}

// --------------------------------------------------------------- fixtures

fn app() -> App {
    App::new(UtcOffset::UTC)
}

fn root(id: &str, label: &str, index: &str, files: u64) -> RootState {
    RootState {
        id: id.into(),
        label: label.into(),
        available: true,
        index: index.into(),
        indexed_files: files,
        local_path: format!("/home/carmine/{label}"),
        writable: false,
        allows_commands: false,
        network: false,
        network_access: None,
    }
}

fn status(connection: &str, roots: Vec<RootState>) -> DaemonStatus {
    DaemonStatus {
        protocol: 1,
        version: "0.1.0".into(),
        paired: connection != "not_paired",
        server: (connection != "not_paired").then(|| "https://chatwithwork.com".into()),
        device_id: (connection != "not_paired").then(|| "42".into()),
        proxy: None,
        paused: false,
        connection: Link {
            connection: connection.into(),
            since: Some("2026-09-25T08:14:03Z".into()),
            last_error: None,
        },
        roots,
        config_file: Some("/srv/cww/config.toml".into()),
        audit_file: Some("/srv/cww/audit.jsonl".into()),
    }
}

fn running(app: &mut App, status: DaemonStatus) {
    app.update(Msg::Daemon(DaemonMsg::Status(Box::new(status))));
}

fn documents() -> Suggestion {
    Suggestion {
        path: "/home/carmine/Documents".into(),
        label: "Documents".into(),
        exists: true,
        shared: false,
    }
}

fn tool(ts: &str, tool: &str, decision: Decision) -> AuditEntry {
    AuditEntry {
        ts: ts.into(),
        event: "tool".into(),
        tool: Some(tool.into()),
        decision: Some(decision),
        chat_id: Some("1234".into()),
        request_id: Some("7".into()),
        ..AuditEntry::default()
    }
}

fn event(ts: &str, event: &str, detail: Option<&str>) -> AuditEntry {
    AuditEntry {
        ts: ts.into(),
        event: event.into(),
        detail: detail.map(Into::into),
        ..AuditEntry::default()
    }
}

fn history() -> Vec<AuditEntry> {
    let mut search = tool("2026-09-25T08:19:58Z", "search", Decision::Allowed);
    search.query = Some("budget".into());
    search.results = Some(3);
    search.bytes = Some(1840);
    search.duration_ms = Some(1.3);
    let mut read = tool("2026-09-25T08:16:10Z", "read", Decision::Allowed);
    read.path = Some("work-docs:plans/q3.md".into());
    read.bytes = Some(5210);
    let mut denied = tool("2026-09-25T08:17:30Z", "read", Decision::Denied);
    denied.path = Some("work-docs:.env".into());
    denied.code = Some("denied".into());
    denied.reason = Some("this path is on the deny list (.env*)".into());
    let mut list = tool("2026-09-25T08:18:02Z", "list", Decision::Allowed);
    list.path = Some("projects:".into());
    list.results = Some(12);
    let mut error = tool("2026-09-25T08:18:40Z", "read", Decision::Error);
    error.path = Some("projects:big.pdf".into());
    error.code = Some("too_large".into());
    error.reason = Some("the file is larger than 64 MiB".into());
    vec![
        event("2026-09-25T08:14:00Z", "started", None),
        event(
            "2026-09-25T08:14:03Z",
            "connected",
            Some("https://chatwithwork.com"),
        ),
        read,
        denied,
        list,
        error,
        event(
            "2026-09-25T08:19:00Z",
            "shutdown_requested",
            Some("over the control channel"),
        ),
        search,
    ]
}

fn key(code: KeyCode) -> Msg {
    Msg::Key(KeyEvent::new(code, KeyModifiers::NONE))
}

fn char(c: char) -> Msg {
    key(KeyCode::Char(c))
}

// -------------------------------------------------------------- snapshots

#[test]
fn snapshot_daemon_not_running() {
    let mut app = app();
    let mut work = root("work-docs", "Work docs", "", 0);
    work.local_path = "/home/carmine/Documents/Work".into();
    app.update(Msg::Daemon(DaemonMsg::NotRunning {
        offline: Box::new(Offline {
            paired: false,
            server: None,
            device_id: None,
            paused: false,
            roots: vec![work],
            error: None,
            config_file: None,
            audit_file: None,
        }),
        audit: history()[..2].to_vec(),
        suggestion: Some(documents()),
    }));
    assert_snapshot("daemon_not_running", &app);
}

#[test]
fn snapshot_not_paired() {
    let mut app = app();
    running(
        &mut app,
        status(
            "not_paired",
            vec![root("work-docs", "Work docs", "ready", 1532)],
        ),
    );
    assert_snapshot("not_paired", &app);
}

#[test]
fn snapshot_pairing() {
    let mut app = app();
    running(&mut app, status("not_paired", vec![]));
    assert_eq!(
        app.update(char('c')),
        vec![Effect::Daemon(DaemonCommand::Pair)]
    );
    app.update(Msg::Daemon(DaemonMsg::Pairing(PairingMsg::Code {
        code: "WDJB-MJHT".into(),
        url: "https://chatwithwork.com/device?user_code=WDJB-MJHT".into(),
        name: "carmine-mbp".into(),
        fingerprint: "3sQ2x9…".into(),
        opened: true,
    })));
    assert_snapshot("pairing", &app);
}

#[test]
fn snapshot_connected_with_roots() {
    let mut app = app();
    running(
        &mut app,
        status(
            "connected",
            vec![
                root("work-docs", "Work docs", "ready", 1532),
                root("projects", "Projects", "indexing", 214),
            ],
        ),
    );
    app.update(Msg::Daemon(DaemonMsg::AuditHistory(history())));
    app.update(Msg::Chat(ChatMsg::Listed(Ok(chat_list()))));
    app.update(char(','));
    assert_eq!(app.view, View::Settings(Page::Folders));
    assert_snapshot("connected_with_roots", &app);
}

#[test]
fn snapshot_crash_reports_question() {
    let mut app = app().with_crash_reports(crate::crash_reports::Consent::default());
    running(
        &mut app,
        status(
            "connected",
            vec![root("work-docs", "Work docs", "ready", 1532)],
        ),
    );
    assert_eq!(app.modal, Some(Modal::CrashReports));
    assert_snapshot("crash_reports_dialog", &app);
}

#[test]
fn crash_reports_are_asked_once_and_switched_on_the_general_page() {
    use crate::crash_reports::Consent;
    // Already chosen, or set in the environment: nothing to ask.
    for enabled in [Some(true), Some(false)] {
        let app = app().with_crash_reports(Consent {
            enabled,
            from_env: false,
        });
        assert_eq!(app.modal, None);
    }
    let mut app = app().with_crash_reports(Consent::default());
    assert_eq!(app.modal, Some(Modal::CrashReports));
    // Other keys leave the question open.
    assert!(app.update(char('x')).is_empty());
    assert_eq!(app.modal, Some(Modal::CrashReports));
    assert_eq!(app.update(char('y')), vec![Effect::CrashReports(true)]);
    assert_eq!(app.modal, None);
    assert!(app.crash_reports.sends());

    let mut declined = self::app().with_crash_reports(Consent::default());
    assert_eq!(
        declined.update(key(KeyCode::Esc)),
        vec![Effect::CrashReports(false)]
    );
    assert_eq!(declined.crash_reports.enabled, Some(false));

    // The General page switches it either way.
    app.view = View::Settings(Page::General);
    assert_eq!(app.update(char('e')), vec![Effect::CrashReports(false)]);
    assert_eq!(app.update(char('e')), vec![Effect::CrashReports(true)]);
    // Elsewhere, e is not the switch.
    app.view = View::Settings(Page::Privacy);
    assert!(!app.update(char('e')).contains(&Effect::CrashReports(false)));
    // CWW_CRASH_REPORTS decides, and the page says so.
    let mut env = self::app().with_crash_reports(Consent {
        enabled: Some(true),
        from_env: true,
    });
    env.view = View::Settings(Page::General);
    assert!(env.update(char('e')).is_empty());
    let screen = render_to_string(&env, 100, 30);
    assert!(screen.contains("set by CWW_CRASH_REPORTS"), "{screen}");

    // A setting that couldn't be saved says so.
    app.update(Msg::CrashReportsNotSaved("read-only file system".into()));
    assert!(
        app.notice
            .as_ref()
            .is_some_and(|n| n.text.contains("read-only file system")),
        "{:?}",
        app.notice
    );
}

#[test]
fn snapshot_settings_account_and_general() {
    let mut app = app();
    chats_ready(&mut app);
    app.update(char(','));
    app.update(char('4'));
    assert_snapshot("settings_account", &app);
    app.update(key(KeyCode::Tab));
    assert_eq!(app.view, View::Settings(Page::General));
    assert_snapshot("settings_general", &app);
}

#[test]
fn settings_go_page_to_page_and_back() {
    let mut app = app();
    chats_ready(&mut app);
    for (key_code, page) in [
        (KeyCode::Char(','), Page::Folders),
        (KeyCode::Tab, Page::Privacy),
        (KeyCode::Right, Page::Activity),
        (KeyCode::BackTab, Page::Privacy),
        (KeyCode::Left, Page::Folders),
        (KeyCode::BackTab, Page::General),
        (KeyCode::Char('3'), Page::Activity),
    ] {
        app.update(key(key_code));
        assert_eq!(app.view, View::Settings(page), "{key_code:?}");
    }
    app.update(key(KeyCode::Esc));
    assert_eq!(app.view, View::Chat);
    app.update(char(','));
    app.update(char(','));
    assert_eq!(app.view, View::Chat, "a comma goes back too");

    // Where something needs you, the settings open there.
    running(&mut app, status("revoked", vec![]));
    app.update(char(','));
    assert_eq!(app.view, View::Settings(Page::Account));
    app.update(key(KeyCode::Esc));
    app.update(Msg::Daemon(DaemonMsg::NotRunning {
        offline: Box::new(Offline::default()),
        audit: vec![],
        suggestion: None,
    }));
    app.update(char(','));
    assert_eq!(app.view, View::Settings(Page::General));
    app.update(key(KeyCode::Esc));
    app.focus = Focus::Composer;
    type_text(&mut app, "/settings");
    app.update(key(KeyCode::Enter));
    assert_eq!(app.view, View::Settings(Page::General));
}

#[test]
fn a_folder_is_renamed_from_its_page() {
    let mut app = app();
    running(
        &mut app,
        status(
            "connected",
            vec![
                root("a", "A", "ready", 1),
                root("work-docs", "Work docs", "ready", 3),
            ],
        ),
    );
    app.update(char('r'));
    assert_eq!(app.modal, None, "r looks for the daemon in the chats");
    app.update(char(','));
    app.update(key(KeyCode::Down));
    app.update(char('r'));
    assert_eq!(
        app.modal,
        Some(Modal::RenameRoot {
            id: "work-docs".into(),
            input: "Work docs".into()
        })
    );
    app.update(ctrl('u'));
    type_text(&mut app, "Team docs");
    assert_eq!(
        app.update(key(KeyCode::Enter)),
        vec![Effect::Daemon(DaemonCommand::LabelRoot {
            id: "work-docs".into(),
            label: "Team docs".into()
        })]
    );
    // An unchanged or empty name sends nothing.
    app.update(char('r'));
    assert!(app.update(key(KeyCode::Enter)).is_empty());
    app.update(char('r'));
    app.update(ctrl('u'));
    assert!(app.update(key(KeyCode::Enter)).is_empty());
}

#[test]
fn one_status_word_and_only_when_something_needs_you() {
    let mut app = app();
    budget_open(&mut app, every_action());
    let screen = render_to_string(&app, 100, 30);
    for gone in [
        "LIVE",
        "connected",
        "ACTIVITY",
        "enter send",
        "tab focus",
        "AUDIT LOG",
    ] {
        assert!(!screen.contains(gone), "{gone}: {screen}");
    }
    let mut s = status(
        "connected",
        vec![root("work-docs", "Work docs", "ready", 1532)],
    );
    s.paused = true;
    running(&mut app, s);
    let screen = render_to_string(&app, 100, 30);
    assert_eq!(screen.matches("paused").count(), 1, "{screen}");
    // It opens the settings where pausing is.
    let (x, y) = find(&app, "paused");
    click(&mut app, x, y);
    assert_eq!(app.view, View::Settings(Page::General));
    let screen = render_to_string(&app, 100, 30);
    assert!(screen.contains("p resume sharing"), "{screen}");
    for (connection, word) in [
        ("offline", "offline"),
        ("revoked", "needs to reconnect"),
        ("not_paired", "not paired"),
        ("connecting", "connecting"),
    ] {
        running(&mut app, status(connection, vec![]));
        let screen = render_to_string(&app, 100, 30);
        assert!(screen.lines().next().unwrap().contains(word), "{screen}");
    }
}

#[test]
fn the_account_page_disconnects_after_asking() {
    let mut app = app();
    chats_ready(&mut app);
    app.update(char(','));
    app.update(char('4'));
    app.update(char('d'));
    assert_eq!(app.modal, Some(Modal::ConfirmLogout));
    assert_eq!(
        app.update(char('y')),
        vec![Effect::Daemon(DaemonCommand::Logout)]
    );
}

#[test]
fn shows_the_proxy_without_credentials() {
    let mut app = app();
    let mut s = status(
        "connected",
        vec![root("work-docs", "Work docs", "ready", 1532)],
    );
    s.proxy = Some(crate::proxy::ProxyInfo {
        url: "http://alice:***@proxy.corp:3128".into(),
        source: "config".into(),
    });
    running(&mut app, s);
    app.update(char(','));
    app.update(char('4'));
    assert_eq!(app.view, View::Settings(Page::Account));
    let screen = render_to_string(&app, 100, 30);
    assert!(screen.contains("proxy.corp:3128"), "{screen}");
    assert!(!screen.contains("alice"), "{screen}");
}

#[test]
fn snapshot_paused() {
    let mut app = app();
    let mut s = status(
        "connected",
        vec![root("work-docs", "Work docs", "ready", 1532)],
    );
    s.paused = true;
    running(&mut app, s);
    app.update(Msg::Daemon(DaemonMsg::AuditHistory(vec![event(
        "2026-09-25T08:10:00Z",
        "paused",
        None,
    )])));
    assert_snapshot("paused", &app);
}

#[test]
fn snapshot_first_run_offer() {
    let mut app = app();
    running(&mut app, status("connected", vec![]));
    app.update(Msg::Daemon(DaemonMsg::Suggestions(vec![documents()])));
    assert_snapshot("first_run_offer", &app);
}

#[test]
fn snapshot_audit_log() {
    let mut app = app();
    running(
        &mut app,
        status(
            "connected",
            vec![root("work-docs", "Work docs", "ready", 1532)],
        ),
    );
    app.update(Msg::Daemon(DaemonMsg::AuditHistory(history())));
    app.update(char('l'));
    assert_snapshot("audit_log", &app);
}

#[test]
fn snapshot_chat_connect_state() {
    let mut app = app();
    running(
        &mut app,
        status(
            "connected",
            vec![root("work-docs", "Work docs", "ready", 1532)],
        ),
    );
    assert_snapshot("chat_connect_state", &app);
}

#[test]
fn snapshot_add_folder_dialog() {
    let mut app = app();
    running(
        &mut app,
        status(
            "connected",
            vec![root("work-docs", "Work docs", "ready", 1532)],
        ),
    );
    app.update(Msg::Daemon(DaemonMsg::Suggestions(vec![documents()])));
    app.update(char('a'));
    assert_snapshot("add_folder_dialog", &app);
}

/// Changes in the activity log: what each did, and where a move went.
#[test]
fn snapshot_audit_log_changes() {
    let mut app = app();
    let mut writable = root("work-docs", "Work docs", "ready", 1532);
    writable.writable = true;
    running(&mut app, status("connected", vec![writable]));
    let change = |ts: &str, tool_name: &str, path: &str, effect: &str| {
        let mut e = tool(ts, tool_name, Decision::Allowed);
        e.path = Some(path.into());
        e.effect = Some(effect.into());
        e
    };
    let mut created = change(
        "2026-09-25T08:15:00Z",
        "create",
        "work-docs:plans/q4.md",
        "created",
    );
    created.written = Some(2048);
    let mut checked = change(
        "2026-09-25T08:16:00Z",
        "write",
        "work-docs:plans/q4.md",
        "replaced",
    );
    checked.dry_run = Some(true);
    let mut replaced = change(
        "2026-09-25T08:16:30Z",
        "write",
        "work-docs:plans/q4.md",
        "replaced",
    );
    replaced.written = Some(2100);
    replaced.trash = Some("/home/carmine/.local/share/Trash/files/q4.md".into());
    let mut moved = change(
        "2026-09-25T08:17:00Z",
        "move",
        "work-docs:plans/q4.md",
        "moved",
    );
    moved.to = Some("work-docs:archive/q4.md".into());
    let trashed = change("2026-09-25T08:18:00Z", "delete", "work-docs:old", "trashed");
    let mut refused = tool("2026-09-25T08:19:00Z", "create", Decision::Denied);
    refused.path = Some("projects:x.md".into());
    refused.code = Some("not_writable".into());
    refused.reason = Some("Changes aren't allowed in the shared folder “Projects”.".into());
    app.update(Msg::Daemon(DaemonMsg::AuditHistory(vec![
        created, checked, replaced, moved, trashed, refused,
    ])));
    app.update(char('l'));
    assert_snapshot("audit_log_changes", &app);
}

/// `w` asks before allowing changes, and makes a folder read-only at once.
#[test]
fn allowing_changes_asks_first() {
    let mut app = app();
    running(
        &mut app,
        status(
            "connected",
            vec![root("work-docs", "Work docs", "ready", 1532)],
        ),
    );
    app.update(char(','));
    assert!(app.update(char('w')).is_empty());
    assert_snapshot("allow_changes_dialog", &app);
    assert!(app.update(char('z')).is_empty(), "other keys keep asking");
    assert!(app.update(char('n')).is_empty());
    assert_eq!(app.modal, None);
    app.update(char('w'));
    assert_eq!(
        app.update(char('y')),
        vec![Effect::Daemon(DaemonCommand::SetWritable {
            id: "work-docs".into(),
            writable: true,
        })]
    );
    let mut writable = root("work-docs", "Work docs", "ready", 1532);
    writable.writable = true;
    running(&mut app, status("connected", vec![writable]));
    assert_eq!(
        app.update(char('w')),
        vec![Effect::Daemon(DaemonCommand::SetWritable {
            id: "work-docs".into(),
            writable: false,
        })]
    );
    assert_eq!(app.modal, None, "read-only needs no question");
}

/// `m` asks before allowing commands, only where changes are allowed, and
/// `i` switches their network at once.
#[test]
fn allowing_commands_asks_first() {
    let mut app = app();
    running(
        &mut app,
        status(
            "connected",
            vec![root("work-docs", "Work docs", "ready", 1532)],
        ),
    );
    app.update(char(','));
    assert!(app.update(char('m')).is_empty());
    assert_eq!(app.modal, None, "read-only folders run nothing");
    assert!(
        app.notice
            .as_ref()
            .unwrap()
            .text
            .contains("Allow changes in Work docs first")
    );
    let mut writable = root("work-docs", "Work docs", "ready", 1532);
    writable.writable = true;
    running(&mut app, status("connected", vec![writable.clone()]));
    assert!(app.update(char('m')).is_empty());
    assert_snapshot("allow_commands_dialog", &app);
    assert!(app.update(char('n')).is_empty());
    app.update(char('m'));
    assert_eq!(
        app.update(char('y')),
        vec![Effect::Daemon(DaemonCommand::SetCommands {
            id: "work-docs".into(),
            commands: true,
            network: false,
            local_services: None,
        })]
    );
    writable.allows_commands = true;
    running(&mut app, status("connected", vec![writable]));
    assert_eq!(
        app.update(char('i')),
        vec![Effect::Daemon(DaemonCommand::SetCommands {
            id: "work-docs".into(),
            commands: true,
            network: cfg!(windows),
            local_services: Some(true),
        })]
    );
    assert_eq!(
        app.update(char('m')),
        vec![Effect::Daemon(DaemonCommand::SetCommands {
            id: "work-docs".into(),
            commands: false,
            network: false,
            local_services: None,
        })]
    );
}

#[test]
fn snapshot_remove_folder_dialog() {
    let mut app = app();
    running(
        &mut app,
        status(
            "connected",
            vec![root("work-docs", "Work docs", "ready", 1532)],
        ),
    );
    app.update(char(','));
    app.update(char('d'));
    assert_snapshot("remove_folder_dialog", &app);
}

#[test]
fn renders_at_any_size_without_panicking() {
    let mut apps = vec![app()];
    let mut a = app();
    running(
        &mut a,
        status(
            "connected",
            vec![
                root(
                    "work-docs",
                    "A label much longer than any sidebar",
                    "ready",
                    1532,
                ),
                root("projects", "Projects", "indexing", 214),
            ],
        ),
    );
    a.update(Msg::Daemon(DaemonMsg::AuditHistory(history())));
    apps.push(a.clone());
    for page in Page::ALL {
        a.view = View::Settings(page);
        apps.push(a.clone());
    }
    a.view = View::Settings(Page::Folders);
    a.update(char('d'));
    apps.push(a.clone());
    a.modal = Some(Modal::Help { scroll: 0 });
    apps.push(a.clone());
    a.modal = None;
    a.view = View::Chat;
    a.update(char('l'));
    apps.push(a);
    let mut offer = app();
    running(&mut offer, status("revoked", vec![]));
    offer.update(Msg::Daemon(DaemonMsg::Suggestions(vec![documents()])));
    offer.update(char('a'));
    apps.push(offer);
    for app in &apps {
        for (w, h) in [
            (1, 1),
            (20, 5),
            (40, 12),
            (63, 20),
            (64, 8),
            (90, 30),
            (240, 70),
        ] {
            render_to_string(app, w, h);
        }
    }
}

// ---------------------------------------------------------------- reducer

#[test]
fn quits_on_q_and_ctrl_c() {
    let mut app = app();
    assert_eq!(app.update(char('q')), vec![Effect::Quit]);
    let mut app = self::app();
    let ctrl_c = || Msg::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
    assert!(app.update(ctrl_c()).is_empty(), "once only warns");
    assert!(!app.quit);
    assert!(app.notice.as_ref().unwrap().text.contains("again to quit"));
    // Another key in between starts over.
    app.update(key(KeyCode::Down));
    assert!(app.update(ctrl_c()).is_empty());
    assert_eq!(app.update(ctrl_c()), vec![Effect::Quit]);
    assert!(app.quit);
}

#[test]
fn pause_toggles_from_the_daemons_state() {
    let mut app = app();
    assert!(app.update(char('p')).is_empty(), "nothing known yet");
    running(&mut app, status("connected", vec![]));
    assert_eq!(
        app.update(char('p')),
        vec![Effect::Daemon(DaemonCommand::Pause)]
    );
    let mut s = status("connected", vec![]);
    s.paused = true;
    running(&mut app, s);
    assert_eq!(
        app.update(char('p')),
        vec![Effect::Daemon(DaemonCommand::Resume)]
    );
}

#[test]
fn documents_is_shared_only_on_an_explicit_yes() {
    let mut app = app();
    running(&mut app, status("connected", vec![]));
    app.update(Msg::Daemon(DaemonMsg::Suggestions(vec![documents()])));
    assert!(app.offer().is_some());

    // Other keys don't share it.
    for c in ['j', 'k', 'l', 'l', 'x'] {
        let effects = app.update(char(c));
        assert!(
            !effects
                .iter()
                .any(|e| matches!(e, Effect::Daemon(DaemonCommand::AddRoot { .. }))),
            "{c} shared a folder"
        );
    }
    assert_eq!(
        app.update(char('y')),
        vec![Effect::Daemon(DaemonCommand::AddRoot {
            path: "/home/carmine/Documents".into(),
            label: Some("Documents".into()),
            i_know: false,
        })]
    );
    assert!(app.offer().is_none(), "asked once");
}

#[test]
fn declining_the_offer_hides_it() {
    let mut app = app();
    running(&mut app, status("connected", vec![]));
    app.update(Msg::Daemon(DaemonMsg::Suggestions(vec![documents()])));
    assert!(app.update(char('n')).is_empty());
    assert!(app.offer().is_none());
    assert!(app.update(char('y')).is_empty());
}

#[test]
fn no_offer_when_something_is_shared_or_documents_is_missing() {
    let mut app = app();
    running(
        &mut app,
        status("connected", vec![root("a", "A", "ready", 1)]),
    );
    app.update(Msg::Daemon(DaemonMsg::Suggestions(vec![documents()])));
    assert!(app.offer().is_none());

    let mut app = self::app();
    running(&mut app, status("connected", vec![]));
    let mut missing = documents();
    missing.exists = false;
    app.update(Msg::Daemon(DaemonMsg::Suggestions(vec![missing])));
    assert!(app.offer().is_none());
}

#[test]
fn adding_a_folder_prefills_documents_and_takes_typing() {
    let mut app = app();
    running(&mut app, status("connected", vec![]));
    app.update(Msg::Daemon(DaemonMsg::Suggestions(vec![documents()])));
    app.update(char('a'));
    assert_eq!(
        app.modal,
        Some(Modal::AddRoot {
            input: "/home/carmine/Documents".into()
        })
    );
    // Ctrl-W drops the last path component; typing and paste append.
    app.update(Msg::Key(KeyEvent::new(
        KeyCode::Char('w'),
        KeyModifiers::CONTROL,
    )));
    for c in "Work".chars() {
        app.update(char(c));
    }
    app.update(Msg::Paste("/Plans\n".into()));
    assert_eq!(
        app.update(key(KeyCode::Enter)),
        vec![Effect::Daemon(DaemonCommand::AddRoot {
            path: "/home/carmine/Work/Plans".into(),
            label: None,
            i_know: false,
        })]
    );
    assert_eq!(app.modal, None);

    app.update(char('a'));
    assert!(app.update(key(KeyCode::Esc)).is_empty());
    assert_eq!(app.modal, None);
}

#[test]
fn a_too_broad_folder_asks_before_i_know() {
    let mut app = app();
    running(&mut app, status("connected", vec![]));
    let command = DaemonCommand::AddRoot {
        path: "/home/carmine".into(),
        label: None,
        i_know: false,
    };
    app.update(Msg::Daemon(DaemonMsg::Done {
        command,
        result: Err(
            "refusing to share /home/carmine: it is your home folder. Share a narrower \
                     folder, or pass --i-know if you really mean it"
                .into(),
        ),
    }));
    assert_eq!(
        app.modal,
        Some(Modal::ConfirmBroad {
            path: "/home/carmine".into(),
            reason: "It is your home folder".into(),
        })
    );
    assert_eq!(
        app.update(char('y')),
        vec![Effect::Daemon(DaemonCommand::AddRoot {
            path: "/home/carmine".into(),
            label: None,
            i_know: true,
        })]
    );
}

#[test]
fn removing_a_folder_needs_confirmation() {
    let mut app = app();
    running(
        &mut app,
        status(
            "connected",
            vec![root("a", "A", "ready", 1), root("b", "B", "ready", 1)],
        ),
    );
    app.update(char(','));
    assert_eq!(app.view, View::Settings(Page::Folders));
    app.update(key(KeyCode::Down));
    app.update(char('d'));
    assert!(matches!(app.modal, Some(Modal::ConfirmRemove { ref id, .. }) if id == "b"));
    assert!(app.update(char('z')).is_empty(), "other keys keep asking");
    assert!(app.update(char('n')).is_empty());
    assert_eq!(app.modal, None);

    app.update(char('x'));
    assert_eq!(
        app.update(char('y')),
        vec![Effect::Daemon(DaemonCommand::RemoveRoot { id: "b".into() })]
    );
}

#[test]
fn selection_stays_in_range_when_roots_go_away() {
    let mut app = app();
    running(
        &mut app,
        status(
            "connected",
            vec![root("a", "A", "ready", 1), root("b", "B", "ready", 1)],
        ),
    );
    app.update(char(','));
    app.update(key(KeyCode::Down));
    app.update(key(KeyCode::Down));
    assert_eq!(app.selected_root, 1);
    running(
        &mut app,
        status("connected", vec![root("a", "A", "ready", 1)]),
    );
    assert_eq!(app.selected_root, 0);
}

#[test]
fn command_results_become_notices() {
    let mut app = app();
    app.update(Msg::Daemon(DaemonMsg::Done {
        command: DaemonCommand::Pause,
        result: Ok("Paused.".into()),
    }));
    assert_eq!(app.notice.as_ref().unwrap().signal, Signal::Positive);
    app.update(Msg::Daemon(DaemonMsg::Done {
        command: DaemonCommand::RemoveRoot { id: "x".into() },
        result: Err("no root matches x".into()),
    }));
    let notice = app.notice.clone().unwrap();
    assert_eq!(notice.signal, Signal::Negative);
    assert_eq!(notice.text, "no root matches x");
    app.update(char('j'));
    assert_eq!(app.notice, None, "a key clears it");
}

#[test]
fn audit_history_and_live_entries_merge_without_duplicates() {
    let mut app = app();
    let history = history();
    let live = history.last().unwrap().clone();
    let newer = event("2026-09-25T08:19:59Z", "paused", None);
    app.update(Msg::Daemon(DaemonMsg::Audit(Box::new(live))));
    app.update(Msg::Daemon(DaemonMsg::Audit(Box::new(newer.clone()))));
    app.update(Msg::Daemon(DaemonMsg::AuditHistory(history.clone())));
    assert_eq!(app.audit.len(), history.len() + 1);
    assert_eq!(app.audit.last(), Some(&newer));
}

#[test]
fn the_log_view_scrolls_and_follows() {
    let mut app = app();
    app.update(Msg::Daemon(DaemonMsg::AuditHistory(history())));
    app.update(char('l'));
    assert_eq!(app.view, View::Settings(Page::Activity));
    app.update(key(KeyCode::PageUp));
    let first = history().len() - 1;
    assert_eq!(app.log_scroll, first, "at most to the first entry");
    app.update(Msg::Daemon(DaemonMsg::Audit(Box::new(event(
        "2026-09-25T08:20:00Z",
        "resumed",
        None,
    )))));
    assert_eq!(app.log_scroll, first + 1, "scrolled view stays put");
    app.update(key(KeyCode::End));
    assert_eq!(app.log_scroll, 0);
    app.update(key(KeyCode::Esc));
    assert_eq!(app.view, View::Chat);
}

#[test]
fn losing_the_daemon_forgets_its_state() {
    let mut app = app();
    running(
        &mut app,
        status("connected", vec![root("a", "A", "ready", 1)]),
    );
    app.update(Msg::Daemon(DaemonMsg::Lost));
    assert_eq!(app.daemon, Daemon::Unknown);
    assert_eq!(
        app.update(char('r')),
        vec![Effect::Daemon(DaemonCommand::Retry)]
    );
}

#[test]
fn a_newer_protocol_is_flagged() {
    let mut app = app();
    let mut s = status("connected", vec![]);
    s.protocol = 2;
    running(&mut app, s);
    assert_eq!(app.notice.as_ref().unwrap().signal, Signal::Attention);
}

#[test]
fn parses_the_daemons_status_json() {
    let json = serde_json::json!({
        "ok": true, "protocol": 1, "version": "0.1.0", "platform": "linux", "pid": 1,
        "paired": true, "server": "https://chatwithwork.com", "device_id": "42",
        "paused": false, "future_field": [1, 2],
        "connection": { "connection": "connected", "since": "2026-09-25T08:14:03Z" },
        "roots": [{ "id": "w", "label": "W", "available": false, "index": "ready",
                    "indexed_files": 3, "local_path": "/w" }]
    });
    let status: DaemonStatus = serde_json::from_value(json).unwrap();
    assert_eq!(status.connection.connection, "connected");
    assert!(!status.roots[0].available);
    assert_eq!(status.roots[0].indexed_files, 3);
}

#[test]
fn locked_composer_takes_no_input() {
    let mut app = app();
    running(&mut app, status("connected", vec![]));
    app.update(key(KeyCode::Tab));
    assert_eq!(app.focus, Focus::Chats, "nothing else to focus");
    app.update(char('i'));
    assert_eq!(app.focus, Focus::Chats);
    assert!(app.start().is_empty(), "no chat calls");
}

#[test]
fn redraws_only_when_something_changes() {
    let mut app = app();
    assert_eq!(app.next_wakeup(NOW), None, "idle");
    running(
        &mut app,
        status("connected", vec![root("a", "A", "indexing", 1)]),
    );
    assert_eq!(app.next_wakeup(NOW), None, "the folders aren't on screen");
    app.update(char(','));
    assert_eq!(app.next_wakeup(NOW), Some(FRAME), "their spinner is");
    running(
        &mut app,
        status("connected", vec![root("a", "A", "ready", 1)]),
    );
    assert_eq!(app.next_wakeup(NOW), None);
    running(&mut app, status("connecting", vec![]));
    assert_eq!(app.next_wakeup(NOW), Some(FRAME), "connecting spins");
    running(&mut app, status("connected", vec![]));

    // Activity coming in changes nothing that counts time.
    let recent = event("2026-09-25T08:19:58.250Z", "connected", None);
    app.update(Msg::Daemon(DaemonMsg::Audit(Box::new(recent))));
    assert_eq!(app.next_wakeup(NOW), None);
    app.update(key(KeyCode::Esc));
    assert_eq!(app.next_wakeup(NOW), None);
}

#[test]
fn pairing_starts_only_when_needed_and_can_be_cancelled() {
    let mut app = app();
    running(
        &mut app,
        status(
            "connected",
            vec![root("work-docs", "Work docs", "ready", 3)],
        ),
    );
    assert!(app.update(char('c')).is_empty(), "already paired");
    assert_eq!(app.pairing, None);

    running(&mut app, status("revoked", vec![]));
    assert_eq!(
        app.update(char('c')),
        vec![Effect::Daemon(DaemonCommand::Pair)]
    );
    assert_eq!(app.pairing, Some(Pairing::Starting));
    assert!(app.update(char('c')).is_empty(), "one pairing at a time");
    assert_eq!(
        app.update(key(KeyCode::Esc)),
        vec![Effect::Daemon(DaemonCommand::CancelPairing)]
    );
    assert_eq!(app.pairing, None);
    // The cancelled pairing's thread reports back quietly.
    app.update(Msg::Daemon(DaemonMsg::Pairing(PairingMsg::Finished(Err(
        "pairing was cancelled".into(),
    )))));
    assert_eq!(app.notice, None);
}

#[test]
fn a_finished_pairing_says_so_and_looks_again() {
    let mut app = app();
    running(&mut app, status("not_paired", vec![]));
    app.update(char('c'));
    let effects = app.update(Msg::Daemon(DaemonMsg::Pairing(PairingMsg::Finished(Ok(
        "https://chatwithwork.com".into(),
    )))));
    assert_eq!(effects, vec![Effect::Daemon(DaemonCommand::Retry)]);
    assert_eq!(app.pairing, None);
    assert!(app.notice.as_ref().unwrap().text.contains("Paired with"));
}

#[test]
fn s_starts_a_daemon_that_isnt_running() {
    let mut app = app();
    app.update(Msg::Daemon(DaemonMsg::NotRunning {
        offline: Box::new(Offline::default()),
        audit: vec![],
        suggestion: None,
    }));
    assert_eq!(
        app.update(char('s')),
        vec![Effect::Daemon(DaemonCommand::InstallService)]
    );
}

#[test]
fn the_stopped_notice_goes_when_the_daemon_is_back() {
    let mut app = app();
    running(&mut app, status("connected", vec![]));
    app.update(Msg::Daemon(DaemonMsg::Lost));
    assert!(app.notice.is_some());
    running(&mut app, status("connected", vec![]));
    assert_eq!(app.notice, None);
}

// ------------------------------------------------------------------ chats

fn summary(number: u64, title: &str, updated_at: &str) -> ChatSummary {
    ChatSummary {
        number,
        title: title.into(),
        state: "idle".into(),
        project: None,
        mine: true,
        updated_at: updated_at.into(),
        created_at: updated_at.into(),
        url: format!("https://chatwithwork.com/482139075/chats/{number}"),
        model: None,
        share: None,
        web_search: false,
        schedule: None,
        can: None,
        ..ChatSummary::default()
    }
}

fn saved_chat() -> App {
    let mut app = app();
    running(&mut app, status("offline", vec![]));
    let mut list = chat_list();
    list.cached_at = Some("2026-09-25T08:13:00Z".into());
    app.update(Msg::Chat(ChatMsg::Listed(Ok(list))));
    assert!(app.chat.select(SideItem::Chat(42)));
    app.update(key(KeyCode::Enter));
    let mut copy = budget_transcript("idle");
    copy.cached_at = Some("2026-09-25T08:14:00Z".into());
    app.update(Msg::Chat(ChatMsg::Shown {
        chat: 42,
        result: Ok(copy),
    }));
    app
}

#[test]
fn snapshot_offline_chat() {
    let mut app = saved_chat();
    app.update(key(KeyCode::Esc));
    assert_snapshot("offline_chat", &app);
    let narrow = render_to_string(&app, 76, 24);
    assert!(narrow.contains("Offline · saved 6 min ago"));
    assert!(!narrow.contains("reconnect to…"));
    assert!(!narrow.contains("New chat"));
    assert!(narrow.contains("Reconnect"));
}

#[test]
fn offline_reading_never_sends_or_queues_a_question() {
    let mut app = saved_chat();
    for message in [char('q'), char('x'), char('/'), key(KeyCode::Enter)] {
        assert!(app.update(message).is_empty());
    }
    assert!(app.chat.input.is_empty());
    assert!(!app.chat.sending);
    assert!(!app.quit);
    app.update(key(KeyCode::Esc));
    app.update(char('n'));
    assert_eq!(app.chat.open, Some(42));
    assert!(app.chat.select(SideItem::Reconnect));
    let effects = app.update(key(KeyCode::Enter));
    assert!(effects.contains(&Effect::Chat(ChatCommand::List)));
    assert!(effects.contains(&Effect::Chat(ChatCommand::Open(42))));
}

#[test]
fn coming_back_online_refreshes_both_the_list_and_the_open_transcript() {
    let mut app = saved_chat();
    let effects = app.update(Msg::Daemon(DaemonMsg::Status(Box::new(status(
        "connected",
        vec![],
    )))));
    assert!(effects.contains(&Effect::Chat(ChatCommand::List)));
    assert!(effects.contains(&Effect::Chat(ChatCommand::Open(42))));
    app.update(Msg::Chat(ChatMsg::Listed(Ok(chat_list()))));
    assert!(
        app.chat.cached_at().is_some(),
        "wait for the transcript too"
    );
    app.update(Msg::Chat(ChatMsg::Shown {
        chat: 42,
        result: Ok(budget_transcript("idle")),
    }));
    assert!(app.chat.cached_at().is_none());
    assert!(app.chat.locked_reason().is_none());
}

#[test]
fn a_live_refusal_or_a_policy_change_drops_the_saved_screen() {
    for live in [
        ListLive::Refused,
        ListLive::Account(super::chat::AccountUpdate::default()),
    ] {
        let mut app = saved_chat();
        let old_generation = app.chat_generation;
        app.update(Msg::Chat(ChatMsg::ListLive(live)));
        assert!(app.chat_generation != old_generation);
        assert!(app.chat.list.chats.is_empty());
        assert!(app.chat.transcript.is_none());
    }
    let mut app = saved_chat();
    let mut list = chat_list();
    list.chats.retain(|c| c.number != 42);
    app.update(Msg::Chat(ChatMsg::Listed(Ok(list))));
    assert!(app.chat.transcript.is_none());
    assert!(!render_to_string(&app, 100, 30).contains("signed off by"));
}

#[test]
fn an_unread_chat_and_a_refusal_never_display_the_previous_copy() {
    let mut app = saved_chat();
    app.update(key(KeyCode::Esc));
    let other = app
        .chat
        .list
        .chats
        .iter()
        .find(|c| c.number != 42 && c.project.is_none())
        .unwrap()
        .number;
    assert!(app.chat.select(SideItem::Chat(other)));
    app.update(key(KeyCode::Enter));
    app.update(Msg::Chat(ChatMsg::Shown {
        chat: other,
        result: Err(Failure::new("unreachable", "offline")),
    }));
    let screen = render_to_string(&app, 100, 30);
    assert!(screen.contains("hasn't been saved"), "{screen}");
    assert!(!screen.contains("signed off by"));
    app.update(Msg::Chat(ChatMsg::Shown {
        chat: other,
        result: Err(Failure::new("forbidden", "Denied")),
    }));
    assert!(app.chat.list.chats.is_empty());
    assert!(app.chat.transcript.is_none());
}

fn chat_list() -> ChatList {
    let mut launch = summary(40, "Launch plan for Falcon", "2026-09-25T07:02:00Z");
    launch.project = Some(Project {
        id: 3,
        name: "Falcon".into(),
        ..Project::default()
    });
    launch.mine = false;
    ChatList {
        cached_at: None,
        copy_answers_as: Default::default(),
        chats: vec![
            summary(42, "Q3 budget", "2026-09-25T08:14:03Z"),
            launch,
            summary(38, "Onboarding checklist", "2026-09-24T16:30:00Z"),
            summary(31, "Vendor contracts", "2026-09-19T10:00:00Z"),
            summary(27, "Hiring plan", "2026-09-02T10:00:00Z"),
        ],
        projects: vec![Project {
            id: 3,
            name: "Falcon".into(),
            ..Project::default()
        }],
        account: Named {
            name: "Plenty".into(),
            ..Named::default()
        },
        user: Named {
            name: "Carmine".into(),
            ..Named::default()
        },
        locked_reason: None,
        web_search: Default::default(),
        credits: Some(super::chat::Credits {
            left: 1250,
            capacity: 5000,
            running_low: false,
        }),
        links: super::chat::Links {
            projects: Some("https://chatwithwork.com/482139075/projects".into()),
            settings: ["Account", "Usage", "Connectors"]
                .iter()
                .map(|label| super::chat::SettingsLink {
                    tab: label.to_lowercase(),
                    label: label.to_string(),
                    url: format!(
                        "https://chatwithwork.com/482139075/settings?tab={}",
                        label.to_lowercase()
                    ),
                    ..super::chat::SettingsLink::default()
                })
                .collect(),
            ..super::chat::Links::default()
        },
        sidebar: None,
        // Falcon is pinned; projects show in the tree, not under Pinned.
        pins: super::chat::Pins {
            projects: vec![3],
            ..super::chat::Pins::default()
        },
    }
}

fn budget_transcript(state: &str) -> Transcript {
    let mut chat = summary(42, "Q3 budget", "2026-09-25T08:14:03Z");
    chat.state = state.into();
    Transcript {
        cached_at: None,
        chat,
        locked_reason: None,
        approvals: vec![],
        questions: vec![],
        queued: vec![],
        bot_draft: None,
        entries: vec![
            Entry::User {
                id: 1,
                content: "What did we budget for Q3, and who signed it off?".into(),
                author: None,
                attachments: vec![],
            },
            Entry::Activity {
                glyphs: vec![],
                id: 2,
                title: "Searched Drive and Carmine's MacBook".into(),
                details: Some("2 searches, read 1 file".into()),
                progress: None,
                services: vec!["Drive".into(), "Carmine's MacBook".into()],
                logos: vec![],
                pending: false,
                steps: vec![
                    Step {
                        code: None,
                        downloads: vec![],
                        glyph: None,
                        summary: "Searched Drive for “q3 budget”".into(),
                        pending: false,
                        files: vec!["Q3 plan.pdf".into(), "Budget 2026.xlsx".into()],
                        app: None,
                        waiting: false,
                        logo: None,
                        ..Step::default()
                    },
                    Step {
                        code: None,
                        downloads: vec![],
                        glyph: None,
                        summary: "Read plans/q3.md".into(),
                        pending: false,
                        files: vec![],
                        app: None,
                        waiting: false,
                        logo: None,
                        ..Step::default()
                    },
                ],
            },
            Entry::Assistant {
                id: 3,
                content: "The Q3 budget is **€40k**, signed off by *Ada* on 12 September.\n\n\
                          - Marketing: €18k\n- Engineering: `€22k`\n\n\
                          Details are in [the plan](https://drive.google.com/file/d/q3)."
                    .into(),
                sources: vec![Source {
                    title: "Q3 plan.pdf".into(),
                    url: Some("https://drive.google.com/file/d/q3".into()),
                    icon: None,
                }],
                answered_with: None,
            },
        ],
    }
}

fn chats_ready(app: &mut App) {
    running(
        app,
        status(
            "connected",
            vec![root("work-docs", "Work docs", "ready", 1532)],
        ),
    );
    app.update(Msg::Chat(ChatMsg::Listed(Ok(chat_list()))));
}

fn open_budget(app: &mut App) -> Vec<Effect> {
    chats_ready(app);
    assert!(app.chat.select(SideItem::Chat(42)));
    app.update(key(KeyCode::Enter))
}

#[test]
fn snapshot_chat_conversation() {
    let mut app = app();
    assert_eq!(
        open_budget(&mut app),
        vec![
            Effect::Chat(ChatCommand::Open(42)),
            Effect::Chat(ChatCommand::Follow(Some(42)))
        ]
    );
    app.update(Msg::Chat(ChatMsg::Shown {
        chat: 42,
        result: Ok(budget_transcript("idle")),
    }));
    app.update(key(KeyCode::Esc));
    assert_eq!(app.focus, Focus::Chats);
    assert_snapshot("chat_conversation", &app);
}

#[test]
fn snapshot_chat_streaming() {
    let mut app = app();
    open_budget(&mut app);
    let mut transcript = budget_transcript("processing");
    transcript.entries.push(Entry::User {
        id: 4,
        content: "And Q4?".into(),
        author: None,
        attachments: vec![],
    });
    transcript.entries.push(Entry::Activity {
        glyphs: vec![],
        id: 5,
        title: "Searching Carmine's MacBook".into(),
        details: Some("1 search".into()),
        progress: None,
        services: vec!["Carmine's MacBook".into()],
        logos: vec![],
        pending: true,
        steps: vec![Step {
            code: None,
            downloads: vec![],
            glyph: None,
            summary: "Searching for “q4 budget”…".into(),
            pending: true,
            files: vec![],
            app: None,
            waiting: false,
            logo: None,
            ..Step::default()
        }],
    });
    app.update(Msg::Chat(ChatMsg::Shown {
        chat: 42,
        result: Ok(transcript),
    }));
    app.update(Msg::Chat(ChatMsg::Live {
        chat: 42,
        live: Live::Progress("Reading plans/q4.md · 3 of 5".into()),
    }));
    assert_snapshot("chat_streaming", &app);
}

#[test]
fn snapshot_chat_needs_approval() {
    let mut app = app();
    running(
        &mut app,
        status(
            "connected",
            vec![root("work-docs", "Work docs", "ready", 1532)],
        ),
    );
    app.update(Msg::Chat(ChatMsg::Listed(Err(Failure {
        code: "chat_access_required".into(),
        message: "Allow this computer to use your chats in Settings".into(),
        approve_url: Some(
            "https://chatwithwork.com/482139075/settings?tab=connectors#computers".into(),
        ),
        requested: false,
    }))));
    assert_snapshot("chat_needs_approval", &app);

    assert_eq!(
        app.update(char('o')),
        vec![Effect::Chat(ChatCommand::RequestAccess)]
    );
    let url = "https://chatwithwork.com/482139075/settings?tab=connectors#computers";
    assert_eq!(
        app.update(Msg::Chat(ChatMsg::Access(Ok(AccessRequest {
            granted: false,
            requested: true,
            approve_url: Some(url.into()),
        })))),
        vec![Effect::Chat(ChatCommand::OpenUrl(url.into()))]
    );
    app.notice = None;
    assert_snapshot("chat_waiting_for_approval", &app);

    // Once allowed, the poll's list arrives and the chats show.
    app.update(Msg::Chat(ChatMsg::Listed(Ok(chat_list()))));
    assert!(app.chat.ready());
    assert_eq!(app.focus, Focus::Chats);
}

#[test]
fn a_request_made_elsewhere_is_waited_for_too() {
    let mut app = app();
    running(&mut app, status("connected", vec![]));
    let effects = app.update(Msg::Chat(ChatMsg::Listed(Err(Failure {
        code: "chat_access_required".into(),
        message: "Allow it".into(),
        approve_url: None,
        requested: true,
    }))));
    assert_eq!(effects, vec![Effect::Chat(ChatCommand::WaitForAccess)]);
}

#[test]
fn chats_taken_back_show_at_once_and_come_back_live() {
    let mut app = app();
    open_budget(&mut app);
    app.update(Msg::Chat(ChatMsg::Shown {
        chat: 42,
        result: Ok(budget_transcript("idle")),
    }));
    // The server refuses to follow the chat after a reconnect: ask why.
    assert_eq!(
        app.update(Msg::Chat(ChatMsg::Live {
            chat: 42,
            live: Live::Refused
        })),
        vec![Effect::Chat(ChatCommand::List)]
    );
    app.update(Msg::Chat(ChatMsg::Listed(Err(Failure {
        code: "chat_access_required".into(),
        message: "Allow it".into(),
        approve_url: None,
        requested: false,
    }))));
    assert!(matches!(app.chat.access, Access::NeedsApproval { .. }));
    assert_eq!(app.focus, Focus::Chats, "nothing to type into");

    // Allowed again: the list is kept current, and the open chat is read
    // and followed again.
    assert_eq!(
        app.update(Msg::Chat(ChatMsg::Listed(Ok(chat_list())))),
        vec![
            Effect::Chat(ChatCommand::FollowList(true)),
            Effect::Chat(ChatCommand::Follow(Some(42))),
            Effect::Chat(ChatCommand::Open(42)),
        ]
    );
    assert_eq!(app.chat.following, Following::Starting);
}

#[test]
fn a_chat_refused_while_chats_still_work_is_not_followed_in_a_loop() {
    let mut app = app();
    open_budget(&mut app);
    app.update(Msg::Chat(ChatMsg::Shown {
        chat: 42,
        result: Ok(budget_transcript("idle")),
    }));
    assert_eq!(
        app.update(Msg::Chat(ChatMsg::Live {
            chat: 42,
            live: Live::Refused
        })),
        vec![Effect::Chat(ChatCommand::List)]
    );
    assert!(app.chat.ready(), "still usable while the list says why");
    // The list works: the refusal was about this chat. Following it again
    // would only be refused again.
    assert!(
        app.update(Msg::Chat(ChatMsg::Listed(Ok(chat_list()))))
            .is_empty()
    );
    assert_eq!(app.chat.following, Following::Refused);
    let screen = render_to_string(&app, 100, 30);
    assert!(screen.contains("not live"), "{screen}");

    // r tries again, once.
    app.update(key(KeyCode::Esc));
    let effects = app.update(char('r'));
    assert!(effects.contains(&Effect::Chat(ChatCommand::Follow(Some(42)))));
    assert_eq!(app.chat.following, Following::Starting);
}

#[test]
fn a_connection_that_cant_follow_chats_asks_nothing_more() {
    let mut app = app();
    open_budget(&mut app);
    app.update(Msg::Chat(ChatMsg::Shown {
        chat: 42,
        result: Ok(budget_transcript("idle")),
    }));
    assert!(
        app.update(Msg::Chat(ChatMsg::Live {
            chat: 42,
            live: Live::Unsupported
        }))
        .is_empty()
    );
    assert_eq!(app.chat.following, Following::Unsupported);
    assert!(app.chat.ready());
    assert!(
        app.update(Msg::Chat(ChatMsg::Listed(Ok(chat_list()))))
            .is_empty()
    );
    let screen = render_to_string(&app, 100, 30);
    assert!(screen.contains("not live"), "{screen}");
}

#[test]
fn a_reconnect_follows_the_open_chat_once() {
    let mut app = app();
    open_budget(&mut app);
    app.update(Msg::Chat(ChatMsg::Shown {
        chat: 42,
        result: Ok(budget_transcript("idle")),
    }));
    app.update(Msg::Chat(ChatMsg::Listed(Err(Failure::new(
        "daemon_stopped",
        "Gone.",
    )))));
    let effects = app.update(Msg::Daemon(DaemonMsg::Status(Box::new(status(
        "connected",
        vec![],
    )))));
    assert_eq!(
        effects
            .iter()
            .filter(|e| **e == Effect::Chat(ChatCommand::Follow(Some(42))))
            .count(),
        1
    );
    assert!(
        !app.update(Msg::Chat(ChatMsg::Listed(Ok(chat_list()))))
            .contains(&Effect::Chat(ChatCommand::Follow(Some(42)))),
        "already following"
    );
}

#[test]
fn snapshot_chat_search() {
    let mut app = app();
    chats_ready(&mut app);
    app.update(char('/'));
    for c in "pla".chars() {
        app.update(char(c));
    }
    assert_eq!(app.chat.visible().len(), 2, "Launch plan and Hiring plan");
    assert_snapshot("chat_search", &app);
    app.update(key(KeyCode::Down));
    assert_eq!(
        app.update(key(KeyCode::Enter)),
        vec![
            Effect::Chat(ChatCommand::Open(27)),
            Effect::Chat(ChatCommand::Follow(Some(27)))
        ]
    );
    assert_eq!(app.chat.search, None);
    assert_eq!(app.chat.selected_chat().map(|c| c.number), Some(27));
}

#[test]
fn snapshot_chat_new() {
    let mut app = app();
    chats_ready(&mut app);
    assert!(app.update(char('n')).is_empty(), "nothing followed yet");
    assert_eq!(app.focus, Focus::Composer);
    for c in "What changed in Falcon this week?".chars() {
        app.update(char(c));
    }
    assert_snapshot("chat_new", &app);
}

#[test]
fn chats_load_once_a_running_daemon_is_paired() {
    let mut app = app();
    let effects = app.update(Msg::Daemon(DaemonMsg::Status(Box::new(status(
        "not_paired",
        vec![],
    )))));
    assert!(effects.is_empty());
    assert_eq!(app.chat.access, Access::Unknown);

    let effects = app.update(Msg::Daemon(DaemonMsg::Status(Box::new(status(
        "connected",
        vec![],
    )))));
    assert_eq!(
        effects,
        vec![
            Effect::Chat(ChatCommand::List),
            Effect::Chat(ChatCommand::FollowList(true))
        ]
    );
    assert_eq!(app.chat.access, Access::Loading);
    // More status events don't ask again.
    assert!(
        app.update(Msg::Daemon(DaemonMsg::Status(Box::new(status(
            "connected",
            vec![]
        )))))
        .is_empty()
    );
    app.update(Msg::Chat(ChatMsg::Listed(Ok(chat_list()))));
    assert!(app.chat.ready());
    assert_eq!(app.focus, Focus::Chats);
    assert_eq!(app.focus_order(), vec![Focus::Chats, Focus::Composer]);

    // The daemon going away forgets that chats worked.
    app.update(Msg::Daemon(DaemonMsg::Lost));
    assert_eq!(app.chat.access, Access::Unknown);
}

#[test]
fn a_streamed_answer_builds_up_then_the_chat_is_read_back() {
    let mut app = app();
    chats_ready(&mut app);
    app.update(char('n'));
    for c in "q3 budget?".chars() {
        app.update(char(c));
    }
    assert_eq!(
        app.update(key(KeyCode::Enter)),
        vec![
            Effect::Remember("q3 budget?".into()),
            Effect::Chat(ChatCommand::Send {
                web_search: None,
                chat: None,
                text: "q3 budget?".into(),
                model: None,
                project: None,
                attachments: vec![],
            })
        ]
    );
    assert!(app.chat.working());
    assert_eq!(app.chat.pending_question.as_deref(), Some("q3 budget?"));

    let mut started = summary(43, "Chat #43", "2026-09-25T08:20:00Z");
    started.state = "processing".into();
    let effects = app.update(Msg::Chat(ChatMsg::Sent {
        chat: None,
        result: Ok(started),
    }));
    assert_eq!(
        effects,
        vec![
            Effect::Chat(ChatCommand::List),
            Effect::Chat(ChatCommand::Follow(Some(43))),
            Effect::Chat(ChatCommand::Open(43)),
        ]
    );
    assert_eq!(app.chat.open, Some(43));

    // Changes while a read is under way ask for one more read, not many.
    for _ in 0..3 {
        assert!(
            app.update(Msg::Chat(ChatMsg::Live {
                chat: 43,
                live: Live::Changed
            }))
            .is_empty()
        );
    }
    for (seq, text) in [(7, "€40k."), (2, "It's "), (7, "€40k.")] {
        app.update(Msg::Chat(ChatMsg::Live {
            chat: 43,
            live: Live::Chunk {
                message_id: 9,
                seq: Some(seq),
                text: text.into(),
            },
        }));
    }
    assert_eq!(
        app.chat.streamed.get(&9).map(String::as_str),
        Some("It's €40k.")
    );

    let mut transcript = budget_transcript("processing");
    transcript.chat.number = 43;
    transcript.entries = vec![
        Entry::User {
            id: 8,
            content: "q3 budget?".into(),
            author: None,
            attachments: vec![],
        },
        Entry::Assistant {
            id: 9,
            content: String::new(),
            sources: vec![],
            answered_with: None,
        },
    ];
    let effects = app.update(Msg::Chat(ChatMsg::Shown {
        chat: 43,
        result: Ok(transcript.clone()),
    }));
    assert_eq!(
        effects,
        vec![Effect::Chat(ChatCommand::Open(43))],
        "the stale read"
    );
    assert_eq!(
        app.chat.pending_question, None,
        "the chat shows the question"
    );
    assert!(
        app.chat.streamed.contains_key(&9),
        "an empty answer keeps what streamed"
    );
    let screen = render_to_string(&app, 100, 30);
    assert!(screen.contains("It's €40k."), "{screen}");

    transcript.chat.state = "idle".into();
    transcript.entries[1] = Entry::Assistant {
        id: 9,
        content: "It's €40k.".into(),
        sources: vec![],
        answered_with: None,
    };
    app.update(Msg::Chat(ChatMsg::Shown {
        chat: 43,
        result: Ok(transcript),
    }));
    assert!(app.chat.streamed.is_empty());
    assert!(!app.chat.working());
    assert_eq!(app.next_wakeup(NOW), None, "nothing moves once it's done");
    app.update(Msg::Chat(ChatMsg::Live {
        chat: 43,
        live: Live::Chunk {
            message_id: 9,
            seq: Some(7),
            text: "€40k.".into(),
        },
    }));
    assert!(app.chat.streamed.is_empty());
    assert!(!app.chat.working());
}

#[test]
fn esc_stops_an_answer_then_goes_back_to_the_list() {
    let mut app = app();
    open_budget(&mut app);
    app.update(Msg::Chat(ChatMsg::Shown {
        chat: 42,
        result: Ok(budget_transcript("processing")),
    }));
    assert_eq!(app.focus, Focus::Composer);
    assert_eq!(
        app.update(key(KeyCode::Esc)),
        vec![Effect::Chat(ChatCommand::Cancel(42))]
    );
    assert!(app.chat.stopping);
    assert!(app.update(key(KeyCode::Esc)).is_empty());
    assert_eq!(app.focus, Focus::Chats);
}

#[test]
fn a_failed_question_comes_back_to_the_composer() {
    let mut app = app();
    open_budget(&mut app);
    app.update(Msg::Chat(ChatMsg::Shown {
        chat: 42,
        result: Ok(budget_transcript("idle")),
    }));
    for c in "And Q4?".chars() {
        app.update(char(c));
    }
    app.update(key(KeyCode::Enter));
    assert!(app.chat.input.is_empty());
    app.update(Msg::Chat(ChatMsg::Sent {
        chat: Some(42),
        result: Err(Failure::new(
            "locked",
            "You're out of credits. Add credits in Settings to keep going.",
        )),
    }));
    assert_eq!(app.chat.input, "And Q4?");
    assert!(!app.chat.working());
    assert_eq!(app.notice.as_ref().unwrap().signal, Signal::Negative);
}

#[test]
fn a_locked_composer_says_why_and_sends_nothing() {
    let mut app = app();
    running(&mut app, status("connected", vec![]));
    let mut list = chat_list();
    list.locked_reason =
        Some("You're out of credits. Add credits in Settings to keep going.".into());
    app.update(Msg::Chat(ChatMsg::Listed(Ok(list))));
    app.update(char('n'));
    for c in "hi".chars() {
        app.update(char(c));
    }
    assert!(app.update(key(KeyCode::Enter)).is_empty());
    let screen = render_to_string(&app, 100, 30);
    assert!(screen.contains("You're out of credits"), "{screen}");
}

#[test]
fn only_pages_on_the_paired_server_open_in_the_browser() {
    let mut app = app();
    running(&mut app, status("connected", vec![]));
    let mut list = chat_list();
    list.chats[0].url = "https://evil.example/chats/42".into();
    app.update(Msg::Chat(ChatMsg::Listed(Ok(list))));
    app.chat.tree.open.insert(3, true);
    assert!(app.chat.select(SideItem::Chat(42)));
    assert!(app.update(char('o')).is_empty(), "not the paired server");
    assert!(app.chat.select(SideItem::Chat(40)));
    assert_eq!(
        app.update(char('o')),
        vec![Effect::Chat(ChatCommand::OpenUrl(
            "https://chatwithwork.com/482139075/chats/40".into()
        ))]
    );
}

#[test]
fn live_updates_for_another_chat_are_ignored_and_offline_shows() {
    let mut app = app();
    open_budget(&mut app);
    app.update(Msg::Chat(ChatMsg::Shown {
        chat: 42,
        result: Ok(budget_transcript("processing")),
    }));
    assert!(
        app.update(Msg::Chat(ChatMsg::Live {
            chat: 7,
            live: Live::Chunk {
                message_id: 1,
                seq: None,
                text: "x".into()
            }
        }))
        .is_empty()
    );
    assert!(app.chat.streamed.is_empty());
    app.update(Msg::Chat(ChatMsg::Live {
        chat: 42,
        live: Live::Offline,
    }));
    assert_eq!(app.chat.following, Following::Offline);
    let screen = render_to_string(&app, 100, 30);
    assert!(screen.contains("reconnecting"), "{screen}");
    assert_eq!(
        app.update(Msg::Chat(ChatMsg::Live {
            chat: 42,
            live: Live::Watching
        })),
        vec![Effect::Chat(ChatCommand::Open(42))],
        "catch up on what happened while offline"
    );
}

#[test]
fn offline_without_a_saved_chat_list_gives_one_way_back() {
    let mut app = app();
    running(&mut app, status("offline", vec![]));
    app.update(Msg::Chat(ChatMsg::Listed(Err(Failure::new(
        "unreachable",
        "No connection.",
    )))));
    for (columns, rows) in [(76, 24), (100, 30)] {
        let screen = render_to_string(&app, columns, rows);
        assert_eq!(
            screen.matches("Can't reach Chat with Work").count(),
            1,
            "{screen}"
        );
        assert!(screen.contains("No saved chats"), "{screen}");
        assert!(screen.contains("try again"), "{screen}");
    }
}

#[test]
fn chat_cards_say_what_to_do() {
    for (code, title) in [
        ("unsupported", "This server doesn't offer chats here"),
        ("revoked", "This computer needs to reconnect"),
        ("unreachable", "Can't reach Chat with Work"),
    ] {
        let mut app = app();
        running(&mut app, status("connected", vec![]));
        app.update(Msg::Chat(ChatMsg::Listed(Err(Failure::new(
            code, "Because.",
        )))));
        let screen = render_to_string(&app, 100, 30);
        assert!(screen.contains(title), "{code}: {screen}");
    }
}

// ------------------------------------------- composer, commands, prompts

fn ctrl(c: char) -> Msg {
    Msg::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL))
}

fn type_text(app: &mut App, text: &str) {
    for c in text.chars() {
        app.update(char(c));
    }
}

/// Draw the app, so the mouse knows what's where.
fn draw(app: &mut App) {
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    let mut hits = Hits::default();
    terminal
        .draw(|frame| {
            hits = super::ui::render_hits(frame, app, &Theme::new(Depth::Ansi), NOW);
        })
        .unwrap();
    app.hits = hits;
}

fn mouse(app: &mut App, kind: crossterm::event::MouseEventKind, x: u16, y: u16) -> Vec<Effect> {
    draw(app);
    app.update(Msg::Mouse(crossterm::event::MouseEvent {
        kind,
        column: x,
        row: y,
        modifiers: KeyModifiers::NONE,
    }))
}

fn click(app: &mut App, x: u16, y: u16) -> Vec<Effect> {
    use crossterm::event::{MouseButton, MouseEventKind};
    mouse(app, MouseEventKind::Down(MouseButton::Left), x, y)
}

/// Where `text` is on screen, as (column, row).
fn find(app: &App, text: &str) -> (u16, u16) {
    let screen = render_to_string(app, 100, 30);
    for (y, line) in screen.lines().enumerate() {
        if let Some(byte) = line.find(text) {
            return (line[..byte].chars().count() as u16, y as u16);
        }
    }
    panic!("{text:?} isn't on screen:\n{screen}");
}

fn every_action() -> Option<super::chat::Can> {
    Some(super::chat::Can {
        retry: true,
        branch: true,
        rename: true,
        delete: true,
        share: true,
        pin: true,
        r#move: true,
    })
}

/// The budget chat, open, read, with what the server allows.
fn budget_open(app: &mut App, can: Option<super::chat::Can>) {
    open_budget(app);
    let mut transcript = budget_transcript("idle");
    transcript.chat.can = can;
    transcript.chat.model = Some(super::chat::ModelRef {
        id: "12".into(),
        name: "Gemini 3.8 Flash".into(),
        logo: None,
    });
    app.update(Msg::Chat(ChatMsg::Shown {
        chat: 42,
        result: Ok(transcript),
    }));
}

fn models() -> super::chat::Models {
    use super::chat::{Model, Models};
    Models {
        default_model_id: Some("12".into()),
        models: vec![
            Model {
                id: "12".into(),
                name: "Gemini 3.8 Flash".into(),
                provider: "vertexai".into(),
                rate: Some("About 3 credits per answer".into()),
                ..Model::default()
            },
            Model {
                id: "15".into(),
                name: "GPT-6 Sol".into(),
                provider: "azure".into(),
                rate: Some("About 12 credits per answer".into()),
                ..Model::default()
            },
            Model {
                id: "16".into(),
                name: "Claude Opus".into(),
                provider: "anthropic".into(),
                selectable: false,
                reason: Some(
                    "You're out of credits. Add credits in Settings to keep going.".into(),
                ),
                ..Model::default()
            },
        ],
    }
}

#[test]
fn snapshot_chat_slash_menu() {
    let mut app = app();
    budget_open(&mut app, every_action());
    type_text(&mut app, "/re");
    let names: Vec<&str> = app.menu().iter().map(|c| c.name).collect();
    assert_eq!(
        names,
        ["resume", "retry", "rename", "refresh"],
        "what fits here"
    );
    assert_snapshot("chat_slash_menu", &app);

    // Down, then Tab completes; Enter on one that needs a title leaves room.
    app.update(key(KeyCode::Down));
    app.update(key(KeyCode::Tab));
    assert_eq!(app.chat.input, "/retry");
    app.chat.input.clear();
    type_text(&mut app, "/sea");
    assert!(app.update(key(KeyCode::Enter)).is_empty());
    assert_eq!(app.chat.input, "/search ");
    assert!(app.menu().is_empty(), "closed once there's an argument");

    // Esc closes the list; typing opens it again.
    app.chat.input.clear();
    type_text(&mut app, "/");
    assert!(!app.menu().is_empty());
    app.update(key(KeyCode::Esc));
    assert!(app.menu().is_empty());
    assert_eq!(app.focus, Focus::Composer, "esc only closed the list");
    type_text(&mut app, "n");
    assert_eq!(app.menu()[0].name, "new");
}

#[test]
fn commands_run_from_the_composer() {
    let mut app = app();
    budget_open(&mut app, None);
    // Not offered on an older server, and says so when typed.
    type_text(&mut app, "/re");
    let names: Vec<&str> = app.menu().iter().map(|c| c.name).collect();
    assert_eq!(names, ["resume", "refresh"]);
    app.chat.input.clear();
    type_text(&mut app, "/retry");
    assert_eq!(
        app.update(key(KeyCode::Enter)),
        vec![Effect::Remember("/retry".into())]
    );
    assert!(
        app.notice
            .as_ref()
            .unwrap()
            .text
            .contains("can't retry chats from here yet")
    );

    type_text(&mut app, "/frobnicate");
    app.update(key(KeyCode::Enter));
    assert!(app.notice.as_ref().unwrap().text.contains("no /frobnicate"));
    assert_eq!(app.chat.input, "/frobnicate", "kept to fix");
    app.chat.input.clear();

    // `//` asks something that starts with a slash.
    type_text(&mut app, "//etc/hosts?");
    let effects = app.update(key(KeyCode::Enter));
    assert!(effects.contains(&Effect::Chat(ChatCommand::Send {
        web_search: None,
        chat: Some(42),
        text: "/etc/hosts?".into(),
        model: None,
        project: None,
        attachments: vec![],
    })));

    let mut app = self::app();
    chats_ready(&mut app);
    // The sidebar is on screen, so its search is where /search types.
    draw(&mut app);
    app.update(char('i'));
    type_text(&mut app, "/search pla");
    let effects = app.update(key(KeyCode::Enter));
    assert_eq!(effects, vec![Effect::Remember("/search pla".into())]);
    assert_eq!(app.focus, Focus::Chats);
    assert_eq!(app.chat.visible().len(), 2);

    // /new, /log, /folders, /help and /exit.
    app.update(key(KeyCode::Esc));
    app.update(char('i'));
    type_text(&mut app, "/log");
    app.update(key(KeyCode::Enter));
    assert_eq!(app.view, View::Settings(Page::Activity));
    app.update(key(KeyCode::Esc));
    assert_eq!(app.view, View::Chat);
    app.focus = Focus::Composer;
    type_text(&mut app, "/folders");
    app.update(key(KeyCode::Enter));
    assert_eq!(app.view, View::Settings(Page::Folders));
    app.update(key(KeyCode::Esc));
    app.focus = Focus::Composer;
    type_text(&mut app, "/help");
    app.update(key(KeyCode::Enter));
    assert_eq!(app.modal, Some(Modal::Help { scroll: 0 }));
    let screen = render_to_string(&app, 100, 30);
    assert!(screen.contains("move through the sidebar"), "{screen}");
    let mut end = app.clone();
    end.modal = Some(Modal::Help { scroll: 500 });
    let screen = render_to_string(&end, 100, 30);
    assert!(screen.contains("/exit"), "{screen}");
    app.update(key(KeyCode::Down));
    assert_eq!(app.modal, Some(Modal::Help { scroll: 1 }), "it scrolls");
    app.update(char('x'));
    assert_eq!(app.modal, None);
    type_text(&mut app, "/status");
    app.update(key(KeyCode::Enter));
    assert_eq!(
        app.notice.as_ref().unwrap().text,
        "Connected to chatwithwork.com as device 42 · 1 folder shared · answering · cww 0.1.0"
    );
    type_text(&mut app, "/quit");
    assert!(app.update(key(KeyCode::Enter)).contains(&Effect::Quit));
}

#[test]
fn folder_and_pairing_commands_confirm_first() {
    let mut app = app();
    chats_ready(&mut app);
    app.update(char('i'));
    type_text(&mut app, "/unshare work docs");
    app.update(key(KeyCode::Enter));
    assert!(matches!(app.modal, Some(Modal::ConfirmRemove { ref id, .. }) if id == "work-docs"));
    app.update(char('n'));
    app.focus = Focus::Composer;
    type_text(&mut app, "/share ~/Projects");
    assert!(
        app.update(key(KeyCode::Enter))
            .contains(&Effect::Daemon(DaemonCommand::AddRoot {
                path: "~/Projects".into(),
                label: None,
                i_know: false,
            }))
    );
    type_text(&mut app, "/pause");
    assert!(
        app.update(key(KeyCode::Enter))
            .contains(&Effect::Daemon(DaemonCommand::Pause))
    );
    type_text(&mut app, "/logout");
    app.update(key(KeyCode::Enter));
    assert_eq!(app.modal, Some(Modal::ConfirmLogout));
    assert_eq!(
        app.update(char('y')),
        vec![Effect::Daemon(DaemonCommand::Logout)]
    );
}

#[test]
fn up_recalls_questions_and_text_takes_several_lines() {
    let mut app = app().with_history(vec!["first".into(), "second".into()]);
    chats_ready(&mut app);
    app.update(char('n'));
    type_text(&mut app, "draft");
    app.update(key(KeyCode::Up));
    assert_eq!(app.chat.input, "second");
    app.update(key(KeyCode::Up));
    assert_eq!(app.chat.input, "first");
    app.update(key(KeyCode::Down));
    app.update(key(KeyCode::Down));
    assert_eq!(app.chat.input, "draft", "back to what was typed");

    // Shift-Enter, Alt-Enter, Ctrl-J and a trailing backslash break lines.
    app.chat.input.clear();
    type_text(&mut app, "one");
    app.update(Msg::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT)));
    type_text(&mut app, "two");
    app.update(Msg::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT)));
    type_text(&mut app, "three");
    app.update(ctrl('j'));
    type_text(&mut app, "four\\");
    app.update(key(KeyCode::Enter));
    type_text(&mut app, "five");
    assert_eq!(app.chat.input, "one\ntwo\nthree\nfour\nfive");
    // Up moves between the lines before it reaches the history.
    app.update(key(KeyCode::Up));
    assert_eq!(app.chat.input, "one\ntwo\nthree\nfour\nfive");
    assert_snapshot("chat_multiline", &app);

    // Pasted lines stay lines.
    app.chat.input.clear();
    app.update(Msg::Paste("a\r\nb".into()));
    assert_eq!(app.chat.input, "a\nb");

    // Ctrl-C clears what's typed rather than quitting.
    assert!(app.update(ctrl('c')).is_empty());
    assert!(app.chat.input.is_empty());
    assert!(!app.quit_armed);
    assert_eq!(app.update(ctrl('l')), vec![Effect::Redraw]);

    // What's sent is remembered, here and in the file.
    type_text(&mut app, "third");
    let effects = app.update(key(KeyCode::Enter));
    assert_eq!(effects[0], Effect::Remember("third".into()));
    assert_eq!(app.chat.history.entries().last().unwrap(), "third");
}

#[test]
fn snapshot_chat_model_picker() {
    let mut app = app();
    budget_open(&mut app, every_action());
    type_text(&mut app, "/model");
    assert_eq!(
        app.update(key(KeyCode::Enter)),
        vec![
            Effect::Remember("/model".into()),
            Effect::Chat(ChatCommand::Models)
        ]
    );
    assert_eq!(app.chat.models, ModelList::Loading);
    app.update(Msg::Chat(ChatMsg::Models(Ok(models()))));
    assert_snapshot("chat_model_picker", &app);

    // One that can't be used says why and stays open.
    type_text(&mut app, "opus");
    app.update(key(KeyCode::Enter));
    assert!(app.notice.as_ref().unwrap().text.contains("out of credits"));
    assert!(app.chat.picker.is_some());
    for _ in 0..4 {
        app.update(key(KeyCode::Backspace));
    }
    app.update(key(KeyCode::Down));
    app.update(key(KeyCode::Enter));
    assert_eq!(app.chat.picker, None);
    assert_eq!(app.chat.model_name(), Some("GPT-6 Sol"));
    let screen = render_to_string(&app, 100, 30);
    assert!(screen.contains(" GPT-6 Sol "), "{screen}");

    // The next question asks with it; a refusal goes back to the chat's own.
    type_text(&mut app, "And Q4?");
    let effects = app.update(key(KeyCode::Enter));
    assert!(effects.contains(&Effect::Chat(ChatCommand::Send {
        web_search: None,
        chat: Some(42),
        text: "And Q4?".into(),
        model: Some("15".into()),
        project: None,
        attachments: vec![],
    })));
    app.update(Msg::Chat(ChatMsg::Sent {
        chat: Some(42),
        result: Err(Failure::new(
            "model_unavailable",
            "That model isn't available. Pick another one.",
        )),
    }));
    assert_eq!(app.chat.model, None);
    assert_eq!(app.chat.input, "And Q4?");

    // `/model gemini` picks it at once.
    app.chat.input.clear();
    type_text(&mut app, "/model gemini");
    assert_eq!(
        app.update(key(KeyCode::Enter)),
        vec![Effect::Remember("/model gemini".into())]
    );
    assert_eq!(app.chat.model_name(), Some("Gemini 3.8 Flash"));
}

#[test]
fn an_older_server_has_no_model_to_pick() {
    let mut app = app();
    budget_open(&mut app, None);
    type_text(&mut app, "/model");
    app.update(key(KeyCode::Enter));
    app.update(Msg::Chat(ChatMsg::Models(Err(Failure::new(
        "unsupported",
        "This Chat with Work server doesn't let you pick a model from here yet. Chats use your default model.",
    )))));
    assert_eq!(app.chat.picker, None);
    assert!(matches!(app.chat.models, ModelList::Unavailable(_)));
    assert!(
        app.notice
            .as_ref()
            .unwrap()
            .text
            .contains("doesn't let you pick")
    );
    // Asked again: the sentence, and nothing sent.
    type_text(&mut app, "/model");
    assert_eq!(
        app.update(key(KeyCode::Enter)),
        Vec::<Effect>::new(),
        "already remembered"
    );
    assert!(
        app.notice
            .as_ref()
            .unwrap()
            .text
            .contains("doesn't let you pick")
    );
}

#[test]
fn projects_and_chats_are_picked_from_lists() {
    let mut app = app();
    budget_open(&mut app, every_action());
    type_text(&mut app, "/project falcon");
    let effects = app.update(key(KeyCode::Enter));
    assert!(
        effects.contains(&Effect::Chat(ChatCommand::Follow(None))),
        "a new chat"
    );
    assert_eq!(app.chat.open, None);
    let screen = render_to_string(&app, 100, 30);
    assert!(
        screen.contains("New chat") && screen.contains("Falcon"),
        "{screen}"
    );
    type_text(&mut app, "Plan?");
    let effects = app.update(key(KeyCode::Enter));
    assert!(effects.contains(&Effect::Chat(ChatCommand::Send {
        web_search: None,
        chat: None,
        text: "Plan?".into(),
        model: None,
        project: Some(3),
        attachments: vec![],
    })));

    let mut app = self::app();
    budget_open(&mut app, every_action());
    type_text(&mut app, "/resume");
    app.update(key(KeyCode::Enter));
    type_text(&mut app, "hiring");
    assert_snapshot("chat_resume_picker", &app);
    assert_eq!(
        app.update(key(KeyCode::Enter)),
        vec![
            Effect::Chat(ChatCommand::Open(27)),
            Effect::Chat(ChatCommand::Follow(Some(27)))
        ]
    );
}

fn approval() -> super::chat::Approval {
    super::chat::Approval {
        preview: None,
        id: 31,
        service: "Slack".into(),
        logo: None,
        effect: "write".into(),
        decidable: true,
        summary: "Post a message to #general".into(),
        details: vec![
            super::chat::Detail {
                label: "Channel".into(),
                value: "#general".into(),
            },
            super::chat::Detail {
                label: "Message".into(),
                value: "We shipped!".into(),
            },
        ],
        allow_for_rest_of_chat: true,
        waiting_for: None,
    }
}

fn waiting(
    app: &mut App,
    approvals: Vec<super::chat::Approval>,
    questions: Vec<super::chat::Question>,
) {
    open_budget(app);
    let mut transcript = budget_transcript("idle");
    transcript.approvals = approvals;
    transcript.questions = questions;
    app.update(Msg::Chat(ChatMsg::Shown {
        chat: 42,
        result: Ok(transcript),
    }));
}

#[test]
fn snapshot_chat_tool_approval() {
    let mut app = app();
    waiting(&mut app, vec![approval()], vec![]);
    assert_snapshot("chat_tool_approval", &app);

    // Typing doesn't land in the composer, but a command does.
    app.update(char('x'));
    assert!(app.chat.input.is_empty());
    type_text(&mut app, "/op");
    assert_eq!(app.menu()[0].name, "open");
    app.update(ctrl('c'));
    app.update(key(KeyCode::Down));
    assert_eq!(
        app.update(key(KeyCode::Enter)),
        vec![Effect::Chat(ChatCommand::Approve {
            chat: 42,
            tool_call: 31,
            for_rest_of_chat: true
        })]
    );
    assert!(app.update(char('y')).is_empty(), "one answer at a time");
    let mut busy = summary(42, "Q3 budget", "2026-09-25T08:14:03Z");
    busy.state = "processing".into();
    assert_eq!(
        app.update(Msg::Chat(ChatMsg::Decided {
            chat: 42,
            result: Ok(busy)
        })),
        vec![Effect::Chat(ChatCommand::Open(42))]
    );
    assert!(!app.chat.deciding);

    // Denied with what to do instead.
    let mut app = self::app();
    waiting(&mut app, vec![approval()], vec![]);
    app.update(char('4'));
    assert!(app.chat.reason);
    type_text(&mut app, "Post in #launch");
    assert_eq!(
        app.update(key(KeyCode::Enter)),
        vec![Effect::Chat(ChatCommand::Deny {
            chat: 42,
            tool_call: 31,
            reason: Some("Post in #launch".into())
        })]
    );
    let mut app = self::app();
    waiting(&mut app, vec![approval()], vec![]);
    assert_eq!(
        app.update(char('n')),
        vec![Effect::Chat(ChatCommand::Deny {
            chat: 42,
            tool_call: 31,
            reason: None
        })]
    );

    // Someone else's to decide: only whose it is.
    let mut app = self::app();
    let mut theirs = approval();
    theirs.decidable = false;
    theirs.waiting_for = Some("Ada".into());
    waiting(&mut app, vec![theirs], vec![]);
    let screen = render_to_string(&app, 100, 30);
    assert!(
        screen.contains("Waiting for Ada to approve a change in Slack"),
        "{screen}"
    );
    assert_eq!(app.chat.pending_decision(), None);
}

fn question() -> super::chat::Question {
    use super::chat::{Field, Question};
    Question {
        id: 32,
        service: "Notion".into(),
        decidable: true,
        message: "Which environment should the report cover?".into(),
        kind: "form".into(),
        fields: vec![
            Field {
                name: "environment".into(),
                title: "Environment".into(),
                kind: "string".into(),
                required: true,
                choices: Some(vec!["staging".into(), "production".into()]),
                ..Field::default()
            },
            Field {
                name: "days".into(),
                title: "Days".into(),
                kind: "integer".into(),
                ..Field::default()
            },
            Field {
                name: "include_drafts".into(),
                title: "Include drafts".into(),
                kind: "boolean".into(),
                default: Some(serde_json::json!(false)),
                ..Field::default()
            },
        ],
        note: Some(
            "Only Notion sees your answer. Never enter a password here; sign in on the \
             service's own page instead."
                .into(),
        ),
        ..Question::default()
    }
}

#[test]
fn snapshot_chat_tool_question() {
    let mut app = app();
    waiting(&mut app, vec![], vec![question()]);
    assert_eq!(app.chat.form.values, ["", "", "no"], "the defaults");
    app.update(key(KeyCode::Right));
    app.update(key(KeyCode::Right));
    assert_eq!(app.chat.form.values[0], "production");
    app.update(key(KeyCode::Down));
    app.update(key(KeyCode::Enter));
    assert_eq!(app.chat.form.editing, Some(1));
    type_text(&mut app, "30");
    assert_snapshot("chat_tool_question", &app);
    app.update(key(KeyCode::Enter));
    assert_eq!(app.chat.form.values[1], "30");
    assert_eq!(app.chat.form.row, 2, "on to the next");
    app.update(char(' '));
    app.update(key(KeyCode::Down));
    let effects = app.update(key(KeyCode::Enter));
    assert_eq!(
        effects,
        vec![Effect::Chat(ChatCommand::Answer {
            chat: 42,
            tool_call: 32,
            input: Some(serde_json::json!({
                "environment": "production",
                "days": "30",
                "include_drafts": true
            }))
        })]
    );

    // Declined.
    let mut app = self::app();
    waiting(&mut app, vec![], vec![question()]);
    for _ in 0..4 {
        app.update(key(KeyCode::Down));
    }
    assert_eq!(
        app.update(key(KeyCode::Enter)),
        vec![Effect::Chat(ChatCommand::Decline {
            chat: 42,
            tool_call: 32
        })]
    );

    // A page to open, then say it's done.
    let mut app = self::app();
    let mut page = question();
    page.kind = "url".into();
    page.fields.clear();
    page.url = Some("https://notion.so/connect".into());
    page.host = Some("notion.so".into());
    waiting(&mut app, vec![], vec![page]);
    let screen = render_to_string(&app, 100, 30);
    assert!(screen.contains("Open notion.so in the browser"), "{screen}");
    assert_eq!(
        app.update(key(KeyCode::Enter)),
        vec![Effect::Chat(ChatCommand::OpenUrl(
            "https://notion.so/connect".into()
        ))]
    );
    app.update(key(KeyCode::Down));
    assert_eq!(
        app.update(key(KeyCode::Enter)),
        vec![Effect::Chat(ChatCommand::Answer {
            chat: 42,
            tool_call: 32,
            input: None
        })]
    );
}

#[test]
fn files_go_with_the_next_question() {
    let mut app = app();
    budget_open(&mut app, every_action());
    type_text(&mut app, "/attach ~/notes.txt");
    assert_eq!(
        app.update(key(KeyCode::Enter)),
        vec![
            Effect::Remember("/attach ~/notes.txt".into()),
            Effect::Chat(ChatCommand::Upload("~/notes.txt".into()))
        ]
    );
    type_text(&mut app, "Summarize");
    let effects = app.update(key(KeyCode::Enter));
    assert!(effects.is_empty(), "still uploading");
    assert!(
        app.notice
            .as_ref()
            .unwrap()
            .text
            .contains("still uploading")
    );
    app.update(Msg::Chat(ChatMsg::Uploaded {
        path: "~/notes.txt".into(),
        result: Ok(super::chat::Uploaded {
            signed_id: "signed-1".into(),
            filename: "notes.txt".into(),
            byte_size: 2048,
            content_type: "text/plain".into(),
            icon: None,
        }),
    }));
    let screen = render_to_string(&app, 100, 30);
    assert!(screen.contains("+ notes.txt · 2.0 KB"), "{screen}");
    let effects = app.update(key(KeyCode::Enter));
    assert!(effects.contains(&Effect::Chat(ChatCommand::Send {
        web_search: None,
        chat: Some(42),
        text: "Summarize".into(),
        model: None,
        project: None,
        attachments: vec!["signed-1".into()],
    })));
    assert!(app.chat.attachments.is_empty());

    // A refused file says why and is gone.
    type_text(&mut app, "/attach logo.svg");
    app.update(key(KeyCode::Enter));
    app.update(Msg::Chat(ChatMsg::Uploaded {
        path: "logo.svg".into(),
        result: Err(Failure::new(
            "attachment_refused",
            "logo.svg has a blocked file type",
        )),
    }));
    assert!(app.chat.attachments.is_empty());
    assert_eq!(
        app.notice.as_ref().unwrap().text,
        "logo.svg has a blocked file type"
    );
}

#[test]
fn chat_actions_ask_the_server() {
    let mut app = app();
    budget_open(&mut app, every_action());
    let run = |app: &mut App, line: &str| {
        app.focus = Focus::Composer;
        app.chat.input.clear();
        type_text(app, line);
        app.update(key(KeyCode::Enter))
            .into_iter()
            .filter(|e| !matches!(e, Effect::Remember(_)))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        run(&mut app, "/retry"),
        vec![Effect::Chat(ChatCommand::Act {
            chat: 42,
            action: ChatAction::Retry
        })]
    );
    assert!(run(&mut app, "/rename").is_empty());
    assert_eq!(app.chat.input, "/rename Q3 budget", "the title to edit");
    assert_eq!(
        run(&mut app, "/rename Q3 budget, final"),
        vec![Effect::Chat(ChatCommand::Act {
            chat: 42,
            action: ChatAction::Rename("Q3 budget, final".into())
        })]
    );
    assert!(run(&mut app, "/delete").is_empty());
    assert!(matches!(
        app.modal,
        Some(Modal::ConfirmDelete { chat: 42, .. })
    ));
    assert_eq!(
        app.update(char('y')),
        vec![Effect::Chat(ChatCommand::Act {
            chat: 42,
            action: ChatAction::Delete
        })]
    );
    let effects = app.update(Msg::Chat(ChatMsg::Acted {
        chat: 42,
        action: ChatAction::Delete,
        result: Ok(Acted::Deleted),
    }));
    assert!(effects.contains(&Effect::Chat(ChatCommand::Follow(None))));
    assert_eq!(app.chat.open, None);
    assert!(app.chat.list.chats.iter().all(|c| c.number != 42));

    let mut app = self::app();
    budget_open(&mut app, every_action());
    run(&mut app, "/share-chat");
    let mut shared_chat = summary(42, "Q3 budget", "2026-09-25T08:14:03Z");
    shared_chat.share = Some(super::chat::ShareLink {
        url: "https://chatwithwork.com/shared/abc".into(),
        expires_at: None,
    });
    let effects = app.update(Msg::Chat(ChatMsg::Acted {
        chat: 42,
        action: ChatAction::Share,
        result: Ok(Acted::Shared(super::chat::Shared {
            url: "https://chatwithwork.com/shared/abc".into(),
            expires_at: None,
            chat: shared_chat,
        })),
    }));
    assert_eq!(
        effects,
        vec![Effect::Copy("https://chatwithwork.com/shared/abc".into())]
    );
    assert_eq!(
        run(&mut app, "/unshare-chat"),
        vec![Effect::Chat(ChatCommand::Act {
            chat: 42,
            action: ChatAction::Unshare
        })]
    );
    assert_eq!(
        run(&mut app, "/copy"),
        vec![Effect::Copy(
            "The Q3 budget is **€40k**, signed off by *Ada* on 12 September.\n\n\
             - Marketing: €18k\n- Engineering: `€22k`\n\n\
             Details are in [the plan](https://drive.google.com/file/d/q3)."
                .into()
        )]
    );
    let branch = summary(44, "Branch of Q3 budget", "2026-09-25T08:20:00Z");
    let effects = app.update(Msg::Chat(ChatMsg::Acted {
        chat: 42,
        action: ChatAction::Branch,
        result: Ok(Acted::Chat(branch)),
    }));
    assert!(effects.contains(&Effect::Chat(ChatCommand::Open(44))));
    assert_eq!(app.chat.open, Some(44));
}

#[test]
fn the_mouse_selects_opens_and_scrolls() {
    use crossterm::event::MouseEventKind;
    let mut app = app();
    chats_ready(&mut app);
    // A chat in the sidebar.
    let (x, y) = find(&app, "Hiring plan");
    assert_eq!(
        click(&mut app, x, y),
        vec![
            Effect::Chat(ChatCommand::Open(27)),
            Effect::Chat(ChatCommand::Follow(Some(27)))
        ]
    );
    // Your name opens the settings; a page, a folder, and back.
    let (x, y) = find(&app, "Carmine");
    click(&mut app, x, y);
    assert_eq!(app.view, View::Settings(Page::Folders));
    let (x, y) = find(&app, "Activity");
    click(&mut app, x, y);
    assert_eq!(app.view, View::Settings(Page::Activity));
    let (x, y) = find(&app, "Shared folders");
    click(&mut app, x, y);
    let (x, y) = find(&app, "Work docs");
    click(&mut app, x, y);
    assert_eq!(app.selected_root, 0);
    let (x, y) = find(&app, "Chats");
    click(&mut app, x, y);
    assert_eq!(app.view, View::Chat);
    // The composer, then a row of the slash list.
    let (x, y) = find(&app, "Reply to Chat with Work");
    click(&mut app, x, y);
    assert_eq!(app.focus, Focus::Composer);
    type_text(&mut app, "/lo");
    let (x, y) = find(&app, "/log");
    click(&mut app, x, y);
    assert_eq!(app.view, View::Settings(Page::Activity));

    // The wheel scrolls the conversation, and links open.
    let mut app = self::app();
    budget_open(&mut app, every_action());
    let (x, y) = find(&app, "Marketing");
    mouse(&mut app, MouseEventKind::ScrollUp, x, y);
    assert_eq!(app.chat.scroll, 3);
    mouse(&mut app, MouseEventKind::ScrollDown, x, y);
    assert_eq!(app.chat.scroll, 0);
    let (x, y) = find(&app, "https://drive.google.com/file/d/q3");
    assert_eq!(
        click(&mut app, x, y),
        vec![Effect::Chat(ChatCommand::OpenUrl(
            "https://drive.google.com/file/d/q3".into()
        ))]
    );

    // The approval prompt's answers.
    let mut app = self::app();
    waiting(&mut app, vec![approval()], vec![]);
    let (x, y) = find(&app, "3. Deny");
    assert_eq!(
        click(&mut app, x, y),
        vec![Effect::Chat(ChatCommand::Deny {
            chat: 42,
            tool_call: 31,
            reason: None
        })]
    );

    // A picker's rows.
    let mut app = self::app();
    budget_open(&mut app, every_action());
    type_text(&mut app, "/resume");
    app.update(key(KeyCode::Enter));
    let (x, y) = find(&app, "Vendor contracts");
    assert_eq!(
        click(&mut app, x, y),
        vec![
            Effect::Chat(ChatCommand::Open(31)),
            Effect::Chat(ChatCommand::Follow(Some(31)))
        ]
    );
}

#[test]
fn thinking_shimmers_in_the_terminals_own_ink_rather_than_the_rainbow() {
    use ratatui::style::{Color, Modifier};
    let mut app = app();
    open_budget(&mut app);
    app.update(Msg::Chat(ChatMsg::Shown {
        chat: 42,
        result: Ok(budget_transcript("processing")),
    }));
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    terminal
        .draw(|frame| render(frame, &app, &Theme::new(Depth::Ansi), NOW))
        .unwrap();
    let buffer = terminal.backend().buffer();
    let (x, y) = find(&app, "Thinking");
    let mut dim = 0;
    for i in 0..8 {
        let cell = &buffer[(x + i, y)];
        assert_eq!(cell.fg, Color::Reset, "{} is coloured", cell.symbol());
        dim += usize::from(cell.modifier.contains(Modifier::DIM));
    }
    assert!(dim > 0, "the band sweeps over dim letters");
    // Writing, once the answer streams in.
    app.update(Msg::Chat(ChatMsg::Live {
        chat: 42,
        live: Live::Chunk {
            message_id: 7,
            seq: None,
            text: "It's".into(),
        },
    }));
    let screen = render_to_string(&app, 100, 30);
    assert!(screen.contains("Writing"), "{screen}");
}

#[test]
fn snapshot_a_project_from_the_sidebar() {
    let mut app = app();
    chats_ready(&mut app);
    app.update(key(KeyCode::Down));
    assert_eq!(app.chat.selected_item(), Some(SideItem::Project(3)));
    // Enter opens it in place, showing its chats under it.
    app.update(key(KeyCode::Enter));
    assert!(app.chat.side_items().contains(&SideItem::Chat(40)));
    assert_snapshot("chat_project", &app);
    // + starts a new chat in it.
    assert!(app.update(char('+')).is_empty());
    assert_eq!(app.chat.project.as_ref().map(|p| p.id), Some(3));
    assert_eq!(app.focus, Focus::Composer, "a new chat in it");
    type_text(&mut app, "Plan?");
    let effects = app.update(key(KeyCode::Enter));
    assert!(effects.contains(&Effect::Chat(ChatCommand::Send {
        web_search: None,
        chat: None,
        text: "Plan?".into(),
        model: None,
        project: Some(3),
        attachments: vec![],
    })));

    // A click on it closes it again.
    let mut app = self::app();
    chats_ready(&mut app);
    let (x, y) = find(&app, "Falcon");
    click(&mut app, x, y);
    assert!(app.chat.side_items().contains(&SideItem::Chat(40)));
    let (x, y) = find(&app, "Falcon");
    click(&mut app, x, y);
    assert!(!app.chat.side_items().contains(&SideItem::Chat(40)));
}

#[test]
fn the_list_keeps_its_selection_as_chats_come_and_go() {
    let mut app = app();
    chats_ready(&mut app);
    app.chat.tree.open.insert(3, true);
    assert!(app.chat.select(SideItem::Chat(40)));
    assert_eq!(app.chat.selected_chat().map(|c| c.number), Some(40));
    // A newer chat goes on top; the selection stays on the same chat.
    app.chat
        .upsert_chat(summary(50, "Fresh", "2026-09-25T08:19:00Z"));
    assert_eq!(app.chat.list.chats[0].number, 50);
    assert_eq!(app.chat.selected_chat().map(|c| c.number), Some(40));
    // A renamed chat is replaced where its time puts it.
    app.chat.upsert_chat(summary(
        31,
        "Vendor contracts, signed",
        "2026-09-25T08:19:30Z",
    ));
    assert_eq!(app.chat.list.chats[0].title, "Vendor contracts, signed");
    assert_eq!(app.chat.list.chats.len(), 6);
    assert_eq!(app.chat.selected_chat().map(|c| c.number), Some(40));
    app.chat.remove_chat(40);
    assert!(app.chat.selected_chat().is_some(), "still on a row");
    assert!(app.chat.list.chats.iter().all(|c| c.number != 40));
}

#[test]
fn the_list_puts_the_latest_question_first() {
    let mut app = app();
    chats_ready(&mut app);
    let order = |app: &App| -> Vec<u64> { app.chat.list.chats.iter().map(|c| c.number).collect() };
    // An answer changes the chat, not when it was last asked: it stays put.
    let mut answered = summary(38, "Onboarding checklist", "2026-09-25T09:00:00Z");
    answered.last_asked_at = "2026-09-24T16:30:00.123456Z".into();
    app.chat.upsert_chat(answered);
    assert_eq!(order(&app), [42, 40, 38, 31, 27]);
    // A question moves it to the top.
    let mut asked = summary(31, "Vendor contracts", "2026-09-25T09:01:00Z");
    asked.last_asked_at = "2026-09-25T09:00:59.5Z".into();
    app.chat.upsert_chat(asked);
    assert_eq!(order(&app), [31, 42, 40, 38, 27]);
    // Asked at the same moment, the newer chat goes first.
    let mut same = summary(27, "Hiring plan", "2026-09-25T09:02:00Z");
    same.last_asked_at = "2026-09-25T09:00:59.5Z".into();
    app.chat.upsert_chat(same);
    assert_eq!(order(&app), [31, 27, 42, 40, 38]);
}

#[test]
fn asking_in_a_chat_moves_it_to_the_top_at_once() {
    let mut app = app();
    chats_ready(&mut app);
    for _ in 0..4 {
        app.update(key(KeyCode::Down));
    }
    assert_eq!(app.chat.selected_chat().map(|c| c.number), Some(31));
    app.update(key(KeyCode::Enter));
    let mut transcript = budget_transcript("idle");
    transcript.chat = summary(31, "Vendor contracts", "2026-09-19T10:00:00Z");
    app.update(Msg::Chat(ChatMsg::Shown {
        chat: 31,
        result: Ok(transcript),
    }));
    type_text(&mut app, "Which ones renew this year?");
    let effects = app.update(key(KeyCode::Enter));
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::Chat(ChatCommand::Send { chat: Some(31), .. })))
    );
    let order: Vec<u64> = app.chat.list.chats.iter().map(|c| c.number).collect();
    assert_eq!(order, [31, 42, 40, 38, 27], "before the server answers");
    assert_eq!(app.chat.selected_chat().map(|c| c.number), Some(31));
}

#[test]
fn the_list_stays_current_over_the_daemons_socket() {
    let mut app = app();
    budget_open(&mut app, every_action());
    // Confirmed: list once to catch up.
    assert_eq!(
        app.update(Msg::Chat(ChatMsg::ListLive(ListLive::Watching))),
        vec![Effect::Chat(ChatCommand::List)]
    );
    assert!(app.chat.list_live);

    // A chat started elsewhere appears on top; the selection stays put.
    let selected = app.chat.selected_chat().map(|c| c.number);
    let mut fresh = summary(51, "Started on the web", "2026-09-25T08:19:30Z");
    fresh.state = "processing".into();
    assert!(
        app.update(Msg::Chat(ChatMsg::ListLive(ListLive::Chat(fresh))))
            .is_empty()
    );
    assert_eq!(app.chat.list.chats[0].number, 51);
    assert_eq!(app.chat.selected_chat().map(|c| c.number), selected);
    assert_eq!(
        app.next_wakeup(NOW),
        Some(FRAME),
        "it shimmers while answered"
    );
    let mut done = summary(51, "Q4 forecast", "2026-09-25T08:19:40Z");
    done.state = "idle".into();
    app.update(Msg::Chat(ChatMsg::ListLive(ListLive::Chat(done))));
    assert_eq!(app.chat.list.chats[0].title, "Q4 forecast");
    assert_eq!(app.next_wakeup(NOW), None);
    let screen = render_to_string(&app, 100, 30);
    assert!(screen.contains("Q4 forecast"), "{screen}");

    // Asking here needs no read of the list: the server sends the chat.
    type_text(&mut app, "And Q4?");
    app.update(key(KeyCode::Enter));
    let effects = app.update(Msg::Chat(ChatMsg::Sent {
        chat: Some(42),
        result: Ok(summary(42, "Q3 budget", "2026-09-25T08:20:00Z")),
    }));
    assert!(
        !effects.contains(&Effect::Chat(ChatCommand::List)),
        "{effects:?}"
    );

    // Projects and the header change in place.
    app.update(Msg::Chat(ChatMsg::ListLive(ListLive::Projects(vec![
        Project {
            id: 3,
            name: "Falcon".into(),
            ..Project::default()
        },
        Project {
            id: 9,
            name: "Hiring".into(),
            ..Project::default()
        },
    ]))));
    assert_eq!(app.chat.list.projects.len(), 2);
    app.update(Msg::Chat(ChatMsg::ListLive(ListLive::Account(
        super::chat::AccountUpdate {
            user: Named {
                name: "Ada".into(),
                ..Named::default()
            },
            locked_reason: Some("You're out of credits.".into()),
            ..super::chat::AccountUpdate::default()
        },
    ))));
    assert_eq!(app.chat.list.user.name, "Ada");
    assert_eq!(app.chat.locked_reason(), None, "the open chat says its own");

    // The open chat deleted elsewhere closes, saying so.
    let effects = app.update(Msg::Chat(ChatMsg::ListLive(ListLive::Removed(42))));
    assert!(effects.contains(&Effect::Chat(ChatCommand::Follow(None))));
    assert_eq!(app.chat.open, None);
    assert!(app.notice.as_ref().unwrap().text.contains("deleted"));
    assert!(app.chat.list.chats.iter().all(|c| c.number != 42));

    // Offline: changes are read again after each action, until it's back.
    app.update(Msg::Chat(ChatMsg::Listed(Ok(chat_list()))));
    app.update(Msg::Chat(ChatMsg::ListLive(ListLive::Offline)));
    assert!(!app.chat.list_live);
    assert_eq!(
        app.update(Msg::Chat(ChatMsg::ListLive(ListLive::Missed))),
        vec![Effect::Chat(ChatCommand::List)]
    );
}

#[test]
fn an_older_daemon_or_server_keeps_reading_the_list() {
    let mut app = app();
    chats_ready(&mut app);
    app.update(Msg::Chat(ChatMsg::ListFollowFailed(Failure::new(
        "daemon_outdated",
        "The daemon running now is older than this cww.",
    ))));
    assert!(!app.chat.list_live);
    assert!(app.chat.ready(), "chats carry on");
    assert_eq!(app.notice, None, "nothing to say about it");
    app.update(char('n'));
    type_text(&mut app, "Hi");
    app.update(key(KeyCode::Enter));
    let effects = app.update(Msg::Chat(ChatMsg::Sent {
        chat: None,
        result: Ok(summary(60, "Hi", "2026-09-25T08:20:00Z")),
    }));
    assert!(effects.contains(&Effect::Chat(ChatCommand::List)));
}

#[test]
fn snapshot_pinned_sits_under_recent_as_on_the_web() {
    let mut app = app();
    running(
        &mut app,
        status(
            "connected",
            vec![root("work-docs", "Work docs", "ready", 1532)],
        ),
    );
    let mut list = chat_list();
    list.projects.insert(
        0,
        Project {
            id: 1,
            name: "HQ".into(),
            hq: true,
            ..Project::default()
        },
    );
    list.pins.chats = vec![31, 38];
    list.pins.projects = vec![3];
    list.credits.as_mut().unwrap().left = 400;
    list.credits.as_mut().unwrap().running_low = true;
    app.update(Msg::Chat(ChatMsg::Listed(Ok(list))));
    // Recent keeps every chat in no project, pinned ones too, newest first.
    let order: Vec<u64> = app.chat.visible().iter().map(|c| c.number).collect();
    let mut newest: Vec<(String, u64)> = app
        .chat
        .list
        .chats
        .iter()
        .filter(|c| c.project.is_none())
        .map(|c| (c.asked_at().to_string(), c.number))
        .collect();
    newest.sort_by(|a, b| b.0.cmp(&a.0));
    assert_eq!(order, newest.iter().map(|(_, n)| *n).collect::<Vec<_>>());
    assert!(order.contains(&31) && order.contains(&38));
    // Pinned, above: the pinned chats, in pin order.
    let pins: Vec<SideItem> = app
        .chat
        .side_items()
        .into_iter()
        .filter(|i| matches!(i, SideItem::PinnedChat(_)))
        .collect();
    assert_eq!(pins, [SideItem::PinnedChat(31), SideItem::PinnedChat(38)]);
    assert_snapshot("chat_pinned", &app);
}

#[test]
fn the_webs_settings_open_from_the_account_page() {
    let mut app = app();
    chats_ready(&mut app);
    app.update(char(','));
    app.update(char('4'));
    let screen = render_to_string(&app, 100, 30);
    assert!(screen.contains("1,250 of 5,000 credits left"), "{screen}");
    assert!(screen.contains("Organization    Plenty"), "{screen}");
    app.update(key(KeyCode::Down));
    assert_eq!(
        app.update(key(KeyCode::Enter)),
        vec![Effect::Chat(ChatCommand::OpenUrl(
            "https://chatwithwork.com/482139075/settings?tab=usage".into()
        ))]
    );
    let (x, y) = find(&app, "Connectors");
    assert_eq!(
        click(&mut app, x, y),
        vec![Effect::Chat(ChatCommand::OpenUrl(
            "https://chatwithwork.com/482139075/settings?tab=connectors".into()
        ))]
    );
    // Only pages of the paired server open.
    app.chat.list.links.settings[0].url = "https://evil.example/settings".into();
    app.update(key(KeyCode::Up));
    app.update(key(KeyCode::Up));
    assert!(app.update(key(KeyCode::Enter)).is_empty());
}

#[test]
fn snapshot_settings_privacy() {
    let mut app = app();
    chats_ready(&mut app);
    app.update(char(','));
    assert_eq!(
        app.update(char('2')),
        vec![Effect::Daemon(DaemonCommand::LoadDeny)],
        "read each time the page opens"
    );
    assert_eq!(app.view, View::Settings(Page::Privacy));
    assert!(
        app.update(key(KeyCode::Down)).is_empty(),
        "not again while open"
    );
    app.update(Msg::Daemon(DaemonMsg::Deny(Ok(DenyList {
        builtin: [
            ".ssh", ".gnupg", ".aws", ".env*", "*.pem", "*.key", "id_*", "*.kdbx",
        ]
        .map(String::from)
        .to_vec(),
        extra: vec!["*.secret".into()],
        removed: vec![".npmrc".into()],
        own_dirs: vec!["/srv/cww".into()],
        allow_hardlinks: false,
        config_file: Some("/srv/cww/config.toml".into()),
    }))));
    assert_snapshot("settings_privacy", &app);
    // A long list scrolls.
    let mut long = app.clone();
    if let Some(Ok(deny)) = &mut long.deny {
        deny.builtin = (0..200).map(|i| format!("pattern-{i}")).collect();
    }
    let screen = render_to_string(&long, 100, 30);
    assert!(
        screen.contains("↑↓ scroll") && !screen.contains("Also private"),
        "{screen}"
    );
    for _ in 0..40 {
        long.update(key(KeyCode::Down));
    }
    let screen = render_to_string(&long, 100, 30);
    assert!(screen.contains("Also private"), "{screen}");
    app.update(Msg::Daemon(DaemonMsg::Deny(Err(
        "can't read config.toml".into()
    ))));
    let screen = render_to_string(&app, 100, 30);
    assert!(screen.contains("can't read config.toml"), "{screen}");
}

#[test]
fn a_card_that_needs_you_is_ringed_in_its_colour_on_the_terminals_background() {
    use ratatui::style::Color;
    let mut app = app();
    waiting(&mut app, vec![approval()], vec![]);
    let theme = Theme::new(Depth::Ansi);
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    terminal
        .draw(|frame| render(frame, &app, &theme, NOW))
        .unwrap();
    let buffer = terminal.backend().buffer();
    let (x, y) = find(&app, "Waiting for your approval");
    // The ring left of the title, and the space inside it.
    let ring = (0..x)
        .rev()
        .find(|&cx| buffer[(cx, y)].symbol() == "│")
        .expect("a ring");
    assert_eq!(buffer[(ring, y)].fg, Color::Yellow);
    assert_eq!(buffer[(ring + 1, y)].bg, Color::Reset);
    assert_eq!(buffer[(x, y)].bg, Color::Reset);
}

#[test]
fn a_sent_question_stays_near_the_top_while_its_answer_grows() {
    let mut app = app();
    open_budget(&mut app);
    app.update(Msg::Chat(ChatMsg::Shown {
        chat: 42,
        result: Ok(budget_transcript("idle")),
    }));
    assert_eq!(app.focus, Focus::Composer);
    type_text(&mut app, "And Q4?");
    app.update(key(KeyCode::Enter));
    assert!(app.chat.pinned);
    // The server takes the question, then streams the answer under it.
    let mut taken = budget_transcript("processing");
    taken.entries.push(Entry::User {
        id: 76,
        content: "And Q4?".into(),
        author: None,
        attachments: vec![],
    });
    app.update(Msg::Chat(ChatMsg::Shown {
        chat: 42,
        result: Ok(taken),
    }));
    let long: String = (1..=60)
        .map(|n| format!("Line {n} of the answer.\n\n"))
        .collect();
    app.update(Msg::Chat(ChatMsg::Live {
        chat: 42,
        live: Live::Chunk {
            message_id: 77,
            seq: None,
            text: long,
        },
    }));
    let screen = render_to_string(&app, 100, 30);
    let row = screen
        .lines()
        .position(|l| l.contains("And Q4?"))
        .unwrap_or_else(|| panic!("the question in view:\n{screen}"));
    assert!(row <= 2, "near the top, not pushed off:\n{screen}");
    assert!(screen.contains("Line 1 of the answer."), "{screen}");
    assert!(!screen.contains("Line 60 of the answer."), "{screen}");

    // Scrolling lets go of it.
    let (x, y) = find(&app, "Line 1 of the answer.");
    mouse(&mut app, crossterm::event::MouseEventKind::ScrollDown, x, y);
    assert!(!app.chat.pinned);
}

#[test]
fn a_decided_change_leaves_in_place_and_a_race_is_no_error() {
    let mut app = app();
    let mut second = approval();
    second.id = 32;
    second.summary = "Post a message to #launch".into();
    waiting(&mut app, vec![approval(), second], vec![]);
    assert_eq!(app.chat.decision_for, Some(31));
    app.update(Msg::Chat(ChatMsg::Decided {
        chat: 42,
        result: Ok(summary(42, "Q3 budget", "2026-09-25T08:14:03Z")),
    }));
    // Another change still waits: the decided card is gone, the next one shows.
    let screen = render_to_string(&app, 100, 30);
    assert!(!screen.contains("Post a message to #general"), "{screen}");
    assert!(screen.contains("Post a message to #launch"), "{screen}");

    // The read hasn't come back yet when a second press loses the race.
    app.chat.loading = false;
    app.chat.decision_for = Some(32);
    let effects = app.update(Msg::Chat(ChatMsg::Decided {
        chat: 42,
        result: Err(Failure::new(
            "already_decided",
            "Someone already decided this.",
        )),
    }));
    assert_eq!(effects, vec![Effect::Chat(ChatCommand::Open(42))]);
    assert!(app.notice.is_none(), "settled, not an error");
    assert!(app.chat.transcript.as_ref().unwrap().approvals.is_empty());
}

#[test]
fn web_search_checks_the_model_and_keeps_the_choice_with_the_question() {
    use super::commands::Cmd;
    let mut app = app();
    chats_ready(&mut app);
    app.chat.list.web_search = super::chat::WebSearch {
        allowed: true,
        rate: "1.4 credits per search".into(),
        note: Some("Searches leave the EU.".into()),
    };
    assert_eq!(
        app.run_command(Cmd::Web, "on"),
        vec![Effect::Chat(ChatCommand::Models)]
    );
    let mut choices = models();
    choices.models[0].searches_web = true;
    app.update(Msg::Chat(ChatMsg::Models(Ok(choices))));
    assert_eq!(app.chat.web_search, Some(true));
    type_text(&mut app, "Find the announcement");
    let effects = app.update(key(KeyCode::Enter));
    assert!(effects.iter().any(|e| matches!(
        e,
        Effect::Chat(ChatCommand::Send {
            web_search: Some(true),
            ..
        })
    )));
    app.chat.sending = false;
    app.run_command(Cmd::New, "");
    assert_eq!(app.chat.web_search, None);
    app.run_command(Cmd::Web, "off");
    assert_eq!(app.chat.web_search, Some(false));
    app.chat.list.web_search.allowed = false;
    app.run_command(Cmd::Web, "on");
    assert_eq!(app.chat.web_search, Some(false));
}

#[test]
fn code_deliverables_stay_visible_and_download_to_the_chosen_path() {
    let mut app = app();
    budget_open(&mut app, every_action());
    let activity: Entry = serde_json::from_value(serde_json::json!({
        "kind":"activity","id":900,"title":"Ran code","steps":[{
            "summary":"Ran Python","code":{"language":"python","source":"print(42)","stdout":"42","exit_code":0},
            "downloads":[{"filename":"budget.csv","byte_size":42,"path":"/rails/active_storage/blobs/proxy/signed-token/budget.csv?disposition=attachment"}]
        }]
    })).unwrap();
    app.chat.transcript.as_mut().unwrap().entries = vec![activity];
    let folded = render_to_string(&app, 100, 30);
    assert!(folded.contains("budget.csv"), "{folded}");
    assert!(!folded.contains("print(42)"), "{folded}");
    app.chat.show_steps = true;
    assert!(render_to_string(&app, 100, 40).contains("print(42)"));
    type_text(&mut app, "/download");
    app.update(key(KeyCode::Enter));
    assert!(app.notice.as_ref().unwrap().text.contains("1. budget.csv"));
    type_text(&mut app, "/download 1 ~/My report.csv");
    let effects = app.update(key(KeyCode::Enter));
    assert!(
        effects.contains(&Effect::Chat(ChatCommand::Download {
            path:
                "/rails/active_storage/blobs/proxy/signed-token/budget.csv?disposition=attachment"
                    .into(),
            destination: "~/My report.csv".into()
        })),
        "{effects:?}"
    );
    type_text(&mut app, "/download 0 /tmp/nope");
    assert!(
        !app.update(key(KeyCode::Enter))
            .iter()
            .any(|e| matches!(e, Effect::Chat(ChatCommand::Download { .. })))
    );
}

#[test]
fn step_outcomes_plans_and_whose_sources_show_as_on_the_web() {
    let mut app = app();
    budget_open(&mut app, every_action());
    let entries: Vec<Entry> = serde_json::from_value(serde_json::json!([
        {"kind":"activity","id":901,"title":"Planned and posted to Slack","steps":[
            {"summary":"Updated the plan","glyph":"list-checks","plan":{"headline":"Updated the plan","items":[
                {"content":"Find the Q3 numbers","state":"done"},
                {"content":"Draft the summary","state":"pending"},
                {"content":"Ask finance","state":"removed"}]}},
            {"summary":"Denied: Post to #general","glyph":"prohibit","details":"“Not before Monday”"},
            {"summary":"Posted to #launch","badge":"already done","link":{"label":"Open in Slack","url":"https://slack.com/archives/C1/p2"}},
            {"summary":"Didn't upload budget.xlsx","tone":"warning","details":"The channel is archived"}
        ]},
        {"kind":"assistant","id":902,"content":"Posted.","answered_with":"Ada"},
        {"kind":"notice","tone":"negative","text":"Slack stopped working.","action":{"label":"Reconnect Slack","url":"https://chatwithwork.com/482139075/settings/connectors"}}
    ])).unwrap();
    app.chat.transcript.as_mut().unwrap().entries = entries;
    app.chat.show_steps = true;
    let screen = render_to_string(&app, 120, 60);
    for text in [
        "✓ Find the Q3 numbers",
        "○ Draft the summary",
        "⊘ Denied: Post to #general",
        "“Not before Monday”",
        "Posted to #launch · already done",
        "Open in Slack: https://slack.com/archives/C1/p2",
        "! Didn't upload budget.xlsx",
        "The channel is archived",
        "Answered with Ada's sources",
        "Reconnect Slack: https://chatwithwork.com/482139075/settings/connectors",
    ] {
        assert!(screen.contains(text), "{text}: {screen}");
    }
}

#[test]
fn a_free_answer_waiting_its_turn_and_a_stop_from_elsewhere_say_so() {
    let mut app = app();
    budget_open(&mut app, every_action());
    let transcript = app.chat.transcript.as_mut().unwrap();
    transcript.chat.state = "processing".into();
    transcript.chat.waiting_for_turn = true;
    let open = transcript.chat.number;
    if let Some(chat) = app.chat.list.chats.iter_mut().find(|c| c.number == open) {
        chat.state = "processing".into();
        chat.waiting_for_turn = true;
    }
    let screen = render_to_string(&app, 120, 40);
    assert!(
        screen.contains("Free models are busy. Retrying in a moment…"),
        "{screen}"
    );

    let transcript = app.chat.transcript.as_mut().unwrap();
    transcript.chat.stopping = true;
    if let Some(chat) = app.chat.list.chats.iter_mut().find(|c| c.number == open) {
        chat.stopping = true;
    }
    let screen = render_to_string(&app, 120, 40);
    assert!(screen.contains("Stopping…"), "{screen}");
}

#[test]
fn local_change_previews_include_the_diff_and_unchecked_warning() {
    let mut app = app();
    let mut change = approval();
    change.preview=Some(serde_json::from_value(serde_json::json!({"action":"edit","rows":[{"label":"File","value":"plan.md"}],"body":{"kind":"diff","lines":[{"kind":"removed","text":"-Monday"},{"kind":"added","text":"+Thursday"}]},"notes":[{"tone":"warning","text":"This preview was not checked against the file."}]})).unwrap());
    waiting(&mut app, vec![change], vec![]);
    let screen = render_to_string(&app, 100, 60);
    for text in [
        "plan.md",
        "-Monday",
        "+Thursday",
        "not checked against the file",
    ] {
        assert!(screen.contains(text), "{screen}");
    }
    assert!(
        !screen.contains("We shipped!"),
        "raw details must not replace the preview: {screen}"
    );
}

#[test]
fn selected_organization_is_independent_of_folder_pairing_and_rejects_stale_replies() {
    let mut app = App::new(UtcOffset::UTC).with_organization("918273645".into());
    assert!(
        app.update(Msg::Daemon(DaemonMsg::Status(Box::new(status(
            "connected",
            vec![root("documents", "Documents", "ready", 1)]
        )))))
        .is_empty()
    );
    let mut selected = status("connected", vec![]);
    selected.device_id = Some("second-device".into());
    selected.server = Some("https://other.example".into());
    let effects = app.update(Msg::OrganizationStatus(Ok(Box::new(selected))));
    assert!(effects.contains(&Effect::Chat(ChatCommand::List)));
    let mut list = chat_list();
    list.account.id = "918273645".into();
    list.account.name = "Akamai Robotics".into();
    app.update(Msg::Chat(ChatMsg::Listed(Ok(list.clone()))));
    for width in [60, 100] {
        assert!(render_to_string(&app, width, 30).contains("Akamai Robotics"));
    }
    assert!(app.chat.select(SideItem::Chat(42)));
    app.update(key(KeyCode::Enter));
    app.update(Msg::Chat(ChatMsg::Shown {
        chat: 42,
        result: Ok(budget_transcript("idle")),
    }));
    app.chat.list.account.id = "918273645".into();
    app.update(Msg::WindowFocus(true));
    assert_eq!(app.notification_view().unwrap().account, "918273645");
    let generation = app.chat_generation;
    let transcript = app.chat.transcript.clone().unwrap();
    app.update(Msg::Daemon(DaemonMsg::Status(Box::new(status(
        "not_paired",
        vec![],
    )))));
    assert_eq!(app.chat_generation, generation);
    assert!(
        app.chat.transcript.is_some(),
        "folder logout must not clear another chat grant"
    );
    app.update(Msg::OrganizationStatus(Err(
        "The selected sign-in was removed".into(),
    )));
    assert!(app.chat.transcript.is_none());
    assert!(app.notification_view().is_none());
    app.update(Msg::ScopedChat {
        generation,
        message: ChatMsg::Shown {
            chat: 42,
            result: Ok(transcript),
        },
    });
    assert!(app.chat.transcript.is_none());
    let effects = app.update(Msg::Chat(ChatMsg::Listed(Ok(chat_list()))));
    assert!(effects.contains(&Effect::Chat(ChatCommand::FollowList(false))));
    assert!(!app.chat.ready());
    assert!(app.chat.list.chats.is_empty());
}

#[test]
fn organization_terminal_review_screens() {
    let Ok(directory) = std::env::var("CWW_ORGANIZATION_TUI_EVIDENCE") else {
        return;
    };
    std::fs::create_dir_all(&directory).unwrap();
    let mut before = app();
    chats_ready(&mut before);
    let mut after = App::new(UtcOffset::UTC).with_organization("918273645".into());
    after.update(Msg::OrganizationStatus(Ok(Box::new(status(
        "connected",
        vec![],
    )))));
    let mut list = chat_list();
    list.account.id = "918273645".into();
    list.account.name = "Akamai Robotics".into();
    after.update(Msg::Chat(ChatMsg::Listed(Ok(list))));
    for (name, app) in [("before", before), ("after", after)] {
        for (width, height) in [(60, 24), (100, 36)] {
            for (mode, depth, ink, canvas) in [
                ("dark", Depth::Ansi, "#e9ecf4", "#06070b"),
                ("mono", Depth::Mono, "#111111", "#ffffff"),
            ] {
                let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
                terminal
                    .draw(|frame| render(frame, &app, &Theme::new(depth), NOW))
                    .unwrap();
                let buffer = terminal.backend().buffer();
                let mut svg = format!(
                    r#"<svg xmlns="http://www.w3.org/2000/svg" width="{}" height="{}"><rect width="100%" height="100%" fill="{canvas}"/><g font-family="DejaVu Sans Mono" font-size="14">"#,
                    width * 9,
                    height * 18
                );
                for y in 0..height {
                    for x in 0..width {
                        let cell = &buffer[(x, y)];
                        let color = |color, fallback: &str| match color {
                            ratatui::style::Color::Rgb(r, g, b) => {
                                format!("#{r:02x}{g:02x}{b:02x}")
                            }
                            _ => fallback.into(),
                        };
                        let (mut fg, mut bg) = (color(cell.fg, ink), color(cell.bg, canvas));
                        if cell.modifier.contains(ratatui::style::Modifier::REVERSED) {
                            std::mem::swap(&mut fg, &mut bg);
                        }
                        let weight = if cell.modifier.contains(ratatui::style::Modifier::BOLD) {
                            "bold"
                        } else {
                            "normal"
                        };
                        let text = cell
                            .symbol()
                            .replace('&', "&amp;")
                            .replace('<', "&lt;")
                            .replace('>', "&gt;");
                        svg.push_str(&format!(r#"<rect x="{}" y="{}" width="9" height="18" fill="{bg}"/><text x="{}" y="{}" fill="{fg}" font-weight="{weight}">{text}</text>"#, x*9, y*18, x*9, y*18+14));
                    }
                }
                svg.push_str("</g></svg>");
                std::fs::write(
                    std::path::Path::new(&directory).join(format!("tui-{name}-{mode}-{width}.svg")),
                    svg,
                )
                .unwrap();
            }
        }
    }
}

// ---------------------------------------------------------------- commands

fn listed(id: &str, command: &str, state: &str, exit_code: Option<i32>) -> Listed {
    Listed {
        summary: Summary {
            status: RunStatus {
                id: id.into(),
                state: state.into(),
                exit_code,
                duration_ms: 42_000,
                output_bytes: 120,
                error: None,
                limit: None,
                blocked: Vec::new(),
                network_access: None,
            },
            root: "app".into(),
            dir: "api".into(),
            command: command.into(),
            network: false,
            started_at: 1_792_217_040,
        },
        folder: "App".into(),
    }
}

fn commands_running(app: &mut App) {
    app.update(Msg::Commands(Snapshot {
        commands: vec![
            listed("aaaaaaaaaaaa", "bin/rails test", "running", None),
            listed("bbbbbbbbbbbb", "npm run build", "exited", Some(0)),
            listed("cccccccccccc", "make lint", "exited", Some(2)),
        ],
        printed: None,
    }));
}

/// A command running here shows over the composer, and `/commands` lists
/// them with what the chosen one prints, and stops it.
#[test]
fn snapshot_commands_running_and_followed() {
    let mut app = app();
    budget_open(&mut app, every_action());
    commands_running(&mut app);
    assert_snapshot("chat_command_running", &app);
    type_text(&mut app, "/commands");
    assert!(
        app.update(key(KeyCode::Enter))
            .contains(&Effect::FollowCommand(Some("aaaaaaaaaaaa".into())))
    );
    let mut snapshot = app.commands.clone();
    snapshot.printed = Some(Printed {
        id: "aaaaaaaaaaaa".into(),
        text: "Running 214 tests in parallel\n\u{1b}[32m..........\u{1b}[0m\n\
               10%\r60%\r100%\nFinished in 8.1s\n"
            .into(),
        cut: 0,
        done: false,
    });
    app.update(Msg::Commands(snapshot));
    assert_snapshot("chat_commands_dialog", &app);
    assert_eq!(
        app.update(char('s')),
        vec![Effect::StopCommand("aaaaaaaaaaaa".into())]
    );
    assert_eq!(
        app.update(key(KeyCode::Down)),
        vec![Effect::FollowCommand(Some("bbbbbbbbbbbb".into()))]
    );
    assert!(
        app.update(char('s')).is_empty(),
        "it ended: nothing to stop"
    );
    assert_eq!(
        app.update(key(KeyCode::Esc)),
        vec![Effect::FollowCommand(None)]
    );
    assert_eq!(app.modal, None);
}

#[test]
fn commands_is_offered_only_when_something_ran() {
    let mut app = app();
    budget_open(&mut app, every_action());
    type_text(&mut app, "/comm");
    assert!(app.menu().iter().all(|c| c.name != "commands"));
    commands_running(&mut app);
    assert!(app.menu().iter().any(|c| c.name == "commands"));
}

// ------------------------------------------------------- queued messages

fn alt(code: KeyCode) -> Msg {
    Msg::Key(KeyEvent::new(code, KeyModifiers::ALT))
}

fn queued(id: u64, content: &str, steer: bool, mine: bool) -> super::chat::Queued {
    super::chat::Queued {
        id,
        content: content.into(),
        steer,
        queued_at: "2026-09-25T08:19:00Z".into(),
        author: (!mine).then(|| "Ada".into()),
        attachments: None,
        unqueue_path: mine.then(|| format!("/desktop/chats/42/queued_messages/{id}")),
    }
}

/// The budget chat, open, with an answer running and `queue` waiting.
fn budget_answering(app: &mut App, queue: Vec<super::chat::Queued>) {
    open_budget(app);
    let mut transcript = budget_transcript("processing");
    transcript.queued = queue;
    app.update(Msg::Chat(ChatMsg::Shown {
        chat: 42,
        result: Ok(transcript),
    }));
}

#[test]
fn the_composer_queues_while_an_answer_runs() {
    let mut app = app();
    budget_answering(&mut app, vec![]);
    assert!(app.chat.working() && app.chat.queues());
    assert!(render_to_string(&app, 100, 30).contains("Add to this answer, or queue what's next"));

    // Enter steers the answer, without the model or web search.
    type_text(&mut app, "Use the EU file");
    assert!(render_to_string(&app, 100, 30).contains("alt-enter sends after it"));
    assert_eq!(
        app.update(key(KeyCode::Enter)),
        vec![
            Effect::Remember("Use the EU file".into()),
            Effect::Chat(ChatCommand::Queue {
                chat: 42,
                text: "Use the EU file".into(),
                steer: true,
                attachments: vec![],
            })
        ]
    );
    assert!(app.chat.input.is_empty() && !app.chat.sending);
    assert!(render_to_string(&app, 100, 30).contains("Queued"));

    // Alt-Enter waits for the answer to end.
    type_text(&mut app, "And Q4?");
    let effects = app.update(alt(KeyCode::Enter));
    assert!(effects.contains(&Effect::Chat(ChatCommand::Queue {
        chat: 42,
        text: "And Q4?".into(),
        steer: false,
        attachments: vec![],
    })));
    assert!(render_to_string(&app, 100, 30).contains("After this answer"));

    // A refusal gives the message back; the chat is read again.
    let effects = app.update(Msg::Chat(ChatMsg::Queued {
        chat: 42,
        text: "And Q4?".into(),
        result: Err(Failure::new("chat_busy", super::chat::NO_QUEUE)),
    }));
    assert_eq!(effects, vec![Effect::Chat(ChatCommand::Open(42))]);
    assert_eq!(app.chat.input, "And Q4?");
    assert_eq!(app.chat.pending_queued.len(), 1);

    // The queue shows it, so the one on its way goes.
    let mut transcript = budget_transcript("processing");
    transcript.queued = vec![queued(9, "Use the EU file", true, true)];
    app.update(Msg::Chat(ChatMsg::Shown {
        chat: 42,
        result: Ok(transcript),
    }));
    assert!(app.chat.pending_queued.is_empty());

    // The model and web search stay as they are while it runs.
    app.chat.input.clear();
    assert!(app.run_command(Cmd::Model, "").is_empty());
    assert!(app.chat.picker.is_none());
}

#[test]
fn snapshot_chat_queued() {
    let mut app = app();
    let mut theirs = queued(10, "Check the Berlin numbers too", false, false);
    theirs.attachments = Some(2);
    budget_answering(
        &mut app,
        vec![queued(9, "Use the EU file", true, true), theirs],
    );
    assert_snapshot("chat_queued", &app);
}

#[test]
fn queued_messages_wait_for_the_next_question_once_the_answer_stops() {
    let mut app = app();
    open_budget(&mut app);
    let mut transcript = budget_transcript("idle");
    transcript.queued = vec![queued(9, "Use the EU file", true, true)];
    app.update(Msg::Chat(ChatMsg::Shown {
        chat: 42,
        result: Ok(transcript),
    }));
    assert!(!app.chat.queues());
    let screen = render_to_string(&app, 100, 30);
    assert!(
        screen.contains("Waiting. These go out with the next question."),
        "{screen}"
    );
    // Asking now is an ordinary question, which takes them in first.
    type_text(&mut app, "Go on");
    let effects = app.update(key(KeyCode::Enter));
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::Chat(ChatCommand::Send { .. }))),
        "{effects:?}"
    );
}

#[test]
fn alt_up_and_the_x_take_back_your_latest_queued_message() {
    let mut app = app();
    budget_answering(
        &mut app,
        vec![
            queued(9, "Use the EU file", true, true),
            queued(10, "Not mine", true, false),
            queued(11, "And Q4?", false, true),
        ],
    );
    // Only your own: the newest of them.
    let effects = app.update(alt(KeyCode::Up));
    assert_eq!(
        effects,
        vec![Effect::Chat(ChatCommand::Unqueue {
            chat: 42,
            queued: queued(11, "And Q4?", false, true),
        })]
    );
    assert!(app.update(alt(KeyCode::Up)).is_empty(), "once at a time");

    // Taken back: its words come back to the composer, to edit.
    let effects = app.update(Msg::Chat(ChatMsg::Unqueued {
        chat: 42,
        queued: queued(11, "And Q4?", false, true),
        result: Ok(()),
    }));
    assert_eq!(effects, vec![Effect::Chat(ChatCommand::Open(42))]);
    assert_eq!(app.chat.input, "And Q4?");
    let queue = &app.chat.transcript.as_ref().unwrap().queued;
    assert_eq!(queue.iter().map(|q| q.id).collect::<Vec<_>>(), [9, 10]);

    // The x above your own message takes it back too; others' have none.
    app.chat.input.clear();
    app.update(Msg::Chat(ChatMsg::Shown {
        chat: 42,
        result: Ok({
            let mut t = budget_transcript("processing");
            t.queued = vec![
                queued(9, "Use the EU file", true, true),
                queued(10, "Not mine", true, false),
            ];
            t
        }),
    }));
    let screen = render_to_string(&app, 100, 30);
    assert_eq!(screen.matches('✕').count(), 1, "{screen}");
    let (x, y) = find(&app, "✕");
    assert_eq!(
        click(&mut app, x, y),
        vec![Effect::Chat(ChatCommand::Unqueue {
            chat: 42,
            queued: queued(9, "Use the EU file", true, true),
        })]
    );
    // One the answer took meanwhile is gone already.
    app.update(Msg::Chat(ChatMsg::Unqueued {
        chat: 42,
        queued: queued(9, "Use the EU file", true, true),
        result: Err(Failure::new("not_found", "Not found")),
    }));
    assert!(app.chat.input.is_empty());
    assert_eq!(app.chat.unqueueing, None);
}

// ---------------------------------------------------------------- sidebar

/// The list as a server with the web's sidebar sends it: HQ open with a
/// project only Carmine is on inside it, Falcon open with seven chats of
/// twelve loaded and a bot, and a personal bot in Recent.
fn sidebar_list() -> ChatList {
    let mut list = chat_list();
    let in_project = |number, title: &str, at: &str, id, name: &str| {
        let mut chat = summary(number, title, at);
        chat.project = Some(Project {
            id,
            name: name.into(),
            ..Project::default()
        });
        chat
    };
    list.chats.extend([
        in_project(
            41,
            "Falcon launch copy",
            "2026-09-25T08:19:00Z",
            3,
            "Falcon",
        ),
        in_project(39, "Falcon pricing", "2026-09-24T12:00:00Z", 3, "Falcon"),
        in_project(37, "Falcon press list", "2026-09-23T12:00:00Z", 3, "Falcon"),
        in_project(36, "Falcon FAQ", "2026-09-22T12:00:00Z", 3, "Falcon"),
        in_project(
            35,
            "Falcon demo script",
            "2026-09-21T12:00:00Z",
            3,
            "Falcon",
        ),
        in_project(34, "Falcon risks", "2026-09-20T12:00:00Z", 3, "Falcon"),
    ]);
    list.chats.sort_by(|a, b| b.asked_at().cmp(a.asked_at()));
    list.projects = vec![
        Project {
            id: 1,
            number: Some(1),
            name: "HQ".into(),
            hq: true,
            ..Project::default()
        },
        Project {
            id: 3,
            number: Some(3),
            name: "Falcon".into(),
            ..Project::default()
        },
        Project {
            id: 5,
            number: Some(5),
            name: "Drafts".into(),
            ..Project::default()
        },
    ];
    list.pins.chats = vec![38];
    list.sidebar = Some(
        serde_json::from_value(serde_json::json!({
            "decisions": {"count": 3},
            "can": {"new_bot": true, "new_chat": true, "new_project": true},
            "projects": [
                {"id": 1, "number": 1, "name": "HQ", "icon": "buildings", "hq": true, "solo": false,
                 "depth": 0, "parent": null, "collapsed": false, "chats": [], "more": 0,
                 "bots": [7], "waiting": 0, "working": false},
                {"id": 5, "number": 5, "name": "Drafts", "solo": true, "depth": 1, "parent": 1,
                 "collapsed": true, "chats": [], "more": 0, "bots": [], "waiting": 2, "working": false},
                {"id": 3, "number": 3, "name": "Falcon", "depth": 0, "parent": null, "collapsed": false,
                 "chats": [41, 40, 39, 37, 36], "more": 7, "bots": [9], "waiting": 1, "working": true}
            ],
            "bots": [
                {"id": 7, "name": "Morning brief", "project": 1, "state": "working", "working": true,
                 "dot": {"tone": "live", "label": "Working now"}, "active_at": "2026-09-25T08:18:00Z"},
                {"id": 9, "name": "Issue fixer", "project": 3, "state": "waiting",
                 "state_label": "Waiting for you", "waiting": 1,
                 "dot": {"tone": "attention", "number": 1, "label": "Needs your yes · 1 decision waiting"},
                 "active_at": "2026-09-25T08:10:00Z",
                 "url": "https://chatwithwork.com/482139075/bots/9"},
                {"id": 11, "name": "Inbox triage", "project": null, "personal": true, "state": "idle",
                 "dot": {"tone": "positive", "number": 4, "label": "Ready · 4 runs since your last visit"},
                 "active_at": "2026-09-24T09:00:00Z"}
            ],
            "waiting": {"chats": {"41": 1}},
            "pins": {"bots": [11]}
        }))
        .unwrap(),
    );
    list
}

fn sidebar_ready(app: &mut App) {
    running(
        app,
        status(
            "connected",
            vec![root("work-docs", "Work docs", "ready", 1532)],
        ),
    );
    app.update(Msg::Chat(ChatMsg::Listed(Ok(sidebar_list()))));
}

#[test]
fn snapshot_sidebar_like_the_web() {
    let mut app = app();
    sidebar_ready(&mut app);
    use SideItem::*;
    assert_eq!(
        app.chat.side_items(),
        vec![
            NewBot,
            NewChat,
            Decisions,
            PinnedChat(38),
            PinnedBot(11),
            Project(1),
            Project(5),
            Bot(7),
            Project(3),
            Chat(41),
            Bot(9),
            Chat(40),
            Chat(39),
            Chat(37),
            Chat(36),
            More(3),
            Chat(42),
            Chat(38),
            Bot(11),
            Chat(31),
            Chat(27),
        ],
        "projects, inside them their projects first, then chats and bots by time; Recent below"
    );
    assert_eq!(app.chat.more_in(3), 7, "twelve in Falcon, five shown");
    assert_snapshot("sidebar_tree", &app);
}

#[test]
fn projects_open_and_close_with_the_arrows() {
    let mut app = app();
    sidebar_ready(&mut app);
    // Right opens a closed project, Left closes it again.
    assert!(app.chat.select(SideItem::Project(5)));
    app.update(key(KeyCode::Right));
    assert_eq!(app.chat.tree.open.get(&5), Some(&true));
    app.update(char('h'));
    assert_eq!(app.chat.tree.open.get(&5), Some(&false));
    // Left on a row steps up to its project; on an open project, closes it.
    assert!(app.chat.select(SideItem::Chat(39)));
    app.update(key(KeyCode::Left));
    assert_eq!(app.chat.selected_item(), Some(SideItem::Project(3)));
    app.update(key(KeyCode::Left));
    assert!(!app.chat.side_items().contains(&SideItem::Chat(39)));
    assert_eq!(app.chat.selected_item(), Some(SideItem::Project(3)));
    // Enter opens it again; l steps into an open one.
    app.update(key(KeyCode::Enter));
    assert!(app.chat.side_items().contains(&SideItem::Chat(39)));
    app.update(char('l'));
    assert_eq!(app.chat.selected_item(), Some(SideItem::Chat(41)));
}

#[test]
fn n_more_shows_the_next_chats_in_place_and_show_fewer_puts_them_away() {
    let mut app = app();
    sidebar_ready(&mut app);
    assert!(app.chat.select(SideItem::More(3)));
    let effects = app.update(key(KeyCode::Enter));
    // Seven are loaded; the rest come from the project's page.
    assert_eq!(
        effects,
        vec![Effect::Chat(ChatCommand::ProjectChats {
            project: 3,
            number: 3,
            before: None
        })]
    );
    for number in [35, 34] {
        assert!(app.chat.side_items().contains(&SideItem::Chat(number)));
    }
    assert_eq!(app.chat.more_in(3), 5);
    let mut older = summary(30, "Falcon kickoff", "2026-09-10T12:00:00Z");
    older.project = Some(Project {
        id: 3,
        name: "Falcon".into(),
        ..Project::default()
    });
    app.update(Msg::Chat(ChatMsg::ProjectChats {
        project: 3,
        result: Ok((vec![older], Some("cursor-2".into()))),
    }));
    assert!(app.chat.side_items().contains(&SideItem::Chat(30)));
    assert_eq!(
        app.chat.tree.cursors.get(&3).map(String::as_str),
        Some("cursor-2")
    );
    // Show fewer.
    assert!(app.chat.select(SideItem::Fewer(3)));
    app.update(key(KeyCode::Enter));
    assert!(!app.chat.side_items().contains(&SideItem::Chat(35)));
    assert_eq!(app.chat.selected_item(), Some(SideItem::More(3)));
}

#[test]
fn the_filter_picks_rows_of_both_lists_and_is_kept() {
    let mut app = app();
    sidebar_ready(&mut app);
    assert_eq!(
        app.update(char('f')),
        vec![Effect::RememberFilter(super::sidebar::Filter::Chats)]
    );
    let items = app.chat.side_items();
    assert!(!items.iter().any(|i| matches!(i, SideItem::Bot(_))));
    assert!(items.contains(&SideItem::Chat(41)) && items.contains(&SideItem::Chat(42)));
    app.update(char('f'));
    let items = app.chat.side_items();
    assert!(
        !items
            .iter()
            .any(|i| matches!(i, SideItem::Chat(_) | SideItem::More(_)))
    );
    assert!(items.contains(&SideItem::Bot(9)) && items.contains(&SideItem::Bot(11)));
    assert!(
        items.contains(&SideItem::Project(3)),
        "projects stay, holding their bots"
    );
    assert_snapshot("sidebar_bots", &app);
    // g a, back to all of them.
    app.update(char('g'));
    assert_eq!(
        app.update(char('a')),
        vec![Effect::RememberFilter(super::sidebar::Filter::All)]
    );
    // A click on a word of the filter.
    let (x, y) = find(&app, "Bots");
    assert_eq!(
        click(&mut app, x, y),
        vec![Effect::RememberFilter(super::sidebar::Filter::Bots)]
    );
}

#[test]
fn search_finds_chats_and_bots_wherever_they_sit() {
    let mut app = app();
    sidebar_ready(&mut app);
    app.update(char('/'));
    for c in "fi".chars() {
        app.update(char(c));
    }
    let items: Vec<SideItem> = app.chat.side_items().into_iter().skip(3).collect();
    assert_eq!(items, vec![SideItem::Bot(9)], "Issue fixer");
    app.update(key(KeyCode::Enter));
    assert_eq!(app.view, View::Bot(9));
}

#[test]
fn an_older_server_gets_its_projects_without_the_tree() {
    let mut app = app();
    chats_ready(&mut app);
    use SideItem::*;
    assert_eq!(
        app.chat.side_items(),
        vec![NewChat, Project(3), Chat(42), Chat(38), Chat(31), Chat(27)]
    );
    assert!(app.chat.select(Project(3)));
    app.update(key(KeyCode::Enter));
    assert!(app.chat.side_items().contains(&Chat(40)));
}

fn decisions_json() -> super::chat::Decisions {
    serde_json::from_value(serde_json::json!({
        "account": {"id": "482139075", "name": "Plenty"},
        "count": 2,
        "decisions": [
            {"key": "tool_call:31", "kind": "approval", "label": "Approve a change",
             "summary": "Post a message to #general",
             "chat": {"number": 41, "title": "Falcon launch copy", "project": "Falcon"},
             "since": "2026-09-25T06:20:00Z", "destructive": false,
             "why": {"asks": ["Posting in Slack is a change, so it asks first."]},
             "card": {"id": 31, "service": "Slack", "effect": "write", "decidable": true,
                      "summary": "Post a message to #general",
                      "details": [{"label": "Channel", "value": "#general"}, {"label": "Message", "value": "We shipped!"}],
                      "allow_for_rest_of_chat": true}},
            {"key": "tool_call:44", "kind": "question", "label": "Answer a question",
             "summary": "Which environment?",
             "chat": {"number": 42, "title": "Q3 budget", "project": null},
             "since": "2026-09-25T08:00:00Z",
             "card": {"id": 44, "service": "Sentry", "decidable": true, "kind": "form", "message": "Which environment?", "fields": []}}
        ],
        "snooze_choices": {}
    }))
    .unwrap()
}

#[test]
fn snapshot_decisions_decided_from_the_terminal() {
    let mut app = app();
    sidebar_ready(&mut app);
    assert!(app.chat.select(SideItem::Decisions));
    assert_eq!(
        app.update(key(KeyCode::Enter)),
        vec![Effect::Chat(ChatCommand::Decisions)]
    );
    assert_eq!(app.view, View::Decisions);
    assert_eq!(app.focus, Focus::Main);
    app.update(Msg::Chat(ChatMsg::Decisions(Ok(decisions_json()))));
    assert_snapshot("decisions", &app);
    assert_eq!(
        app.update(char('A')),
        vec![Effect::Chat(ChatCommand::Approve {
            chat: 41,
            tool_call: 31,
            for_rest_of_chat: true
        })]
    );
    assert_eq!(
        app.update(char('d')),
        vec![Effect::Chat(ChatCommand::Deny {
            chat: 41,
            tool_call: 31,
            reason: None
        })]
    );
    // Decided: Decisions are read again.
    let effects = app.update(Msg::Chat(ChatMsg::Decided {
        chat: 41,
        result: Ok(summary(41, "Falcon launch copy", "2026-09-25T08:19:00Z")),
    }));
    assert!(effects.contains(&Effect::Chat(ChatCommand::Decisions)));
    // A question isn't a change: it opens in its chat.
    app.update(char('j'));
    assert!(app.update(char('a')).is_empty());
    let effects = app.update(key(KeyCode::Enter));
    assert_eq!(effects[0], Effect::Chat(ChatCommand::Open(42)));
    assert_eq!(app.view, View::Chat);
}

fn bot_json() -> serde_json::Value {
    serde_json::json!({
        "account": {"id": "482139075", "name": "Plenty"},
        "bot": {
            "id": 9, "name": "Issue fixer", "state": "waiting", "paused": false,
            "project": {"number": 3, "name": "Falcon"},
            "description": "Fixes small bugs from GitHub issues and opens a pull request.",
            "url": "https://chatwithwork.com/482139075/bots/9",
            "triggers": [{"id": 1, "app": "github", "name": "GitHub", "timing": "When an issue is labelled bug", "paused": false}],
            "integrations": [{"id": 2, "provider": "github", "acts_as": "Carmine", "writes": "ask", "usable": true}],
            "runs": [
                {"number": 61, "title": "Fix the date picker", "state": "idle", "waiting": true, "took_part": false,
                 "created_at": "2026-09-25T07:00:00Z", "last_asked_at": "2026-09-25T07:00:00Z"},
                {"number": 58, "title": "Flaky checkout test", "state": "idle", "outcome": "failed", "took_part": true,
                 "created_at": "2026-09-24T07:00:00Z", "last_asked_at": "2026-09-24T09:00:00Z"}
            ],
            "run_filters": [{"key": null, "label": "All"}, {"key": "waiting", "label": "Waiting"},
                            {"key": "yours", "label": "You took part"}, {"key": "failed", "label": "Failed"}]
        }
    })
}

#[test]
fn snapshot_a_bot_opens_as_its_page() {
    let mut app = app();
    sidebar_ready(&mut app);
    assert!(app.chat.select(SideItem::Bot(9)));
    assert_eq!(
        app.update(key(KeyCode::Enter)),
        vec![Effect::Chat(ChatCommand::Bot {
            id: 9,
            filter: None
        })]
    );
    assert_eq!(app.view, View::Bot(9));
    app.update(Msg::Chat(ChatMsg::Bot {
        id: 9,
        filter: None,
        result: Ok(bot_json()),
    }));
    assert_snapshot("bot_page", &app);
    // f: its runs' next filter, read again.
    assert_eq!(
        app.update(char('f')),
        vec![Effect::Chat(ChatCommand::Bot {
            id: 9,
            filter: Some("waiting".into())
        })]
    );
    // A read of the filter left behind lands late, and changes nothing.
    let mut stale = bot_json();
    stale["bot"]["runs"] = serde_json::json!([]);
    app.update(Msg::Chat(ChatMsg::Bot {
        id: 9,
        filter: None,
        result: Ok(stale),
    }));
    // Its runs open as chats.
    app.update(Msg::Chat(ChatMsg::Bot {
        id: 9,
        filter: Some("waiting".into()),
        result: Ok(bot_json()),
    }));
    app.update(char('j'));
    let effects = app.update(key(KeyCode::Enter));
    assert_eq!(effects[0], Effect::Chat(ChatCommand::Open(58)));
}

#[test]
fn a_bot_without_the_permission_says_where_to_allow_it() {
    let mut app = app();
    sidebar_ready(&mut app);
    assert!(app.chat.select(SideItem::Bot(11)));
    app.update(key(KeyCode::Enter));
    app.update(Msg::Chat(ChatMsg::Bot {
        id: 11,
        filter: None,
        result: Err(Failure::new(
            "bots_access_required",
            "This computer can't manage your bots yet. Allow it at https://chatwithwork.com/settings, then run this again.",
        )),
    }));
    let screen = render_to_string(&app, 100, 30);
    assert!(screen.contains("can't manage your bots yet"), "{screen}");
    assert!(screen.contains("Inbox triage"), "{screen}");
}

#[test]
fn a_change_to_the_sidebar_reads_the_list_once_for_a_burst() {
    let mut app = app();
    sidebar_ready(&mut app);
    let effects = app.update(Msg::Chat(ChatMsg::ListLive(ListLive::Sidebar)));
    assert_eq!(effects, vec![Effect::Chat(ChatCommand::List)]);
    assert!(
        app.update(Msg::Chat(ChatMsg::ListLive(ListLive::Sidebar)))
            .is_empty(),
        "one read for the pair"
    );
    // The second change came during the read: one more read after it.
    let effects = app.update(Msg::Chat(ChatMsg::Listed(Ok(sidebar_list()))));
    assert_eq!(effects, vec![Effect::Chat(ChatCommand::List)]);
    assert!(
        app.update(Msg::Chat(ChatMsg::Listed(Ok(sidebar_list()))))
            .is_empty()
    );
    assert_eq!(
        app.update(Msg::Chat(ChatMsg::ListLive(ListLive::Sidebar))),
        vec![Effect::Chat(ChatCommand::List)]
    );
}

#[test]
fn the_sidebar_hides_and_shows() {
    let mut app = app();
    sidebar_ready(&mut app);
    app.update(char('['));
    assert!(app.sidebar_hidden);
    assert!(!render_to_string(&app, 100, 30).contains("PROJECTS"));
    app.update(char('['));
    assert!(render_to_string(&app, 100, 30).contains("PROJECTS"));
}

// ------------------------------------------------- composer, live, sidebar

/// The composer's bottom edge as the colours each of its cells has.
fn composer_edge_colours(
    app: &App,
    theme: Theme,
    now: OffsetDateTime,
) -> Vec<ratatui::style::Color> {
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    terminal
        .draw(|frame| render(frame, app, &theme, now))
        .unwrap();
    let buffer = terminal.backend().buffer();
    let y = (0..30)
        .rev()
        .find(|&y| buffer[(33, y)].symbol() == "╰")
        .expect("the composer's bottom edge");
    (34..60).map(|x| buffer[(x, y)].fg).collect()
}

#[test]
fn the_composer_wears_the_rainbow_always() {
    use ratatui::style::Color;
    let rainbow = |colours: &[Color]| {
        let distinct: std::collections::HashSet<_> = colours.iter().collect();
        distinct.len() >= 3 && !colours.contains(&Color::Reset)
    };
    // At rest: still.
    let mut app = app();
    budget_open(&mut app, every_action());
    let rest = composer_edge_colours(&app, Theme::new(Depth::Ansi), NOW);
    assert!(rainbow(&rest), "{rest:?}");
    let later = NOW + time::Duration::milliseconds(700);
    assert_eq!(
        rest,
        composer_edge_colours(&app, Theme::new(Depth::Ansi), later),
        "still at rest"
    );
    // Working: it flows.
    let mut working = app.clone();
    working.update(Msg::Chat(ChatMsg::Shown {
        chat: 42,
        result: Ok(budget_transcript("processing")),
    }));
    let a = composer_edge_colours(&working, Theme::new(Depth::Ansi), NOW);
    let b = composer_edge_colours(&working, Theme::new(Depth::Ansi), later);
    assert!(rainbow(&a) && a != b, "flowing");
    // Reduced motion: still while it works.
    working.reduce_motion = true;
    assert_eq!(
        composer_edge_colours(&working, Theme::new(Depth::Ansi), NOW),
        composer_edge_colours(&working, Theme::new(Depth::Ansi), later)
    );
    // A change waits: amber.
    let mut waiting_app = self::app();
    waiting(&mut waiting_app, vec![approval()], vec![]);
    let amber = composer_edge_colours(&waiting_app, Theme::new(Depth::Ansi), NOW);
    assert!(amber.iter().all(|c| *c == Color::Yellow), "{amber:?}");
    // NO_COLOR: no colour at all.
    let mono = composer_edge_colours(&app, Theme::new(Depth::Mono), NOW);
    assert!(mono.iter().all(|c| *c == Color::Reset), "{mono:?}");
}

#[test]
fn a_bots_page_follows_its_runs_and_catches_up_after_a_reconnect() {
    let mut app = app();
    sidebar_ready(&mut app);
    assert!(app.chat.select(SideItem::Bot(9)));
    app.update(key(KeyCode::Enter));
    app.update(Msg::Chat(ChatMsg::Bot {
        id: 9,
        filter: None,
        result: Ok(bot_json()),
    }));
    app.update(char('j'));
    // A run starts: the server says the sidebar changed, and the page is
    // read again, keeping its filter and selection.
    let effects = app.update(Msg::Chat(ChatMsg::ListLive(ListLive::Sidebar)));
    assert!(effects.contains(&Effect::Chat(ChatCommand::List)));
    assert!(effects.contains(&Effect::Chat(ChatCommand::Bot {
        id: 9,
        filter: None
    })));
    // Another change while that read is out: one more read after it.
    assert!(
        !app.update(Msg::Chat(ChatMsg::ListLive(ListLive::Sidebar)))
            .contains(&Effect::Chat(ChatCommand::Bot {
                id: 9,
                filter: None
            }))
    );
    let mut newer = bot_json();
    newer["bot"]["runs"].as_array_mut().unwrap().insert(
        0,
        serde_json::json!({"number": 64, "title": "A new run", "state": "processing"}),
    );
    let mut first = bot_json();
    first["bot"]["runs"][1]["title"] = serde_json::json!("Shown while busy");
    assert_eq!(
        app.update(Msg::Chat(ChatMsg::Bot {
            id: 9,
            filter: None,
            result: Ok(first),
        })),
        vec![Effect::Chat(ChatCommand::Bot {
            id: 9,
            filter: None
        })]
    );
    assert!(
        render_to_string(&app, 100, 30).contains("Shown while busy"),
        "a reply is shown even when another read follows it"
    );
    app.update(Msg::Chat(ChatMsg::Bot {
        id: 9,
        filter: None,
        result: Ok(newer),
    }));
    assert!(render_to_string(&app, 100, 30).contains("A new run"));
    assert_eq!(
        app.chat.bot_page.as_ref().unwrap().selected,
        2,
        "the same run stays chosen, a row lower now"
    );
    // After a reconnect or waking up, the list and the page catch up.
    app.update(Msg::Chat(ChatMsg::Listed(Ok(sidebar_list()))));
    let effects = app.update(Msg::Chat(ChatMsg::ListLive(ListLive::Watching)));
    assert!(effects.contains(&Effect::Chat(ChatCommand::Bot {
        id: 9,
        filter: None
    })));
}

#[test]
fn r_and_slash_refresh_read_the_screen_again_but_never_while_typing() {
    let mut app = app();
    sidebar_ready(&mut app);
    assert!(app.chat.select(SideItem::Decisions));
    app.update(key(KeyCode::Enter));
    app.update(Msg::Chat(ChatMsg::Decisions(Ok(decisions_json()))));
    app.update(key(KeyCode::Tab));
    assert_eq!(app.focus, Focus::Chats);
    let effects = app.update(char('r'));
    assert!(effects.contains(&Effect::Chat(ChatCommand::List)));
    assert!(effects.contains(&Effect::Chat(ChatCommand::Decisions)));
    // In the composer, r is a letter.
    let mut app = self::app();
    budget_open(&mut app, every_action());
    assert_eq!(app.focus, Focus::Composer);
    assert!(app.update(char('r')).is_empty());
    assert_eq!(app.chat.input.text(), "r");
    app.update(ctrl('c'));
    type_text(&mut app, "/refresh");
    let effects = app.update(key(KeyCode::Enter));
    assert!(
        effects.contains(&Effect::Chat(ChatCommand::List)),
        "{effects:?}"
    );
    assert!(
        effects.contains(&Effect::Chat(ChatCommand::Open(42))),
        "{effects:?}"
    );
}

#[test]
fn the_sidebar_hides_with_a_key_or_a_command_and_is_remembered() {
    let mut app = app();
    sidebar_ready(&mut app);
    assert_eq!(app.update(char('[')), vec![Effect::RememberSidebar(true)]);
    assert!(!render_to_string(&app, 100, 30).contains("PROJECTS"));
    assert_snapshot("sidebar_hidden", &app);
    app.focus = Focus::Composer;
    type_text(&mut app, "/sidebar show");
    assert!(
        app.update(key(KeyCode::Enter))
            .contains(&Effect::RememberSidebar(false))
    );
    assert!(render_to_string(&app, 100, 30).contains("PROJECTS"));
    let app = self::app().with_layout(true, false);
    assert!(app.sidebar_hidden, "as the last run left it");
}

#[test]
fn without_the_sidebar_slash_commands_drive_it() {
    let mut app = app();
    sidebar_ready(&mut app);
    app.update(char('['));
    draw(&mut app);
    app.focus = Focus::Composer;
    let run = |app: &mut App, text: &str| {
        app.update(ctrl('c'));
        app.focus = Focus::Composer;
        app.view = View::Chat;
        type_text(app, text);
        let effects = app.update(key(KeyCode::Enter));
        draw(app);
        effects
    };
    // Decisions.
    assert!(run(&mut app, "/decisions").contains(&Effect::Chat(ChatCommand::Decisions)));
    assert_eq!(app.view, View::Decisions);
    // A bot, from its picker.
    run(&mut app, "/bots");
    assert_eq!(app.chat.pick_items().len(), 3);
    type_text(&mut app, "fix");
    let effects = app.update(key(KeyCode::Enter));
    assert!(effects.contains(&Effect::Chat(ChatCommand::Bot {
        id: 9,
        filter: None
    })));
    // A project, then one of its chats.
    run(&mut app, "/projects falcon");
    // Its older chats are read too.
    assert!(
        app.update(key(KeyCode::Enter))
            .contains(&Effect::Chat(ChatCommand::ProjectChats {
                project: 3,
                number: 3,
                before: None
            }))
    );
    assert_eq!(
        app.chat.picker.as_ref().map(|p| p.kind),
        Some(PickerKind::ProjectChats(3))
    );
    let items = app.chat.pick_items();
    assert_eq!(items.len(), 7, "Falcon's chats, and only those");
    assert!(
        items.iter().all(
            |i| matches!(i, PickItem::Chat(c) if c.project.as_ref().is_some_and(|p| p.id == 3))
        )
    );
    // Its next page, from the last row.
    app.update(Msg::Chat(ChatMsg::ProjectChats {
        project: 3,
        result: Ok((vec![], Some("cursor-2".into()))),
    }));
    for _ in 0..6 {
        app.update(key(KeyCode::Down));
    }
    assert_eq!(
        app.update(key(KeyCode::Down)),
        vec![Effect::Chat(ChatCommand::ProjectChats {
            project: 3,
            number: 3,
            before: Some("cursor-2".into())
        })]
    );
    // /open by number, and by a name only one thing has.
    let effects = run(&mut app, "/open 41");
    assert!(effects.contains(&Effect::Chat(ChatCommand::Open(41))));
    let effects = run(&mut app, "/open inbox");
    assert!(effects.contains(&Effect::Chat(ChatCommand::Bot {
        id: 11,
        filter: None
    })));
    // /search, with no sidebar to search in, is a picker of chats and bots.
    run(&mut app, "/search fi");
    assert_eq!(
        app.chat.picker.as_ref().map(|p| p.kind),
        Some(PickerKind::Search)
    );
    // /pin the open chat.
    let mut app = self::app();
    budget_open(&mut app, every_action());
    type_text(&mut app, "/pin");
    assert!(
        app.update(key(KeyCode::Enter))
            .contains(&Effect::Chat(ChatCommand::Act {
                chat: 42,
                action: ChatAction::Pin(true)
            }))
    );
}

#[test]
fn a_refresh_waits_for_the_read_out_and_pickers_work_while_asking_is_locked() {
    let mut app = app();
    sidebar_ready(&mut app);
    assert_eq!(app.focus, Focus::Chats);
    assert!(
        app.update(char('r'))
            .contains(&Effect::Chat(ChatCommand::List))
    );
    assert!(
        !app.update(char('r'))
            .contains(&Effect::Chat(ChatCommand::List)),
        "one read at a time"
    );
    assert_eq!(
        app.update(Msg::Chat(ChatMsg::Listed(Ok(sidebar_list())))),
        vec![Effect::Chat(ChatCommand::List)],
        "then once more"
    );
    // Out of credits: the bots picker still shows and takes keys.
    let mut list = sidebar_list();
    list.locked_reason = Some("You're out of credits.".into());
    app.update(Msg::Chat(ChatMsg::Listed(Ok(list))));
    app.focus = Focus::Composer;
    app.view = View::Chat;
    type_text(&mut app, "/bots");
    app.update(key(KeyCode::Enter));
    let screen = render_to_string(&app, 100, 30);
    assert!(screen.contains("Open a bot"), "{screen}");
    // The organizations survive the chats starting over.
    let mut app = self::app().with_organizations(
        vec![
            OrgChoice {
                id: None,
                name: "Plenty".into(),
            },
            OrgChoice {
                id: Some("k1".into()),
                name: "Akamai Robotics".into(),
            },
        ],
        None,
    );
    chats_ready(&mut app);
    let mut other = chat_list();
    other.account.id = "918273645".into();
    app.update(Msg::Chat(ChatMsg::Listed(Ok(other))));
    assert_eq!(app.chat.orgs.len(), 2);
}

#[test]
fn slash_org_switches_between_the_organizations_signed_in_here() {
    let orgs = || {
        vec![
            OrgChoice {
                id: None,
                name: "This computer's organization".into(),
            },
            OrgChoice {
                id: Some("k1".into()),
                name: "Akamai Robotics".into(),
            },
        ]
    };
    let run = |app: &mut App, text: &str| {
        app.update(ctrl('c'));
        app.focus = Focus::Composer;
        type_text(app, text);
        app.update(key(KeyCode::Enter))
    };
    // One organization: a plain sentence.
    let mut alone = app();
    chats_ready(&mut alone);
    run(&mut alone, "/org");
    assert_eq!(
        alone.notice.as_ref().unwrap().text,
        "You're only in Plenty."
    );
    // A picker of them, the open one marked by its own name.
    let mut app = app().with_organizations(orgs(), None);
    chats_ready(&mut app);
    run(&mut app, "/org");
    assert_eq!(
        app.chat.picker.as_ref().map(|p| p.kind),
        Some(PickerKind::Orgs)
    );
    let screen = render_to_string(&app, 100, 30);
    assert!(
        screen.contains("Plenty") && screen.contains("current"),
        "{screen}"
    );
    assert!(screen.contains("Akamai Robotics"), "{screen}");
    app.update(key(KeyCode::Down));
    assert_eq!(
        app.update(key(KeyCode::Enter)),
        vec![Effect::SwitchOrganization(Some("k1".into()))]
    );
    // By name or number, at once; the open one says so.
    assert!(
        run(&mut app, "/organization akamai")
            .contains(&Effect::SwitchOrganization(Some("k1".into())))
    );
    assert!(
        !run(&mut app, "/org 1")
            .iter()
            .any(|e| matches!(e, Effect::SwitchOrganization(_)))
    );
    assert_eq!(
        app.notice.as_ref().unwrap().text,
        "You're in Plenty already."
    );
    let mut there = self::app().with_organizations(orgs(), Some("k1".into()));
    chats_ready(&mut there);
    assert!(run(&mut there, "/org 1").contains(&Effect::SwitchOrganization(None)));
}

// ---------------------------------------------------------------- new bot

fn recipes() -> Vec<super::newbot::Recipe> {
    serde_json::from_value(serde_json::json!([
        {"key": "inbox_triage", "name": "Inbox triage", "summary": "Sorts new email and drafts replies.",
         "group": "For you", "starts": "When an email arrives"},
        {"key": "standup", "name": "Daily standup", "summary": "Asks the team what they did.",
         "group": "Team", "starts": "Every weekday at 9:00"}
    ]))
    .unwrap()
}

fn recipe_form() -> serde_json::Value {
    serde_json::json!({
        "recipe": {"key": "inbox_triage", "name": "Inbox triage", "summary": "Sorts new email and drafts replies.", "starts": "When an email arrives"},
        "defaults": {"name": "Inbox triage"},
        "slots": [{"kind": "email", "label": "Email", "optional": false, "chosen": "gmail",
                   "tools": [{"key": "gmail", "name": "Gmail", "connected": true},
                             {"key": "outlook", "name": "Outlook", "connected": false}]}],
        "trigger": {"key": "gmail", "name": "When an email arrives"},
        "projects": [{"number": 3, "name": "Falcon"}],
        "still_needs": []
    })
}

fn new_bot_open(app: &mut App) {
    sidebar_ready(app);
    assert!(app.chat.select(SideItem::NewBot));
    assert_eq!(
        app.update(key(KeyCode::Enter)),
        vec![Effect::Chat(ChatCommand::Recipes)]
    );
    assert_eq!(app.view, View::NewBot);
    app.update(Msg::Chat(ChatMsg::Recipes(Ok(recipes()))));
}

#[test]
fn snapshot_new_bot_starts_from_a_sentence_in_a_chat() {
    let mut app = app();
    new_bot_open(&mut app);
    for c in "Every morning, sum up yesterday's tickets".chars() {
        app.update(char(c));
    }
    assert_snapshot("new_bot", &app);
    assert_eq!(
        app.update(key(KeyCode::Enter)),
        vec![Effect::Chat(ChatCommand::StartBotBuilder {
            sentence: "Every morning, sum up yesterday's tickets".into(),
            project: None
        })]
    );
    // The chat that builds it opens, as on the web.
    let mut started = summary(
        70,
        "Every morning, sum up yesterday's tickets",
        "2026-09-25T08:20:00Z",
    );
    started.state = "processing".into();
    let effects = app.update(Msg::Chat(ChatMsg::BotBuilderStarted(Ok(started))));
    assert_eq!(effects[0], Effect::Chat(ChatCommand::Open(70)));
    assert_eq!(app.view, View::Chat);
    assert!(app.chat.new_bot.is_none());
}

#[test]
fn snapshot_a_chat_that_builds_a_bot_shows_its_card_and_makes_it() {
    let mut app = app();
    sidebar_ready(&mut app);
    let mut chat = summary(70, "Ticket digest", "2026-09-25T08:20:00Z");
    chat.can = every_action();
    app.chat.upsert_chat(chat.clone());
    assert!(app.chat.select(SideItem::Chat(70)));
    app.update(key(KeyCode::Enter));
    let mut transcript = budget_transcript("idle");
    transcript.chat = chat;
    transcript.bot_draft = Some(
        serde_json::from_value(serde_json::json!({
            "name": "Ticket digest", "recipe": null,
            "when": ["Every day at 8:00"], "uses": ["Chatwoot"],
            "does": "Reads yesterday's tickets and sums them up by theme.",
            "ready": true, "needs": [], "connect": [], "try_refusal": null, "made": null
        }))
        .unwrap(),
    );
    app.update(Msg::Chat(ChatMsg::Shown {
        chat: 70,
        result: Ok(transcript.clone()),
    }));
    assert_snapshot("new_bot_card", &app);
    type_text(&mut app, "/make-bot");
    let effects = app.update(key(KeyCode::Enter));
    assert!(
        effects.contains(&Effect::Chat(ChatCommand::MakeBot {
            body: serde_json::json!({"builder": 70}),
            origin: super::newbot::Origin::Chat(70)
        })),
        "{effects:?}"
    );
    let effects = app.update(Msg::Chat(ChatMsg::BotMade {
        origin: super::newbot::Origin::Chat(70),
        result: Ok(serde_json::json!({"bot": {"id": 21, "name": "Ticket digest"}})),
    }));
    assert!(
        effects.contains(&Effect::Chat(ChatCommand::List)),
        "it joins the sidebar"
    );
    assert!(effects.contains(&Effect::Chat(ChatCommand::Open(70))));
    assert_eq!(
        app.chat.draft_result[0],
        "Made Ticket digest. It's in your sidebar."
    );
}

#[test]
fn snapshot_a_recipe_opens_as_new_bots_form_tries_and_makes() {
    let mut app = app();
    new_bot_open(&mut app);
    app.update(key(KeyCode::Down));
    assert_eq!(
        app.update(key(KeyCode::Enter)),
        vec![Effect::Chat(ChatCommand::Recipe {
            key: "inbox_triage".into(),
            tools: vec![]
        })]
    );
    app.update(Msg::Chat(ChatMsg::Recipe {
        key: "inbox_triage".into(),
        result: Ok(recipe_form()),
    }));
    // When: a time.
    app.update(key(KeyCode::Down));
    app.update(key(KeyCode::Right));
    for c in "08:30".chars() {
        app.update(char(c));
    }
    // Email: Outlook, which isn't connected; the server is asked again.
    app.update(key(KeyCode::Down));
    assert_eq!(
        app.update(key(KeyCode::Right)),
        vec![Effect::Chat(ChatCommand::Recipe {
            key: "inbox_triage".into(),
            tools: vec![("email".into(), "outlook".into())]
        })]
    );
    app.update(Msg::Chat(ChatMsg::Recipe {
        key: "inbox_triage".into(),
        result: Ok(recipe_form()),
    }));
    assert_snapshot("new_bot_form", &app);
    // c connects it in the browser.
    assert_eq!(
        app.update(char('c')),
        vec![Effect::Chat(ChatCommand::Connect {
            key: "outlook".into(),
            server: "https://chatwithwork.com".into()
        })]
    );
    // Try it, then Make bot.
    app.update(key(KeyCode::Down));
    app.update(key(KeyCode::Down));
    let effects = app.update(key(KeyCode::Enter));
    let Effect::Chat(ChatCommand::TryBot {
        body,
        origin: super::newbot::Origin::Form(1),
    }) = &effects[0]
    else {
        panic!("{effects:?}");
    };
    assert_eq!(body["schedule"]["frequency"], "day");
    assert_eq!(body["schedule"]["at"], "08:30");
    assert_eq!(body["bot"]["choices"]["email"], "outlook");
    app.update(Msg::Chat(ChatMsg::Trial {
        origin: super::newbot::Origin::Form(1),
        result: Ok(
            serde_json::json!({"trial": {"state": "done", "answer": "3 new emails, 1 needs you."}}),
        ),
    }));
    let screen = render_to_string(&app, 100, 30);
    assert!(screen.contains("3 new emails"), "{screen}");
    app.update(key(KeyCode::Down));
    let effects = app.update(key(KeyCode::Enter));
    assert!(matches!(
        effects[0],
        Effect::Chat(ChatCommand::MakeBot {
            origin: super::newbot::Origin::Form(1),
            ..
        })
    ));
    let effects = app.update(Msg::Chat(ChatMsg::BotMade {
        origin: super::newbot::Origin::Form(1),
        result: Ok(serde_json::json!({"bot": {"id": 22, "name": "Inbox triage"}, "connect_first": [{"key": "outlook", "name": "Outlook"}]})),
    }));
    assert!(effects.contains(&Effect::Chat(ChatCommand::List)));
    assert!(effects.contains(&Effect::Chat(ChatCommand::Bot {
        id: 22,
        filter: None
    })));
    assert_eq!(app.view, View::Bot(22));
}

#[test]
fn a_tries_answer_reaches_only_the_form_it_was_started_from() {
    let mut app = app();
    new_bot_open(&mut app);
    app.update(key(KeyCode::Down));
    app.update(key(KeyCode::Enter));
    app.update(key(KeyCode::Esc));
    // Another recipe, opened while the first one's try still runs.
    app.update(key(KeyCode::Down));
    app.update(key(KeyCode::Enter));
    let form = app.chat.new_bot.as_ref().unwrap().form.as_ref().unwrap();
    assert_eq!((form.id, form.key.as_str()), (2, "standup"));
    app.update(Msg::Chat(ChatMsg::Trial {
        origin: super::newbot::Origin::Form(1),
        result: Ok(serde_json::json!({"trial": {"state": "done", "answer": "old"}})),
    }));
    let form = app.chat.new_bot.as_ref().unwrap().form.as_ref().unwrap();
    assert!(form.result.is_empty(), "the old form's try");
    // Paste lands in the field.
    app.update(Msg::Paste("Standup notes".into()));
    let form = app.chat.new_bot.as_ref().unwrap().form.as_ref().unwrap();
    assert_eq!(form.name, "Standup notes");
    // Back from the browser, the recipe is read again.
    app.update(Msg::Chat(ChatMsg::Recipe {
        key: "standup".into(),
        result: Ok(recipe_form()),
    }));
    assert_eq!(
        app.update(Msg::WindowFocus(true)),
        vec![Effect::Chat(ChatCommand::Recipe {
            key: "standup".into(),
            tools: vec![("email".into(), "gmail".into())]
        })]
    );
}

#[test]
fn new_bot_says_why_it_cant_when_the_server_refuses() {
    let mut app = app();
    new_bot_open(&mut app);
    for c in "Watch the ECB rate".chars() {
        app.update(char(c));
    }
    app.update(key(KeyCode::Enter));
    app.update(Msg::Chat(ChatMsg::BotBuilderStarted(Err(Failure::new(
        "locked",
        "You're out of credits. Top up in Settings.",
    )))));
    assert_eq!(app.view, View::NewBot);
    let screen = render_to_string(&app, 100, 30);
    assert!(screen.contains("out of credits"), "{screen}");
    // b opens it from anywhere in the sidebar too.
    app.update(key(KeyCode::Esc));
    assert_eq!(app.view, View::Chat);
    assert!(app.update(char('b')).is_empty(), "recipes kept");
    assert_eq!(app.view, View::NewBot);
}

// --------------------------------------------------------------- evidence

/// The screen as ANSI text, colours and attributes as the terminal would
/// get them, for reviewing a change in a real terminal or as an image.
pub(super) fn buffer_to_ansi(buffer: &ratatui::buffer::Buffer) -> String {
    use ratatui::style::{Color, Modifier};
    fn colour(c: Color, bg: bool) -> String {
        let base = if bg { 40 } else { 30 };
        let named = |i: u8| {
            if i < 8 {
                format!("{}", base + i)
            } else {
                format!("{}", base + 60 + i - 8)
            }
        };
        match c {
            Color::Reset => format!("{}", base + 9),
            Color::Black => named(0),
            Color::Red => named(1),
            Color::Green => named(2),
            Color::Yellow => named(3),
            Color::Blue => named(4),
            Color::Magenta => named(5),
            Color::Cyan => named(6),
            Color::Gray => named(7),
            Color::DarkGray => named(8),
            Color::LightRed => named(9),
            Color::LightGreen => named(10),
            Color::LightYellow => named(11),
            Color::LightBlue => named(12),
            Color::LightMagenta => named(13),
            Color::LightCyan => named(14),
            Color::White => named(15),
            Color::Indexed(i) => format!("{};5;{i}", base + 8),
            Color::Rgb(r, g, b) => format!("{};2;{r};{g};{b}", base + 8),
        }
    }
    let mut out = String::new();
    for y in 0..buffer.area.height {
        let mut last = String::new();
        // Cells under a double-width character, which the terminal fills.
        let mut covered = 0;
        for x in 0..buffer.area.width {
            if covered > 0 {
                covered -= 1;
                continue;
            }
            let cell = &buffer[(x, y)];
            covered = ratatui::text::Span::raw(cell.symbol())
                .width()
                .saturating_sub(1);
            let mut sgr = vec!["0".to_string()];
            for (m, code) in [
                (Modifier::BOLD, "1"),
                (Modifier::DIM, "2"),
                (Modifier::ITALIC, "3"),
                (Modifier::UNDERLINED, "4"),
                (Modifier::REVERSED, "7"),
                (Modifier::CROSSED_OUT, "9"),
            ] {
                if cell.modifier.contains(m) {
                    sgr.push(code.into());
                }
            }
            sgr.push(colour(cell.fg, false));
            sgr.push(colour(cell.bg, true));
            let sgr = format!("\x1b[{}m", sgr.join(";"));
            if sgr != last {
                out.push_str(&sgr);
                last = sgr;
            }
            out.push_str(cell.symbol());
        }
        out.push_str("\x1b[0m\n");
    }
    out
}

#[test]
fn a_question_with_wide_characters_keeps_its_outline_straight() {
    let mut app = app();
    open_budget(&mut app);
    let mut transcript = budget_transcript("idle");
    transcript.entries.push(Entry::User {
        id: 9,
        content: "第三季度的预算是多少".into(),
        author: None,
        attachments: vec![],
    });
    app.update(Msg::Chat(ChatMsg::Shown {
        chat: 42,
        result: Ok(transcript),
    }));
    let screen = render_to_string(&app, 100, 30);
    let lines: Vec<&str> = screen.lines().collect();
    let at = lines
        .iter()
        .position(|l| l.contains("第"))
        .expect("the question");
    let rows = &lines[at - 1..=at + 1];
    // A cell each, a wide character's covered cell as a space.
    let right_edge = |line: &str| line.trim_end().chars().count();
    let widths: Vec<usize> = rows.iter().map(|l| right_edge(l)).collect();
    assert!(widths.windows(2).all(|w| w[0] == w[1]), "{rows:#?}");
}

#[test]
fn ansi_text_keeps_wide_characters_in_their_columns() {
    let mut buffer = ratatui::buffer::Buffer::empty(ratatui::layout::Rect::new(0, 0, 3, 1));
    buffer.set_string(0, 0, "界X", ratatui::style::Style::new());
    let text = buffer_to_ansi(&buffer);
    let visible: String = text
        .split('\x1b')
        .map(|part| part.split_once('m').map_or(part, |(_, rest)| rest))
        .collect();
    assert_eq!(visible, "界X\n");
}

/// `cargo test --lib tui::tests::evidence -- --ignored` with
/// `CWW_EVIDENCE_DIR` set writes the main screens as ANSI text there, at
/// 140x40, for each colour depth.
#[test]
#[ignore]
fn evidence() {
    let Some(dir) = std::env::var_os("CWW_EVIDENCE_DIR") else {
        return;
    };
    let dir = std::path::PathBuf::from(dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut screens: Vec<(&str, App)> = Vec::new();
    {
        let mut app = app();
        budget_open(&mut app, every_action());
        app.update(key(KeyCode::Esc));
        screens.push(("chat", app));
    }
    {
        let mut app = app();
        waiting(&mut app, vec![approval()], vec![]);
        screens.push(("approval", app));
    }
    {
        let mut app = app();
        chats_ready(&mut app);
        app.update(char('n'));
        for c in "What changed in Falcon this week?".chars() {
            app.update(char(c));
        }
        screens.push(("new_chat", app));
    }
    {
        let mut app = app();
        running(
            &mut app,
            status(
                "connected",
                vec![root("work-docs", "Work docs", "ready", 1532)],
            ),
        );
        app.update(Msg::Chat(ChatMsg::Listed(Ok(chat_list()))));
        app.view = View::Settings(Page::Folders);
        screens.push(("settings", app));
    }
    {
        let mut app = app();
        sidebar_ready(&mut app);
        assert!(app.chat.select(SideItem::Chat(41)));
        app.update(key(KeyCode::Enter));
        app.update(Msg::Chat(ChatMsg::Shown {
            chat: 41,
            result: Ok(budget_transcript("idle")),
        }));
        app.update(key(KeyCode::Esc));
        screens.push(("sidebar", app));
    }
    {
        let mut app = app();
        sidebar_ready(&mut app);
        assert!(app.chat.select(SideItem::Decisions));
        app.update(key(KeyCode::Enter));
        app.update(Msg::Chat(ChatMsg::Decisions(Ok(decisions_json()))));
        screens.push(("decisions", app));
    }
    {
        let mut app = app();
        sidebar_ready(&mut app);
        assert!(app.chat.select(SideItem::Bot(9)));
        app.update(key(KeyCode::Enter));
        app.update(Msg::Chat(ChatMsg::Bot {
            id: 9,
            filter: None,
            result: Ok(bot_json()),
        }));
        screens.push(("bot", app));
    }
    {
        let mut app = app();
        new_bot_open(&mut app);
        for c in "Every morning, sum up yesterday's tickets".chars() {
            app.update(char(c));
        }
        screens.push(("new_bot", app));
    }
    {
        let mut app = app();
        new_bot_open(&mut app);
        app.update(key(KeyCode::Down));
        app.update(key(KeyCode::Enter));
        app.update(Msg::Chat(ChatMsg::Recipe {
            key: "inbox_triage".into(),
            result: Ok(recipe_form()),
        }));
        app.update(key(KeyCode::Down));
        app.update(key(KeyCode::Right));
        screens.push(("new_bot_form", app));
    }
    {
        let mut app = app();
        sidebar_ready(&mut app);
        assert!(app.chat.select(SideItem::Chat(42)));
        app.update(key(KeyCode::Enter));
        app.update(Msg::Chat(ChatMsg::Shown {
            chat: 42,
            result: Ok(budget_transcript("processing")),
        }));
        screens.push(("working", app));
    }
    {
        let mut app = app();
        sidebar_ready(&mut app);
        assert!(app.chat.select(SideItem::Chat(42)));
        app.update(key(KeyCode::Enter));
        app.update(Msg::Chat(ChatMsg::Shown {
            chat: 42,
            result: Ok(budget_transcript("idle")),
        }));
        app.update(key(KeyCode::Esc));
        app.update(char('['));
        screens.push(("sidebar_hidden", app));
    }
    for (name, app) in &screens {
        for (depth_name, theme) in evidence_themes() {
            let mut terminal = Terminal::new(TestBackend::new(140, 40)).unwrap();
            terminal
                .draw(|frame| render(frame, app, &theme, NOW))
                .unwrap();
            let text = buffer_to_ansi(terminal.backend().buffer());
            std::fs::write(dir.join(format!("{name}.{depth_name}.ans")), text).unwrap();
        }
    }
}

fn evidence_themes() -> Vec<(&'static str, Theme)> {
    vec![
        ("ansi", Theme::new(Depth::Ansi)),
        ("mono", Theme::new(Depth::Mono)),
    ]
}

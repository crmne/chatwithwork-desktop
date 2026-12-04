//! `browser_script` as the server calls it: offered only where the person
//! allowed scripts and everything they need is there, never to bots, and
//! never run without the person's approval of that very script.

use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio_util::sync::CancellationToken;

use super::bridge::{Bridge, EXTENSION_ID, Policy, origin};
use super::tools::BrowserTools;
use crate::config::Limits;
use crate::error::ErrorCode;
use crate::limits::Limiter;
use crate::tools::Caller;

type Calls = Arc<Mutex<Vec<String>>>;

const PICTURE: &str = "/9j/AAAA";

/// A bridge serving a fake extension that says `hello`, answers a look at a
/// tab with a picture, and keeps the methods it was asked for.
async fn attached(hello: Option<Value>, policy: Policy) -> (Arc<Bridge>, Calls) {
    let bridge = Arc::new(Bridge::new(policy, vec![origin(EXTENSION_ID)], || {}));
    let calls: Calls = Arc::default();
    let Some(hello) = hello else {
        return (bridge, calls);
    };
    let (daemon_end, extension_end) = tokio::io::duplex(1 << 20);
    {
        let bridge = Arc::clone(&bridge);
        tokio::spawn(async move {
            let (read, mut write) = tokio::io::split(daemon_end);
            let _ = bridge
                .serve(
                    origin(EXTENSION_ID),
                    &mut write,
                    &mut BufReader::new(read),
                    CancellationToken::new(),
                )
                .await;
        });
    }
    let (read, mut write) = tokio::io::split(extension_end);
    let mut lines = BufReader::new(read).lines();
    lines.next_line().await.unwrap().unwrap();
    lines.next_line().await.unwrap().unwrap();
    write
        .write_all(format!("{hello}\n").as_bytes())
        .await
        .unwrap();
    let kept = Arc::clone(&calls);
    tokio::spawn(async move {
        while let Ok(Some(line)) = lines.next_line().await {
            let request: Value = serde_json::from_str(&line).unwrap();
            if request.get("id").is_none() {
                continue;
            }
            let method = request["method"].as_str().unwrap().to_string();
            kept.lock().unwrap().push(method.clone());
            let result = match method.as_str() {
                "look" | "screenshot" => json!({
                    "tab": request["params"]["tab"], "url": "https://example.com/form",
                    "title": "Form", "capture": "c1",
                    "image": {"mime_type": "image/jpeg", "data": PICTURE},
                }),
                _ => json!({}),
            };
            let reply = json!({"id": request["id"], "result": result});
            write
                .write_all(format!("{reply}\n").as_bytes())
                .await
                .unwrap();
        }
    });
    for _ in 0..200 {
        if bridge.extension().is_some_and(|e| !e.version.is_empty()) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    (bridge, calls)
}

fn hello(scripts: bool) -> Option<Value> {
    Some(json!({
        "event": "hello", "version": "0.1.7", "site_policy_version": 2, "engine_protocol": 1,
        "pointer": 1, "purchases": 1, "scripts": if scripts { 1 } else { 0 },
    }))
}

fn policy() -> Policy {
    Policy {
        sites: vec!["example.com".into()],
        changes: true,
        ..Default::default()
    }
}

fn tools(bridge: Arc<Bridge>, changes: bool) -> BrowserTools {
    BrowserTools::new(
        bridge,
        None,
        Arc::new(Limiter::new(Limits::default())),
        changes,
    )
}

fn offered(tools: &BrowserTools) -> bool {
    tools.offered().iter().any(|d| d.name == "browser_script")
}

fn args() -> Value {
    json!({
        "tab": 3,
        "purpose": "Fill in the order form from the table.",
        "steps": ["Type each row's name", "Press Save"],
        "script": "await page.getByLabel('Name').fill('Ada'); return 'ok';",
    })
}

#[tokio::test]
async fn offered_only_with_the_switch_actions_the_runner_and_a_browser_that_relays_scripts() {
    let (bridge, _) = attached(hello(true), policy()).await;
    // The switch is off by default.
    assert!(!offered(
        &tools(Arc::clone(&bridge), true).with_script_runner(true)
    ));
    // An engine without the runner.
    assert!(!offered(
        &tools(Arc::clone(&bridge), true).with_scripts(true)
    ));
    // Reading only.
    assert!(!offered(
        &tools(Arc::clone(&bridge), false)
            .with_scripts(true)
            .with_script_runner(true)
    ));
    let on = tools(Arc::clone(&bridge), true)
        .with_scripts(true)
        .with_script_runner(true);
    assert!(offered(&on));
    let (old, _) = attached(hello(false), policy()).await;
    assert!(
        !offered(&tools(old, true).with_scripts(true).with_script_runner(true)),
        "an extension that doesn't relay scripts"
    );
    // Before a browser attaches, the call itself checks.
    let (none, _) = attached(None, policy()).await;
    let waiting = tools(none, true)
        .with_scripts(true)
        .with_script_runner(true);
    assert!(offered(&waiting));
    assert_eq!(
        waiting
            .call("browser_script", args(), &Caller::Person, None)
            .await
            .err()
            .unwrap()
            .code,
        ErrorCode::BrowserUnavailable
    );
}

#[tokio::test]
async fn the_tool_is_destructive_and_never_carries_the_automatic_mark() {
    let (bridge, _) = attached(
        hello(true),
        Policy {
            auto_approve: true,
            ..policy()
        },
    )
    .await;
    let on = tools(bridge, true)
        .with_scripts(true)
        .with_script_runner(true);
    let listed = crate::tools::browser_tools(&on);
    let tool = listed.iter().find(|t| t.name == "browser_script").unwrap();
    let annotations = tool.annotations.as_ref().unwrap();
    assert_eq!(annotations.destructive_hint, Some(true));
    assert_eq!(annotations.read_only_hint, Some(false));
    assert!(
        tool.meta
            .as_ref()
            .is_none_or(|meta| !meta.contains_key(crate::tools::BROWSER_AUTO_APPROVE_META))
    );
    assert_eq!(tool.title.as_deref(), Some("Run a browser script"));
    let schema = serde_json::to_value(&*tool.input_schema).unwrap();
    assert_eq!(
        schema["required"],
        json!(["tab", "purpose", "steps", "script"])
    );
    let description = tool.description.as_deref().unwrap();
    assert!(description.starts_with("Run a short Playwright script"));
    assert!(
        !description.contains("<!--"),
        "the guide's notice is left out"
    );
    assert!(description.contains("screenshot({ page?"));
    assert!(!description.contains('\u{2014}'), "no em dashes");
    // Other actions keep the computer's choice.
    let click = listed.iter().find(|t| t.name == "browser_click").unwrap();
    assert!(
        click
            .meta
            .as_ref()
            .is_some_and(|meta| meta.contains_key(crate::tools::BROWSER_AUTO_APPROVE_META))
    );
}

#[tokio::test]
async fn bots_are_refused_whatever_they_were_lent() {
    let (bridge, calls) = attached(hello(true), policy()).await;
    bridge.configure(policy(), vec![origin(EXTENSION_ID)], vec!["42".into()]);
    let on = tools(bridge, true)
        .with_scripts(true)
        .with_script_runner(true);
    for caller in [
        Caller::Bot {
            id: "42".into(),
            unattended: false,
        },
        Caller::BrowserAutomatic {
            bot: Some("42".into()),
        },
    ] {
        for dry_run in [false, true] {
            let mut call = args();
            call["dry_run"] = json!(dry_run);
            let error = on
                .call("browser_script", call, &caller, None)
                .await
                .err()
                .unwrap();
            assert!(
                matches!(
                    error.code,
                    ErrorCode::Unsupported | ErrorCode::NeedsApproval
                ),
                "{:?}",
                error.code
            );
        }
    }
    assert!(
        calls.lock().unwrap().is_empty(),
        "the browser heard nothing"
    );
}

#[tokio::test]
async fn a_script_never_runs_automatically() {
    let (bridge, calls) = attached(
        hello(true),
        Policy {
            auto_approve: true,
            ..policy()
        },
    )
    .await;
    let on = tools(bridge, true)
        .with_scripts(true)
        .with_script_runner(true);
    assert!(
        on.auto_approves(),
        "the computer runs actions without asking"
    );
    for caller in [
        Caller::BrowserAutomatic { bot: None },
        Caller::LocalBrowser { approved: false },
    ] {
        let error = on
            .call("browser_script", args(), &caller, None)
            .await
            .err()
            .unwrap();
        assert_eq!(error.code, ErrorCode::NeedsApproval);
    }
    assert!(
        calls.lock().unwrap().is_empty(),
        "the browser heard nothing"
    );
    // Its dry run may be automatic: it only looks.
    let mut dry = args();
    dry["dry_run"] = json!(true);
    let answer = on
        .call(
            "browser_script",
            dry,
            &Caller::BrowserAutomatic { bot: None },
            None,
        )
        .await
        .unwrap();
    assert_eq!(answer.value["dry_run"], true);
}

#[tokio::test]
async fn off_on_this_computer_refuses_before_anything_reaches_the_browser() {
    let (bridge, calls) = attached(hello(true), policy()).await;
    for off in [
        tools(Arc::clone(&bridge), true).with_script_runner(true),
        tools(Arc::clone(&bridge), true).with_scripts(true),
    ] {
        let error = off
            .call("browser_script", args(), &Caller::Person, None)
            .await
            .err()
            .unwrap();
        assert_eq!(error.code, ErrorCode::NotWritable);
    }
    let read_only = tools(Arc::clone(&bridge), false)
        .with_scripts(true)
        .with_script_runner(true);
    bridge.configure(
        Policy {
            changes: false,
            ..policy()
        },
        vec![origin(EXTENSION_ID)],
        vec![],
    );
    assert_eq!(
        read_only
            .call("browser_script", args(), &Caller::Person, None)
            .await
            .err()
            .unwrap()
            .code,
        ErrorCode::NotWritable
    );
    assert!(calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn arguments_are_checked_as_the_schema_says() {
    let (bridge, calls) = attached(hello(true), policy()).await;
    let on = tools(bridge, true)
        .with_scripts(true)
        .with_script_runner(true);
    let with = |key: &str, value: Value| {
        let mut call = args();
        call[key] = value;
        call
    };
    let without = |key: &str| {
        let mut call = args();
        call.as_object_mut().unwrap().remove(key);
        call
    };
    for bad in [
        without("tab"),
        without("purpose"),
        without("steps"),
        without("script"),
        with("tab", json!(0)),
        with("tab", json!("3")),
        with("purpose", json!("")),
        with("purpose", json!("x".repeat(301))),
        with("steps", json!([])),
        with("steps", json!(vec!["a step"; 21])),
        with("steps", json!(["x".repeat(201)])),
        with("steps", json!([3])),
        with("script", json!("x".repeat(20_001))),
        with("timeout_s", json!(4)),
        with("timeout_s", json!(121)),
        with("timeout_s", json!(30.5)),
        with("dry_run", json!("yes")),
        with("unknown", json!(1)),
    ] {
        let error = on
            .call("browser_script", bad.clone(), &Caller::Person, None)
            .await
            .err()
            .unwrap();
        assert_eq!(error.code, ErrorCode::InvalidArgument, "{bad}");
    }
    assert!(calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_dry_run_looks_at_the_tab_and_runs_nothing() {
    let (bridge, calls) = attached(hello(true), policy()).await;
    let on = tools(bridge, true)
        .with_scripts(true)
        .with_script_runner(true);
    let mut dry = args();
    dry["dry_run"] = json!(true);
    let answer = on
        .call("browser_script", dry, &Caller::Person, None)
        .await
        .unwrap();
    assert_eq!(
        answer.value,
        json!({"dry_run": true, "tab": 3, "url": "https://example.com/form", "title": "Form", "site": "example.com"})
    );
    assert_eq!(answer.images.len(), 1);
    assert_eq!(answer.images[0].data, PICTURE);
    assert_eq!(*calls.lock().unwrap(), ["look"]);
}

#[tokio::test]
async fn a_real_run_needs_the_engine_that_runs_scripts() {
    let (bridge, calls) = attached(hello(true), policy()).await;
    // The switch is on and the extension relays scripts, but this test
    // process has no installed engine to run them.
    let on = tools(bridge, true)
        .with_scripts(true)
        .with_script_runner(true);
    let error = on
        .call("browser_script", args(), &Caller::Person, None)
        .await
        .err()
        .unwrap();
    assert_eq!(error.code, ErrorCode::BrowserUnavailable);
    assert!(calls.lock().unwrap().is_empty());
}

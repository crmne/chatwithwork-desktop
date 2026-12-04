use super::*;
use crate::browsing::bridge::{EXTENSION_ID, Policy, origin};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio_util::sync::CancellationToken;

#[test]
fn state_is_kept_per_chat_within_its_cap() {
    let states = States::default();
    let now = Instant::now();
    assert_eq!(states.get_at("chat-1", now), json!({}));
    assert!(states.keep_at("chat-1", r#"{"page":2}"#.into(), now));
    assert_eq!(states.get_at("chat-1", now), json!({"page": 2}));
    assert_eq!(states.get_at("chat-2", now), json!({}), "another chat's");
    // A newer state replaces the old one whole.
    assert!(states.keep_at("chat-1", r#"{"rows":[1]}"#.into(), now));
    assert_eq!(states.get_at("chat-1", now), json!({"rows": [1]}));
    // Too big, or not an object, or no chat: nothing kept.
    let big = format!(r#"{{"x":"{}"}}"#, "a".repeat(MAX_STATE));
    assert!(!states.keep_at("chat-1", big, now));
    assert!(!states.keep_at("chat-1", "[1]".into(), now));
    assert!(!states.keep_at("chat-1", "not json".into(), now));
    assert!(!states.keep_at("", r#"{"a":1}"#.into(), now));
    assert_eq!(states.get_at("chat-1", now), json!({"rows": [1]}));
    let exactly = format!(r#"{{"x":"{}"}}"#, "a".repeat(MAX_STATE - 8));
    assert_eq!(exactly.len(), MAX_STATE);
    assert!(states.keep_at("chat-1", exactly, now));
}

#[test]
fn state_is_forgotten_after_thirty_idle_minutes() {
    let states = States::default();
    let start = Instant::now();
    states.keep_at("chat", r#"{"a":1}"#.into(), start);
    // Each script that reads it keeps it alive.
    let later = start + Duration::from_secs(29 * 60);
    assert_eq!(states.get_at("chat", later), json!({"a": 1}));
    assert_eq!(
        states.get_at("chat", later + Duration::from_secs(29 * 60)),
        json!({"a": 1})
    );
    assert_eq!(
        states.get_at("chat", later + Duration::from_secs(60 * 60)),
        json!({})
    );
    assert!(states.0.lock().unwrap().is_empty());
}

#[test]
fn only_so_many_chats_keep_state() {
    let states = States::default();
    let start = Instant::now();
    for i in 0..MAX_STATES + 3 {
        states.keep_at(
            &format!("chat-{i}"),
            r#"{"a":1}"#.into(),
            start + Duration::from_secs(i as u64),
        );
    }
    let all = states.0.lock().unwrap();
    assert_eq!(all.len(), MAX_STATES);
    assert!(!all.contains_key("chat-0"), "the least recently used went");
    assert!(all.contains_key(&format!("chat-{}", MAX_STATES + 2)));
}

#[test]
fn the_runners_result_is_checked_field_by_field() {
    let ran = parse_result(&json!({
        "ended": "returned", "value": {"n": 1}, "console": ["hi"],
        "images": [{"mime_type": "image/jpeg", "data": "/9j/AA=="}],
        "state": "{\"n\":1}",
    }))
    .unwrap();
    assert_eq!(ran.value, Some(json!({"n": 1})));
    assert_eq!(ran.images.len(), 1);
    assert_eq!(ran.state.as_deref(), Some("{\"n\":1}"));
    // A script that threw keeps no value or state.
    let threw =
        parse_result(&json!({"ended": "threw", "error": "boom", "images": [], "state": "{}"}))
            .unwrap();
    assert_eq!(threw.value, None);
    assert_eq!(threw.state, None);
    for bad in [
        json!({"ended": "finished", "images": []}),
        json!({"ended": "returned", "images": [], "extra": 1}),
        json!({"ended": "returned", "images": [{"mime_type": "text/html", "data": "PGI+"}]}),
        json!({"ended": "returned", "images": [{"mime_type": "image/png", "data": "not base64!"}]}),
        json!({"ended": "returned", "console": [1]}),
        json!({"ended": "returned", "images": vec![json!({"mime_type":"image/png","data":"AA=="}); 7]}),
        json!({"ended": "returned", "state": {"a": 1}}),
    ] {
        assert!(parse_result(&bad).is_err(), "{bad}");
    }
    // A state that isn't an object is dropped, not the run.
    assert_eq!(
        parse_result(&json!({"ended": "returned", "state": "[1]"}))
            .unwrap()
            .state,
        None
    );
}

#[test]
fn the_value_and_console_are_bounded_together() {
    // Two hundred lines of 2,000 characters fit the runner's frame, but
    // never come back whole: the console gets what the value leaves.
    let lines: Vec<String> = (0..200).map(|_| "x".repeat(2_000)).collect();
    let ran = parse_result(&json!({
        "ended": "returned", "value": "y".repeat(9_000), "console": lines, "images": [],
    }))
    .unwrap();
    let console: usize = ran.console.iter().map(|l| l.chars().count()).sum();
    assert_eq!(console, MIN_CONSOLE.max(MAX_RESULT - 9_002));
    assert!(read_chars(&json!({"value": ran.value, "console": ran.console})) <= MAX_RESULT);
    // A value past the runner's own bound means the runner isn't ours.
    assert!(
        parse_result(&json!({"ended": "returned", "value": "y".repeat(20_000), "images": []}))
            .is_err()
    );
}

#[test]
fn a_scripts_value_console_and_error_are_charged_as_reads() {
    assert_eq!(
        read_chars(
            &json!({"value": {"a": "bc"}, "console": ["hi", "there"], "error": "boom", "ended": "returned"})
        ),
        r#"{"a":"bc"}"#.len() + 2 + 5 + 4
    );
    assert_eq!(read_chars(&json!({"ended": "returned"})), 0);
}

#[test]
fn the_extensions_verdict_wins() {
    let policy = Policy {
        sites: vec!["shop.example".into()],
        ..Default::default()
    };
    let mut ran = parse_result(&json!({"ended": "returned", "value": 1, "state": "{}"})).unwrap();
    apply_finish(
        &mut ran,
        &json!({"ended": {"code": "needs_approval", "message": "This pays", "purchase": {"amount": "€12"}},
                "tabs": [{"tab": 1, "url": "https://shop.example/", "title": "Shop"},
                         {"tab": 2, "url": "https://mail.example/", "title": "Re: salary"}]}),
        &policy,
    );
    assert_eq!(ran.ended, "needs_approval");
    assert_eq!(ran.purchase, Some(json!({"amount": "€12"})));
    assert_eq!(ran.value, None);
    assert_eq!(ran.state, None);
    assert_eq!(
        ran.tabs,
        vec![json!({"tab": 1, "url": "https://shop.example/", "title": "Shop"})]
    );
    for code in ["site_not_allowed", "sensitive_field", "browser_stopped"] {
        let mut ran = parse_result(&json!({"ended": "returned"})).unwrap();
        apply_finish(
            &mut ran,
            &json!({"ended": {"code": code, "message": "why\n"}}),
            &policy,
        );
        assert_eq!(ran.ended, "stopped");
        assert_eq!(ran.reason.as_deref(), Some("why"));
    }
}

/// A bridge serving a fake extension that relays scripts: `answer` gives
/// the messages it writes back for each request (answers and events), and
/// every request it got goes to the returned receiver.
async fn attached(
    answer: impl Fn(&Value) -> Vec<Value> + Send + 'static,
) -> (
    Arc<Bridge>,
    mpsc::UnboundedReceiver<Value>,
    CancellationToken,
) {
    let bridge = Arc::new(Bridge::new(
        Policy {
            sites: vec!["example.com".into()],
            changes: true,
            ..Default::default()
        },
        vec![origin(EXTENSION_ID)],
        || {},
    ));
    let stop = CancellationToken::new();
    let (daemon, extension) = tokio::io::duplex(1 << 20);
    let server = Arc::clone(&bridge);
    let shutdown = stop.clone();
    tokio::spawn(async move {
        let (read, mut write) = tokio::io::split(daemon);
        let _ = server
            .serve(
                origin(EXTENSION_ID),
                &mut write,
                &mut BufReader::new(read),
                shutdown,
            )
            .await;
    });
    let (read, mut write) = tokio::io::split(extension);
    let mut lines = BufReader::new(read).lines();
    lines.next_line().await.unwrap().unwrap();
    lines.next_line().await.unwrap().unwrap();
    let line = |value: &Value| format!("{value}\n").into_bytes();
    write
        .write_all(&line(
            &json!({"event":"hello","engine_protocol":1,"site_policy_version":2,"scripts":1}),
        ))
        .await
        .unwrap();
    let (requests, receive) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Ok(Some(text)) = lines.next_line().await {
            let request: Value = serde_json::from_str(&text).unwrap();
            if request.get("id").is_none() {
                continue;
            }
            let _ = requests.send(request.clone());
            for message in answer(&request) {
                if write.write_all(&line(&message)).await.is_err() {
                    return;
                }
            }
        }
    });
    tokio::time::timeout(Duration::from_secs(2), async {
        while bridge.engine_session().is_none() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(bridge.extension().unwrap().scripts);
    (bridge, receive, stop)
}

const LEASE: &str = "script-lease-1234567890";

fn extension(request: &Value) -> Vec<Value> {
    let id = &request["id"];
    let params = &request["params"];
    match request["method"].as_str().unwrap() {
        "script_begin" => vec![json!({"id": id, "result": {
            "lease": LEASE, "tab": params["tab"], "target_id": "T1",
            "url": "https://example.com/", "title": "Example", "timeout_ms": params["timeout_ms"],
        }})],
        "script_command" => {
            let method = params["command"]["method"].as_str().unwrap();
            let mut out = Vec::new();
            if method == "Page.navigate" {
                // An event of the run, and one of another lease that never
                // reaches this runner.
                out.push(json!({"event": "engine", "lease": LEASE, "message": {"method": "Page.loadEventFired", "params": {}}}));
                out.push(json!({"event": "engine", "lease": "another-lease-1234567", "message": {"method": "Secret.event"}}));
            }
            if method == "Browser.close" {
                out.push(json!({"id": id, "result": {"error": {"code": "unsupported", "message": "Browser.close isn't available to scripts"}}}));
            } else {
                out.push(json!({"id": id, "result": {"result": {"method": method}}}));
            }
            out
        }
        "script_finish" => vec![json!({"id": id, "result": {
            "tabs": [{"tab": 7, "url": "https://example.com/done", "title": "Done"}],
        }})],
        "script_cancel" => vec![json!({"id": id, "result": {}})],
        other => panic!("unexpected {other}"),
    }
}

/// A runner on the other end of two pipes, run by `behave`.
fn runner<F, Fut>(
    behave: F,
) -> (
    tokio::io::DuplexStream,
    BufReader<tokio::io::DuplexStream>,
    tokio::task::JoinHandle<Vec<Value>>,
)
where
    F: FnOnce(tokio::io::Lines<BufReader<tokio::io::DuplexStream>>, tokio::io::DuplexStream) -> Fut
        + Send
        + 'static,
    Fut: std::future::Future<Output = Vec<Value>> + Send + 'static,
{
    let (input, runner_in) = tokio::io::duplex(1 << 20);
    let (runner_out, output) = tokio::io::duplex(1 << 20);
    let task = tokio::spawn(behave(BufReader::new(runner_in).lines(), runner_out));
    (input, BufReader::new(output), task)
}

async fn frame(out: &mut tokio::io::DuplexStream, value: Value) {
    out.write_all(format!("{value}\n").as_bytes())
        .await
        .unwrap();
}

fn script(source: &str) -> Script<'_> {
    Script {
        tab: 3,
        source,
        timeout: Duration::from_secs(30),
        state: json!({"page": 1}),
    }
}

#[tokio::test]
async fn relays_commands_in_order_and_events_of_its_own_run() {
    let (bridge, mut requests, _stop) = attached(extension).await;
    let mut session = bridge.engine_session().unwrap();
    let (input, mut output, task) =
        runner(|mut lines, mut out| async move {
            let mut seen = Vec::new();
            let call: Value =
                serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            seen.push(call);
            // Sent together, as Playwright sends a click's press and release.
            for (id, method) in [
                (1, "Page.navigate"),
                (2, "Input.dispatchMouseEvent"),
                (3, "Browser.close"),
            ] {
                frame(
                    &mut out,
                    json!({"type": "command", "id": id, "command": {"id": id, "method": method}}),
                )
                .await;
            }
            let mut replies = 0;
            while replies < 3 {
                let message: Value =
                    serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
                if message["type"] == "reply" {
                    replies += 1;
                }
                seen.push(message);
            }
            frame(&mut out, json!({"type": "result", "result": {
            "ended": "returned", "value": {"rows": 2}, "console": ["two rows"],
            "images": [{"mime_type": "image/jpeg", "data": "/9j/"}], "state": "{\"page\":2}",
        }})).await;
            seen
        });
    let ran = drive(
        &bridge,
        &mut session,
        script("return 1"),
        input,
        &mut output,
    )
    .await
    .unwrap();
    assert_eq!(ran.ended, "returned");
    assert_eq!(ran.value, Some(json!({"rows": 2})));
    assert_eq!(ran.console, ["two rows"]);
    assert_eq!(ran.images.len(), 1);
    assert_eq!(ran.state.as_deref(), Some("{\"page\":2}"));
    assert_eq!(ran.commands, 3);
    assert_eq!(ran.url, "https://example.com/");
    assert_eq!(
        ran.tabs,
        vec![json!({"tab": 7, "url": "https://example.com/done", "title": "Done"})]
    );

    let seen = task.await.unwrap();
    assert_eq!(
        seen[0],
        json!({"type": "call", "operation": {"script": "return 1", "timeout_ms": 30_000, "state": {"page": 1}}})
    );
    let replies: Vec<&Value> = seen.iter().filter(|m| m["type"] == "reply").collect();
    assert!(
        replies
            .iter()
            .any(|r| r["id"] == 3 && r["error"]["code"] == "unsupported")
    );
    assert!(
        replies
            .iter()
            .any(|r| r["id"] == 1 && r["result"]["method"] == "Page.navigate")
    );
    let events: Vec<&Value> = seen.iter().filter(|m| m["type"] == "event").collect();
    assert_eq!(
        events,
        [&json!({"type": "event", "message": {"method": "Page.loadEventFired", "params": {}}})]
    );

    let mut methods = Vec::new();
    while let Ok(request) = requests.try_recv() {
        methods.push(match request["method"].as_str().unwrap() {
            "script_command" => request["params"]["command"]["method"]
                .as_str()
                .unwrap()
                .to_string(),
            other => other.to_string(),
        });
    }
    assert_eq!(
        methods,
        [
            "script_begin",
            "Page.navigate",
            "Input.dispatchMouseEvent",
            "Browser.close",
            "script_finish"
        ],
        "in the order the runner sent them, and never a cancel"
    );
}

#[tokio::test]
async fn a_runner_that_fails_cancels_the_run() {
    for failure in [
        json!({"type": "error", "error": {"code": "too_large"}}),
        json!({"type": "result", "result": {"ended": "done"}}),
        json!({"type": "command", "id": 0, "command": {"method": "Page.enable"}}),
        json!({"type": "mystery"}),
    ] {
        let (bridge, mut requests, _stop) = attached(extension).await;
        let mut session = bridge.engine_session().unwrap();
        let sent = failure.clone();
        let (input, mut output, _task) = runner(|mut lines, mut out| async move {
            lines.next_line().await.unwrap();
            frame(&mut out, sent).await;
            // Stay up: the daemon ends it.
            while let Ok(Some(_)) = lines.next_line().await {}
            Vec::new()
        });
        let error = drive(&bridge, &mut session, script("x"), input, &mut output)
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::PageError, "{failure}");
        let mut methods = Vec::new();
        while let Ok(request) = requests.try_recv() {
            methods.push(request["method"].as_str().unwrap().to_string());
        }
        assert_eq!(methods, ["script_begin", "script_cancel"], "{failure}");
    }
}

#[tokio::test]
async fn stop_ends_the_run_at_once() {
    let (bridge, mut requests, _stop) = attached(extension).await;
    let mut session = bridge.engine_session().unwrap();
    let (input, mut output, task) = runner(|mut lines, out| async move {
        // Its stdout stays open: the daemon ends it.
        let _out = out;
        let mut seen = Vec::new();
        while let Ok(Some(line)) = lines.next_line().await {
            seen.push(serde_json::from_str::<Value>(&line).unwrap());
        }
        seen
    });
    let stopper = Arc::clone(&bridge);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        let mut policy = stopper.policy();
        policy.stopped = true;
        stopper.configure(policy, vec![origin(EXTENSION_ID)], vec![]);
    });
    let error = drive(
        &bridge,
        &mut session,
        script("for(;;) await 0"),
        input,
        &mut output,
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, ErrorCode::BrowserStopped);
    let seen = task.await.unwrap();
    assert_eq!(seen.last().unwrap(), &json!({"type": "cancel"}));
    let mut methods = Vec::new();
    while let Ok(request) = requests.try_recv() {
        methods.push(request["method"].as_str().unwrap().to_string());
    }
    assert_eq!(methods, ["script_begin", "script_cancel"]);
}

#[tokio::test]
async fn the_daemons_clock_ends_a_runner_that_never_answers() {
    let (bridge, mut requests, _stop) = attached(extension).await;
    let mut session = bridge.engine_session().unwrap();
    let (input, mut output, _task) = runner(|mut lines, out| async move {
        // Its stdout stays open: the daemon ends it.
        let _out = out;
        while let Ok(Some(_)) = lines.next_line().await {}
        Vec::new()
    });
    let mut short = script("await new Promise(() => {})");
    short.timeout = Duration::from_millis(500);
    let started = tokio::time::Instant::now();
    let error = drive(&bridge, &mut session, short, input, &mut output)
        .await
        .unwrap_err();
    assert!(error.message.contains("ran past its time"));
    assert!(
        started.elapsed() >= Duration::from_millis(5_500),
        "its time and the slack"
    );
    let mut methods = Vec::new();
    while let Ok(request) = requests.try_recv() {
        methods.push(request["method"].as_str().unwrap().to_string());
    }
    assert_eq!(methods, ["script_begin", "script_cancel"]);
}

#[tokio::test]
async fn a_run_on_a_site_that_isnt_allowed_never_starts_the_script() {
    let (bridge, mut requests, _stop) = attached(|request| {
        if request["method"] == "script_begin" {
            let mut answer = extension(request);
            answer[0]["result"]["url"] = json!("https://mail.example/inbox");
            answer
        } else {
            extension(request)
        }
    })
    .await;
    let mut session = bridge.engine_session().unwrap();
    let (input, mut output, task) = runner(|mut lines, out| async move {
        // Its stdout stays open: the daemon ends it.
        let _out = out;
        let mut seen = Vec::new();
        while let Ok(Some(line)) = lines.next_line().await {
            seen.push(line);
        }
        seen.into_iter().map(Value::String).collect()
    });
    let error = drive(&bridge, &mut session, script("x"), input, &mut output)
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::SiteNotAllowed);
    assert!(!error.message.contains("inbox"));
    assert!(task.await.unwrap().is_empty(), "the runner got nothing");
    let mut methods = Vec::new();
    while let Ok(request) = requests.try_recv() {
        methods.push(request["method"].as_str().unwrap().to_string());
    }
    assert_eq!(methods, ["script_begin", "script_cancel"]);
}

#[test]
fn an_answer_is_cut_to_what_the_chat_may_still_read() {
    let mut answer = json!({
        "ended": "returned",
        "value": "x".repeat(1_000),
        "console": ["a".repeat(50), "b".repeat(50)],
        "error": "e".repeat(10),
    });
    bound_to_allowance(&mut answer, 100);
    assert!(read_chars(&answer) <= 100, "{}", read_chars(&answer));
    assert_eq!(answer["ended"], "returned", "how it ended stays");
    assert!(answer["cut"].is_string());
    assert!(answer.get("console").is_none());

    // A value that fits keeps its shape; the console takes what's left.
    let mut answer = json!({ "ended": "returned", "value": {"n": 1}, "console": ["a".repeat(50), "b".repeat(50)] });
    bound_to_allowance(&mut answer, 60);
    assert_eq!(answer["value"], json!({"n": 1}));
    assert!(read_chars(&answer) <= 60);
    assert_eq!(answer["console"][0], "a".repeat(50));

    // Within the allowance, nothing changes.
    let mut answer = json!({ "ended": "returned", "value": 1 });
    bound_to_allowance(&mut answer, 100);
    assert!(answer.get("cut").is_none());
}

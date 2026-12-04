//! `browser_script` (docs/browser-scripts.md): a short Playwright program the
//! person approved, run by the bundled engine's runner (`script.mjs`) under
//! Node's permission model, its CDP relayed to the extension, whose filter
//! for scripts decides what each command may do.
//!
//! The daemon starts the runner, opens the run in the extension
//! (`script_begin`), relays the runner's commands to it in the order they
//! were sent and its events back, and closes the run (`script_finish`),
//! whose verdict wins over the runner's. Anything else (a failure, the clock,
//! Stop, a pause, new browser settings, the call dropped) cancels the run in
//! the extension (`script_cancel`) and ends the runner.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::future::BoxFuture;
use futures_util::stream::{FuturesUnordered, StreamExt};
use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncWrite, AsyncWriteExt};
use tokio::sync::mpsc;

use super::bridge::{Bridge, EngineSession, stopped};
use super::engine::{Lease, ReadyChild, read_frame, startup_failed};
use super::tools::Image;
use crate::error::{ErrorCode, ToolError};

/// The most a chat's `state` may hold, as JSON.
pub const MAX_STATE: usize = 256 * 1024;
/// A chat's `state` is forgotten after this long without a script.
const STATE_IDLE: Duration = Duration::from_secs(30 * 60);
/// The most chats whose `state` is kept at once; the least recently used
/// goes first.
const MAX_STATES: usize = 64;
const MAX_FRAME: usize = 8 * 1024 * 1024;
const MAX_TOTAL: usize = 256 * 1024 * 1024;
const MAX_COMMANDS: u64 = 50_000;
const MAX_IN_FLIGHT: usize = 1024;
const MAX_IMAGES: usize = 6;
const MAX_CONSOLE: usize = 200;
/// The value and the console together, in characters, as the runner
/// bounds them (`script.mjs`, `MAX_RESULT`): the value up to 10,000 and the
/// console what's left, at least 2,000. A little more is allowed for the
/// marks the runner adds where it cut.
const MAX_RESULT: usize = 12_000;
const MIN_CONSOLE: usize = 2_000;
const MAX_VALUE: usize = 10_100;
/// The daemon's own clock is the script's, plus this.
const SLACK: Duration = Duration::from_secs(5);
/// Loading Node and Playwright, before anything reaches the browser.
const STARTUP: Duration = Duration::from_secs(45);
const BEGIN: Duration = Duration::from_secs(20);
const FINISH: Duration = Duration::from_secs(10);
const CLEANUP: Duration = Duration::from_millis(1_500);

/// What each chat's scripts keep between runs (`state`), in memory only.
#[derive(Default)]
pub struct States(Mutex<HashMap<String, (String, Instant)>>);

impl States {
    /// The chat's `state`, or an empty object.
    pub fn get(&self, chat: &str) -> Value {
        self.get_at(chat, Instant::now())
    }

    fn get_at(&self, chat: &str, now: Instant) -> Value {
        let mut all = self.0.lock().unwrap();
        all.retain(|_, (_, used)| now.saturating_duration_since(*used) < STATE_IDLE);
        match all.get_mut(chat) {
            Some((kept, used)) => {
                *used = now;
                serde_json::from_str(kept).unwrap_or_else(|_| json!({}))
            }
            None => json!({}),
        }
    }

    /// Keep `state` (a runner's JSON object) for the chat, in place of what
    /// it kept. A chat without an id, or a state too big, keeps nothing.
    pub fn keep(&self, chat: &str, state: String) -> bool {
        self.keep_at(chat, state, Instant::now())
    }

    fn keep_at(&self, chat: &str, state: String, now: Instant) -> bool {
        if chat.is_empty()
            || state.len() > MAX_STATE
            || !serde_json::from_str::<Value>(&state).is_ok_and(|value| value.is_object())
        {
            return false;
        }
        let mut all = self.0.lock().unwrap();
        all.retain(|_, (_, used)| now.saturating_duration_since(*used) < STATE_IDLE);
        if !all.contains_key(chat)
            && all.len() >= MAX_STATES
            && let Some(oldest) = all
                .iter()
                .min_by_key(|(_, (_, used))| *used)
                .map(|(key, _)| key.clone())
        {
            all.remove(&oldest);
        }
        all.insert(chat.to_string(), (state, now));
        true
    }
}

/// One script to run.
pub(crate) struct Script<'a> {
    pub tab: u64,
    pub source: &'a str,
    pub timeout: Duration,
    pub state: Value,
}

/// How a script ended, as the extension and the runner said.
#[derive(Debug)]
pub(crate) struct Ran {
    /// The address of the tab the run began on.
    pub url: String,
    /// `returned`, `threw`, `timed_out`, `stopped` or `needs_approval`.
    pub ended: String,
    pub value: Option<Value>,
    pub error: Option<String>,
    pub reason: Option<String>,
    pub console: Vec<String>,
    pub images: Vec<Image>,
    /// The runner's `state`, as JSON, after a script that returned.
    pub state: Option<String>,
    /// What a press the extension stopped would have paid.
    pub purchase: Option<Value>,
    /// The run's tabs at its end, on allowed sites: `tab`, `url`, `title`.
    pub tabs: Vec<Value>,
    pub commands: u64,
}

pub(crate) fn unavailable() -> ToolError {
    ToolError::new(
        ErrorCode::BrowserUnavailable,
        "The browser engine that runs scripts isn't available on this computer. Nothing was run.",
    )
}

fn failed() -> ToolError {
    ToolError::new(
        ErrorCode::PageError,
        "The script didn't finish, and what it did before it stopped stays done. Read the page before deciding what to do next.",
    )
}

fn timed_out() -> ToolError {
    ToolError::new(
        ErrorCode::PageError,
        "The script ran past its time and was stopped. What it did before stays done; read the page before deciding what to do next.",
    )
}

fn revoked(bridge: &Bridge) -> ToolError {
    if bridge.policy().stopped || bridge.extension().is_some_and(|e| e.stopped) {
        return stopped();
    }
    ToolError::new(
        ErrorCode::PageError,
        "The script was stopped because the browser's settings on this computer changed. What it did before stays done; read the page before deciding what to do next.",
    )
}

/// Run `script` with the bundled engine's runner.
pub(crate) async fn run(bridge: &Arc<Bridge>, script: Script<'_>) -> Result<Ran, ToolError> {
    let installation = super::engine::installed()
        .filter(|installation| installation.runs_scripts())
        .ok_or_else(unavailable)?;
    let mut session = bridge.engine_session().ok_or_else(unavailable)?;
    // Node and Playwright load before the extension opens a run.
    let ReadyChild {
        _child,
        input,
        mut output,
    } = tokio::select! {
        biased;
        _ = session.revision.changed() => return Err(startup_failed()),
        started = tokio::time::timeout(STARTUP, installation.start_script()) => {
            started.map_err(|_| startup_failed())??
        }
    };
    // `_child` lives to the end of the run: dropping it kills the runner.
    drive(bridge, &mut session, script, input, &mut output).await
}

/// Open the run in the extension, relay the runner, and close the run.
pub(crate) async fn drive<W, R>(
    bridge: &Arc<Bridge>,
    session: &mut EngineSession,
    script: Script<'_>,
    input: W,
    output: &mut R,
) -> Result<Ran, ToolError>
where
    W: AsyncWrite + Unpin + Send + 'static,
    R: AsyncBufRead + Unpin,
{
    if session.revision.has_changed().unwrap_or(true) {
        return Err(revoked(bridge));
    }
    let timeout_ms = u64::try_from(script.timeout.as_millis()).unwrap_or(u64::MAX);
    let begin = tokio::time::timeout(
        BEGIN,
        bridge.call_in_session(
            session.id,
            "script_begin",
            json!({"tab": script.tab, "timeout_ms": timeout_ms}),
        ),
    )
    .await
    .map_err(|_| failed())??;
    let lease = begin
        .get("lease")
        .and_then(Value::as_str)
        .filter(|s| {
            (16..=128).contains(&s.len())
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        })
        .ok_or_else(failed)?
        .to_string();
    let mut cleanup = Lease {
        bridge: Arc::clone(bridge),
        session: session.id,
        lease: lease.clone(),
        cancel: "script_cancel",
        finished: false,
    };
    let url = begin
        .get("url")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if begin.get("tab").and_then(Value::as_u64) != Some(script.tab)
        || begin.get("timeout_ms").and_then(Value::as_u64) != Some(timeout_ms)
        || !begin.get("title").is_none_or(Value::is_string)
        || !begin.get("target_id").is_some_and(Value::is_string)
    {
        return cancel(failed(), &mut cleanup).await;
    }
    if !bridge.policy().allows(&url) {
        return cancel(
            ToolError::new(
                ErrorCode::SiteNotAllowed,
                format!(
                    "{} isn't on the sites the person allowed for Chat with Work on this computer. Nothing was run.",
                    super::sites::host(&url)
                ),
            ),
            &mut cleanup,
        )
        .await;
    }
    let call = json!({"type": "call", "operation": {
        "script": script.source,
        "timeout_ms": timeout_ms,
        "state": script.state,
    }});
    let deadline = tokio::time::Instant::now() + script.timeout + SLACK;
    let (result, commands) =
        match relay(bridge, session, &lease, call, input, output, deadline).await {
            Ok(relayed) => relayed,
            Err(error) => return cancel(error, &mut cleanup).await,
        };
    let mut ran = match parse_result(&result) {
        Ok(ran) => ran,
        Err(error) => return cancel(error, &mut cleanup).await,
    };
    ran.url = url;
    ran.commands = commands;
    let finish = tokio::time::timeout(
        FINISH,
        bridge.call_in_session(session.id, "script_finish", json!({"lease": lease})),
    )
    .await;
    let finish = match finish {
        Ok(Ok(finish)) => {
            cleanup.finished = true;
            finish
        }
        // Whether a press that pays was stopped is the extension's to say:
        // without its answer the run's outcome isn't known, so it fails.
        _ => return cancel(failed(), &mut cleanup).await,
    };
    apply_finish(&mut ran, &finish, &bridge.policy());
    Ok(ran)
}

/// End the run in the extension, then answer `error`.
async fn cancel(error: ToolError, cleanup: &mut Lease) -> Result<Ran, ToolError> {
    let _ = tokio::time::timeout(
        CLEANUP,
        cleanup.bridge.call_in_session(
            cleanup.session,
            "script_cancel",
            json!({"lease": cleanup.lease}),
        ),
    )
    .await;
    cleanup.finished = true;
    Err(error)
}

/// The extension's verdict on the run wins over the runner's.
fn apply_finish(ran: &mut Ran, finish: &Value, policy: &super::bridge::Policy) {
    if let Some(ended) = finish.get("ended").filter(|ended| ended.is_object()) {
        let code = ended
            .get("code")
            .and_then(Value::as_str)
            .unwrap_or("browser_stopped");
        let message = ended
            .get("message")
            .and_then(Value::as_str)
            .map(|message| plain(message, 500))
            .filter(|message| !message.is_empty());
        match code {
            "needs_approval" => {
                ran.ended = "needs_approval".into();
                ran.purchase = ended.get("purchase").filter(|p| p.is_object()).cloned();
                ran.reason = message.or(ran.reason.take());
            }
            "timeout" => ran.ended = "timed_out".into(),
            _ => {
                ran.ended = "stopped".into();
                ran.reason = message.or(ran.reason.take());
            }
        }
    }
    if ran.ended != "returned" {
        ran.value = None;
        ran.state = None;
    }
    ran.tabs = finish
        .get("tabs")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|tab| {
            let id = tab.get("tab").and_then(Value::as_u64)?;
            let url = tab.get("url").and_then(Value::as_str)?;
            policy.allows(url).then(|| {
                json!({
                    "tab": id,
                    "url": url,
                    "title": plain(tab.get("title").and_then(Value::as_str).unwrap_or_default(), 300),
                })
            })
        })
        .take(50)
        .collect();
}

fn plain(text: &str, max: usize) -> String {
    text.chars().filter(|c| !c.is_control()).take(max).collect()
}

/// The runner's `result`, checked field by field: anything it doesn't know
/// fails the run.
fn parse_result(result: &Value) -> Result<Ran, ToolError> {
    let object = result.as_object().ok_or_else(failed)?;
    let known = [
        "ended", "value", "error", "reason", "console", "images", "state",
    ];
    if object.keys().any(|key| !known.contains(&key.as_str())) {
        return Err(failed());
    }
    let ended = object
        .get("ended")
        .and_then(Value::as_str)
        .filter(|ended| {
            matches!(
                *ended,
                "returned" | "threw" | "timed_out" | "stopped" | "needs_approval"
            )
        })
        .ok_or_else(failed)?
        .to_string();
    let text = |key: &str, max: usize| -> Result<Option<String>, ToolError> {
        match object.get(key) {
            None => Ok(None),
            Some(Value::String(text)) => Ok(Some(text.chars().take(max).collect())),
            Some(_) => Err(failed()),
        }
    };
    let console = match object.get("console") {
        None => Vec::new(),
        Some(Value::Array(lines)) if lines.len() <= MAX_CONSOLE => lines
            .iter()
            .map(|line| {
                line.as_str()
                    .map(|line| line.chars().take(2_000).collect())
                    .ok_or_else(failed)
            })
            .collect::<Result<_, _>>()?,
        Some(_) => return Err(failed()),
    };
    let images = match object.get("images") {
        None => Vec::new(),
        Some(Value::Array(images)) if images.len() <= MAX_IMAGES => images
            .iter()
            .map(|image| {
                let mime_type = image.get("mime_type").and_then(Value::as_str)?;
                let data = image.get("data").and_then(Value::as_str)?;
                (matches!(mime_type, "image/jpeg" | "image/png")
                    && !data.is_empty()
                    && data
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=')))
                .then(|| Image {
                    mime_type: mime_type.to_string(),
                    data: data.to_string(),
                })
            })
            .collect::<Option<_>>()
            .ok_or_else(failed)?,
        Some(_) => return Err(failed()),
    };
    let state = match object.get("state") {
        None => None,
        Some(Value::String(state))
            if state.len() <= MAX_STATE
                && serde_json::from_str::<Value>(state).is_ok_and(|v| v.is_object()) =>
        {
            Some(state.clone())
        }
        // A state too big or not an object is dropped, not the run.
        Some(Value::String(_)) => None,
        Some(_) => return Err(failed()),
    };
    let value = object.get("value").cloned().filter(|_| ended == "returned");
    let value_chars = value
        .as_ref()
        .map_or(0, |value| value.to_string().chars().count());
    if value_chars > MAX_VALUE {
        return Err(failed());
    }
    let console = bound_console(
        console,
        MAX_RESULT.saturating_sub(value_chars).max(MIN_CONSOLE),
    );
    Ok(Ran {
        url: String::new(),
        value,
        state: state.filter(|_| ended == "returned"),
        ended,
        error: text("error", 4_000)?,
        reason: text("reason", 500)?.map(|reason| plain(&reason, 500)),
        console,
        images,
        purchase: None,
        tabs: Vec::new(),
        commands: 0,
    })
}

/// Console lines up to `budget` characters in all: the rest is left out.
fn bound_console(lines: Vec<String>, budget: usize) -> Vec<String> {
    let mut used = 0;
    let mut kept = Vec::new();
    for line in lines {
        let chars = line.chars().count();
        if used + chars > budget {
            kept.push(line.chars().take(budget - used).collect());
            break;
        }
        used += chars;
        kept.push(line);
    }
    kept
}

/// The characters of page content a script's answer carries (its value,
/// console and error), charged to the chat's reading allowance as a read's
/// text is.
pub fn read_chars(answer: &Value) -> usize {
    let text = |key: &str| {
        answer
            .get(key)
            .and_then(Value::as_str)
            .map_or(0, |t| t.chars().count())
    };
    answer
        .get("value")
        .map_or(0, |value| value.to_string().chars().count())
        + answer
            .get("console")
            .and_then(Value::as_array)
            .map_or(0, |lines| {
                lines
                    .iter()
                    .filter_map(Value::as_str)
                    .map(|l| l.chars().count())
                    .sum()
            })
        + text("error")
}

/// Cut a script's answer to `allowance` characters of page content, as
/// `read_chars` counts them: the value first, then the console, then the
/// error. A value that doesn't fit becomes the start of its JSON text, and
/// `cut` says so; the rest of the answer (how it ended, its tabs) stays.
pub fn bound_to_allowance(answer: &mut Value, allowance: usize) {
    if read_chars(answer) <= allowance {
        return;
    }
    let Some(object) = answer.as_object_mut() else {
        return;
    };
    let mut left = allowance;
    if let Some(value) = object.get("value") {
        let text = value.to_string();
        let chars = text.chars().count();
        if chars > left {
            // A string is cut itself, anything else as its JSON text; the
            // cut string's own quotes and escapes count, as read_chars
            // counts them.
            let source = value.as_str().map_or(text, str::to_string);
            let mut keep = left;
            let cut = loop {
                let cut = Value::String(source.chars().take(keep).collect());
                let size = cut.to_string().chars().count();
                if size <= left || keep == 0 {
                    break cut;
                }
                keep = keep.saturating_sub(size - left);
            };
            left = left.saturating_sub(cut.to_string().chars().count());
            object.insert("value".into(), cut);
        } else {
            left -= chars;
        }
    }
    if let Some(Value::Array(lines)) = object.get("console") {
        let lines: Vec<String> = lines
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect();
        let kept = bound_console(lines, left);
        left -= kept.iter().map(|l| l.chars().count()).sum::<usize>();
        let kept: Vec<String> = kept.into_iter().filter(|l| !l.is_empty()).collect();
        if kept.is_empty() {
            object.remove("console");
        } else {
            object.insert("console".into(), json!(kept));
        }
    }
    if let Some(Value::String(error)) = object.get("error") {
        let kept: String = error.chars().take(left).collect();
        object.insert("error".into(), Value::String(kept));
    }
    object.insert(
        "cut".into(),
        json!("What the script gave back was cut to what this chat may still read from pages; the script itself ran as `ended` says, so don't run it again for the rest."),
    );
}

type Pending = BoxFuture<'static, (u64, Result<Value, ToolError>)>;

/// The runner's stdin, written by a task of its own, so that a runner busy
/// writing to us never waits on us writing to it. Ended with the relay.
struct Out {
    frames: Option<mpsc::UnboundedSender<Vec<u8>>>,
    writer: tokio::task::JoinHandle<std::io::Result<()>>,
    written: usize,
}

impl Out {
    fn start<W: AsyncWrite + Unpin + Send + 'static>(input: W) -> Self {
        let (frames, mut queue) = mpsc::unbounded_channel::<Vec<u8>>();
        let writer = tokio::spawn(async move {
            let mut input = input;
            while let Some(frame) = queue.recv().await {
                input.write_all(&frame).await?;
                input.flush().await?;
            }
            Ok(())
        });
        Self {
            frames: Some(frames),
            writer,
            written: 0,
        }
    }

    fn send(&mut self, value: &Value) -> Result<(), ToolError> {
        let mut bytes = serde_json::to_vec(value).map_err(|_| failed())?;
        if bytes.len() > MAX_FRAME {
            return Err(failed());
        }
        bytes.push(b'\n');
        self.written = self.written.saturating_add(bytes.len());
        if self.written > MAX_TOTAL {
            return Err(failed());
        }
        self.frames
            .as_ref()
            .ok_or_else(failed)?
            .send(bytes)
            .map_err(|_| failed())
    }

    /// Write what was sent, for at most `limit`.
    async fn flush(&mut self, limit: Duration) {
        self.frames = None;
        let _ = tokio::time::timeout(limit, &mut self.writer).await;
    }
}

impl Drop for Out {
    fn drop(&mut self) {
        self.writer.abort();
    }
}

/// Relay the runner until its result: its commands to the extension, in
/// the order it sent them (a click's press and release go out together),
/// their answers and the run's events back. Answers the runner's `result` and the number of commands it sent.
async fn relay<W, R>(
    bridge: &Arc<Bridge>,
    session: &mut EngineSession,
    lease: &str,
    call: Value,
    input: W,
    output: &mut R,
    deadline: tokio::time::Instant,
) -> Result<(Value, u64), ToolError>
where
    W: AsyncWrite + Unpin + Send + 'static,
    R: AsyncBufRead + Unpin,
{
    let mut out = Out::start(input);
    out.send(&call)?;
    let mut read = 0_usize;
    let mut last_id = 0_u64;
    let mut commands = 0_u64;
    let mut replies: FuturesUnordered<Pending> = FuturesUnordered::new();
    let mut frame = Vec::new();
    loop {
        tokio::select! {
            biased;
            _ = session.revision.changed() => {
                tracing::debug!(commands, "browser script revoked");
                // The runner hears it before it ends; it's killed anyway.
                if out.send(&json!({"type": "cancel"})).is_ok() {
                    out.flush(CLEANUP).await;
                }
                return Err(revoked(bridge));
            }
            () = tokio::time::sleep_until(deadline) => {
                tracing::debug!(commands, "browser script ran past its clock");
                return Err(timed_out());
            }
            line = read_frame(output, &mut frame, MAX_FRAME) => {
                line.map_err(|_| failed())?;
                read = read.saturating_add(frame.len());
                if read > MAX_TOTAL {
                    return Err(failed());
                }
                let value: Value = serde_json::from_slice(&frame).map_err(|_| failed())?;
                frame.clear();
                match value.get("type").and_then(Value::as_str) {
                    Some("command") => {
                        let id = value.get("id").and_then(Value::as_u64).ok_or_else(failed)?;
                        let command = value
                            .get("command")
                            .filter(|command| command.get("method").is_some_and(Value::is_string))
                            .ok_or_else(failed)?;
                        commands += 1;
                        if id <= last_id || commands > MAX_COMMANDS || replies.len() >= MAX_IN_FLIGHT {
                            return Err(failed());
                        }
                        last_id = id;
                        // Sent now, in this order; answered whenever.
                        let answer = bridge.request_in_session(
                            session.id,
                            "script_command",
                            json!({"lease": lease, "command": command}),
                        )?;
                        replies.push(Box::pin(async move { (id, answer.await) }));
                    }
                    Some("result") => {
                        let result = value.get("result").cloned().ok_or_else(failed)?;
                        return Ok((result, commands));
                    }
                    Some("error") => {
                        tracing::debug!(commands, "browser script runner reported an error");
                        return Err(failed());
                    }
                    _ => return Err(failed()),
                }
            }
            event = session.events.recv() => {
                // A relay that missed an event can't keep Playwright's view
                // of the page true.
                let event = event.map_err(|_| failed())?;
                if event.session == session.id && event.lease == lease {
                    out.send(&json!({"type": "event", "message": event.message}))?;
                }
            }
            Some((id, reply)) = replies.next(), if !replies.is_empty() => {
                let mut response = json!({"type": "reply", "id": id});
                match reply {
                    Ok(Value::Object(envelope))
                        if envelope.len() == 1
                            && (envelope.contains_key("result") || envelope.contains_key("error")) =>
                    {
                        for (key, value) in envelope {
                            response[key] = value;
                        }
                    }
                    Ok(_) => return Err(failed()),
                    Err(error) => {
                        response["error"] = json!({"code": error.code.as_str(), "message": error.message});
                    }
                }
                // The events the extension sent before this answer reach
                // the runner before it, as they came.
                loop {
                    match session.events.try_recv() {
                        Ok(event) => {
                            if event.session == session.id && event.lease == lease {
                                out.send(&json!({"type": "event", "message": event.message}))?;
                            }
                        }
                        Err(tokio::sync::broadcast::error::TryRecvError::Empty) => break,
                        Err(_) => return Err(failed()),
                    }
                }
                out.send(&response)?;
            }
        }
    }
}

#[cfg(test)]
mod tests;

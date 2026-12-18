//! End to end: a fake Chat with Work server (token endpoint, device
//! authorization, the chat API, and an Action Cable style WebSocket at
//! /desktop) drives a real daemon over the wire, the way the Rails side
//! does.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[cfg(unix)]
#[path = "../src/test_process.rs"]
mod test_process;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::http::{HeaderValue, StatusCode};
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_util::sync::CancellationToken;

use cww::auth::key::{DeviceKey, verify_proof};
use cww::auth::secrets::{DEVICE_KEY, REFRESH_TOKEN, SecretStore};
use cww::config::{Config, Limits, Root, ServerConfig};
use cww::control::{self, ControlRequest};
use cww::paths::Paths;

const IDENTIFIER: &str = r#"{"channel":"Desktop::Channel"}"#;
const ACCESS_TOKEN: &str = "access-1";

/// What the fake server knows and has seen.
#[derive(Default)]
struct ServerState {
    pairing_scope: String,
    notifications: bool,
    /// Device public key (JWK `x`) accepted for proofs.
    public_key: Option<String>,
    refresh_tokens: Vec<String>,
    revoked: bool,
    nonce: String,
    /// Device-code polls answered so far.
    polls: usize,
    /// Requests seen, as "METHOD path" strings.
    log: Vec<String>,
    /// The owner lets this computer use their chats.
    chat_access: bool,
    offline_copies: bool,
    /// Drop every incoming connection to model going offline.
    down: bool,
    /// The next chat call says the token predates chat access.
    stale_scope: bool,
    /// Questions posted to the chat API.
    questions: Vec<String>,
    /// The `model_id` and `attachments` each question asked with.
    asked_with: Vec<Value>,
    /// The server predates choosing a model and the newer chat actions.
    old_api: bool,
    /// Approvals, denials and chat actions, as "what chat id detail".
    decisions: Vec<String>,
    /// Files uploaded: (filename, content type, bytes).
    uploads: Vec<(String, String, String)>,
    /// Images asked for that came with a token or a proof.
    assets_with_credentials: usize,
    workspace_requests: Vec<Value>,
    /// The owner lets this computer manage bots.
    bots_access: bool,
    /// Requests made to the bots' endpoints: (method, path, body).
    bot_requests: Vec<(String, String, Value)>,
}

struct FakeServer {
    origin: String,
    state: Arc<Mutex<ServerState>>,
    sockets: mpsc::Receiver<WebSocketStream<TcpStream>>,
}

impl FakeServer {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let state = Arc::new(Mutex::new(ServerState {
            nonce: "nonce-1".into(),
            refresh_tokens: vec!["refresh-1".into()],
            ..ServerState::default()
        }));
        let (tx, sockets) = mpsc::channel(4);
        let (st, org) = (Arc::clone(&state), origin.clone());
        tokio::spawn(async move {
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                let (st, org, tx) = (Arc::clone(&st), org.clone(), tx.clone());
                tokio::spawn(async move { handle(stream, st, org, tx).await });
            }
        });
        Self {
            origin,
            state,
            sockets,
        }
    }
}

async fn handle(
    stream: TcpStream,
    state: Arc<Mutex<ServerState>>,
    origin: String,
    sockets: mpsc::Sender<WebSocketStream<TcpStream>>,
) {
    // Peek at the request line to route without consuming the upgrade.
    let mut buf = [0u8; 2048];
    let n = loop {
        let n = stream.peek(&mut buf).await.unwrap();
        if n == 0 || buf[..n].windows(4).any(|w| w == b"\r\n\r\n") {
            break n;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    };
    let head = String::from_utf8_lossy(&buf[..n]).to_string();
    let request_line = head.lines().next().unwrap_or_default().to_string();
    if state.lock().unwrap().down {
        return;
    }
    state.lock().unwrap().log.push(request_line.clone());
    if request_line.starts_with("GET /desktop ") {
        websocket(stream, state, origin, sockets).await;
    } else {
        http(stream, state, origin).await;
    }
}

/// The WebSocket upgrade: check the DPoP-bound token, pick Action Cable.
// tungstenite's callback signature fixes the error type.
#[allow(clippy::result_large_err)]
async fn websocket(
    stream: TcpStream,
    state: Arc<Mutex<ServerState>>,
    origin: String,
    sockets: mpsc::Sender<WebSocketStream<TcpStream>>,
) {
    let check = |req: &Request, mut resp: Response| -> Result<Response, ErrorResponse> {
        let st = state.lock().unwrap();
        let reject = |why: &str| {
            let mut r = ErrorResponse::new(Some(why.to_string()));
            *r.status_mut() = StatusCode::UNAUTHORIZED;
            r.headers_mut()
                .insert("DPoP-Nonce", HeaderValue::from_str(&st.nonce).unwrap());
            r
        };
        let header = |name: &str| req.headers().get(name).and_then(|v| v.to_str().ok());
        if header("Authorization") != Some(&format!("DPoP {ACCESS_TOKEN}")) || st.revoked {
            return Err(reject("bad token"));
        }
        let Some(key) = &st.public_key else {
            return Err(reject("no key"));
        };
        let claims = verify_proof(header("DPoP").unwrap_or_default(), key)
            .map_err(|_| reject("bad proof"))?;
        let ath = URL_SAFE_NO_PAD.encode(ring::digest::digest(
            &ring::digest::SHA256,
            ACCESS_TOKEN.as_bytes(),
        ));
        if claims["htm"] != "GET"
            || claims["htu"] != format!("{origin}/desktop")
            || claims["ath"] != ath
            || claims["nonce"] != st.nonce.as_str()
        {
            return Err(reject("proof claims"));
        }
        assert_eq!(header("Origin"), Some(origin.as_str()));
        let offered = header("Sec-WebSocket-Protocol").unwrap_or_default();
        assert!(offered.contains("actioncable-v1-json"), "{offered}");
        if st.pairing_scope == "desktop:chat" {
            assert!(!offered.split(',').any(|p| p.trim() == "mcp"));
        }
        resp.headers_mut().insert(
            "Sec-WebSocket-Protocol",
            HeaderValue::from_static("actioncable-v1-json"),
        );
        Ok(resp)
    };
    let Ok(mut ws) = tokio_tungstenite::accept_hdr_async(stream, check).await else {
        return;
    };
    ws.send(Message::text(json!({ "type": "welcome" }).to_string()))
        .await
        .unwrap();
    // Only the folder pairing subscribes to filesystem RPC. Chat-only
    // grants start at notifications, even with every UI closed.
    let files = state.lock().unwrap().pairing_scope != "desktop:chat";
    if files {
        let subscribe = next_text(&mut ws).await.expect("subscribe command");
        let subscribe: Value = serde_json::from_str(&subscribe).unwrap();
        assert_eq!(subscribe["command"], "subscribe");
        assert_eq!(subscribe["identifier"], IDENTIFIER);
        ws.send(Message::text(
            json!({ "identifier": IDENTIFIER, "type": "confirm_subscription" }).to_string(),
        ))
        .await
        .unwrap();
    }
    // The daemon follows notifications even with every UI closed. Older
    // servers refuse just this channel without affecting MCP or chat.
    let subscription: Value =
        serde_json::from_str(&next_text(&mut ws).await.expect("notification subscription"))
            .unwrap();
    let identifier = cww::tunnel::framing::NOTIFICATIONS_IDENTIFIER;
    assert_eq!(subscription["command"], "subscribe");
    assert_eq!(subscription["identifier"], identifier);
    let supported = state.lock().unwrap().notifications;
    ws.send(Message::text(json!({"identifier":identifier, "type": if supported { "confirm_subscription" } else { "reject_subscription" }}).to_string())).await.unwrap();
    if supported {
        ws.send(Message::text(json!({"identifier":identifier, "message":{"type":"ready", "account":"1000001", "device_id":42, "heartbeat_after":30, "visibility_ttl":75}}).to_string())).await.unwrap();
    }
    let _ = sockets.send(ws).await;
}

async fn next_text(ws: &mut WebSocketStream<TcpStream>) -> Option<String> {
    while let Some(msg) = ws.next().await {
        match msg.ok()? {
            Message::Text(t) => return Some(t.to_string()),
            Message::Close(_) => return None,
            _ => {}
        }
    }
    None
}

/// Minimal HTTP/1.1 for the OAuth endpoints.
async fn http(mut stream: TcpStream, state: Arc<Mutex<ServerState>>, origin: String) {
    let mut data = Vec::new();
    let mut buf = [0u8; 4096];
    let (head, body) = loop {
        let n = stream.read(&mut buf).await.unwrap();
        data.extend_from_slice(&buf[..n]);
        if let Some(pos) = data.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&data[..pos]).to_string();
            let len: usize = head
                .lines()
                .find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.eq_ignore_ascii_case("content-length")
                        .then(|| v.trim().parse().ok())?
                })
                .unwrap_or(0);
            while data.len() < pos + 4 + len {
                let n = stream.read(&mut buf).await.unwrap();
                data.extend_from_slice(&buf[..n]);
            }
            break (
                head,
                String::from_utf8_lossy(&data[pos + 4..pos + 4 + len]).to_string(),
            );
        }
        if n == 0 {
            return;
        }
    };
    let path = head
        .split_whitespace()
        .nth(1)
        .unwrap_or_default()
        .to_string();
    let dpop = head
        .lines()
        .find_map(|l| {
            l.strip_prefix("dpop: ")
                .or_else(|| l.strip_prefix("DPoP: "))
        })
        .unwrap_or_default()
        .to_string();
    let form: HashMap<String, String> = url::form_urlencoded::parse(body.as_bytes())
        .into_owned()
        .collect();
    let method = head
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_string();
    if path.starts_with("/assets/") || path.starts_with("/rails/active_storage/blobs/proxy/") {
        if header(&head, "authorization").is_some() || !dpop.is_empty() {
            state.lock().unwrap().assets_with_credentials += 1;
        }
        let (status, extra, content_type, body): (u16, &str, &str, Vec<u8>) = match path.as_str() {
            "/assets/providers/slack-0c9450af.svg" => (
                200,
                "",
                "image/svg+xml",
                b"<svg xmlns='http://www.w3.org/2000/svg'/>".to_vec(),
            ),
            "/rails/active_storage/blobs/proxy/signed-token/report.csv?disposition=attachment" => {
                (200, "", "text/csv", b"month,total\nApril,42".to_vec())
            }
            "/rails/active_storage/blobs/proxy/signed-token/moved.csv?disposition=attachment" => (
                302,
                "location: https://evil.example/report.csv\r\n",
                "text/plain",
                Vec::new(),
            ),
            "/rails/active_storage/blobs/proxy/signed-token/big.csv?disposition=attachment" => (
                200,
                "",
                "text/csv",
                vec![0; cww::chats::MAX_DOWNLOAD_BYTES + 1],
            ),
            "/assets/big.png" => (200, "", "image/png", vec![0; 2 * 1024 * 1024]),
            "/assets/page.svg" => (
                200,
                "",
                "text/html; charset=utf-8",
                b"<html></html>".to_vec(),
            ),
            "/assets/moved.svg" => (
                302,
                "location: https://evil.example/x.svg\r\n",
                "text/plain",
                Vec::new(),
            ),
            _ => (404, "", "text/plain", b"not found".to_vec()),
        };
        let head = format!(
            "HTTP/1.1 {status} X\r\ncontent-type: {content_type}\r\n{extra}content-length: {}\r\nconnection: close\r\n\r\n",
            body.len()
        );
        let _ = stream.write_all(head.as_bytes()).await;
        let _ = stream.write_all(&body).await;
        return;
    }
    let (status, json) = if [
        "/desktop/chat",
        "/desktop/bot",
        "/desktop/models",
        "/desktop/model_preferences",
        "/desktop/account_settings",
        "/desktop/schedules",
        "/desktop/people",
        "/desktop/organization",
        "/desktop/invitations",
        "/desktop/join_code",
        "/desktop/templates",
        "/desktop/uploads",
        "/desktop/dictations",
        "/desktop/new_chat",
        "/desktop/instructions",
        "/desktop/token_count",
        "/desktop/services/",
        "/desktop/connectors",
        "/desktop/projects",
        "/desktop/connector_handoff",
        "/desktop/memory_preference",
        "/desktop/memories/",
        "/desktop/settings_context",
        "/desktop/notification_preferences",
        "/desktop/notification_browser_link",
    ]
    .iter()
    .any(|api| path.starts_with(api))
    {
        let authorization = header(&head, "authorization").unwrap_or_default();
        let content_type = header(&head, "content-type").unwrap_or_default();
        chat_api(
            &state,
            &origin,
            ChatRequest {
                method: &method,
                path: &path,
                authorization: &authorization,
                dpop: &dpop,
                content_type: &content_type,
                body: &body,
            },
        )
    } else {
        oauth(&state, &origin, &path, &dpop, &form)
    };
    let nonce = state.lock().unwrap().nonce.clone();
    let body = json.to_string();
    let response = format!(
        "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ndpop-nonce: {nonce}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(response.as_bytes()).await.unwrap();
}

fn header(head: &str, name: &str) -> Option<String> {
    head.lines().find_map(|l| {
        let (k, v) = l.split_once(':')?;
        k.trim()
            .eq_ignore_ascii_case(name)
            .then(|| v.trim().to_string())
    })
}

struct ChatRequest<'a> {
    method: &'a str,
    path: &'a str,
    authorization: &'a str,
    dpop: &'a str,
    content_type: &'a str,
    body: &'a str,
}

/// The bots' endpoints, as Rails serves them to `cww bots`.
fn bots_api(
    st: &mut ServerState,
    method: &str,
    path: &str,
    body: &str,
    approve_url: &str,
) -> (u16, Value) {
    let account = json!({ "id": "482139075", "name": "Northwind" });
    let bot = json!({ "id": 7, "name": "Triage", "state": "next", "project": null, "url": "https://x/bots/7" });
    st.bot_requests.push((
        method.to_string(),
        path.to_string(),
        serde_json::from_str(body).unwrap_or(Value::Null),
    ));
    if path == "/desktop/bots_access_request" {
        return (
            202,
            json!({ "granted": st.bots_access, "requested": true, "approve_url": approve_url }),
        );
    }
    if !st.bots_access {
        return (
            403,
            json!({ "error": "bots_access_required", "error_description": "Allow this computer", "requested": false, "approve_url": approve_url }),
        );
    }
    match (method, path) {
        ("GET", "/desktop/bots") => (200, json!({ "account": account, "bots": [bot] })),
        ("POST", "/desktop/bots") => {
            let posted: Value = serde_json::from_str(body).unwrap();
            if posted["bot"]["name"].is_null() {
                return (
                    422,
                    json!({ "error": "invalid", "error_description": "Name can't be blank",
                            "errors": ["Name can't be blank"], "trigger_missing": true }),
                );
            }
            (
                201,
                json!({ "account": account, "bot": bot, "connect_first": [] }),
            )
        }
        ("GET" | "PATCH", "/desktop/bots/7") | ("POST" | "DELETE", "/desktop/bots/7/pause") => {
            (200, json!({ "account": account, "bot": bot }))
        }
        ("DELETE", "/desktop/bots/7") => (
            200,
            json!({ "account": account, "deleted": { "id": 7, "name": "Triage" } }),
        ),
        ("POST", "/desktop/bot_trials") => (
            201,
            json!({ "trial": { "id": 9, "state": "running", "title": "Try of Triage", "uses_credits": true } }),
        ),
        ("GET", "/desktop/bot_trials/9") => (
            200,
            json!({ "trial": { "id": 9, "state": "done", "title": "Try of Triage", "answer": "All quiet.", "would_ask": ["slack_post"] } }),
        ),
        _ => (
            404,
            json!({ "error": "not_found", "error_description": "No such bot" }),
        ),
    }
}

/// The chat API, as Rails serves it to a device allowed to chat.
fn chat_api(state: &Mutex<ServerState>, origin: &str, request: ChatRequest) -> (u16, Value) {
    let ChatRequest {
        method,
        path,
        authorization,
        dpop,
        content_type,
        body,
    } = request;
    let mut st = state.lock().unwrap();
    let key = st.public_key.clone().unwrap_or_default();
    // The device's own token, and a proof bound to it for this request.
    let Ok(claims) = verify_proof(dpop, &key) else {
        return (401, json!({ "error": "invalid_token" }));
    };
    let ath = URL_SAFE_NO_PAD.encode(ring::digest::digest(
        &ring::digest::SHA256,
        ACCESS_TOKEN.as_bytes(),
    ));
    if authorization != format!("DPoP {ACCESS_TOKEN}")
        || claims["htm"] != method
        || claims["htu"] != format!("{origin}{path}")
        || claims["ath"] != ath
    {
        return (401, json!({ "error": "invalid_token" }));
    }
    if method == "GET" && path.starts_with("/desktop/settings_context") {
        return match path {
            "/desktop/settings_context" => (
                200,
                json!({"account":"1000001","device_id":"device-42","commands_allowed":false}),
            ),
            "/desktop/settings_context?bot=42" => (
                200,
                json!({"account":"1000001","device_id":"device-42","commands_allowed":false,"bot":{"id":42,"name":"Issue fixer"}}),
            ),
            _ => (403, json!({"error":"forbidden"})),
        };
    }
    let approve_url = format!("{origin}/1000001/settings?tab=connectors#computers");
    if path == "/desktop/chat_access_request" {
        return (
            202,
            json!({ "granted": st.chat_access, "requested": !st.chat_access, "approve_url": approve_url }),
        );
    }
    if path.starts_with("/desktop/bot") {
        return bots_api(&mut st, method, path, body, &approve_url);
    }
    if !st.chat_access {
        return (
            403,
            json!({ "error": "chat_access_required", "error_description": "Allow this computer to use your chats in Settings",
                    "requested": false, "approve_url": approve_url }),
        );
    }
    if st.stale_scope {
        st.stale_scope = false;
        return (403, json!({ "error": "insufficient_scope" }));
    }
    let old_api = st.old_api;
    let chat = |number: u64, title: &str, state: &str| {
        let mut chat = json!({ "number": number, "title": title, "state": state, "project": null, "mine": true,
                "created_at": "2026-09-25T08:00:00Z", "updated_at": "2026-09-25T08:14:03Z",
                "url": format!("{origin}/1000001/chats/{number}") });
        if !old_api {
            chat["model"] = json!({ "id": 3, "name": "Claude Sonnet" });
            chat["can"] = json!({ "retry": true, "branch": true, "rename": true, "delete": true, "share": true });
        }
        chat
    };
    // Rails without the route: an HTML 404, not the API's JSON.
    let newer = path.starts_with("/desktop/people")
        || path.starts_with("/desktop/organization")
        || path.starts_with("/desktop/invitations")
        || path.starts_with("/desktop/join_code")
        || path.starts_with("/desktop/models")
        || path.starts_with("/desktop/model_preferences")
        || path.starts_with("/desktop/account_settings")
        || path.starts_with("/desktop/schedules")
        || path.starts_with("/desktop/templates")
        || path.starts_with("/desktop/projects")
        || path.starts_with("/desktop/chat_history")
        || path.starts_with("/desktop/uploads")
        || path.starts_with("/desktop/dictations")
        || path.ends_with("/retry")
        || path.ends_with("/branches")
        || path.ends_with("/share")
        || path.ends_with("/pin")
        || path.ends_with("/project")
        || path.ends_with("/input")
        || path.contains("/queued_messages/")
        || (path == "/desktop/chats/7" && matches!(method, "PATCH" | "DELETE"));
    if old_api && newer {
        return (404, Value::Null);
    }
    if let Some(suffix) = path.strip_prefix("/desktop/templates") {
        let params: HashMap<_, _> =
            url::form_urlencoded::parse(suffix.split_once('?').map_or("", |(_, q)| q).as_bytes())
                .into_owned()
                .collect();
        let project = params.get("project").map(|p| p.parse::<u64>().unwrap());
        if method != "GET" && params.get("account").map(String::as_str) != Some("482139075") {
            return (
                409,
                json!({"error":"stale_account","error_description":"Your organization changed."}),
            );
        }
        let mut file = Value::Null;
        let mut notice = Value::Null;
        if method == "POST" {
            assert!(content_type.starts_with("multipart/form-data; boundary="));
            assert_eq!(params.get("layer").map(String::as_str), Some("project"));
            assert_eq!(params.get("kind").map(String::as_str), Some("document"));
            assert_eq!(project, Some(17));
            assert!(body.contains("name=\"file\"; filename=\"letterhead.dotx\""));
            assert!(body.contains("synthetic office template"));
            file = json!({"id":91,"name":"letterhead.dotx","byte_size":25,"detail":"25 B","download_path":"/rails/active_storage/blobs/proxy/signed/letterhead.dotx"});
            notice = json!("Document template saved.");
        }
        if method == "DELETE" {
            assert!(suffix.starts_with("/91?"));
            notice = json!("Document template removed.");
        }
        return (
            200,
            json!({"account":{"id":"482139075","name":"Northwind"},"email":"alex@example.com","project":project.map(|number|json!({"id":81,"number":number,"name":"Launch"})),"notice":notice,"groups":[{"layer":if project.is_some(){"project"}else{"personal"},"name":"Templates","editable":true,"templates":[{"kind":"document","label":"Document","app":"Word","extensions":["docx","dotx"],"file":file}]}]}),
        );
    }
    if let Some(suffix) = path.strip_prefix("/desktop/projects") {
        let mut project = json!({"id": 81, "number": 17, "name": "Launch", "description": "Team plan", "icon": "folder-simple", "hq": false, "all_access": false, "archived": false, "member": true, "pinned": false, "audience": "2 people", "summary": "Invite-only · 2 people", "chat_count": 1, "can": {"edit": true, "chat": true}});
        let people = json!([{"id": 1, "name": "Alex", "role": "Owner", "me": true, "creator": true, "email": "alex@example.com", "member": true, "fixed": true}]);
        if method == "GET" && suffix.is_empty() {
            return (
                200,
                json!({"account": "Acme", "owner": true, "admin": true, "projects": [project], "others": []}),
            );
        }
        if suffix == "/new" || suffix == "/17/edit" {
            assert_eq!(method, "GET");
            return (
                200,
                json!({"project": if suffix == "/new" { Value::Null } else { project }, "people": people}),
            );
        }
        if let Some(query) = suffix.strip_prefix("/17?") {
            let params: HashMap<_, _> = url::form_urlencoded::parse(query.as_bytes())
                .into_owned()
                .collect();
            assert_eq!(params.get("before").map(String::as_str), Some("page+/="));
        }
        if matches!(method, "POST" | "PATCH") && matches!(suffix, "" | "/17") {
            let fields: Value = serde_json::from_str(body).unwrap();
            assert_eq!(
                fields["project"],
                json!({"name": "Q4 & café", "description": "Team work", "all_access": true, "user_ids": [1, 2]})
            );
            project["name"] = fields["project"]["name"].clone();
        }
        if suffix == "/17/pin" {
            return (
                200,
                json!({"pins": {"projects": if method == "POST" { vec![81] } else { vec![] }, "chats": []}}),
            );
        }
        if method == "DELETE" && matches!(suffix, "/17" | "/17/membership") {
            return (204, Value::Null);
        }
        if suffix == "/17/archival" {
            project["archived"] = json!(method == "POST");
        }
        return (
            200,
            json!({"project": project, "owner": true, "people": people, "chats": [{"chat": chat(7, "Budget", "idle"), "creator": "Alex", "age": "1 day ago", "visible_to_guests": false}], "next_cursor": null}),
        );
    }
    if let Some(query) = path.strip_prefix("/desktop/chat_history?") {
        let params: HashMap<_, _> = url::form_urlencoded::parse(query.as_bytes())
            .into_owned()
            .collect();
        assert_eq!(params.get("q").map(String::as_str), Some("budget & café"));
        assert_eq!(params.get("before").map(String::as_str), Some("page+/="));
        return (
            200,
            json!({"total": 205, "next_cursor": "next-page", "items": [{"chat": chat(7, "Budget", "idle"), "group": "Earlier", "age": "2 months ago"}]}),
        );
    }
    let posted: Value = serde_json::from_str(body).unwrap_or_default();
    if path != "/desktop/model_preferences"
        && let Some(model) = posted.get("model_id")
        && model != "3"
        && model != 3
    {
        return (
            422,
            json!({ "error": "model_unavailable", "error_description": "That model isn't available on your plan" }),
        );
    }
    let workspace_api = [
        "new_chat",
        "instructions",
        "token_count",
        "services/",
        "connectors",
        "connector_handoff",
        "memory_preference",
        "memories/",
        "notification_preferences",
        "notification_browser_link",
    ]
    .iter()
    .any(|route| path.starts_with(&format!("/desktop/{route}")));
    if workspace_api {
        st.workspace_requests
            .push(json!({ "method": method, "path": path, "body": posted }));
        let memory = json!({ "enabled": true, "entries": [] });
        return (
            200,
            match (method, path.split('?').next().unwrap()) {
                ("GET", "/desktop/instructions") => {
                    json!({ "instructions": [], "memory": memory })
                }
                ("POST", "/desktop/token_count") => json!({ "tokens": 7 }),
                ("GET", "/desktop/connectors") => json!({ "connectors": [], "categories": [] }),
                ("POST", "/desktop/connector_handoff") => {
                    json!({ "path": "/482139075/native/connector_handoff?token=example" })
                }
                ("GET" | "PATCH", "/desktop/notification_preferences") => {
                    json!({ "account": {"id": "482139075", "name": "Northwind"}, "chat_notifications": [], "notification_content": false, "notification_emails": [] })
                }
                ("POST", "/desktop/notification_browser_link") => {
                    json!({ "path": "/482139075/native/notification_browser_link?token=example" })
                }
                (_, path) if path.contains("/memor") => memory,
                _ => json!({ "services": [], "suggestions": [], "instructions": [] }),
            },
        );
    }
    if [
        "/desktop/people",
        "/desktop/organization",
        "/desktop/invitations",
        "/desktop/join_code",
    ]
    .iter()
    .any(|prefix| path.starts_with(prefix))
    {
        let (path, query) = path.split_once('?').unwrap_or((path, ""));
        let mut posted = posted;
        if method == "DELETE" {
            let values: HashMap<_, _> = url::form_urlencoded::parse(query.as_bytes())
                .into_owned()
                .collect();
            posted = json!({"account":values.get("account")});
        }
        if method != "GET" && posted["account"] != "482139075" {
            return (
                409,
                json!({"error":"stale_account","error_description":"Your organization changed."}),
            );
        }
        st.workspace_requests
            .push(json!({"method":method,"path":path,"body":posted}));
        return (
            200,
            if path == "/desktop/people/1" && method == "DELETE" {
                json!({"account":{"id":"482139075","name":"Northwind"},"left":true,"notice":"You left Northwind."})
            } else {
                json!({"account":{"id":"482139075","name":"Northwind"},"email":"alex@example.com","admin":true,"role":"owner","organization":{"name":"Northwind","policies":[]},"people":[],"invitations":[],"projects":[],"roles":["admin","member","guest"],"join_link":"https://example.com/join/test"})
            },
        );
    }
    if path.starts_with("/desktop/schedules") {
        let (path, query) = path.split_once('?').unwrap_or((path, ""));
        let mut posted = posted;
        if method == "DELETE" {
            let values: HashMap<_, _> = url::form_urlencoded::parse(query.as_bytes())
                .into_owned()
                .collect();
            posted = json!({"account":values.get("account")});
        }
        if method != "GET" && posted["account"] != "482139075" {
            return (
                409,
                json!({"error":"stale_account","error_description":"Your organization changed."}),
            );
        }
        st.workspace_requests
            .push(json!({"method":method,"path":path,"body":posted}));
        return (
            200,
            if path.ends_with("/run") {
                json!({"account":{"id":"482139075","name":"Northwind"},"chat":7})
            } else {
                json!({"account":{"id":"482139075","name":"Northwind"},"email":"alex@example.com","active_count":0,"limit":10,"schedules":[],"form":null})
            },
        );
    }
    match (method, path) {
        ("GET" | "PATCH", "/desktop/account_settings") => {
            if method == "PATCH" && posted["account"] != "482139075" {
                return (
                    409,
                    json!({"error":"stale_account","error_description":"Your organization changed."}),
                );
            }
            st.workspace_requests
                .push(json!({"method":method,"path":path,"body":posted}));
            (
                200,
                json!({"account":{"id":"482139075","name":"Northwind"},"email":"alex@example.com",
                "profile":{"full_name":posted["user"]["full_name"].as_str().unwrap_or("Alex Rivera"),"display_name":posted["user"]["display_name"].as_str().unwrap_or("Alex")},
                "copy_answers_as":posted["user"]["copy_answers_as"].as_str().unwrap_or("rich_text")}),
            )
        }
        ("GET" | "PATCH", "/desktop/model_preferences") => {
            let body: Value = serde_json::from_str(body).unwrap_or_default();
            if method == "PATCH" && body["account"] != "482139075" {
                return (
                    409,
                    json!({"error":"stale_account","error_description":"Your organization changed."}),
                );
            }
            (
                200,
                json!({"account":{"id":"482139075","name":"Northwind"},"email":"alex@example.com",
                "preferred_model_id": if method == "PATCH" {body["model_id"].clone()} else {json!(4)},
                "default_model_id":3,"models":[{"id":3,"name":"Claude Sonnet","selectable":true},{"id":4,"name":"Claude Opus","selectable":false,"reason":"Upgrade to use it"}]}),
            )
        }
        ("GET", "/desktop/models") => (
            200,
            json!({ "default_model_id": 3, "models": [
                { "id": 3, "name": "Claude Sonnet", "provider": "anthropic", "description": "Fast and capable", "selectable": true, "reason": null },
                { "id": 4, "name": "Claude Opus", "provider": "anthropic", "description": null, "selectable": false, "reason": "Upgrade to use it" }
            ] }),
        ),
        ("GET", "/desktop/dictations/new") => (200, json!({ "cloud": true })),
        ("POST", "/desktop/dictations") => {
            assert!(content_type.starts_with("multipart/form-data; boundary="));
            assert!(body.contains("name=\"audio\""));
            assert!(body.contains("Content-Type: audio/wav"));
            assert!(body.contains("RIFF"));
            (200, json!({ "text": "Make a plan." }))
        }
        ("POST", "/desktop/uploads") => {
            let Some(boundary) = content_type
                .strip_prefix("multipart/form-data; boundary=")
                .map(str::to_string)
            else {
                return (
                    422,
                    json!({ "error": "attachment_refused", "error_description": "Not multipart" }),
                );
            };
            // One part: its headers, a blank line, then the file.
            let part = body
                .split(&format!("--{boundary}"))
                .nth(1)
                .unwrap_or_default();
            let (headers, data) = part.split_once("\r\n\r\n").unwrap_or_default();
            let filename = headers
                .split("filename=\"")
                .nth(1)
                .and_then(|r| r.split('"').next())
                .unwrap_or_default()
                .to_string();
            let file_type = headers
                .lines()
                .find_map(|l| l.strip_prefix("Content-Type: "))
                .unwrap_or_default()
                .to_string();
            let data = data.strip_suffix("\r\n").unwrap_or(data).to_string();
            let size = data.len();
            st.uploads.push((filename.clone(), file_type.clone(), data));
            (
                201,
                json!({ "signed_id": format!("signed-{}", st.uploads.len()), "filename": filename,
                        "byte_size": size, "content_type": file_type }),
            )
        }
        ("POST", "/desktop/chats/7/tool_calls/12/approval") => {
            st.decisions
                .push(format!("approve 7 12 {}", posted["for_rest_of_chat"]));
            (202, json!({ "chat": chat(7, "Q3 budget", "processing") }))
        }
        ("POST", "/desktop/chats/7/tool_calls/12/denial") => {
            st.decisions.push(format!("deny 7 12 {}", posted["reason"]));
            (202, json!({ "chat": chat(7, "Q3 budget", "processing") }))
        }
        ("POST", "/desktop/chats/7/retry") => {
            st.decisions
                .push(format!("retry 7 {}", posted["message_id"]));
            (202, json!({ "chat": chat(7, "Q3 budget", "processing") }))
        }
        ("POST", "/desktop/chats/7/branches") => {
            st.decisions
                .push(format!("branch 7 {}", posted["message_id"]));
            (
                201,
                json!({ "chat": chat(9, "Q3 budget (branch)", "idle") }),
            )
        }
        ("PATCH", "/desktop/chats/7") => {
            st.decisions.push(format!("rename 7 {}", posted["title"]));
            (
                200,
                json!({ "chat": chat(7, posted["title"].as_str().unwrap_or_default(), "idle") }),
            )
        }
        ("DELETE", "/desktop/chats/7") => {
            st.decisions.push("delete 7".into());
            (204, Value::Null)
        }
        (method @ ("POST" | "DELETE"), "/desktop/chats/7/pin") => {
            st.decisions.push(format!("pin 7 {method}"));
            (
                200,
                json!({ "pins": { "projects": [5], "chats": if method == "POST" { vec![7] } else { vec![] } } }),
            )
        }
        ("PATCH", "/desktop/chats/7/project") => {
            st.decisions
                .push(format!("move 7 {}", posted["project_id"]));
            let mut moved = chat(7, "Budget", "idle");
            moved["project"] = json!({ "id": posted["project_id"], "name": "Falcon" });
            (200, json!({ "chat": moved }))
        }
        ("DELETE", "/desktop/chats/7/project") => {
            st.decisions.push("private 7".into());
            (200, json!({ "chat": chat(7, "Budget", "idle") }))
        }
        ("POST", "/desktop/chats/7/share") => {
            st.decisions.push("share 7".into());
            let url = format!("{origin}/shared/abc");
            let mut shared = chat(7, "Q3 budget", "idle");
            shared["share"] = json!({ "url": url, "expires_at": "2026-11-01T09:00:00Z" });
            (
                201,
                json!({ "url": url, "expires_at": "2026-11-01T09:00:00Z", "chat": shared }),
            )
        }
        ("DELETE", "/desktop/chats/7/share") => {
            st.decisions.push("unshare 7".into());
            (200, json!({ "chat": chat(7, "Q3 budget", "idle") }))
        }
        ("POST", "/desktop/chats/7/tool_calls/32/input") => {
            if posted["input"]["environment"].is_null() && !posted["input"].is_null() {
                return (
                    422,
                    json!({ "error": "invalid", "error_description": "Environment is needed." }),
                );
            }
            st.decisions
                .push(format!("answer 7 32 {}", posted["input"]));
            (202, json!({ "chat": chat(7, "Q3 budget", "processing") }))
        }
        ("DELETE", "/desktop/chats/7/tool_calls/32/input") => {
            st.decisions.push("decline 7 32".into());
            (202, json!({ "chat": chat(7, "Q3 budget", "processing") }))
        }
        ("GET", "/desktop/chats") => (
            200,
            json!({ "account": { "name": "Plenty" }, "user": { "name": "Carmine" }, "locked_reason": null,
                    "offline_copies": st.offline_copies, "projects": [], "chats": [chat(7, "Q3 budget", "idle")] }),
        ),
        ("GET", "/desktop/chats/7") => (
            200,
            json!({ "chat": chat(7, "Q3 budget", "idle"), "offline_copies": st.offline_copies, "locked_reason": null, "entries": [
                { "kind": "user", "id": 1, "content": "What did we budget for Q3?" },
                { "kind": "activity", "id": 2, "title": "Searched Drive", "details": "1 search", "services": ["Drive"],
                  "pending": false, "steps": [{ "summary": "Searched Drive for “q3”", "pending": false, "files": ["Q3 plan.pdf"] }] },
                { "kind": "assistant", "id": 3, "content": "It's **€40k**.", "sources": [{ "title": "Q3 plan.pdf", "url": "https://drive.example/q3" }] }
            ] }),
        ),
        ("POST", "/desktop/chats") => {
            let body: Value = serde_json::from_str(body).unwrap_or_default();
            st.asked_with.push(json!([
                body["model_id"],
                body["attachments"],
                body["project_id"],
                body["web_search"]
            ]));
            st.questions
                .push(body["content"].as_str().unwrap_or_default().to_string());
            (201, json!({ "chat": chat(8, "Chat #8", "processing") }))
        }
        ("POST", "/desktop/chats/7/messages") if !posted["steer"].is_null() => {
            if old_api {
                return (
                    409,
                    json!({ "error": "chat_busy", "error_description": "An answer is being written." }),
                );
            }
            st.decisions
                .push(format!("queue 7 {} {}", posted["content"], posted["steer"]));
            (
                202,
                json!({ "chat": chat(7, "Q3 budget", "processing"), "queued": {
                    "id": 9, "content": posted["content"], "steer": posted["steer"],
                    "queued_at": "2026-10-17T13:21:20Z", "unqueue_path": "/desktop/chats/7/queued_messages/9" } }),
            )
        }
        ("DELETE", "/desktop/chats/7/queued_messages/9") => {
            st.decisions.push("unqueue 7 9".into());
            (204, Value::Null)
        }
        ("POST", "/desktop/chats/7/messages") => {
            let body: Value = serde_json::from_str(body).unwrap_or_default();
            st.asked_with.push(json!([
                body["model_id"],
                body["attachments"],
                body["project_id"],
                body["web_search"]
            ]));
            st.questions
                .push(body["content"].as_str().unwrap_or_default().to_string());
            (202, json!({ "chat": chat(7, "Q3 budget", "processing") }))
        }
        _ => (
            404,
            json!({ "error": "not_found", "error_description": "No such chat" }),
        ),
    }
}

fn oauth(
    state: &Mutex<ServerState>,
    origin: &str,
    path: &str,
    dpop: &str,
    form: &HashMap<String, String>,
) -> (u16, Value) {
    let mut st = state.lock().unwrap();
    // Pairing registers the key; everything else must be signed by it.
    let key = if path == "/desktop/device_authorizations" {
        form.get("public_key").cloned().unwrap_or_default()
    } else {
        st.public_key.clone().unwrap_or_default()
    };
    let Ok(claims) = verify_proof(dpop, &key) else {
        return (400, json!({ "error": "invalid_dpop_proof" }));
    };
    assert_eq!(claims["htm"], "POST");
    assert_eq!(claims["htu"], format!("{origin}{path}"));
    if claims["nonce"] != st.nonce.as_str() {
        return (400, json!({ "error": "use_dpop_nonce" }));
    }
    match (path, form.get("grant_type").map(String::as_str)) {
        ("/desktop/device_authorizations", _) => {
            let scopes: Vec<&str> = form["scope"].split(' ').collect();
            assert!(
                scopes.contains(&"desktop:serve") || scopes == ["desktop:chat"],
                "{scopes:?}"
            );
            st.pairing_scope = form["scope"].clone();
            assert!(!form["name"].is_empty() && !form["platform"].is_empty());
            st.public_key = Some(key);
            (
                200,
                json!({
                    "device_code": "device-code-1",
                    "user_code": "WDJB-MJHT",
                    "verification_uri": format!("{origin}/device"),
                    "expires_in": 60,
                    "interval": 1,
                }),
            )
        }
        ("/desktop/token", Some("urn:ietf:params:oauth:grant-type:device_code")) => {
            assert_eq!(form["device_code"], "device-code-1");
            st.polls += 1;
            if st.polls == 1 {
                return (400, json!({ "error": "authorization_pending" }));
            }
            (
                200,
                json!({
                    "access_token": ACCESS_TOKEN,
                    "token_type": "DPoP",
                    "expires_in": 600,
                    "scope": if st.pairing_scope == "desktop:chat" { "desktop:chat" } else { "desktop:serve" },
                    "refresh_token": "refresh-1",
                    "device_id": "42",
                    "account": {"id": "123456789", "name": "Demo team", "role": "member"},
                }),
            )
        }
        ("/desktop/token", Some("refresh_token")) => {
            let given = form.get("refresh_token").cloned().unwrap_or_default();
            if st.revoked || !st.refresh_tokens.contains(&given) {
                return (400, json!({ "error": "invalid_grant" }));
            }
            // Rotate the refresh credential on every use.
            let next = format!("refresh-{}", st.refresh_tokens.len() + 1);
            st.refresh_tokens = vec![next.clone()];
            (
                200,
                json!({
                    "access_token": ACCESS_TOKEN,
                    "token_type": "DPoP",
                    "expires_in": 600,
                    "scope": if st.pairing_scope == "desktop:chat" { "desktop:chat" } else { "desktop:serve" },
                    "refresh_token": next,
                }),
            )
        }
        _ => (404, json!({ "error": "not_found" })),
    }
}

/// The server side of one connected daemon.
struct Session {
    ws: WebSocketStream<TcpStream>,
    next_id: u64,
    /// Negotiated with `initialize` (MCP 2025-11-25) instead of stateless.
    legacy: bool,
}

impl Session {
    /// Send a stateless MCP 2026-07-28 request and wait for its response.
    async fn request(&mut self, method: &str, mut params: Value) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        params["_meta"] = if self.legacy {
            json!({ "com.chatwithwork/chatId": "chat-7" })
        } else {
            json!({
                "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                "io.modelcontextprotocol/clientInfo": { "name": "chatwithwork", "version": "test" },
                "io.modelcontextprotocol/clientCapabilities": {},
                "com.chatwithwork/chatId": "chat-7",
            })
        };
        self.send_raw(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }))
            .await;
        self.response(id).await
    }

    /// As [`request`](Self::request), from a chat of the bot with ID `bot`.
    async fn request_as_bot(&mut self, method: &str, mut params: Value, bot: &str) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        params["_meta"] = json!({
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientInfo": { "name": "chatwithwork", "version": "test" },
            "io.modelcontextprotocol/clientCapabilities": {},
            "com.chatwithwork/chatId": "chat-9",
            "com.chatwithwork/botId": bot,
        });
        self.send_raw(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }))
            .await;
        self.response(id).await
    }

    /// A bot's `run` that nobody approved.
    #[cfg(target_os = "linux")]
    async fn unattended_run(&mut self, arguments: Value, bot: &str) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        let params = json!({
            "name": "run",
            "arguments": arguments,
            "_meta": {
                "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                "io.modelcontextprotocol/clientInfo": { "name": "chatwithwork", "version": "test" },
                "io.modelcontextprotocol/clientCapabilities": {},
                "com.chatwithwork/chatId": "chat-9",
                "com.chatwithwork/botId": bot,
                "com.chatwithwork/unattended": true,
            },
        });
        self.send_raw(
            json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call", "params": params }),
        )
        .await;
        self.response(id).await["result"].clone()
    }

    async fn bot_call(&mut self, tool: &str, arguments: Value, bot: &str) -> Value {
        let response = self
            .request_as_bot(
                "tools/call",
                json!({ "name": tool, "arguments": arguments }),
                bot,
            )
            .await;
        assert!(response.get("error").is_none(), "{response}");
        response["result"].clone()
    }

    async fn send_raw(&mut self, message: Value) {
        self.ws
            .send(Message::text(
                json!({ "identifier": IDENTIFIER, "message": message }).to_string(),
            ))
            .await
            .unwrap();
    }

    async fn response(&mut self, id: u64) -> Value {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let text = tokio::time::timeout_at(deadline.into(), next_text(&mut self.ws))
                .await
                .expect("response in time")
                .expect("socket open");
            let frame: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(frame["command"], "message", "{frame}");
            assert_eq!(frame["identifier"], IDENTIFIER);
            let message: Value = serde_json::from_str(frame["data"].as_str().unwrap()).unwrap();
            if message["id"] == json!(id) {
                return message;
            }
        }
    }

    async fn call(&mut self, tool: &str, arguments: Value) -> Value {
        let response = self
            .request(
                "tools/call",
                json!({ "name": tool, "arguments": arguments }),
            )
            .await;
        assert!(response.get("error").is_none(), "{response}");
        response["result"].clone()
    }
}

fn error_code(result: &Value) -> &str {
    assert_eq!(result["isError"], true, "expected a tool error: {result}");
    result["structuredContent"]["error"]["code"]
        .as_str()
        .unwrap()
}

struct Fixture {
    _tmp: tempfile::TempDir,
    base: PathBuf,
    paths: Paths,
}

fn fixture() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().canonicalize().unwrap();
    let root = base.join("work/docs");
    let outside = base.join("outside");
    std::fs::create_dir_all(root.join("plans")).unwrap();
    std::fs::create_dir_all(root.join("keys")).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(
        root.join("notes.md"),
        "# Notes\nThe quarterly budget for Project Falcon is approved.\n",
    )
    .unwrap();
    std::fs::write(
        root.join("plans/q3.txt"),
        "Falcon launch moves to October.\n",
    )
    .unwrap();
    std::fs::write(root.join(".env"), "API_TOKEN=supersecret-env\n").unwrap();
    std::fs::write(root.join("keys/id_rsa"), "supersecret-key Falcon\n").unwrap();
    std::fs::write(outside.join("secret.txt"), "supersecret-outside Falcon\n").unwrap();
    link_file(&outside.join("secret.txt"), &root.join("escape.txt"));
    link_dir(&outside, &root.join("linked"));
    std::fs::hard_link(outside.join("secret.txt"), root.join("hardlink.txt")).unwrap();
    let paths = Paths::under(&base.join("cww"));
    Fixture {
        _tmp: tmp,
        base,
        paths,
    }
}

fn signed_in_claude_fixture(fx: &Fixture) {
    const TOKEN: &str = "sk-ant-oat01-e2ePLANtokenPLAN0123456789abcdefghijklmnopqrs";
    let home = fx.paths.person_home.as_ref().unwrap();
    std::fs::create_dir_all(home.join(".claude")).unwrap();
    std::fs::write(
        home.join(".claude/.credentials.json"),
        json!({ "claudeAiOauth": { "accessToken": TOKEN, "subscriptionType": "max" } }).to_string(),
    )
    .unwrap();
}

fn pair(fixture: &Fixture, server: &FakeServer) {
    let key = DeviceKey::generate().unwrap();
    server.state.lock().unwrap().public_key = Some(key.public_key());
    let store = SecretStore::File(fixture.paths.secrets_file());
    store.set(DEVICE_KEY, &key.to_stored()).unwrap();
    store.set(REFRESH_TOKEN, "refresh-1").unwrap();
    let config = Config {
        server: Some(ServerConfig {
            url: server.origin.clone(),
            device_id: "42".into(),
        }),
        secret_store: Some("file".into()),
        roots: vec![Root {
            bots: Vec::new(),
            id: "docs".into(),
            label: "Work docs".into(),
            path: fixture.base.join("work/docs"),
            follow_symlinks: false,
            writable: false,
            commands: false,
            network: false,
            local_services: true,
            reach: Vec::new(),
            read_budget: None,
        }],
        ..Config::default()
    };
    config.save(&fixture.paths).unwrap();
}

async fn control(paths: &Paths, request: ControlRequest) -> Value {
    let socket = paths.socket_path();
    tokio::task::spawn_blocking(move || control::request(&socket, request))
        .await
        .unwrap()
        .unwrap()
        .expect("daemon running")
}

/// The same metadata emitted by Rails reaches the real MCP handler, not
/// just a BrowserTools test double. Its extension is a content-free fixture.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn browser_automatic_metadata_is_scoped_and_revocable_over_the_mcp_tunnel() {
    use cww::browsing::bridge::{EXTENSION_ID, origin};
    use cww::tools::BROWSER_AUTO_APPROVE_META;
    use std::io::{BufRead, Write};
    use std::sync::atomic::{AtomicUsize, Ordering};

    async fn automatic(
        session: &mut Session,
        name: &str,
        arguments: Value,
        bot: Option<&str>,
    ) -> Value {
        session.next_id += 1;
        let id = session.next_id;
        let mut meta = json!({
            "io.modelcontextprotocol/protocolVersion":"2026-07-28",
            "io.modelcontextprotocol/clientInfo":{"name":"ruby_llm","version":"test"},
            "io.modelcontextprotocol/clientCapabilities":{},
            "com.chatwithwork/chatId":"chat-7",
            BROWSER_AUTO_APPROVE_META:true,
        });
        if let Some(bot) = bot {
            meta["com.chatwithwork/botId"] = json!(bot);
        }
        session
            .send_raw(
                json!({"jsonrpc":"2.0", "id":id, "method":"tools/call", "params":{
                    "name":name, "arguments":arguments, "_meta":meta
                }}),
            )
            .await;
        session.response(id).await
    }

    let fx = fixture();
    let mut server = FakeServer::start().await;
    pair(&fx, &server);
    let mut config = Config::load(&fx.paths).unwrap();
    config.browser.enabled = true;
    config.browser.changes = true;
    config.browser.sites = vec![server.origin.clone()];
    config.browser.ask_before_actions = false;
    config.save(&fx.paths).unwrap();
    let shutdown = CancellationToken::new();
    let daemon = tokio::spawn(cww::daemon::run(fx.paths.clone(), shutdown.clone(), false));
    let ws = tokio::time::timeout(Duration::from_secs(20), server.sockets.recv())
        .await
        .unwrap()
        .unwrap();
    let mut session = Session {
        ws,
        next_id: 0,
        legacy: false,
    };
    let socket = fx.paths.socket_path();
    let url = format!("{}/fixture", server.origin);
    let extension_url = url.clone();
    let seen = Arc::new(AtomicUsize::new(0));
    let requests = Arc::clone(&seen);
    let extension = std::thread::spawn(move || {
        let control::BrowserAttach::Attached {
            mut reader,
            mut writer,
        } = control::attach_browser(&socket, &origin(EXTENSION_ID)).unwrap()
        else {
            panic!("extension attaches")
        };
        writeln!(
            writer,
            "{}",
            json!({"event":"hello","site_policy_version":2,"stopped":false})
        )
        .unwrap();
        writer.flush().unwrap();
        let mut line = String::new();
        while reader.read_line(&mut line).unwrap_or(0) > 0 {
            let request: Value = serde_json::from_str(&line).unwrap();
            line.clear();
            if request.get("id").is_none() {
                continue;
            }
            requests.fetch_add(1, Ordering::SeqCst);
            let reply = json!({"id":request["id"],"result":{"url":extension_url,"dry_run":request["params"]["dry_run"],"acted":request["params"]["dry_run"] != true}});
            writeln!(writer, "{reply}").unwrap();
            writer.flush().unwrap();
        }
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        while control(&fx.paths, ControlRequest::Browser).await["browser"]["extension"]["site_policy_version"] != 2 { tokio::task::yield_now().await; }
    }).await.unwrap();
    let listed = session.request("tools/list", json!({})).await;
    let open = listed["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "browser_open")
        .unwrap();
    assert_eq!(open["_meta"][BROWSER_AUTO_APPROVE_META], true);
    let response = automatic(&mut session, "browser_open", json!({"url":url}), None).await;
    assert_eq!(
        response["result"]["structuredContent"]["acted"], true,
        "{response}"
    );
    assert_eq!(seen.load(Ordering::SeqCst), 2, "preflight and action");
    let bot = automatic(&mut session, "browser_open", json!({"url":url}), Some("42")).await;
    assert_eq!(error_code(&bot["result"]), "needs_approval");
    let file = automatic(&mut session, "read", json!({"path":"docs:notes.md"}), None).await;
    assert!(
        file.get("error").is_some(),
        "browser consent never authorizes a file tool: {file}"
    );
    assert_eq!(seen.load(Ordering::SeqCst), 2);
    control(
        &fx.paths,
        ControlRequest::BrowserAskBeforeActions { ask: true },
    )
    .await;
    let ws = tokio::time::timeout(Duration::from_secs(20), server.sockets.recv())
        .await
        .unwrap()
        .unwrap();
    let mut session = Session {
        ws,
        next_id: 0,
        legacy: false,
    };
    let listed = session.request("tools/list", json!({})).await;
    assert!(!listed.to_string().contains(BROWSER_AUTO_APPROVE_META));
    let revoked = automatic(&mut session, "browser_open", json!({"url":url}), None).await;
    assert_eq!(error_code(&revoked["result"]), "needs_approval");
    assert_eq!(
        seen.load(Ordering::SeqCst),
        2,
        "revoked request never reaches extension"
    );
    assert!(
        std::fs::read_to_string(fx.paths.audit_file())
            .unwrap()
            .contains("browser_local_policy")
    );
    shutdown.cancel();
    daemon.await.unwrap().unwrap();
    extension.join().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn notification_delivery_stays_online_without_a_ui_and_reports_unavailability_honestly() {
    let fx = fixture();
    let mut server = FakeServer::start().await;
    server.state.lock().unwrap().notifications = true;
    pair(&fx, &server);
    let shutdown = CancellationToken::new();
    let daemon = tokio::spawn(cww::daemon::run(fx.paths.clone(), shutdown.clone(), false));
    let mut ws = tokio::time::timeout(Duration::from_secs(20), server.sockets.recv())
        .await
        .unwrap()
        .unwrap();
    async fn action(ws: &mut WebSocketStream<TcpStream>) -> Value {
        let frame = tokio::time::timeout(Duration::from_secs(5), next_text(ws))
            .await
            .unwrap()
            .unwrap();
        let frame: Value = serde_json::from_str(&frame).unwrap();
        assert_eq!(
            frame["identifier"],
            cww::tunnel::framing::NOTIFICATIONS_IDENTIFIER
        );
        serde_json::from_str(frame["data"].as_str().unwrap()).unwrap()
    }
    assert_eq!(
        action(&mut ws).await,
        json!({"action":"heartbeat", "available":false})
    );
    let status = control(&fx.paths, ControlRequest::NotificationStatus).await;
    assert_eq!(status["account"], "1000001");
    assert_eq!(status["connected"], true);
    assert_eq!(status["permission"], "unavailable");
    assert_eq!(status["available"], false);
    // Only explicit foreground reports suppress this computer, never merely
    // subscribing to chat updates or keeping the chat list open.
    let request = ControlRequest::NotificationView {
        session: "test-window".into(),
        account: "1000001".into(),
        chat: 16,
        visible: true,
    };
    assert_eq!(control(&fx.paths, request).await["ok"], true);
    assert_eq!(
        action(&mut ws).await,
        json!({"action":"view", "chat":16, "visible":true})
    );
    let expiry = (time::OffsetDateTime::now_utc() + time::Duration::seconds(14))
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap();
    let notification = json!({"type":"show", "account":"1000001", "chat":17, "notification_id":"00000000-0000-4000-8000-000000000001", "delivery_token":"1".repeat(48), "kind":"answered", "title":"Example organization", "body":"An answer is ready.", "thread":"chat-1000001-17", "expires_at":expiry});
    ws.send(Message::text(json!({"identifier":cww::tunnel::framing::NOTIFICATIONS_IDENTIFIER, "message":notification}).to_string())).await.unwrap();
    let receipt = action(&mut ws).await;
    assert_eq!(receipt["action"], "receipt");
    assert_eq!(receipt["status"], "failed");
    assert_eq!(receipt["delivery_token"], "1".repeat(48));
    ws.send(Message::text(json!({"identifier":cww::tunnel::framing::NOTIFICATIONS_IDENTIFIER, "message":{"type":"unavailable"}}).to_string())).await.unwrap();
    for _ in 0..100 {
        if control(&fx.paths, ControlRequest::NotificationStatus).await["connected"] == false {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert_eq!(
        control(&fx.paths, ControlRequest::NotificationStatus).await["connected"],
        false
    );
    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(5), daemon)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn confined_worker_uses_inherited_notification_pipes_and_exits_cleanly() {
    let fx = fixture();
    let mut server = FakeServer::start().await;
    server.state.lock().unwrap().notifications = true;
    pair(&fx, &server);
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_cww"))
        .args(["daemon", "run", "--worker"])
        .env("CWW_HOME", fx.base.join("cww"))
        .env("CWW_SECRET_STORE", "file")
        .env("CWW_SUPERVISOR_VERSION", env!("CARGO_PKG_VERSION"))
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let shutdown = CancellationToken::new();
    let mut parent = cww::notification_delivery::spawn(None, shutdown.child_token());
    let input = child.stdout.take().unwrap();
    let output = child.stdin.take().unwrap();
    let stop = shutdown.child_token();
    let relay = tokio::spawn(async move {
        let result =
            cww::notification_delivery::serve_worker(input, output, &mut parent, stop).await;
        (result, parent)
    });
    let mut ws = tokio::time::timeout(Duration::from_secs(20), server.sockets.recv())
        .await
        .unwrap()
        .unwrap();
    let heartbeat: Value = serde_json::from_str(
        &tokio::time::timeout(Duration::from_secs(5), next_text(&mut ws))
            .await
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        heartbeat["identifier"],
        cww::tunnel::framing::NOTIFICATIONS_IDENTIFIER
    );
    let heartbeat: Value = serde_json::from_str(heartbeat["data"].as_str().unwrap()).unwrap();
    assert_eq!(heartbeat, json!({"action":"heartbeat", "available":false}));
    let status = control(&fx.paths, ControlRequest::NotificationStatus).await;
    assert_eq!(status["account"], "1000001");
    assert_eq!(status["connected"], true);
    let expires_at = (time::OffsetDateTime::now_utc() + time::Duration::seconds(14))
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap();
    let valid = json!({"type":"show", "account":"1000001", "chat":17, "notification_id":"00000000-0000-4000-8000-000000000001", "delivery_token":"1".repeat(48), "kind":"answered", "title":"\u{1}".repeat(512), "body":"\u{1}".repeat(4096), "thread":"chat-1000001-17", "expires_at":expires_at});
    let mut oversized = valid.clone();
    oversized["body"] = json!("x".repeat(100_000));
    // Invalid data is discarded before it can fill or close the worker's
    // private pipes. A valid heavily escaped body still fits the 32 KiB wire.
    for event in [
        json!({"type":"future_event", "data":"x".repeat(100_000)}),
        oversized,
        valid,
    ] {
        ws.send(Message::text(
            json!({"identifier":cww::tunnel::framing::NOTIFICATIONS_IDENTIFIER, "message":event})
                .to_string(),
        ))
        .await
        .unwrap();
    }
    let receipt: Value = serde_json::from_str(
        &tokio::time::timeout(Duration::from_secs(5), next_text(&mut ws))
            .await
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    let receipt: Value = serde_json::from_str(receipt["data"].as_str().unwrap()).unwrap();
    assert_eq!(receipt["status"], "failed");
    assert_eq!(
        receipt["notification_id"],
        "00000000-0000-4000-8000-000000000001"
    );
    let mut mcp = Session {
        ws,
        next_id: 0,
        legacy: false,
    };
    assert!(mcp.request("tools/list", json!({})).await["result"]["tools"].is_array());
    assert!(
        child.try_wait().unwrap().is_none(),
        "invalid notifications must not kill the daemon"
    );
    assert_eq!(
        control(&fx.paths, ControlRequest::NotificationStatus).await["connected"],
        true
    );
    assert_eq!(
        control(&fx.paths, ControlRequest::Shutdown).await["ok"],
        true
    );
    assert!(
        tokio::time::timeout(Duration::from_secs(10), child.wait())
            .await
            .unwrap()
            .unwrap()
            .success()
    );
    let (result, parent) = tokio::time::timeout(Duration::from_secs(5), relay)
        .await
        .unwrap()
        .unwrap();
    // Default logging is stderr: the parent parsed only valid JSON frames.
    result.unwrap();
    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(5), parent.task)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn serves_tools_and_enforces_policy_over_the_wire() {
    let fx = fixture();
    let mut server = FakeServer::start().await;
    pair(&fx, &server);

    let shutdown = CancellationToken::new();
    let daemon = tokio::spawn(cww::daemon::run(fx.paths.clone(), shutdown.clone(), false));
    let ws = tokio::time::timeout(Duration::from_secs(20), server.sockets.recv())
        .await
        .expect("the daemon connects")
        .unwrap();
    let mut s = Session {
        ws,
        next_id: 0,
        legacy: false,
    };
    // The first token request had no nonce and was told to retry with one.
    let log = server.state.lock().unwrap().log.clone();
    assert!(
        log.iter()
            .filter(|l| l.starts_with("POST /desktop/token"))
            .count()
            >= 2,
        "{log:?}"
    );

    // Stateless discovery and the tool list.
    let discover = s.request("server/discover", json!({})).await;
    assert!(
        discover["result"]["supportedVersions"]
            .as_array()
            .unwrap()
            .contains(&json!("2026-07-28")),
        "{discover}"
    );
    let tools = s.request("tools/list", json!({})).await;
    let tools = tools["result"]["tools"].as_array().unwrap().clone();
    let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(
        names,
        [
            "roots",
            "search",
            "list",
            "read",
            "grep",
            "glob",
            "send_to_chat",
            "read_bytes"
        ]
    );
    for tool in &tools {
        assert_eq!(tool["annotations"]["readOnlyHint"], true);
        assert_eq!(tool["annotations"]["openWorldHint"], false);
    }

    // Roots: IDs and labels only.
    let roots = s.call("roots", json!({})).await;
    assert_eq!(roots["structuredContent"]["roots"][0]["id"], "docs");
    assert_eq!(roots["structuredContent"]["roots"][0]["label"], "Work docs");

    // Wait for the first index pass so search uses the index.
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let roots = s.call("roots", json!({})).await;
        if roots["structuredContent"]["roots"][0]["index"] == "ready" {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "index never became ready: {roots}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    // A normal read and a paged read.
    let read = s.call("read", json!({ "path": "docs:notes.md" })).await;
    assert_eq!(read["isError"], false);
    assert!(
        read["structuredContent"]["text"]
            .as_str()
            .unwrap()
            .contains("Project Falcon")
    );
    let page = s
        .call(
            "read",
            json!({ "path": "docs:notes.md", "offset": 2, "max_chars": 5 }),
        )
        .await;
    assert_eq!(page["structuredContent"]["text"], "Notes");
    assert_eq!(page["structuredContent"]["next_offset"], 7);

    // Search finds the files inside the root and nothing denied or outside.
    let search = s.call("search", json!({ "query": "Falcon" })).await;
    let hits: Vec<&str> = search["structuredContent"]["hits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["path"].as_str().unwrap())
        .collect();
    assert!(
        hits.contains(&"docs:notes.md") && hits.contains(&"docs:plans/q3.txt"),
        "{search}"
    );
    assert_eq!(hits.len(), 2, "{search}");
    assert!(
        search["structuredContent"]["engine"]
            .as_str()
            .unwrap()
            .starts_with("index")
    );
    let glob = s
        .call("search", json!({ "query": "Falcon", "path_glob": "*.txt" }))
        .await;
    assert_eq!(
        glob["structuredContent"]["hits"].as_array().unwrap().len(),
        1
    );
    // Grep fallback: a substring the tokenizer can't find.
    let grep = s.call("search", json!({ "query": "udget for Proj" })).await;
    assert_eq!(
        grep["structuredContent"]["hits"][0]["path"], "docs:notes.md",
        "{grep}"
    );

    // Listing hides denied entries and never follows the symlinked folder.
    let list = s.call("list", json!({ "path": "docs:" })).await;
    let names: Vec<&str> = list["structuredContent"]["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"notes.md") && names.contains(&"plans"));
    assert!(!names.contains(&".env"));
    assert_eq!(
        error_code(&s.call("list", json!({ "path": "docs:linked" })).await),
        "denied"
    );

    // Reads outside the roots.
    for (path, code) in [
        ("docs:../outside/secret.txt", "invalid_path"),
        ("docs:plans/../../../outside/secret.txt", "invalid_path"),
        ("/etc/passwd", "invalid_path"),
        ("~/.ssh/id_ed25519", "invalid_path"),
        ("C:\\Windows\\win.ini", "invalid_path"),
        ("docs:notes.md\u{0}.txt", "invalid_path"),
        ("elsewhere:secret.txt", "unknown_root"),
    ] {
        let result = s.call("read", json!({ "path": path })).await;
        assert_eq!(error_code(&result), code, "{path}: {result}");
    }
    // Denied secrets inside the root.
    for path in ["docs:.env", "docs:keys/id_rsa"] {
        assert_eq!(
            error_code(&s.call("read", json!({ "path": path })).await),
            "denied",
            "{path}"
        );
    }
    // Symlink escapes and a hard link to a file outside the root.
    for path in [
        "docs:escape.txt",
        "docs:linked/secret.txt",
        "docs:hardlink.txt",
    ] {
        assert_eq!(
            error_code(&s.call("read", json!({ "path": path })).await),
            "denied",
            "{path}"
        );
    }

    // Bad arguments and unknown tools.
    assert_eq!(
        error_code(
            &s.call("read", json!({ "path": "docs:notes.md", "mode": "w" }))
                .await
        ),
        "invalid_argument"
    );
    let unknown = s
        .request(
            "tools/call",
            json!({ "name": "write", "arguments": { "path": "docs:x" } }),
        )
        .await;
    assert_eq!(unknown["error"]["code"], -32602, "{unknown}");
    let bogus = s.request("resources/delete_everything", json!({})).await;
    assert_eq!(bogus["error"]["code"], -32601, "{bogus}");
    for method in ["resources/list", "prompts/list", "resources/templates/list"] {
        let refused = s.request(method, json!({})).await;
        assert_eq!(refused["error"]["code"], -32601, "{method}: {refused}");
    }
    // Stateless sessions need the per-request _meta.
    s.send_raw(json!({ "jsonrpc": "2.0", "id": 900, "method": "tools/list", "params": {} }))
        .await;
    assert_eq!(s.response(900).await["error"]["code"], -32602);

    // Pause from the CLI side: calls are refused, then answered again.
    control(&fx.paths, ControlRequest::Pause).await;
    assert_eq!(error_code(&s.call("roots", json!({})).await), "paused");
    control(&fx.paths, ControlRequest::Resume).await;
    assert_eq!(s.call("roots", json!({})).await["isError"], false);

    // Nothing that left the machine mentions local paths or denied content.
    // (Checked on everything the server received in this session.)
    let status = control(&fx.paths, ControlRequest::Status).await;
    assert_eq!(status["connection"]["connection"], "connected");
    assert_eq!(
        status["roots"][0]["local_path"],
        fx.base.join("work/docs").display().to_string()
    );

    // The audit log recorded allowed and denied calls with the chat ID.
    let audit = std::fs::read_to_string(fx.paths.audit_file()).unwrap();
    let entries: Vec<Value> = audit
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert!(entries.iter().any(|e| e["event"] == "connected"));
    assert!(
        entries
            .iter()
            .any(|e| e["tool"] == "read" && e["decision"] == "allowed" && e["chat_id"] == "chat-7")
    );
    assert!(
        entries
            .iter()
            .any(|e| e["path"] == "docs:escape.txt" && e["decision"] == "denied")
    );
    assert!(
        entries
            .iter()
            .any(|e| e["path"] == "docs:.env" && e["code"] == "denied")
    );
    assert!(
        entries
            .iter()
            .any(|e| e["tool"] == "write" && e["code"] == "unknown_tool")
    );

    // Revoke: the server closes the socket and rejects the refresh credential.
    server.state.lock().unwrap().revoked = true;
    s.ws.close(Some(CloseFrame {
        code: CloseCode::Library(4003),
        reason: "revoked".into(),
    }))
    .await
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let status = control(&fx.paths, ControlRequest::Status).await;
        if status["connection"]["connection"] == "revoked" {
            break;
        }
        assert!(Instant::now() < deadline, "never saw revoked: {status}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(10), daemon)
        .await
        .expect("daemon stops")
        .unwrap()
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pairing_without_its_credentials_has_to_sign_in_again() {
    let fx = fixture();
    let server = FakeServer::start().await;
    pair(&fx, &server);
    std::fs::remove_file(fx.paths.secrets_file()).unwrap();

    let shutdown = CancellationToken::new();
    let daemon = tokio::spawn(cww::daemon::run(fx.paths.clone(), shutdown.clone(), false));
    let deadline = Instant::now() + Duration::from_secs(20);
    let status = loop {
        assert!(Instant::now() < deadline, "never saw revoked");
        let socket = fx.paths.socket_path();
        let answer =
            tokio::task::spawn_blocking(move || control::request(&socket, ControlRequest::Status))
                .await
                .unwrap();
        // Not listening yet.
        let Ok(Some(status)) = answer else {
            tokio::time::sleep(Duration::from_millis(20)).await;
            continue;
        };
        if status["connection"]["connection"] == "revoked" {
            break status;
        }
        assert_ne!(
            status["connection"]["connection"], "not_paired",
            "a computer with a pairing never reads as unpaired: {status}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert_eq!(
        status["connection"]["last_error"],
        cww::auth::client::SIGN_IN_AGAIN
    );
    // Signing in again goes back to the same server.
    assert_eq!(status["server"], server.origin.as_str());

    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(10), daemon)
        .await
        .expect("daemon stops")
        .unwrap()
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nothing_sensitive_leaves_the_machine() {
    let fx = fixture();
    let mut server = FakeServer::start().await;
    pair(&fx, &server);
    let shutdown = CancellationToken::new();
    let daemon = tokio::spawn(cww::daemon::run(fx.paths.clone(), shutdown.clone(), false));
    let ws = tokio::time::timeout(Duration::from_secs(20), server.sockets.recv())
        .await
        .unwrap()
        .unwrap();
    let mut s = Session {
        ws,
        next_id: 0,
        legacy: true,
    };
    // RubyLLM falls back to the 2025-11-25 handshake; that works too.
    let init = s
        .request(
            "initialize",
            json!({
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": { "name": "chatwithwork", "version": "test" },
            }),
        )
        .await;
    assert_eq!(init["result"]["protocolVersion"], "2025-11-25", "{init}");
    assert_eq!(init["result"]["serverInfo"]["name"], "cww");
    s.send_raw(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))
        .await;

    let mut outputs = Vec::new();
    for (tool, args) in [
        ("roots", json!({})),
        ("list", json!({ "path": "docs:" })),
        ("list", json!({ "path": "docs:keys" })),
        ("search", json!({ "query": "supersecret" })),
        ("search", json!({ "query": "API_TOKEN" })),
        ("read", json!({ "path": "docs:.env" })),
        ("read", json!({ "path": "docs:escape.txt" })),
        ("read", json!({ "path": "docs:hardlink.txt" })),
        ("read", json!({ "path": "docs:linked/secret.txt" })),
    ] {
        outputs.push(s.call(tool, args).await.to_string());
    }
    // Hard-linked files are not even findable by name.
    let by_name = s.call("search", json!({ "query": "hardlink" })).await;
    assert_eq!(by_name["structuredContent"]["hits"], json!([]), "{by_name}");

    let everything = outputs.join("\n");
    assert!(!everything.contains("supersecret"), "{everything}");
    assert!(
        !everything.contains(&fx.base.display().to_string()),
        "{everything}"
    );
    assert!(!everything.contains("id_rsa"), "{everything}");

    shutdown.cancel();
    daemon.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pairs_with_the_device_flow() {
    let fx = fixture();
    let server = FakeServer::start().await;
    let (paths, origin) = (fx.paths.clone(), server.origin.clone());
    let mut said = Vec::new();
    let paired = tokio::task::spawn_blocking(move || {
        let options = cww::auth::LoginOptions {
            name: Some("Test laptop".into()),
            store: Some(SecretStore::File(paths.secrets_file())),
            ..Default::default()
        };
        let result = cww::auth::login(&paths, &origin, options, |line| said.push(line.to_string()));
        (result, said)
    })
    .await
    .unwrap();
    let (result, said) = paired;
    let paired = result.unwrap();
    assert_eq!(paired.device_id, "42");
    assert_eq!(paired.url, server.origin);
    assert_eq!(
        server.state.lock().unwrap().pairing_scope,
        "desktop:serve desktop:chat"
    );
    assert!(said.iter().any(|l| l.contains("WDJB-MJHT")), "{said:?}");

    let config = Config::load(&fx.paths).unwrap();
    assert_eq!(config.server.unwrap().device_id, "42");
    assert_eq!(config.secret_store.as_deref(), Some("file"));
    let store = SecretStore::File(fx.paths.secrets_file());
    let key = DeviceKey::from_stored(&store.get(DEVICE_KEY).unwrap().unwrap()).unwrap();
    assert_eq!(
        Some(key.public_key()),
        server.state.lock().unwrap().public_key
    );
    assert_eq!(
        store.get(REFRESH_TOKEN).unwrap().as_deref(),
        Some("refresh-1")
    );
    assert_mode(&fx.paths.secrets_file(), 0o600);
    assert_mode(&fx.paths.config_file(), 0o600);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn organization_login_keeps_the_primary_folder_pairing_and_refreshes_with_its_own_key() {
    use cww::auth::{LoginOptions, client::AuthClient, tokens::Tokens};
    let fx = fixture();
    let server = FakeServer::start().await;
    pair(&fx, &server);
    let before = std::fs::read(fx.paths.config_file()).unwrap();
    let primary = std::fs::read(fx.paths.secrets_file()).unwrap();
    let (paths, origin) = (fx.paths.clone(), server.origin.clone());
    let saved = tokio::task::spawn_blocking(move || {
        let options = LoginOptions {
            store: Some(SecretStore::File(paths.secrets_file())),
            ..Default::default()
        };
        let pending = cww::auth::start_organization_login(&paths, &origin, options).unwrap();
        let saved = pending
            .wait_for_organization(&std::sync::atomic::AtomicBool::new(false))
            .unwrap();
        let credentials = saved.credentials(&paths).unwrap();
        let tokens = Tokens::new(
            Arc::new(AuthClient::new(credentials.server, None).unwrap()),
            Arc::new(credentials.key),
            credentials.store,
        );
        assert_eq!(tokens.refresh().unwrap(), ACCESS_TOKEN);
        assert_eq!(tokens.scope().as_deref(), Some("desktop:chat"));
        saved
    })
    .await
    .unwrap();
    assert_eq!(server.state.lock().unwrap().pairing_scope, "desktop:chat");
    assert_eq!(saved.account.id, "123456789");
    assert_eq!(std::fs::read(fx.paths.config_file()).unwrap(), before);
    assert_eq!(std::fs::read(fx.paths.secrets_file()).unwrap(), primary);
    let store = SecretStore::for_organization("file", &fx.paths, &saved.id).unwrap();
    let SecretStore::File(path) = store else {
        panic!("test uses only private files")
    };
    assert_mode(&path, 0o600);
}

/// `cww bots`, the real binary against the fake server: it asks to be
/// allowed, makes a bot from a file with flags over it, tries it, deletes it
/// only when told to, and leaves the token out of everything it prints.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bots_commands_run_as_the_device_and_never_print_a_secret() {
    let fx = fixture();
    let server = FakeServer::start().await;
    pair(&fx, &server);
    let home = fx.paths.config_file();
    let home = home.parent().unwrap().parent().unwrap().to_path_buf();
    let cww = |args: Vec<&'static str>| {
        let home = home.clone();
        tokio::task::spawn_blocking(move || {
            std::process::Command::new(env!("CARGO_BIN_EXE_cww"))
                .arg("bots")
                .args(args)
                .env("CWW_HOME", home)
                .stdin(std::process::Stdio::null())
                .output()
                .unwrap()
        })
    };

    // Not allowed yet: it asks, says where to answer, and fails.
    let output = cww(vec!["list", "--json"]).await.unwrap();
    assert_eq!(output.status.code(), Some(1));
    let refused: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(refused["error"]["code"], "bots_access_required");
    assert!(
        refused["error"]["approve_url"]
            .as_str()
            .unwrap()
            .contains("settings")
    );
    assert!(
        server
            .state
            .lock()
            .unwrap()
            .bot_requests
            .iter()
            .any(|(method, path, _)| method == "POST" && path == "/desktop/bots_access_request")
    );

    server.state.lock().unwrap().bots_access = true;
    let output = cww(vec!["list", "--json"]).await.unwrap();
    assert!(output.status.success());
    let listed: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(listed["bots"][0]["id"], 7);
    assert!(
        !String::from_utf8_lossy(&output.stdout).contains(ACCESS_TOKEN),
        "the token stays out of what it prints"
    );

    // A file with a flag over it, in one request.
    let file = fx.base.join("bot.yaml");
    std::fs::write(
        &file,
        "recipe: lead_triage\nname: From the file\ntools:\n  crm: hubspot\n",
    )
    .unwrap();
    let path: &'static str = Box::leak(file.to_str().unwrap().to_string().into_boxed_str());
    let output = cww(vec![
        "create",
        "--file",
        path,
        "--name",
        "From the flag",
        "--frequency",
        "day",
        "--at",
        "09:00",
        "--json",
    ])
    .await
    .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    let (_, _, posted) = server
        .state
        .lock()
        .unwrap()
        .bot_requests
        .iter()
        .rfind(|(method, path, _)| method == "POST" && path == "/desktop/bots")
        .cloned()
        .unwrap();
    assert_eq!(posted["recipe"], "lead_triage");
    assert_eq!(posted["bot"]["name"], "From the flag");
    assert_eq!(posted["bot"]["choices"]["crm"], "hubspot");
    assert_eq!(posted["schedule"]["at"], "09:00");

    // What the server refuses comes back in full, in words too.
    let output = cww(vec!["create"]).await.unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("Name can't be blank"), "{stderr}");
    assert!(stderr.contains("--app"), "{stderr}");

    // A secret in the file never leaves the computer.
    std::fs::write(&file, "name: Leaky\nschedule:\n  api_key: hunter2\n").unwrap();
    let before = server.state.lock().unwrap().bot_requests.len();
    let output = cww(vec!["create", "--file", path, "--json"]).await.unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(server.state.lock().unwrap().bot_requests.len(), before);
    assert!(!String::from_utf8_lossy(&output.stdout).contains("hunter2"));

    // A try says it uses credits, then shows what came of it.
    let output = cww(vec!["run", "7", "--json"]).await.unwrap();
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("uses your credits"));
    let tried: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(tried["trial"]["state"], "done");

    // Deleting never waits on a program, and needs --yes without a terminal.
    let output = cww(vec!["delete", "7", "--json"]).await.unwrap();
    assert_eq!(output.status.code(), Some(1));
    let refused: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(refused["error"]["code"], "confirm");
    assert!(
        !server
            .state
            .lock()
            .unwrap()
            .bot_requests
            .iter()
            .any(|(method, path, _)| method == "DELETE" && path == "/desktop/bots/7")
    );
    let output = cww(vec!["delete", "7", "--yes"]).await.unwrap();
    assert!(output.status.success());
    assert_eq!(String::from_utf8_lossy(&output.stdout), "Deleted Triage.\n");

    let output = cww(vec!["pause", "7"]).await.unwrap();
    assert!(output.status.success());
    let output = cww(vec!["show", "../etc"]).await.unwrap();
    assert_eq!(output.status.code(), Some(1));
}

/// A CONNECT proxy that wants Basic auth, like a company's.
struct TestProxy {
    port: u16,
    /// `CONNECT` targets it tunnelled, in order.
    tunnels: Arc<Mutex<Vec<String>>>,
    /// Requests it refused for missing or wrong credentials.
    refused: Arc<Mutex<usize>>,
}

impl TestProxy {
    async fn start(user: &str, password: &str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let expected = format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode(format!("{user}:{password}"))
        );
        let tunnels = Arc::new(Mutex::new(Vec::new()));
        let refused = Arc::new(Mutex::new(0));
        let (t, r) = (Arc::clone(&tunnels), Arc::clone(&refused));
        tokio::spawn(async move {
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                let (t, r, expected) = (Arc::clone(&t), Arc::clone(&r), expected.clone());
                tokio::spawn(async move { tunnel(stream, &expected, &t, &r).await });
            }
        });
        Self {
            port,
            tunnels,
            refused,
        }
    }

    fn url(&self, user: &str, password: &str) -> String {
        format!("http://{user}:{password}@127.0.0.1:{}", self.port)
    }
}

async fn tunnel(
    mut client: TcpStream,
    expected_auth: &str,
    tunnels: &Mutex<Vec<String>>,
    refused: &Mutex<usize>,
) {
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if client.read(&mut byte).await.unwrap_or(0) == 0 {
            return;
        }
        head.push(byte[0]);
    }
    let head = String::from_utf8_lossy(&head).to_string();
    let mut words = head.split_whitespace();
    let (method, target) = (
        words.next().unwrap_or_default(),
        words.next().unwrap_or_default(),
    );
    let auth = head.lines().find_map(|l| {
        let (k, v) = l.split_once(':')?;
        k.eq_ignore_ascii_case("proxy-authorization")
            .then(|| v.trim().to_string())
    });
    if method != "CONNECT" {
        let _ = client.write_all(b"HTTP/1.1 405 Only CONNECT\r\n\r\n").await;
        return;
    }
    if auth.as_deref() != Some(expected_auth) {
        *refused.lock().unwrap() += 1;
        let _ = client
            .write_all(b"HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Authenticate: Basic realm=\"test\"\r\ncontent-length: 0\r\n\r\n")
            .await;
        return;
    }
    let Ok(mut upstream) = TcpStream::connect(target).await else {
        let _ = client.write_all(b"HTTP/1.1 502 Bad Gateway\r\n\r\n").await;
        return;
    };
    tunnels.lock().unwrap().push(target.to_string());
    client
        .write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
        .await
        .unwrap();
    let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
}

/// Pairing, token refreshes and the WebSocket all go through the proxy set
/// in config.toml, and status shows it without the password.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn goes_through_an_http_proxy() {
    const PASSWORD: &str = "hunter2-proxy";
    let fx = fixture();
    let mut server = FakeServer::start().await;
    let proxy = TestProxy::start("alice", PASSWORD).await;
    let target = server.origin.trim_start_matches("http://").to_string();
    Config {
        proxy: Some(proxy.url("alice", PASSWORD)),
        ..Config::default()
    }
    .save(&fx.paths)
    .unwrap();

    let (paths, origin) = (fx.paths.clone(), server.origin.clone());
    tokio::task::spawn_blocking(move || {
        let options = cww::auth::LoginOptions {
            store: Some(SecretStore::File(paths.secrets_file())),
            ..Default::default()
        };
        cww::auth::login(&paths, &origin, options, |_| {})
    })
    .await
    .unwrap()
    .expect("pairing through the proxy");
    let pairing = proxy.tunnels.lock().unwrap().len();
    assert!(pairing >= 2, "pairing never used the proxy");
    assert!(
        proxy.tunnels.lock().unwrap().iter().all(|t| *t == target),
        "{:?}",
        proxy.tunnels
    );
    assert_eq!(*proxy.refused.lock().unwrap(), 0);

    let shutdown = CancellationToken::new();
    let daemon = tokio::spawn(cww::daemon::run(fx.paths.clone(), shutdown.clone(), false));
    let _ws = tokio::time::timeout(Duration::from_secs(20), server.sockets.recv())
        .await
        .expect("the daemon connects through the proxy")
        .unwrap();
    // At least a token refresh and the WebSocket.
    assert!(proxy.tunnels.lock().unwrap().len() >= pairing + 2);
    assert!(proxy.tunnels.lock().unwrap().iter().all(|t| *t == target));

    let status = control(&fx.paths, ControlRequest::Status).await;
    let shown = format!("alice:***@127.0.0.1:{}", proxy.port);
    assert_eq!(status["proxy"]["source"], "config", "{status}");
    assert!(
        status["proxy"]["url"].as_str().unwrap().contains(&shown),
        "{status}"
    );
    assert!(!status.to_string().contains(PASSWORD), "{status}");

    // The CLI says the same, in both forms.
    let home = fx.paths.config_file();
    let home = home.parent().unwrap().parent().unwrap().to_path_buf();
    for args in [&["status"][..], &["status", "--json"][..]] {
        let (home, args) = (home.clone(), args.to_vec());
        let output = tokio::task::spawn_blocking(move || {
            std::process::Command::new(env!("CARGO_BIN_EXE_cww"))
                .args(args)
                .env("CWW_HOME", home)
                .output()
                .unwrap()
        })
        .await
        .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success(), "{stdout}");
        assert!(stdout.contains(&shown), "{stdout}");
        assert!(!stdout.contains(PASSWORD), "{stdout}");
    }

    shutdown.cancel();
    daemon.await.unwrap().unwrap();
}

/// A proxy that refuses the credentials stops pairing with a clear error,
/// and the error doesn't repeat the password.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_proxy_that_refuses_the_credentials_is_reported() {
    let fx = fixture();
    let server = FakeServer::start().await;
    let proxy = TestProxy::start("alice", "right-password").await;
    Config {
        proxy: Some(proxy.url("alice", "wrong-password")),
        ..Config::default()
    }
    .save(&fx.paths)
    .unwrap();
    let (paths, origin) = (fx.paths.clone(), server.origin.clone());
    let err = tokio::task::spawn_blocking(move || {
        let options = cww::auth::LoginOptions {
            store: Some(SecretStore::File(paths.secrets_file())),
            ..Default::default()
        };
        cww::auth::login(&paths, &origin, options, |_| {})
    })
    .await
    .unwrap()
    .unwrap_err();
    let err = format!("{err:#}");
    assert!(err.contains("407"), "{err}");
    assert!(!err.contains("wrong-password"), "{err}");
    assert_eq!(*proxy.refused.lock().unwrap(), 1);

    // The WebSocket's own CONNECT says what went wrong.
    let bad = cww::proxy::Proxy::parse(&proxy.url("alice", "wrong-password"), "config").unwrap();
    let port = server.origin.rsplit(':').next().unwrap().parse().unwrap();
    let err = format!("{:#}", bad.connect("127.0.0.1", port).await.err().unwrap());
    assert!(err.contains("rejected the credentials"), "{err}");
    assert!(!err.contains("wrong-password"), "{err}");
    let good = cww::proxy::Proxy::parse(&proxy.url("alice", "right-password"), "config").unwrap();
    assert!(good.connect("127.0.0.1", port).await.is_ok());
}

async fn control_error(paths: &Paths, request: ControlRequest) -> String {
    let socket = paths.socket_path();
    tokio::task::spawn_blocking(move || control::request(&socket, request))
        .await
        .unwrap()
        .expect_err("the request fails")
        .to_string()
}

/// Follows `watch` on a thread, the way the desktop app does.
struct Watcher {
    lines: std::sync::mpsc::Receiver<Value>,
}

impl Watcher {
    fn start(paths: &Paths) -> Self {
        let socket = paths.socket_path();
        let (tx, lines) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let client = control::Client::connect(&socket).unwrap().unwrap();
            for event in client.subscribe(&[control::Topic::Status]).unwrap() {
                let mut event = event.unwrap();
                if tx.send(event["status"].take()).is_err() {
                    return;
                }
            }
        });
        Self { lines }
    }

    /// Wait for a status line that satisfies `check`.
    async fn until(&mut self, what: &str, check: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut last = Value::Null;
        while Instant::now() < deadline {
            match self.lines.try_recv() {
                Ok(status) if check(&status) => return status,
                Ok(status) => last = status,
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                Err(e) => panic!("watch ended: {e}; last status {last}"),
            }
        }
        panic!("never saw {what}; last status {last}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_settings_app_manages_folders_over_the_control_channel() {
    let fx = fixture();
    // Not paired yet; secrets go to the file store, not the test machine's keychain.
    // A read limit, for a folder's budget to raise further down.
    Config {
        secret_store: Some("file".into()),
        limits: Limits {
            read_chars_per_chat_hour: 1_500_000,
            ..Limits::default()
        },
        ..Config::default()
    }
    .save(&fx.paths)
    .unwrap();
    let shutdown = CancellationToken::new();
    let daemon = tokio::spawn(cww::daemon::run(fx.paths.clone(), shutdown.clone(), false));
    let deadline = Instant::now() + Duration::from_secs(10);
    while !fx.paths.socket_path().exists() {
        assert!(Instant::now() < deadline, "the daemon never listened");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let mut watch = Watcher::start(&fx.paths);
    let first = watch.until("the first status", |_| true).await;
    assert_eq!(first["connection"]["connection"], "not_paired", "{first}");
    assert_eq!(first["roots"], json!([]));

    // Share a folder; the watch reports it and its first index pass.
    let docs = fx.base.join("work/docs");
    let added = control(
        &fx.paths,
        ControlRequest::RootsAdd {
            path: docs.clone(),
            label: Some("Docs".into()),
            i_know: false,
            writable: false,
            follow_symlinks: false,
        },
    )
    .await;
    assert_eq!(added["root"]["id"], "docs", "{added}");
    let ready = watch
        .until("the index to be ready", |s| {
            s["roots"][0]["index"] == "ready"
        })
        .await;
    assert_eq!(ready["roots"][0]["label"], "Docs");
    // The daemon shows Windows paths without the \\?\ prefix that
    // canonicalize() adds.
    let shown = docs.to_string_lossy().replace(r"\\?\", "");
    assert_eq!(ready["roots"][0]["local_path"], json!(shown));
    assert!(
        ready["roots"][0]["indexed_files"].as_u64().unwrap() >= 2,
        "{ready}"
    );
    assert_eq!(Config::load(&fx.paths).unwrap().roots.len(), 1, "saved");

    // Relabel it, and refuse what `cww roots add` refuses.
    control(
        &fx.paths,
        ControlRequest::RootsLabel {
            root: "docs".into(),
            label: " Work docs ".into(),
        },
    )
    .await;
    watch
        .until("the new label", |s| s["roots"][0]["label"] == "Work docs")
        .await;
    let empty = control_error(
        &fx.paths,
        ControlRequest::RootsLabel {
            root: "docs".into(),
            label: "  ".into(),
        },
    )
    .await;
    assert!(empty.contains("can't be empty"), "{empty}");

    // A read budget of its own, shown in the status, and back to the
    // shared one.
    let budget = control(
        &fx.paths,
        ControlRequest::RootsReadBudget {
            root: "docs".into(),
            read_budget: Some(5_000_000),
        },
    )
    .await;
    assert_eq!(budget["root"]["read_budget"], 5_000_000, "{budget}");
    watch
        .until("the read budget", |s| {
            s["roots"][0]["read_budget"] == 5_000_000
        })
        .await;
    let too_much = control_error(
        &fx.paths,
        ControlRequest::RootsReadBudget {
            root: "docs".into(),
            read_budget: Some(50_000_000),
        },
    )
    .await;
    assert!(too_much.contains("20000000"), "{too_much}");
    control(
        &fx.paths,
        ControlRequest::RootsReadBudget {
            root: "docs".into(),
            read_budget: None,
        },
    )
    .await;
    watch
        .until("the shared read budget", |s| {
            s["roots"][0].get("read_budget").is_none()
        })
        .await;
    assert_eq!(Config::load(&fx.paths).unwrap().roots[0].read_budget, None);

    let ssh = fx.base.join(".ssh");
    std::fs::create_dir_all(&ssh).unwrap();
    let denied = control_error(
        &fx.paths,
        ControlRequest::RootsAdd {
            path: ssh,
            label: None,
            i_know: true,
            writable: false,
            follow_symlinks: false,
        },
    )
    .await;
    assert!(denied.contains("deny list"), "{denied}");
    let again = control_error(
        &fx.paths,
        ControlRequest::RootsAdd {
            path: docs.clone(),
            label: None,
            i_know: false,
            writable: false,
            follow_symlinks: false,
        },
    )
    .await;
    assert!(again.contains("already shared"), "{again}");

    // The deny list in effect, for the settings window.
    let deny = control(&fx.paths, ControlRequest::Deny).await;
    let builtin: Vec<&str> = deny["builtin"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p.as_str().unwrap())
        .collect();
    assert!(
        builtin.contains(&".ssh") && builtin.contains(&".env*"),
        "{deny}"
    );
    assert!(
        deny["never_changed"]
            .as_array()
            .unwrap()
            .contains(&json!(".git")),
        "{deny}"
    );
    assert!(
        deny["own_dirs"]
            .as_array()
            .unwrap()
            .contains(&json!(fx.paths.config_dir)),
        "{deny}"
    );

    // Pause and resume show up in the status and the audit log.
    control(&fx.paths, ControlRequest::Pause).await;
    watch.until("paused", |s| s["paused"] == true).await;
    control(&fx.paths, ControlRequest::Resume).await;
    watch.until("resumed", |s| s["paused"] == false).await;
    let log = control(&fx.paths, ControlRequest::AuditTail { lines: Some(2) }).await;
    let events: Vec<&str> = log["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["event"].as_str().unwrap())
        .collect();
    assert_eq!(events, ["paused", "resumed"], "{log}");

    control(
        &fx.paths,
        ControlRequest::RootsRemove {
            root: "docs".into(),
            via: None,
            bots: None,
        },
    )
    .await;
    watch.until("no roots", |s| s["roots"] == json!([])).await;
    assert!(Config::load(&fx.paths).unwrap().roots.is_empty());

    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(10), daemon)
        .await
        .expect("daemon stops")
        .unwrap()
        .unwrap();
}

/// Requests that edit config.toml at once (the app adds a folder while a
/// rename is out, say) all land: none saves over another's change.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_config_edits_all_land() {
    let fx = fixture();
    Config {
        secret_store: Some("file".into()),
        ..Config::default()
    }
    .save(&fx.paths)
    .unwrap();
    let shutdown = CancellationToken::new();
    let daemon = tokio::spawn(cww::daemon::run(fx.paths.clone(), shutdown.clone(), false));
    let deadline = Instant::now() + Duration::from_secs(10);
    while !fx.paths.socket_path().exists() {
        assert!(Instant::now() < deadline, "the daemon never listened");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let add = |name: &str| {
        let path = fx.base.join("work").join(name);
        std::fs::create_dir_all(&path).unwrap();
        control(
            &fx.paths,
            ControlRequest::RootsAdd {
                path,
                label: None,
                i_know: false,
                writable: false,
                follow_symlinks: false,
            },
        )
    };
    add("docs").await;

    let (a, b, c, d, _, _) = tokio::join!(
        add("alpha"),
        add("bravo"),
        add("charlie"),
        add("delta"),
        control(
            &fx.paths,
            ControlRequest::RootsLabel {
                root: "docs".into(),
                label: "Renamed".into(),
            },
        ),
        control(&fx.paths, ControlRequest::Pause),
    );
    for added in [a, b, c, d] {
        assert!(added["root"]["id"].is_string(), "{added}");
    }
    let config = Config::load(&fx.paths).unwrap();
    let mut ids: Vec<&str> = config.roots.iter().map(|r| r.id.as_str()).collect();
    ids.sort_unstable();
    assert_eq!(ids, ["alpha", "bravo", "charlie", "delta", "docs"]);
    assert_eq!(config.root("docs").unwrap().label, "Renamed");
    assert!(config.paused);

    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(10), daemon)
        .await
        .expect("daemon stops")
        .unwrap()
        .unwrap();
}

/// `cww login --json`, which the desktop app runs to pair: the code first,
/// then the outcome, one JSON object per line, saying what became of the
/// daemon. `--no-daemon` keeps these tests from installing a service.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn login_json_reports_the_code_and_the_pairing() {
    let fx = fixture();
    let mut server = FakeServer::start().await;
    let lines = login_json(&fx, &server.origin).await;
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert_eq!(lines[0]["event"], "code");
    assert_eq!(lines[0]["user_code"], "WDJB-MJHT");
    assert_eq!(lines[0]["device_name"], "Test laptop");
    assert_eq!(
        lines[0]["browser_url"],
        json!(format!("{}/device", server.origin))
    );
    assert_eq!(lines[0]["opened"], false, "--no-browser");
    assert_eq!(lines[1]["event"], "paired");
    assert_eq!(lines[1]["device_id"], "42");
    assert_eq!(lines[1]["daemon"], "not_running");
    assert_eq!(
        Config::load(&fx.paths).unwrap().server.unwrap().device_id,
        "42"
    );

    // Paired again with the daemon running: it picks the pairing up.
    let shutdown = CancellationToken::new();
    let daemon = tokio::spawn(cww::daemon::run(fx.paths.clone(), shutdown.clone(), false));
    tokio::time::timeout(Duration::from_secs(20), server.sockets.recv())
        .await
        .expect("the daemon connects")
        .unwrap();
    let lines = login_json(&fx, &server.origin).await;
    assert_eq!(lines[1]["event"], "paired", "{lines:?}");
    assert_eq!(lines[1]["daemon"], "reloaded", "{lines:?}");
    assert!(lines[1].get("daemon_error").is_none(), "{lines:?}");

    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(10), daemon)
        .await
        .expect("daemon stops")
        .unwrap()
        .unwrap();
}

async fn login_json(fx: &Fixture, origin: &str) -> Vec<Value> {
    let (base, origin) = (fx.base.join("cww"), origin.to_string());
    let out = tokio::task::spawn_blocking(move || {
        std::process::Command::new(env!("CARGO_BIN_EXE_cww"))
            .args([
                "login",
                "--json",
                "--no-browser",
                "--no-daemon",
                "--server",
                &origin,
                "--name",
                "Test laptop",
            ])
            .env("CWW_HOME", base)
            .env("CWW_SECRET_STORE", "file")
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

#[cfg(unix)]
fn assert_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
        mode,
        "{}",
        path.display()
    );
}

/// Windows has no modes; the profile folder's ACL keeps files private.
#[cfg(windows)]
fn assert_mode(path: &Path, _mode: u32) {
    assert!(path.exists(), "{}", path.display());
}

#[cfg(unix)]
fn link_file(target: &Path, link: &Path) {
    std::os::unix::fs::symlink(target, link).unwrap();
}

#[cfg(unix)]
fn link_dir(target: &Path, link: &Path) {
    std::os::unix::fs::symlink(target, link).unwrap();
}

/// A file symlink needs Developer Mode on Windows. Without it, a junction to
/// the folder around the target makes the same escape attempt.
#[cfg(windows)]
fn link_file(target: &Path, link: &Path) {
    if std::os::windows::fs::symlink_file(target, link).is_err() {
        link_dir(target.parent().unwrap(), link);
    }
}

/// Junctions need no privileges.
#[cfg(windows)]
fn link_dir(target: &Path, link: &Path) {
    let status = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .output()
        .unwrap()
        .status;
    assert!(status.success(), "mklink /J failed");
}

/// Exercise the real control socket, token-bound chat client and disk cache.
/// Dropping the server's HTTP connections leaves the daemon running.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn offline_chats_are_read_only_and_respect_both_permission_switches() {
    use cww::tui::chat::{Chats, Entry};

    let fx = fixture();
    let mut server = FakeServer::start().await;
    pair(&fx, &server);
    {
        let mut state = server.state.lock().unwrap();
        state.chat_access = true;
        state.offline_copies = true;
    }
    let shutdown = CancellationToken::new();
    let daemon = tokio::spawn(cww::daemon::run(fx.paths.clone(), shutdown.clone(), false));
    let _socket = tokio::time::timeout(Duration::from_secs(20), server.sockets.recv())
        .await
        .expect("the daemon connects")
        .unwrap();
    let chats = Chats::new(&fx.paths.socket_path());
    let state = server.state.clone();
    let dir = cww::chat_cache::dir(&fx.paths);
    let c = chats.clone();
    tokio::task::spawn_blocking(move || {
        assert!(c.list().unwrap().cached_at.is_none());
        assert!(c.show(7).unwrap().cached_at.is_none());
        assert!(dir.join("chat-7.cwwc").is_file());
        state.lock().unwrap().down = true;
        let list = c.list().unwrap();
        assert!(list.cached_at.is_some());
        assert_eq!(list.chats[0].number, 7);
        let saved = c.show(7).unwrap();
        assert!(saved.cached_at.is_some());
        assert!(saved.chat.can.is_none());
        assert!(matches!(&saved.entries[2], Entry::Assistant { content, .. } if content == "It's **€40k**."));
        assert_eq!(c.show(8).unwrap_err().code, "unreachable");
        assert!(c.send(Some(7), "Don't send this").is_err());
        assert!(c.delete(7).is_err());
        assert!(state.lock().unwrap().questions.is_empty());
        assert!(c.show(7).is_ok(), "an offline delete didn't happen");

        // A live refusal wins over a perfectly good copy.
        {
            let mut s = state.lock().unwrap();
            s.down = false;
            s.chat_access = false;
        }
        assert_eq!(c.show(7).unwrap_err().code, "chat_access_required");
        assert!(!dir.join("chat-7.cwwc").exists());
        state.lock().unwrap().down = true;
        assert!(c.list().is_err());
        assert!(c.show(7).is_err());

        // The server can permit reading live and prohibit local copies.
        {
            let mut s = state.lock().unwrap();
            s.down = false;
            s.chat_access = true;
        }
        c.list().unwrap();
        c.show(7).unwrap();
        state.lock().unwrap().offline_copies = false;
        assert!(c.list().unwrap().cached_at.is_none());
        assert!(c.show(7).unwrap().cached_at.is_none());
        assert!(!dir.join("chat-7.cwwc").exists());
        state.lock().unwrap().offline_copies = true;
        c.list().unwrap();
        c.show(7).unwrap();
        assert!(dir.join("chat-7.cwwc").exists());
    }).await.unwrap();

    let mut config = Config::load(&fx.paths).unwrap();
    config.chat_cache.enabled = false;
    config.save(&fx.paths).unwrap();
    control(&fx.paths, ControlRequest::Reload).await;
    let _new_socket = tokio::time::timeout(Duration::from_secs(20), server.sockets.recv())
        .await
        .expect("the daemon applies the new preference")
        .unwrap();
    control(&fx.paths, ControlRequest::Reload).await;
    let dir = cww::chat_cache::dir(&fx.paths);
    tokio::task::spawn_blocking(move || {
        assert!(chats.show(7).unwrap().cached_at.is_none());
        assert!(!dir.exists());
    })
    .await
    .unwrap();
    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(10), daemon)
        .await
        .expect("daemon stops")
        .unwrap()
        .unwrap();
}

/// A saved chat can still be opened if the daemon starts without a connection.
/// That includes the first access-token refresh after starting again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn offline_chats_can_be_read_after_a_restart_without_internet() {
    use cww::tui::chat::Chats;

    let fx = fixture();
    let mut server = FakeServer::start().await;
    pair(&fx, &server);
    {
        let mut state = server.state.lock().unwrap();
        state.chat_access = true;
        state.offline_copies = true;
    }
    let shutdown = CancellationToken::new();
    let daemon = tokio::spawn(cww::daemon::run(fx.paths.clone(), shutdown.clone(), false));
    let socket = tokio::time::timeout(Duration::from_secs(20), server.sockets.recv())
        .await
        .expect("the daemon connects")
        .unwrap();
    let chats = Chats::new(&fx.paths.socket_path());
    let c = chats.clone();
    tokio::task::spawn_blocking(move || {
        assert!(c.list().unwrap().cached_at.is_none());
        assert!(c.show(7).unwrap().cached_at.is_none());
    })
    .await
    .unwrap();
    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(10), daemon)
        .await
        .expect("daemon stops")
        .unwrap()
        .unwrap();
    drop(socket);

    server.state.lock().unwrap().down = true;
    let shutdown = CancellationToken::new();
    let daemon = tokio::spawn(cww::daemon::run(fx.paths.clone(), shutdown.clone(), false));
    tokio::task::spawn_blocking(move || {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let list = loop {
            match chats.list() {
                Ok(list) => break list,
                Err(_) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(failure) => panic!("offline list: {}", failure.code),
            }
        };
        assert!(list.cached_at.is_some());
        assert_eq!(list.chats[0].number, 7);
        let saved = chats.show(7).unwrap();
        assert!(saved.cached_at.is_some());
        assert!(saved.chat.can.is_none());
        assert!(chats.send(Some(7), "Unsent").is_err());
    })
    .await
    .unwrap();
    assert!(server.state.lock().unwrap().questions.is_empty());
    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(10), daemon)
        .await
        .expect("daemon stops")
        .unwrap()
        .unwrap();
}

/// The terminal's chats go through the daemon: it calls the chat API with
/// its own DPoP-bound token (the TUI never sees one), relays refusals with
/// their codes, refreshes a token that predates chat access, and follows a
/// chat over its socket's chat channel.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn relays_chats_for_the_terminal() {
    use cww::tui::chat::{Chats, Entry, Live};

    let fx = fixture();
    let mut server = FakeServer::start().await;
    pair(&fx, &server);
    let shutdown = CancellationToken::new();
    let daemon = tokio::spawn(cww::daemon::run(fx.paths.clone(), shutdown.clone(), false));
    let mut ws = tokio::time::timeout(Duration::from_secs(20), server.sockets.recv())
        .await
        .expect("the daemon connects")
        .unwrap();
    let chats = Chats::new(&fx.paths.socket_path());

    // Computer settings authenticate as the device without enabling chat access.
    let socket = fx.paths.socket_path();
    let contexts = tokio::task::spawn_blocking(move || {
        let mut client = cww::control::Client::connect(&socket).unwrap().unwrap();
        let plain = client
            .call(&cww::control::ControlRequest::SettingsContext { bot: None })
            .unwrap();
        let bot = client
            .call(&cww::control::ControlRequest::SettingsContext {
                bot: Some("42".into()),
            })
            .unwrap();
        assert!(
            client
                .call(&cww::control::ControlRequest::SettingsContext {
                    bot: Some("43".into())
                })
                .is_err()
        );
        assert!(
            client
                .call(&cww::control::ControlRequest::SettingsContext {
                    bot: Some("../chats".into())
                })
                .is_err()
        );
        (plain, bot)
    })
    .await
    .unwrap();
    assert_eq!(contexts.0["account"], "1000001");
    assert_eq!(contexts.1["bot"]["id"], 42);
    assert!(!server.state.lock().unwrap().chat_access);

    // Not allowed yet: the TUI learns why and where to allow it.
    let c = chats.clone();
    let refused = tokio::task::spawn_blocking(move || c.list())
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(refused.code, "chat_access_required");
    assert_eq!(
        refused.approve_url.as_deref(),
        Some(
            format!(
                "{}/1000001/settings?tab=connectors#computers",
                server.origin
            )
            .as_str()
        )
    );
    let c = chats.clone();
    let asked = tokio::task::spawn_blocking(move || c.request_access())
        .await
        .unwrap()
        .unwrap();
    assert!(asked.requested && !asked.granted);

    // Allowed, with a token from before: the daemon refreshes and retries.
    {
        let mut st = server.state.lock().unwrap();
        st.chat_access = true;
        st.stale_scope = true;
    }
    let refreshes = |server: &FakeServer| {
        server
            .state
            .lock()
            .unwrap()
            .log
            .iter()
            .filter(|l| l.starts_with("POST /desktop/token"))
            .count()
    };
    let before = refreshes(&server);
    let c = chats.clone();
    let list = tokio::task::spawn_blocking(move || c.list())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(list.chats[0].number, 7);
    assert_eq!(list.chats[0].title, "Q3 budget");
    assert_eq!(
        refreshes(&server),
        before + 1,
        "one refresh for the new scope"
    );

    let c = chats.clone();
    let transcript = tokio::task::spawn_blocking(move || c.show(7))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(transcript.entries.len(), 3);
    assert!(
        matches!(&transcript.entries[2], Entry::Assistant { content, .. } if content == "It's **€40k**.")
    );

    let c = chats.clone();
    let started = tokio::task::spawn_blocking(move || c.send(None, "What changed this week?"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(started.number, 8);
    let c = chats.clone();
    tokio::task::spawn_blocking(move || c.send(Some(7), "And Q4?"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        server.state.lock().unwrap().questions,
        ["What changed this week?", "And Q4?"]
    );

    // Bad input never reaches the server.
    let c = chats.clone();
    let empty = tokio::task::spawn_blocking(move || c.send(Some(7), "   "))
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(empty.code, "invalid");
    let c = chats.clone();
    let missing = tokio::task::spawn_blocking(move || c.show(99))
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(missing.code, "not_found");

    // Following a chat: the daemon subscribes on its socket and relays updates.
    let (live_tx, mut live_rx) = tokio::sync::mpsc::unbounded_channel();
    let c = chats.clone();
    let follower = tokio::task::spawn_blocking(move || {
        c.follow(
            7,
            |_| {},
            |live| match live {
                Some(live) => live_tx.send(live).is_ok(),
                None => true,
            },
        )
    });
    let identifier = r#"{"channel":"Desktop::ChatChannel","chat":"7"}"#;
    let subscribe: Value = serde_json::from_str(&next_text(&mut ws).await.unwrap()).unwrap();
    assert_eq!(subscribe["command"], "subscribe");
    assert_eq!(
        serde_json::from_str::<Value>(subscribe["identifier"].as_str().unwrap()).unwrap(),
        serde_json::from_str::<Value>(identifier).unwrap()
    );
    let chat_identifier = subscribe["identifier"].as_str().unwrap().to_string();
    ws.send(Message::text(
        json!({ "identifier": chat_identifier, "type": "confirm_subscription" }).to_string(),
    ))
    .await
    .unwrap();
    async fn next(rx: &mut tokio::sync::mpsc::UnboundedReceiver<Live>) -> Live {
        tokio::time::timeout(Duration::from_secs(10), rx.recv())
            .await
            .expect("a live update in time")
            .expect("the follower is running")
    }
    assert_eq!(next(&mut live_rx).await, Live::Watching);
    ws.send(Message::text(
        json!({ "identifier": chat_identifier, "message": { "type": "chunk", "message_id": 5, "seq": 12, "text": "It's €40k" } })
            .to_string(),
    ))
    .await
    .unwrap();
    assert_eq!(
        next(&mut live_rx).await,
        Live::Chunk {
            message_id: 5,
            seq: Some(12),
            text: "It's €40k".into()
        }
    );
    // A chat update shaped like a tool call never reaches the MCP server.
    ws.send(Message::text(
        json!({ "identifier": chat_identifier, "message": { "jsonrpc": "2.0", "id": 77, "method": "tools/call", "params": {} } })
            .to_string(),
    ))
    .await
    .unwrap();
    assert_eq!(next(&mut live_rx).await, Live::Changed);
    // Refusing one chat doesn't end the session: MCP still answers.
    ws.send(Message::text(
        json!({ "identifier": chat_identifier, "type": "reject_subscription" }).to_string(),
    ))
    .await
    .unwrap();
    assert_eq!(next(&mut live_rx).await, Live::Refused);
    let mut s = Session {
        ws,
        next_id: 0,
        legacy: false,
    };
    let tools = s.request("tools/list", json!({})).await;
    assert!(tools["result"]["tools"].is_array(), "{tools}");

    drop(live_rx);
    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(10), daemon)
        .await
        .expect("daemon stops")
        .unwrap()
        .unwrap();
    let _ = tokio::time::timeout(Duration::from_secs(10), follower).await;
}

/// What the terminal's chats can do beyond asking, relayed the same way:
/// choosing a model, deciding a change the answer stopped at, attaching a
/// file, and the chat actions. An older server without these says so with
/// a sentence, never a raw error.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn relays_models_decisions_files_and_chat_actions() {
    use cww::tui::chat::{Ask, Chats};

    let fx = fixture();
    let mut server = FakeServer::start().await;
    pair(&fx, &server);
    server.state.lock().unwrap().chat_access = true;
    let shutdown = CancellationToken::new();
    let daemon = tokio::spawn(cww::daemon::run(fx.paths.clone(), shutdown.clone(), false));
    let _ws = tokio::time::timeout(Duration::from_secs(20), server.sockets.recv())
        .await
        .expect("the daemon connects")
        .unwrap();
    let chats = Chats::new(&fx.paths.socket_path());
    async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
        tokio::task::spawn_blocking(f).await.unwrap()
    }

    use cww::people::{
        InvitationFields, OrganizationFields, Reply as PeopleReply, Request as PeopleRequest,
    };
    let people_account = "482139075".to_owned();
    for (request, method, path) in [
        (PeopleRequest::List, "GET", "/desktop/people"),
        (
            PeopleRequest::Organization {
                account: people_account.clone(),
                fields: OrganizationFields {
                    name: "Northwind updated".into(),
                    policies: [("connector_changes".into(), false)].into(),
                },
            },
            "PATCH",
            "/desktop/organization",
        ),
        (
            PeopleRequest::Role {
                account: people_account.clone(),
                id: 2,
                role: "guest".into(),
            },
            "PATCH",
            "/desktop/people/2/role",
        ),
        (
            PeopleRequest::Invite {
                account: people_account.clone(),
                fields: InvitationFields {
                    email: "invited@example.com".into(),
                    role: "guest".into(),
                    project_ids: vec![71],
                },
            },
            "POST",
            "/desktop/invitations",
        ),
        (
            PeopleRequest::Withdraw {
                account: people_account.clone(),
                id: 5,
            },
            "DELETE",
            "/desktop/invitations/5",
        ),
        (
            PeopleRequest::ResetJoinLink {
                account: people_account.clone(),
            },
            "DELETE",
            "/desktop/join_code",
        ),
        (
            PeopleRequest::Remove {
                account: people_account.clone(),
                id: 2,
            },
            "DELETE",
            "/desktop/people/2",
        ),
        (
            PeopleRequest::Remove {
                account: people_account.clone(),
                id: 1,
            },
            "DELETE",
            "/desktop/people/1",
        ),
    ] {
        let c = chats.clone();
        let reply = blocking(move || c.people(request)).await.unwrap();
        assert_eq!(
            matches!(reply, PeopleReply::Left { left: true, .. }),
            path == "/desktop/people/1"
        );
        let sent = server
            .state
            .lock()
            .unwrap()
            .workspace_requests
            .last()
            .unwrap()
            .clone();
        assert_eq!(sent["method"], method);
        assert_eq!(sent["path"], path);
        if method != "GET" {
            assert_eq!(sent["body"]["account"], people_account);
        }
        if path == "/desktop/organization" {
            assert_eq!(sent["body"]["organization"]["connector_changes"], false);
        }
        if path == "/desktop/invitations" {
            assert_eq!(sent["body"]["invitation"]["project_ids"], json!([71]));
        }
        if path.ends_with("/role") {
            assert_eq!(sent["body"]["role"], "guest");
        }
    }
    let c = chats.clone();
    assert_eq!(
        blocking(move || c.people(PeopleRequest::ResetJoinLink {
            account: "918273645".into()
        }))
        .await
        .unwrap_err()
        .code,
        "stale_account"
    );

    use cww::schedules::{Fields, Reply as ScheduleReply, Request as ScheduleRequest};
    let account_id = "482139075".to_owned();
    let fields = Fields {
        name: "Morning briefing".into(),
        prompt: "Summarize Q4".into(),
        repeats: "repeat".into(),
        frequency: "weekday".into(),
        at: "08:30".into(),
        time_zone: "Europe/Berlin".into(),
        ..Fields::default()
    };
    for (request, method, path) in [
        (ScheduleRequest::List, "GET", "/desktop/schedules"),
        (ScheduleRequest::New, "GET", "/desktop/schedules/new"),
        (
            ScheduleRequest::Edit { id: 42 },
            "GET",
            "/desktop/schedules/42/edit",
        ),
        (
            ScheduleRequest::Create {
                account: account_id.clone(),
                fields: fields.clone(),
            },
            "POST",
            "/desktop/schedules",
        ),
        (
            ScheduleRequest::Update {
                account: account_id.clone(),
                id: 42,
                fields: fields.clone(),
            },
            "PATCH",
            "/desktop/schedules/42",
        ),
        (
            ScheduleRequest::Pause {
                account: account_id.clone(),
                id: 42,
            },
            "POST",
            "/desktop/schedules/42/pause",
        ),
        (
            ScheduleRequest::Resume {
                account: account_id.clone(),
                id: 42,
            },
            "DELETE",
            "/desktop/schedules/42/pause",
        ),
        (
            ScheduleRequest::Delete {
                account: account_id.clone(),
                id: 42,
            },
            "DELETE",
            "/desktop/schedules/42",
        ),
        (
            ScheduleRequest::Run {
                account: account_id.clone(),
                id: 42,
            },
            "POST",
            "/desktop/schedules/42/run",
        ),
    ] {
        let c = chats.clone();
        let reply = blocking(move || c.schedules(request)).await.unwrap();
        if path.ends_with("/run") {
            assert!(matches!(reply, ScheduleReply::Run { chat: 7, .. }));
        } else {
            assert!(matches!(reply, ScheduleReply::Page(_)));
        }
        let sent = server
            .state
            .lock()
            .unwrap()
            .workspace_requests
            .last()
            .unwrap()
            .clone();
        assert_eq!(sent["method"], method);
        assert_eq!(sent["path"], path);
        if method != "GET" {
            assert_eq!(sent["body"]["account"], account_id);
        }
        if method == "PATCH" {
            assert_eq!(sent["body"]["schedule"]["prompt"], "Summarize Q4");
        }
    }
    let c = chats.clone();
    let failure = blocking(move || {
        c.schedules(ScheduleRequest::Delete {
            account: "918273645".into(),
            id: 42,
        })
    })
    .await
    .unwrap_err();
    assert_eq!(failure.code, "stale_account");

    // Account settings travel through the daemon's device-bound HTTP client.
    use cww::account_settings::{Change, CopyFormat, Request as AccountRequest};
    let c = chats.clone();
    let account = blocking(move || c.account_settings(AccountRequest::Read))
        .await
        .unwrap();
    assert_eq!(account.account.id, "482139075");
    assert_eq!(account.profile.display_name, "Alex");
    let c = chats.clone();
    let saved = blocking(move || {
        c.account_settings(AccountRequest::Update {
            account: "482139075".into(),
            change: Change::Profile {
                full_name: "Alex Morgan".into(),
                display_name: "Morgan".into(),
            },
        })
    })
    .await
    .unwrap();
    assert_eq!(saved.profile.full_name, "Alex Morgan");
    let c = chats.clone();
    let saved = blocking(move || {
        c.account_settings(AccountRequest::Update {
            account: "482139075".into(),
            change: Change::CopyFormat {
                copy_answers_as: CopyFormat::Markdown,
            },
        })
    })
    .await
    .unwrap();
    assert_eq!(saved.copy_answers_as, CopyFormat::Markdown);
    let sent: Vec<_> = server
        .state
        .lock()
        .unwrap()
        .workspace_requests
        .iter()
        .filter(|r| r["path"] == "/desktop/account_settings")
        .cloned()
        .collect();
    assert_eq!(
        sent[1]["body"],
        json!({"account":"482139075","user":{"full_name":"Alex Morgan","display_name":"Morgan"}})
    );
    assert_eq!(
        sent[2]["body"],
        json!({"account":"482139075","user":{"copy_answers_as":"markdown"}})
    );
    let c = chats.clone();
    assert_eq!(
        blocking(move || c.account_settings(AccountRequest::Update {
            account: "918273645".into(),
            change: Change::CopyFormat {
                copy_answers_as: CopyFormat::Markdown
            }
        }))
        .await
        .unwrap_err()
        .code,
        "stale_account"
    );

    // Models, with the chat's own and a reason for one that can't be used.
    let c = chats.clone();
    let models = blocking(move || c.models()).await.unwrap();
    assert_eq!(models.default_model_id.as_deref(), Some("3"));
    assert_eq!(models.models.len(), 2);
    assert!(!models.models[1].selectable);
    assert_eq!(
        models.models[1].reason.as_deref(),
        Some("Upgrade to use it")
    );
    let c = chats.clone();
    let preferences = blocking(move || c.model_preferences()).await.unwrap();
    assert_eq!(preferences.preferred_model_id.as_deref(), Some("4"));
    assert_eq!(preferences.catalog.default_model_id.as_deref(), Some("3"));
    assert_eq!(preferences.account.id, "482139075");
    let c = chats.clone();
    let saved = blocking(move || c.update_model_preferences("482139075".into(), Some("4".into())))
        .await
        .unwrap();
    assert_eq!(saved.preferred_model_id.as_deref(), Some("4"));
    let c = chats.clone();
    assert_eq!(
        blocking(move || c.update_model_preferences("123456789".into(), None))
            .await
            .unwrap_err()
            .code,
        "stale_account"
    );
    let c = chats.clone();
    let reset = blocking(move || c.update_model_preferences("482139075".into(), None))
        .await
        .unwrap();
    assert_eq!(reset.preferred_model_id, None);
    let c = chats.clone();
    let list = blocking(move || c.list()).await.unwrap();
    assert_eq!(list.chats[0].model.as_ref().unwrap().name, "Claude Sonnet");
    assert!(list.chats[0].can(|can| can.retry));

    // A file, read by the client and uploaded by the daemon.
    let file = fx.base.join("notes.txt");
    std::fs::write(&file, "Q3 notes").unwrap();
    let c = chats.clone();
    let uploaded = blocking(move || c.upload(&file)).await.unwrap();
    assert_eq!(uploaded.signed_id, "signed-1");
    assert_eq!(
        server.state.lock().unwrap().uploads,
        [(
            "notes.txt".to_string(),
            "text/plain".to_string(),
            "Q3 notes".to_string()
        )]
    );

    // Asking with the model and the file; a model that can't be used says why.
    let c = chats.clone();
    blocking(move || {
        c.ask(&Ask {
            chat: None,
            text: "Summarize".into(),
            project: Some(5),
            model: Some("3".into()),
            web_search: Some(false),
            attachments: vec!["signed-1".into()],
            steer: None,
        })
    })
    .await
    .unwrap();
    assert_eq!(
        server.state.lock().unwrap().asked_with,
        [json!(["3", ["signed-1"], 5, false])]
    );
    let c = chats.clone();
    let refused = blocking(move || {
        c.ask(&Ask {
            chat: Some(7),
            text: "Again".into(),
            model: Some("4".into()),
            ..Ask::default()
        })
    })
    .await
    .unwrap_err();
    assert_eq!(refused.code, "model_unavailable");
    assert_eq!(refused.message, "That model isn't available on your plan");

    // Deciding a change, and the chat actions.
    let c = chats.clone();
    blocking(move || c.approve(7, 12, true)).await.unwrap();
    let c = chats.clone();
    blocking(move || c.deny(7, 12, Some("Use the Web team")))
        .await
        .unwrap();
    let c = chats.clone();
    blocking(move || c.retry(7, None)).await.unwrap();
    let c = chats.clone();
    let branch = blocking(move || c.branch(7, Some(3))).await.unwrap();
    assert_eq!(branch.number, 9);
    let c = chats.clone();
    let renamed = blocking(move || c.rename(7, "Budget")).await.unwrap();
    assert_eq!(renamed.title, "Budget");
    let c = chats.clone();
    let shared = blocking(move || c.share(7)).await.unwrap();
    assert_eq!(shared.url, format!("{}/shared/abc", server.origin));
    assert_eq!(shared.chat.share.unwrap().url, shared.url);
    let c = chats.clone();
    let unshared = blocking(move || c.unshare(7)).await.unwrap();
    assert_eq!(unshared.share, None);

    let c = chats.clone();
    let pinned = blocking(move || c.pin(7, true)).await.unwrap();
    assert_eq!(pinned.chats, vec![7]);
    let c = chats.clone();
    let history = blocking(move || c.history("budget & café".into(), Some("page+/=".into())))
        .await
        .unwrap();
    assert_eq!(history.total, 205);
    assert_eq!(history.items[0].chat.number, 7);
    assert_eq!(history.items[0].group, "Earlier");
    assert_eq!(history.items[0].age, "2 months ago");
    assert_eq!(history.next_cursor.as_deref(), Some("next-page"));
    use cww::projects::{
        Fields as ProjectFields, Reply as ProjectReply, Request as ProjectRequest,
    };
    let c = chats.clone();
    let projects = blocking(move || c.projects(ProjectRequest::List))
        .await
        .unwrap();
    assert!(
        matches!(projects, ProjectReply::List(index) if index.projects[0].number == 17 && index.projects[0].id == 81)
    );
    let c = chats.clone();
    let project = blocking(move || {
        c.projects(ProjectRequest::Show {
            project: 17,
            before: Some("page+/=".into()),
        })
    })
    .await
    .unwrap();
    assert!(matches!(project, ProjectReply::Page(page) if page.chats[0].chat.number == 7));
    let c = chats.clone();
    let form = blocking(move || c.projects(ProjectRequest::New))
        .await
        .unwrap();
    assert!(
        matches!(form, ProjectReply::Form(form) if form.project.is_none() && form.people[0].fixed)
    );
    let fields = ProjectFields {
        name: "Q4 & café".into(),
        description: "Team work".into(),
        all_access: true,
        user_ids: vec![1, 2],
    };
    for request in [
        ProjectRequest::Create {
            fields: fields.clone(),
        },
        ProjectRequest::Update {
            project: 17,
            fields,
        },
    ] {
        let c = chats.clone();
        let result = blocking(move || c.projects(request)).await.unwrap();
        assert!(matches!(result, ProjectReply::Page(page) if page.project.name == "Q4 & café"));
    }
    let c = chats.clone();
    let pins = blocking(move || {
        c.projects(ProjectRequest::Pin {
            project: 17,
            pinned: true,
        })
    })
    .await
    .unwrap();
    assert!(matches!(pins, ProjectReply::Pins(pins) if pins.projects == [81]));
    let c = chats.clone();
    let archived = blocking(move || {
        c.projects(ProjectRequest::Archive {
            project: 17,
            archived: true,
        })
    })
    .await
    .unwrap();
    assert!(matches!(archived, ProjectReply::Page(page) if page.project.archived));
    let c = chats.clone();
    assert_eq!(
        blocking(move || c.projects(ProjectRequest::Membership {
            project: 17,
            join: false
        }))
        .await
        .unwrap(),
        ProjectReply::Removed
    );
    let c = chats.clone();
    assert!(
        blocking(move || c.pin(7, false))
            .await
            .unwrap()
            .chats
            .is_empty()
    );
    let c = chats.clone();
    assert_eq!(
        blocking(move || c.move_to(7, Some(5)))
            .await
            .unwrap()
            .project
            .unwrap()
            .id,
        5
    );
    let c = chats.clone();
    assert!(
        blocking(move || c.move_to(7, None))
            .await
            .unwrap()
            .project
            .is_none()
    );

    // Answering a question from a tool's server, or declining it.
    let c = chats.clone();
    let missing = blocking(move || c.answer(7, 32, Some(json!({ "days": "30" }))))
        .await
        .unwrap_err();
    assert_eq!(missing.code, "invalid");
    assert_eq!(missing.message, "Environment is needed.");
    let c = chats.clone();
    blocking(move || {
        c.answer(
            7,
            32,
            Some(json!({ "environment": "production", "days": "30" })),
        )
    })
    .await
    .unwrap();
    let c = chats.clone();
    blocking(move || c.answer(7, 32, None)).await.unwrap();
    let c = chats.clone();
    blocking(move || c.decline(7, 32)).await.unwrap();

    // While an answer runs: a message after it, and taking one back; one
    // the answer took already is gone.
    let c = chats.clone();
    blocking(move || {
        c.ask(&Ask {
            chat: Some(7),
            text: "And Q4?".into(),
            steer: Some(false),
            ..Ask::default()
        })
    })
    .await
    .unwrap();
    let c = chats.clone();
    blocking(move || c.unqueue(7, 9)).await.unwrap();
    let c = chats.clone();
    let taken = blocking(move || c.unqueue(7, 10)).await.unwrap_err();
    assert_eq!(taken.code, "not_found");
    let c = chats.clone();
    blocking(move || c.delete(7)).await.unwrap();
    assert_eq!(
        server.state.lock().unwrap().decisions,
        [
            "approve 7 12 true",
            "deny 7 12 \"Use the Web team\"",
            "retry 7 null",
            "branch 7 3",
            "rename 7 \"Budget\"",
            "share 7",
            "unshare 7",
            "pin 7 POST",
            "pin 7 DELETE",
            "move 7 5",
            "private 7",
            "answer 7 32 {\"days\":\"30\",\"environment\":\"production\"}",
            "answer 7 32 null",
            "decline 7 32",
            "queue 7 \"And Q4?\" false",
            "unqueue 7 9",
            "delete 7",
        ]
    );

    // A file over the limit never leaves the computer.
    let big = fx.base.join("big.bin");
    std::fs::File::create(&big)
        .unwrap()
        .set_len(cww::tui::chat::MAX_UPLOAD_BYTES + 1)
        .unwrap();
    let c = chats.clone();
    let too_big = blocking(move || c.upload(&big)).await.unwrap_err();
    assert_eq!(too_big.code, "attachment_refused");
    assert_eq!(server.state.lock().unwrap().uploads.len(), 1);

    // An older server: a sentence for each, and chats without a model.
    server.state.lock().unwrap().old_api = true;
    let c = chats.clone();
    let error = blocking(move || c.schedules(ScheduleRequest::List))
        .await
        .unwrap_err();
    assert!(error.message.contains("can't manage schedules"));

    let c = chats.clone();
    let error = blocking(move || c.account_settings(AccountRequest::Read))
        .await
        .unwrap_err();
    assert!(
        error.message.contains("can't manage account settings"),
        "{}",
        error.message
    );

    let c = chats.clone();
    assert_eq!(
        blocking(move || c.projects(ProjectRequest::List))
            .await
            .unwrap_err()
            .code,
        "unsupported"
    );
    let c = chats.clone();
    let old = blocking(move || c.history(String::new(), None))
        .await
        .unwrap_err();
    assert_eq!(old.code, "unsupported");
    assert!(old.message.contains("full chat history"));
    let c = chats.clone();
    let old = blocking(move || c.models()).await.unwrap_err();
    assert_eq!(old.code, "unsupported");
    assert!(
        old.message.contains("doesn't let you pick a model"),
        "{}",
        old.message
    );
    let c = chats.clone();
    let old = blocking(move || c.retry(7, None)).await.unwrap_err();
    assert_eq!(old.code, "unsupported");
    assert!(old.message.contains("can't retry"), "{}", old.message);
    // A message while an answer runs: a server from before the queue
    // still says the chat is busy, and why it can't wait.
    let c = chats.clone();
    let busy = blocking(move || {
        c.ask(&Ask {
            chat: Some(7),
            text: "And Q4?".into(),
            steer: Some(true),
            ..Ask::default()
        })
    })
    .await
    .unwrap_err();
    assert_eq!(busy.code, "chat_busy");
    assert!(busy.message.contains("can't queue"), "{}", busy.message);
    let c = chats.clone();
    let old = blocking(move || c.unqueue(7, 9)).await.unwrap_err();
    assert_eq!(old.code, "unsupported");
    assert!(old.message.contains("queued messages"), "{}", old.message);
    let c = chats.clone();
    let list = blocking(move || c.list()).await.unwrap();
    assert_eq!(list.chats[0].model, None);
    assert_eq!(list.chats[0].can, None);

    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(10), daemon)
        .await
        .expect("daemon stops")
        .unwrap()
        .unwrap();
}

/// Workspace calls keep authentication in the daemon and use the exact Rails
/// verbs/parameters, including URL escaping for search and project context.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn relays_native_workspace_controls_with_device_authentication() {
    use cww::control::{Client, ControlRequest};
    use cww::workspace::{InstructionChange, Layer, ServiceKind};
    let fx = fixture();
    let mut server = FakeServer::start().await;
    pair(&fx, &server);
    server.state.lock().unwrap().chat_access = true;
    let shutdown = CancellationToken::new();
    let daemon = tokio::spawn(cww::daemon::run(fx.paths.clone(), shutdown.clone(), false));
    let _ws = tokio::time::timeout(Duration::from_secs(20), server.sockets.recv())
        .await
        .unwrap()
        .unwrap();
    let path = fx.paths.socket_path();
    tokio::task::spawn_blocking(move || {
        let chats = cww::tui::chat::Chats::new(&path);
        let page=chats.templates(cww::templates::Request::List {project:Some(17)}).unwrap();
        assert_eq!(page.project.unwrap().number,17);
        assert!(page.groups[0].templates[0].file.is_none());
        let directory=tempfile::tempdir().unwrap();
        let file=directory.path().join("letterhead.dotx");
        std::fs::write(&file,"synthetic office template").unwrap();
        let target=cww::templates::Target {account:"482139075".into(),project:Some(17),layer:Layer::Project,kind:"document".into()};
        let saved=chats.upload_template(target.clone(),&file).unwrap();
        assert_eq!(saved.groups[0].templates[0].file.as_ref().unwrap().name,"letterhead.dotx");
        assert_eq!(saved.notice.as_deref(),Some("Document template saved."));
        let mut stale=target.clone(); stale.account="918273645".into();
        assert_eq!(chats.upload_template(stale,&file).unwrap_err().code,"stale_account");
        // Neither an empty file nor a file exceeding the limit reaches multipart upload.
        std::fs::write(&file,[]).unwrap();
        assert_eq!(chats.upload_template(target.clone(),&file).unwrap_err().code,"attachment_refused");
        std::fs::File::create(&file).unwrap().set_len(cww::tui::chat::MAX_UPLOAD_BYTES+1).unwrap();
        assert_eq!(chats.upload_template(target.clone(),&file).unwrap_err().code,"attachment_refused");
        assert_eq!(chats.upload_template(target,directory.path()).unwrap_err().code,"attachment_refused");
        let removed=chats.templates(cww::templates::Request::Remove {account:"482139075".into(),project:Some(17),template:91}).unwrap();
        assert_eq!(removed.notice.as_deref(),Some("Document template removed."));
        assert!(removed.groups[0].templates[0].file.is_none());
        assert!(chats.workspace(Some(42)).unwrap().services.is_empty());
        assert!(chats.instructions(Some(42)).unwrap().memory.enabled);
        assert_eq!(
            chats
                .instruction_count("Hello\r\nworld".repeat(5_000))
                .unwrap(),
            7
        );
        assert!(chats.instruction_count("a".repeat(100_001)).is_err());
        assert!(
            chats
                .connectors("docs & files".into(), Some("files".into()))
                .unwrap()
                .connectors
                .is_empty()
        );
        assert!(
            chats
                .connector_handoff("google_workspace".into(), "read".into(), Some("new".into()))
                .unwrap()
                .starts_with("/482139075/")
        );
        chats.memory_preference(false).unwrap();
        chats.memory_forget(7).unwrap();
        chats.computer_remove(8).unwrap();
        let mut client = Client::connect(&path).unwrap().unwrap();
        client
            .call(&ControlRequest::ServicePause {
                kind: ServiceKind::Connector,
                key: "google_workspace".into(),
                paused: true,
            })
            .unwrap();
        client
            .call(&ControlRequest::ServicePause {
                kind: ServiceKind::Connector,
                key: "google_workspace".into(),
                paused: false,
            })
            .unwrap();
        client
            .call(&ControlRequest::InstructionUpdate {
                project: Some(42),
                layer: Layer::Project,
                change: InstructionChange::Edit {
                    body: "Release on Monday\n".repeat(2_000),
                },
            })
            .unwrap();
        client
            .call(&ControlRequest::InstructionUpdate {
                project: None,
                layer: Layer::Personal,
                change: InstructionChange::Restore { revision_id: 19 },
            })
            .unwrap();
        assert_eq!(client.call(&ControlRequest::NotificationPreferences).unwrap()["account"]["id"], "482139075");
        client.call(&ControlRequest::NotificationPreferencesUpdate {
            preferences: json!({ "account": "482139075", "chat_notifications": {"answered": {"push": false}} }),
        }).unwrap();
        assert!(client.call(&ControlRequest::NotificationBrowserLink).unwrap()["path"].as_str().unwrap().starts_with("/482139075/native/notification_browser_link?"));
    })
    .await
    .unwrap();
    let requests = server.state.lock().unwrap().workspace_requests.clone();
    assert_eq!(
        requests
            .iter()
            .map(|r| (r["method"].as_str().unwrap(), r["path"].as_str().unwrap()))
            .collect::<Vec<_>>(),
        vec![
            ("GET", "/desktop/new_chat?project_id=42"),
            ("GET", "/desktop/instructions?project_id=42"),
            ("POST", "/desktop/token_count"),
            ("GET", "/desktop/connectors?q=docs+%26+files&category=files"),
            ("POST", "/desktop/connector_handoff"),
            ("PATCH", "/desktop/memory_preference"),
            ("DELETE", "/desktop/memories/7"),
            ("DELETE", "/desktop/services/computer/8"),
            ("POST", "/desktop/services/connector/google_workspace/pause"),
            (
                "DELETE",
                "/desktop/services/connector/google_workspace/pause"
            ),
            ("PATCH", "/desktop/instructions/project"),
            ("PATCH", "/desktop/instructions/personal"),
            ("GET", "/desktop/notification_preferences"),
            ("PATCH", "/desktop/notification_preferences"),
            ("POST", "/desktop/notification_browser_link"),
        ]
    );
    assert_eq!(
        requests[2]["body"],
        json!({ "text": "Hello\r\nworld".repeat(5_000) })
    );
    assert_eq!(
        requests[4]["body"],
        json!({ "key": "google_workspace", "access": "read", "connection": "new" })
    );
    assert_eq!(
        requests[5]["body"],
        json!({ "user": { "remembers": false } })
    );
    assert_eq!(
        requests[10]["body"],
        json!({ "project_id": 42, "instruction": { "body": "Release on Monday\n".repeat(2_000) } })
    );
    assert_eq!(
        requests[11]["body"],
        json!({ "project_id": null, "revision_id": 19 })
    );
    assert_eq!(
        requests[13]["body"],
        json!({ "account": "482139075", "chat_notifications": {"answered": {"push": false}} })
    );
    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(10), daemon)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

/// The chat list stays current over the daemon's socket: one subscription
/// to the list's channel however many terminals watch it, its changes
/// relayed as they come, and a refused one asked again by the next watcher.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn keeps_the_chat_list_current_for_the_terminal() {
    use cww::tui::chat::{Chats, ListLive};

    let fx = fixture();
    let mut server = FakeServer::start().await;
    pair(&fx, &server);
    server.state.lock().unwrap().chat_access = true;
    let shutdown = CancellationToken::new();
    let daemon = tokio::spawn(cww::daemon::run(fx.paths.clone(), shutdown.clone(), false));
    let mut ws = tokio::time::timeout(Duration::from_secs(20), server.sockets.recv())
        .await
        .expect("the daemon connects")
        .unwrap();
    let chats = Chats::new(&fx.paths.socket_path());
    let identifier = r#"{"channel":"Desktop::ChatsChannel"}"#;

    type Closer = Arc<Mutex<Option<cww::control::Closer>>>;
    let watch = |chats: &Chats| {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let closer: Closer = Arc::default();
        let (c, held) = (chats.clone(), Arc::clone(&closer));
        let task = tokio::task::spawn_blocking(move || {
            c.follow_list(
                |c| *held.lock().unwrap() = c,
                |live| match live {
                    Some(live) => tx.send(live).is_ok(),
                    None => true,
                },
            )
        });
        (rx, task, closer)
    };
    let hang_up = |closer: &Closer| {
        if let Some(c) = closer.lock().unwrap().take() {
            c.close();
        }
    };
    /// The next change. A watcher that came before the tunnel's session
    /// started hears it's offline first.
    async fn next(rx: &mut tokio::sync::mpsc::UnboundedReceiver<ListLive>) -> ListLive {
        loop {
            let live = tokio::time::timeout(Duration::from_secs(10), rx.recv())
                .await
                .expect("a change in time")
                .expect("the watcher is running");
            if live != ListLive::Offline {
                return live;
            }
        }
    }
    async fn subscribed(ws: &mut WebSocketStream<TcpStream>) -> Value {
        serde_json::from_str(&next_text(ws).await.unwrap()).unwrap()
    }

    // The first watcher subscribes; the server refuses (chats were just
    // taken back, say).
    let (mut first, first_task, first_closer) = watch(&chats);
    let subscribe = subscribed(&mut ws).await;
    assert_eq!(subscribe["command"], "subscribe");
    assert_eq!(subscribe["identifier"], identifier);
    ws.send(Message::text(
        json!({ "identifier": identifier, "type": "reject_subscription" }).to_string(),
    ))
    .await
    .unwrap();
    assert_eq!(next(&mut first).await, ListLive::Refused);

    // The next watcher asks again, and this time it's confirmed.
    let (mut second, second_task, second_closer) = watch(&chats);
    assert_eq!(subscribed(&mut ws).await["identifier"], identifier);
    ws.send(Message::text(
        json!({ "identifier": identifier, "type": "confirm_subscription" }).to_string(),
    ))
    .await
    .unwrap();
    assert_eq!(next(&mut first).await, ListLive::Watching);
    assert_eq!(next(&mut second).await, ListLive::Watching);

    // Each change reaches every watcher, and none reaches the MCP server.
    let changes = [
        json!({ "event": "chat", "chat": { "number": 12, "title": "Started on the web", "state": "processing", "updated_at": "2026-10-02T09:05:00Z" } }),
        json!({ "event": "removed", "number": 7 }),
        json!({ "event": "projects", "projects": [{ "id": 7, "name": "Launch", "icon": "folder-simple", "hq": false, "all_access": false, "url": "https://x/projects/4" }] }),
        json!({ "event": "account", "account": { "name": "Plenty UG", "logo": null }, "user": { "name": "Carmine", "avatar": null }, "credits": { "left": 1180, "capacity": 5000, "running_low": false }, "locked_reason": null }),
        json!({ "jsonrpc": "2.0", "id": 77, "method": "tools/call", "params": {} }),
    ];
    for change in &changes {
        ws.send(Message::text(
            json!({ "identifier": identifier, "message": change }).to_string(),
        ))
        .await
        .unwrap();
    }
    for rx in [&mut first, &mut second] {
        let ListLive::Chat(chat) = next(rx).await else {
            panic!("a chat first");
        };
        assert_eq!((chat.number, chat.processing()), (12, true));
        assert_eq!(next(rx).await, ListLive::Removed(7));
        let ListLive::Projects(projects) = next(rx).await else {
            panic!("the projects");
        };
        assert_eq!(projects[0].name, "Launch");
        let ListLive::Account(account) = next(rx).await else {
            panic!("the account");
        };
        assert_eq!(account.credits.unwrap().left, 1180);
    }
    let mut s = Session {
        ws,
        next_id: 0,
        legacy: false,
    };
    let tools = s.request("tools/list", json!({})).await;
    assert!(tools["result"]["tools"].is_array(), "{tools}");

    // The last watcher gone, the daemon unsubscribes at once.
    hang_up(&first_closer);
    hang_up(&second_closer);
    let mut unsubscribed = false;
    for _ in 0..20 {
        let Some(text) = tokio::time::timeout(Duration::from_secs(10), next_text(&mut s.ws))
            .await
            .ok()
            .flatten()
        else {
            break;
        };
        let frame: Value = serde_json::from_str(&text).unwrap();
        if frame["command"] == "unsubscribe" && frame["identifier"] == identifier {
            unsubscribed = true;
            break;
        }
    }
    assert!(unsubscribed, "the daemon leaves the list's channel");

    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(10), daemon)
        .await
        .expect("daemon stops")
        .unwrap()
        .unwrap();
    let _ = tokio::time::timeout(Duration::from_secs(10), first_task).await;
    let _ = tokio::time::timeout(Duration::from_secs(10), second_task).await;
}

/// Logos and file-type icons come from the paired server through the
/// daemon: only images under /assets/, without the token, small, and never
/// through a redirect.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fetches_the_webs_images_for_clients() {
    use cww::tui::chat::Chats;

    let fx = fixture();
    let mut server = FakeServer::start().await;
    pair(&fx, &server);
    let shutdown = CancellationToken::new();
    let daemon = tokio::spawn(cww::daemon::run(fx.paths.clone(), shutdown.clone(), false));
    let _ws = tokio::time::timeout(Duration::from_secs(20), server.sockets.recv())
        .await
        .expect("the daemon connects")
        .unwrap();
    let chats = Chats::new(&fx.paths.socket_path());
    let fetch = |path: &'static str| {
        let c = chats.clone();
        tokio::task::spawn_blocking(move || c.asset(path))
    };

    let logo = fetch("/assets/providers/slack-0c9450af.svg")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(logo.content_type, "image/svg+xml");
    assert!(logo.bytes.starts_with(b"<svg"));
    for (path, code) in [
        ("/assets/missing.svg", "not_found"),
        ("/assets/big.png", "unreachable"),
        ("/assets/page.svg", "unsupported"),
        ("/assets/moved.svg", "unreachable"),
        ("/desktop/chats", "invalid"),
        ("/assets/../desktop/chats", "invalid"),
    ] {
        let failure = fetch(path).await.unwrap().unwrap_err();
        assert_eq!(failure.code, code, "{path}: {}", failure.message);
    }
    // A client that skips the check is refused by the daemon too.
    let refused = control_error(
        &fx.paths,
        ControlRequest::Asset {
            path: "/desktop/chats".into(),
        },
    )
    .await;
    assert!(refused.contains("isn't an image"), "{refused}");
    {
        let st = server.state.lock().unwrap();
        assert_eq!(st.assets_with_credentials, 0, "images go without the token");
        assert!(
            !st.log.iter().any(|l| l.contains("/desktop/chats")),
            "nothing but images was asked for: {:?}",
            st.log
        );
    }

    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(10), daemon)
        .await
        .expect("daemon stops")
        .unwrap()
        .unwrap();
}

/// Pair, sharing `docs` with changes allowed (`writable`) and a read-only
/// `ro` folder next to it.
fn pair_for_changes(fx: &Fixture, server: &FakeServer, writable: bool, limits: Option<Limits>) {
    pair(fx, server);
    let ro = fx.base.join("work/ro");
    std::fs::create_dir_all(&ro).unwrap();
    std::fs::write(ro.join("keep.md"), "keep\n").unwrap();
    let mut config = Config::load(&fx.paths).unwrap();
    config.roots[0].writable = writable;
    config.roots.push(Root {
        bots: Vec::new(),
        id: "ro".into(),
        label: "Read only".into(),
        path: ro,
        follow_symlinks: false,
        writable: false,
        commands: false,
        network: false,
        local_services: true,
        reach: Vec::new(),
        read_budget: None,
    });
    if let Some(limits) = limits {
        config.limits = limits;
    }
    config.save(&fx.paths).unwrap();
}

async fn connect(server: &mut FakeServer) -> Session {
    let ws = tokio::time::timeout(Duration::from_secs(20), server.sockets.recv())
        .await
        .expect("the daemon connects")
        .unwrap();
    Session {
        ws,
        next_id: 0,
        legacy: false,
    }
}

fn tool_names(tools: &Value) -> Vec<String> {
    tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect()
}

/// Every change tool over the wire, and every way out of a shared folder
/// a change could try. The trash lives under the test's own directory
/// (`Paths::under`), as `$XDG_DATA_HOME/Trash` would.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn changes_files_over_the_wire() {
    let fx = fixture();
    let mut server = FakeServer::start().await;
    pair_for_changes(&fx, &server, true, None);
    let docs = fx.base.join("work/docs");
    let outside = fx.base.join("outside");
    let trash = fx.paths.home_trash.clone().unwrap();

    let shutdown = CancellationToken::new();
    let daemon = tokio::spawn(cww::daemon::run(fx.paths.clone(), shutdown.clone(), false));
    let mut s = connect(&mut server).await;

    // The change tools are listed, with annotations the server can trust
    // to tell writes from destructive calls.
    let tools = s.request("tools/list", json!({})).await;
    assert_eq!(
        tool_names(&tools),
        [
            "roots",
            "search",
            "list",
            "read",
            "grep",
            "glob",
            "send_to_chat",
            "read_bytes",
            "create",
            "copy_from_chat",
            "write",
            "edit",
            "mkdir",
            "move",
            "delete",
            "create_document",
            "patch"
        ]
    );
    for tool in tools["result"]["tools"].as_array().unwrap() {
        let name = tool["name"].as_str().unwrap();
        let a = &tool["annotations"];
        assert_eq!(a["openWorldHint"], false, "{name}");
        let read_only = [
            "roots",
            "search",
            "list",
            "read",
            "grep",
            "glob",
            "send_to_chat",
            "read_bytes",
        ]
        .contains(&name);
        assert_eq!(a["readOnlyHint"], read_only, "{name}");
        let destructive = ["write", "move", "delete", "create_document"].contains(&name);
        assert_eq!(a["destructiveHint"], destructive, "{name}");
        assert_eq!(a["idempotentHint"], read_only || name == "mkdir", "{name}");
        assert_eq!(tool["inputSchema"]["additionalProperties"], false, "{name}");
    }
    let meta = |name: &str| {
        tools["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == name)
            .unwrap()["_meta"]["com.chatwithwork/writeWhen"]
            .clone()
    };
    assert_eq!(meta("write"), json!({ "mode": "append" }));
    assert_eq!(meta("move"), json!({ "replace": false }));
    assert_eq!(meta("delete"), Value::Null);
    assert_eq!(meta("create_document"), json!({ "replace": false }));
    let roots = s.call("roots", json!({})).await;
    assert_eq!(roots["structuredContent"]["roots"][0]["writable"], true);
    assert_eq!(roots["structuredContent"]["roots"][1]["writable"], false);

    // create, then a dry run of a replace with its diff, then the replace.
    let made = s
        .call(
            "create",
            json!({ "path": "docs:plans/q4.md", "content": "Q4: ship\n" }),
        )
        .await;
    assert_eq!(made["isError"], false, "{made}");
    assert_eq!(made["structuredContent"]["effect"], "created");
    assert_eq!(made["structuredContent"]["kind"], "file");
    assert_eq!(
        std::fs::read_to_string(docs.join("plans/q4.md")).unwrap(),
        "Q4: ship\n"
    );
    let preview = s
        .call(
            "write",
            json!({ "path": "docs:plans/q4.md", "content": "Q4: ship it\n", "dry_run": true }),
        )
        .await;
    let p = &preview["structuredContent"];
    assert_eq!(p["dry_run"], true);
    assert!(
        p["diff"]
            .as_str()
            .unwrap()
            .contains("-Q4: ship\n+Q4: ship it\n"),
        "{preview}"
    );
    let sha = p["previous"]["sha256"].as_str().unwrap().to_string();
    let replaced = s
        .call(
            "write",
            json!({ "path": "docs:plans/q4.md", "content": "Q4: ship it\n", "expected_sha256": sha }),
        )
        .await;
    assert_eq!(
        replaced["structuredContent"]["effect"], "replaced",
        "{replaced}"
    );
    assert_eq!(replaced["structuredContent"]["previous"]["in_trash"], true);
    let stale = s
        .call(
            "write",
            json!({ "path": "docs:plans/q4.md", "content": "x", "expected_sha256": sha }),
        )
        .await;
    assert_eq!(error_code(&stale), "conflict");

    // append, edit, mkdir.
    s.call(
        "write",
        json!({ "path": "docs:plans/q4.md", "content": "- hire\n", "mode": "append" }),
    )
    .await;
    let edited = s
        .call(
            "edit",
            json!({ "path": "docs:plans/q4.md", "old_text": "- hire", "new_text": "- hire two" }),
        )
        .await;
    assert_eq!(edited["structuredContent"]["effect"], "edited", "{edited}");
    assert_eq!(
        std::fs::read_to_string(docs.join("plans/q4.md")).unwrap(),
        "Q4: ship it\n- hire two\n"
    );
    let folder = s
        .call(
            "mkdir",
            json!({ "path": "docs:archive/2026", "parents": true }),
        )
        .await;
    assert_eq!(
        folder["structuredContent"]["effect"], "created_folder",
        "{folder}"
    );

    // move with and without replace, then delete.
    let moved = s
        .call(
            "move",
            json!({ "from": "docs:plans/q4.md", "to": "docs:archive/2026/q4.md" }),
        )
        .await;
    assert_eq!(
        moved["structuredContent"]["from"], "docs:plans/q4.md",
        "{moved}"
    );
    assert_eq!(
        moved["structuredContent"]["path"],
        "docs:archive/2026/q4.md"
    );
    std::fs::write(docs.join("plans/q4.md"), "newer\n").unwrap();
    let onto = s
        .call(
            "move",
            json!({ "from": "docs:plans/q4.md", "to": "docs:archive/2026/q4.md" }),
        )
        .await;
    assert_eq!(error_code(&onto), "exists");
    let replace = s
        .call(
            "move",
            json!({ "from": "docs:plans/q4.md", "to": "docs:archive/2026/q4.md", "replace": true }),
        )
        .await;
    assert_eq!(
        replace["structuredContent"]["previous"]["in_trash"], true,
        "{replace}"
    );
    let deleted = s.call("delete", json!({ "path": "docs:archive" })).await;
    assert_eq!(
        deleted["structuredContent"]["effect"], "trashed",
        "{deleted}"
    );
    assert_eq!(deleted["structuredContent"]["kind"], "dir");
    assert!(!docs.join("archive").exists());
    assert_eq!(
        std::fs::read_to_string(if cfg!(target_os = "macos") {
            trash.join("archive/2026/q4.md")
        } else {
            trash.join("files/archive/2026/q4.md")
        })
        .unwrap(),
        "newer\n"
    );
    #[cfg(not(target_os = "macos"))]
    {
        let record = std::fs::read_to_string(trash.join("info/archive.trashinfo")).unwrap();
        assert!(record.starts_with("[Trash Info]\nPath=/"), "{record}");
    }

    // Word and Excel documents, read back through `read`.
    let doc = s
        .call(
            "create_document",
            json!({ "path": "docs:report.docx", "content": "# Report\n\n- **Falcon** ships\n" }),
        )
        .await;
    assert_eq!(doc["structuredContent"]["effect"], "created", "{doc}");
    let text = s.call("read", json!({ "path": "docs:report.docx" })).await;
    assert!(
        text["structuredContent"]["text"]
            .as_str()
            .unwrap()
            .contains("Falcon ships"),
        "{text}"
    );
    let sheet = json!({ "path": "docs:budget.xlsx", "sheets": [
        { "name": "Budget", "header": true, "rows": [["Item", "Cost"], ["Falcon", 10.5], ["=2+2", null]] }
    ] });
    let book = s.call("create_document", sheet.clone()).await;
    assert_eq!(book["structuredContent"]["effect"], "created", "{book}");
    let text = s.call("read", json!({ "path": "docs:budget.xlsx" })).await;
    let text = text["structuredContent"]["text"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        text.contains("Falcon\t10.5") && text.contains("=2+2"),
        "{text}"
    );
    assert_eq!(
        error_code(&s.call("create_document", sheet.clone()).await),
        "exists"
    );
    let mut again = sheet.clone();
    again["replace"] = json!(true);
    let replaced_book = s.call("create_document", again).await;
    assert_eq!(
        replaced_book["structuredContent"]["effect"], "replaced",
        "{replaced_book}"
    );
    assert_eq!(
        replaced_book["structuredContent"]["previous"]["in_trash"],
        true
    );
    for (args, expected) in [
        (
            json!({ "path": "docs:deck.pptx", "content": "x" }),
            "invalid_argument",
        ),
        (
            json!({ "path": "docs:macro.docm", "content": "x" }),
            "invalid_argument",
        ),
        (
            json!({ "path": "docs:a.docx", "sheets": [] }),
            "invalid_argument",
        ),
        (
            json!({ "path": "docs:a.xlsx", "content": "x" }),
            "invalid_argument",
        ),
        (
            json!({ "path": "docs:a.xlsx", "sheets": [{ "name": "a/b", "rows": [] }] }),
            "invalid_argument",
        ),
        (
            json!({ "path": "ro:a.docx", "content": "x" }),
            "not_writable",
        ),
    ] {
        let result = s.call("create_document", args.clone()).await;
        assert_eq!(error_code(&result), expected, "{args}: {result}");
    }

    // Every way out of the folder, or around its rules, is refused.
    for (tool, args, expected) in [
        (
            "create",
            json!({ "path": "docs:../outside/x.txt", "content": "x" }),
            "invalid_path",
        ),
        (
            "create",
            json!({ "path": "/etc/x.txt", "content": "x" }),
            "invalid_path",
        ),
        (
            "create",
            json!({ "path": "docs:linked/x.txt", "content": "x" }),
            "denied",
        ),
        (
            "write",
            json!({ "path": "docs:escape.txt", "content": "x" }),
            "denied",
        ),
        (
            "write",
            json!({ "path": "docs:hardlink.txt", "content": "x" }),
            "denied",
        ),
        (
            "edit",
            json!({ "path": "docs:escape.txt", "old_text": "s", "new_text": "x" }),
            "denied",
        ),
        ("delete", json!({ "path": "docs:linked" }), "denied"),
        ("delete", json!({ "path": "docs:escape.txt" }), "denied"),
        (
            "write",
            json!({ "path": "docs:.env", "content": "x" }),
            "denied",
        ),
        (
            "create",
            json!({ "path": "docs:keys/id_ed25519", "content": "x" }),
            "denied",
        ),
        (
            "create",
            json!({ "path": "docs:.git/hooks/pre-commit", "content": "x" }),
            "denied",
        ),
        (
            "move",
            json!({ "from": "docs:.env", "to": "docs:env.txt" }),
            "denied",
        ),
        (
            "move",
            json!({ "from": "docs:notes.md", "to": "docs:.ssh/notes.md" }),
            "denied",
        ),
        (
            "move",
            json!({ "from": "docs:keys", "to": "docs:keys2" }),
            "denied",
        ),
        (
            "move",
            json!({ "from": "docs:notes.md", "to": "ro:notes.md" }),
            "not_writable",
        ),
        (
            "create",
            json!({ "path": "ro:new.md", "content": "x" }),
            "not_writable",
        ),
        ("delete", json!({ "path": "ro:keep.md" }), "not_writable"),
        (
            "create",
            json!({ "path": "docs:setup.exe", "content": "MZ" }),
            "not_changeable",
        ),
        (
            "create",
            json!({ "path": "docs:report.docx", "content": "x" }),
            "not_changeable",
        ),
        ("delete", json!({ "path": "docs:" }), "invalid_path"),
        (
            "write",
            json!({ "path": "docs:notes.md", "content": "x", "mode": "truncate" }),
            "invalid_argument",
        ),
        (
            "delete",
            json!({ "path": "docs:notes.md", "recursive": true }),
            "invalid_argument",
        ),
    ] {
        let result = s.call(tool, args.clone()).await;
        assert_eq!(error_code(&result), expected, "{tool} {args}: {result}");
    }
    assert_eq!(
        std::fs::read_to_string(outside.join("secret.txt")).unwrap(),
        "supersecret-outside Falcon\n"
    );
    assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 1);
    assert_eq!(
        std::fs::read_to_string(docs.join(".env")).unwrap(),
        "API_TOKEN=supersecret-env\n"
    );
    assert!(docs.join("keys/id_rsa").exists());

    // Nothing the server got names a local path or the trash.
    let everything = format!("{made}{replaced}{moved}{replace}{deleted}");
    assert!(
        !everything.contains(&fx.base.display().to_string()),
        "{everything}"
    );

    // The audit log has each change with its effect, and where the trashed
    // copy went (locally only).
    let audit = std::fs::read_to_string(fx.paths.audit_file()).unwrap();
    let entries: Vec<Value> = audit
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let find = |tool: &str, effect: &str| {
        entries
            .iter()
            .find(|e| e["tool"] == tool && e["effect"] == effect && e["dry_run"] != true)
            .unwrap_or_else(|| panic!("no {tool} {effect} in {audit}"))
            .clone()
    };
    let replaced_entry = find("write", "replaced");
    assert!(
        replaced_entry["trash"]
            .as_str()
            .unwrap()
            .starts_with(&trash.display().to_string())
    );
    assert_eq!(replaced_entry["written"], 12);
    let moved_entry = find("move", "moved");
    assert_eq!(moved_entry["path"], "docs:plans/q4.md");
    assert_eq!(moved_entry["to"], "docs:archive/2026/q4.md");
    assert_eq!(find("delete", "trashed")["path"], "docs:archive");
    assert!(
        entries
            .iter()
            .any(|e| e["tool"] == "write" && e["dry_run"] == true && e["effect"] == "replaced")
    );
    assert!(entries.iter().any(|e| e["tool"] == "create"
        && e["code"] == "not_writable"
        && e["decision"] == "denied"));

    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(10), daemon)
        .await
        .expect("daemon stops")
        .unwrap()
        .unwrap();
}

/// Explicit local change quotas remain available.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn changes_are_rate_limited() {
    let fx = fixture();
    let mut server = FakeServer::start().await;
    let limits = Limits {
        changes_per_minute: 2,
        ..Limits::default()
    };
    pair_for_changes(&fx, &server, true, Some(limits));
    let shutdown = CancellationToken::new();
    let daemon = tokio::spawn(cww::daemon::run(fx.paths.clone(), shutdown.clone(), false));
    let mut s = connect(&mut server).await;
    for n in 0..2 {
        let made = s
            .call(
                "create",
                json!({ "path": format!("docs:{n}.md"), "content": "x" }),
            )
            .await;
        assert_eq!(made["isError"], false, "{made}");
    }
    let third = s
        .call("create", json!({ "path": "docs:2.md", "content": "x" }))
        .await;
    assert_eq!(error_code(&third), "rate_limited");
    assert!(!fx.base.join("work/docs/2.md").exists());
    // Reads go on.
    let read = s.call("read", json!({ "path": "docs:0.md" })).await;
    assert_eq!(read["isError"], false, "{read}");
    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(10), daemon)
        .await
        .expect("daemon stops")
        .unwrap()
        .unwrap();
}

/// Upgrading a saved config must remove the old defaults too, not just
/// improve new installations. More than a day's former quota can run now.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn old_default_limits_do_not_interrupt_project_creation() {
    let fx = fixture();
    let mut server = FakeServer::start().await;
    pair_for_changes(
        &fx,
        &server,
        true,
        Some(Limits {
            calls_per_minute: 240,
            read_chars_per_chat_hour: 256_000,
            read_chars_per_hour: 10_000_000,
            changes_per_minute: 30,
            changes_per_day: 500,
            change_bytes_per_hour: 50 * 1024 * 1024,
            copy_bytes_per_hour: 100 * 1024 * 1024,
            ..Limits::default()
        }),
    );
    let shutdown = CancellationToken::new();
    let daemon = tokio::spawn(cww::daemon::run(fx.paths.clone(), shutdown.clone(), false));
    let mut s = connect(&mut server).await;
    for n in 0..510 {
        let made = s
            .call(
                "create",
                json!({
                    "path": format!("docs:source-{n}.txt"), "content": "project file"
                }),
            )
            .await;
        assert_eq!(made["isError"], false, "change {n}: {made}");
    }
    assert_eq!(
        std::fs::read_to_string(fx.base.join("work/docs/source-509.txt")).unwrap(),
        "project file"
    );
    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(10), daemon)
        .await
        .expect("daemon stops")
        .unwrap()
        .unwrap();
}

/// A dry run's diff shows the file as it is, so it counts against the read
/// budget like a read, and stops when the budget is used up.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dry_run_diffs_count_as_reads() {
    let fx = fixture();
    let mut server = FakeServer::start().await;
    let limits = Limits {
        read_chars_per_chat_hour: 200,
        ..Limits::default()
    };
    pair_for_changes(&fx, &server, true, Some(limits));
    let secret: String = (0..40).map(|n| format!("line {n}\n")).collect();
    std::fs::write(fx.base.join("work/docs/long.md"), &secret).unwrap();
    let shutdown = CancellationToken::new();
    let daemon = tokio::spawn(cww::daemon::run(fx.paths.clone(), shutdown.clone(), false));
    let mut s = connect(&mut server).await;
    let dry = s
        .call(
            "write",
            json!({ "path": "docs:long.md", "content": "", "dry_run": true }),
        )
        .await;
    assert_eq!(dry["isError"], false, "{dry}");
    let diff = dry["structuredContent"]["diff"].as_str().unwrap();
    assert!(diff.chars().count() <= 200, "{diff}");
    assert!(!diff.contains("line 39"), "{diff}");
    // The budget is spent: the next look is refused, as a read would be.
    let again = s
        .call(
            "edit",
            json!({
                "path": "docs:long.md",
                "old_text": "line 1\n",
                "new_text": "x\n",
                "dry_run": true
            }),
        )
        .await;
    assert_eq!(error_code(&again), "rate_limited");
    let read = s.call("read", json!({ "path": "docs:long.md" })).await;
    assert_eq!(error_code(&read), "rate_limited");
    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(10), daemon)
        .await
        .expect("daemon stops")
        .unwrap()
        .unwrap();
}

/// Only this computer turns changes on, over the control channel; the
/// tools appear on the next connection and go away with the switch.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn allowing_changes_is_a_local_switch() {
    let fx = fixture();
    let mut server = FakeServer::start().await;
    pair_for_changes(&fx, &server, false, None);
    let shutdown = CancellationToken::new();
    let daemon = tokio::spawn(cww::daemon::run(fx.paths.clone(), shutdown.clone(), false));
    let mut s = connect(&mut server).await;
    let tools = s.request("tools/list", json!({})).await;
    assert_eq!(
        tool_names(&tools),
        [
            "roots",
            "search",
            "list",
            "read",
            "grep",
            "glob",
            "send_to_chat",
            "read_bytes"
        ]
    );
    let refused = s
        .request(
            "tools/call",
            json!({ "name": "create", "arguments": { "path": "docs:x.md", "content": "x" } }),
        )
        .await;
    assert_eq!(refused["error"]["code"], -32602, "{refused}");

    let allowed = control(
        &fx.paths,
        ControlRequest::RootsWritable {
            root: "docs".into(),
            writable: true,
            i_know: false,
        },
    )
    .await;
    assert_eq!(allowed["root"]["writable"], true, "{allowed}");
    assert!(Config::load(&fx.paths).unwrap().roots[0].writable, "saved");
    let status = control(&fx.paths, ControlRequest::Status).await;
    assert_eq!(status["roots"][0]["writable"], true, "{status}");
    // The daemon reconnects so the server lists the new tools.
    let mut s = connect(&mut server).await;
    let tools = s.request("tools/list", json!({})).await;
    assert!(
        tool_names(&tools).contains(&"delete".to_string()),
        "{tools}"
    );
    let made = s
        .call("create", json!({ "path": "docs:x.md", "content": "x" }))
        .await;
    assert_eq!(made["isError"], false, "{made}");
    let ro = s
        .call("create", json!({ "path": "ro:x.md", "content": "x" }))
        .await;
    assert_eq!(error_code(&ro), "not_writable");

    control(
        &fx.paths,
        ControlRequest::RootsWritable {
            root: "docs".into(),
            writable: false,
            i_know: false,
        },
    )
    .await;
    let mut s = connect(&mut server).await;
    let tools = s.request("tools/list", json!({})).await;
    assert_eq!(
        tool_names(&tools),
        [
            "roots",
            "search",
            "list",
            "read",
            "grep",
            "glob",
            "send_to_chat",
            "read_bytes"
        ]
    );
    let log = control(&fx.paths, ControlRequest::AuditTail { lines: Some(200) }).await;
    let events: Vec<&str> = log["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["event"].as_str().unwrap())
        .collect();
    assert!(
        events.contains(&"root_changes_allowed") && events.contains(&"root_changes_stopped"),
        "{events:?}"
    );
    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(10), daemon)
        .await
        .expect("daemon stops")
        .unwrap()
        .unwrap();
}

/// A folder that allows commands says so to the server and in the status,
/// on every platform: the model runs commands only where `roots` says it may.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_folder_that_allows_commands_says_so_everywhere() {
    let fx = fixture();
    let mut server = FakeServer::start().await;
    pair_for_changes(&fx, &server, true, None);
    let mut config = Config::load(&fx.paths).unwrap();
    config.roots[0].commands = true;
    config.roots[0].network = true;
    config.save(&fx.paths).unwrap();
    let shutdown = CancellationToken::new();
    let daemon = tokio::spawn(cww::daemon::run(fx.paths.clone(), shutdown.clone(), false));
    let mut s = connect(&mut server).await;

    let tools = s.request("tools/list", json!({})).await;
    assert!(tool_names(&tools).contains(&"run".to_string()), "{tools}");
    let roots = s.call("roots", json!({})).await;
    let roots = &roots["structuredContent"]["roots"];
    assert_eq!(roots[0]["allows_commands"], true, "{roots}");
    assert_eq!(roots[0]["network"], true, "{roots}");
    assert!(roots[1].get("allows_commands").is_none(), "{roots}");
    let status = control(&fx.paths, ControlRequest::Status).await;
    assert_eq!(status["roots"][0]["allows_commands"], true, "{status}");

    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(10), daemon)
        .await
        .expect("daemon stops")
        .unwrap()
        .unwrap();
}

/// A bot's chat reaches only the folders this computer lends it, and only
/// this computer lends them, over the control channel.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_bot_reaches_only_the_folders_lent_to_it() {
    let fx = fixture();
    let mut server = FakeServer::start().await;
    pair_for_changes(&fx, &server, true, None);
    let shutdown = CancellationToken::new();
    let daemon = tokio::spawn(cww::daemon::run(fx.paths.clone(), shutdown.clone(), false));
    let mut s = connect(&mut server).await;

    let roots = s.bot_call("roots", json!({}), "42").await;
    assert_eq!(roots["structuredContent"]["roots"], json!([]), "{roots}");
    let search = s.bot_call("search", json!({ "query": "keep" }), "42").await;
    assert_eq!(error_code(&search), "not_lent");
    let search = s
        .bot_call("search", json!({ "query": "keep", "root": null }), "42")
        .await;
    assert_eq!(error_code(&search), "not_lent", "a null root is no root");
    let read = s
        .bot_call("read", json!({ "path": "ro:keep.md" }), "42")
        .await;
    assert_eq!(error_code(&read), "not_lent");
    let person = s.call("read", json!({ "path": "ro:keep.md" })).await;
    assert_eq!(
        person["isError"], false,
        "a person's call reaches every shared folder"
    );

    let lent = control(
        &fx.paths,
        ControlRequest::RootsBot {
            root: "ro".into(),
            bot: "42".into(),
            name: Some("Issue fixer".into()),
            lent: true,
            unattended: false,
        },
    )
    .await;
    assert_eq!(lent["root"]["bots"][0]["id"], "42", "{lent}");
    assert_eq!(
        Config::load(&fx.paths).unwrap().roots[1].bots[0].name,
        "Issue fixer",
        "saved"
    );

    let mut s = connect_or_keep(&mut server, s).await;
    let roots = s.bot_call("roots", json!({}), "42").await;
    let listed = roots["structuredContent"]["roots"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(listed.len(), 1, "{roots}");
    assert_eq!(listed[0]["id"], "ro");
    assert_eq!(listed[0]["unattended"], false);
    let read = s
        .bot_call("read", json!({ "path": "ro:keep.md" }), "42")
        .await;
    assert_eq!(read["isError"], false, "{read}");
    let other = s
        .bot_call("read", json!({ "path": "ro:keep.md" }), "7")
        .await;
    assert_eq!(
        error_code(&other),
        "not_lent",
        "another bot doesn't reach it"
    );
    let docs = s
        .bot_call(
            "create",
            json!({ "path": "docs:x.md", "content": "x" }),
            "42",
        )
        .await;
    assert_eq!(error_code(&docs), "not_lent");

    let log = control(&fx.paths, ControlRequest::AuditTail { lines: Some(200) }).await;
    let entries = log["entries"].as_array().unwrap();
    assert!(
        entries.iter().any(|e| e["event"] == "root_bot_lent"),
        "{log}"
    );
    assert!(
        entries
            .iter()
            .any(|e| e["code"] == "not_lent" && e["detail"] == "for bot 42"),
        "{log}"
    );
    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(10), daemon)
        .await
        .expect("daemon stops")
        .unwrap()
        .unwrap();
}

/// A bot allowed this computer's Claude Code sign-in sees it's ready in
/// `roots`, and its commands get it where Claude Code keeps it, with the
/// tokens' text taken out of what they print; a person's commands and
/// another bot's get nothing.
/// The setup's check over the control socket starts a run as the bot does.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_bots_claude_code_runs_get_the_sign_in_and_never_print_it() {
    if !command_sandbox_works() {
        return;
    }
    const TOKEN: &str = "sk-ant-oat01-e2eTOKENe2etoken0123456789abcdefghijklmnopqrs";
    let fx = fixture();
    // The person's own Claude Code sign-in, where Claude Code keeps it.
    let home = fx.paths.person_home.clone().unwrap();
    std::fs::create_dir_all(home.join(".claude")).unwrap();
    std::fs::write(
        home.join(".claude/.credentials.json"),
        json!({ "claudeAiOauth": { "accessToken": TOKEN } }).to_string(),
    )
    .unwrap();
    let mut server = FakeServer::start().await;
    pair_for_changes(&fx, &server, true, None);
    let install = fx.base.join("claude-install");
    std::fs::create_dir_all(&install).unwrap();
    let program = install.join("claude");
    std::fs::write(
        &program,
        "#!/bin/sh\necho \"claude with $(cat \"$HOME/.claude/.credentials.json\")\"\n",
    )
    .unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let mut config = Config::load(&fx.paths).unwrap();
    config.roots[0].commands = true;
    config.roots[0].network = true;
    config.roots[0].bots.push(cww::config::BotLoan {
        id: "42".into(),
        name: "Issue fixer".into(),
        unattended: false,
        claude_code: true,
        codex: false,
        opencode: false,
        gemini: false,
        pi: false,
        owners: Vec::new(),
    });
    config.coding.claude = Some(program);
    config.save(&fx.paths).unwrap();

    let shutdown = CancellationToken::new();
    let daemon = tokio::spawn(cww::daemon::run(fx.paths.clone(), shutdown.clone(), false));
    let mut s = connect(&mut server).await;

    // Claude Code needs the network; where the sandbox can't give one (CI's
    // Ubuntu refuses network namespaces), there's nothing to check.
    let probe = s
        .call("run", json!({ "command": "true", "path": "docs:" }))
        .await;
    if probe["structuredContent"]["state"] == "failed" {
        eprintln!("no network for commands here");
        shutdown.cancel();
        let _ = tokio::time::timeout(Duration::from_secs(10), daemon).await;
        return;
    }

    let roots = s.bot_call("roots", json!({}), "42").await;
    let coding = &roots["structuredContent"]["roots"][0]["coding"];
    assert_eq!(coding["claude_code"], "ready", "{roots}");
    assert!(!roots.to_string().contains("e2eTOKEN"));

    let ran = s
        .bot_call("run", json!({ "command": "claude", "path": "docs:" }), "42")
        .await;
    let out = ran["structuredContent"]["stdout"]
        .as_str()
        .unwrap_or_default();
    let expected = r#"claude with {"claudeAiOauth":{"accessToken":"[claude-code-token]"}}"#;
    assert_eq!(out.trim(), expected, "{ran}");
    assert!(!ran.to_string().contains("e2eTOKEN"), "{ran}");

    let mine = s
        .call(
            "run",
            json!({ "command": "cat \"$HOME/.claude/.credentials.json\"; echo x", "path": "docs:" }),
        )
        .await;
    assert_eq!(
        mine["structuredContent"]["stdout"].as_str().unwrap().trim(),
        "x",
        "{mine}"
    );

    let started = control(
        &fx.paths,
        ControlRequest::CodingCheck {
            root: "docs".into(),
            dir: String::new(),
            command: "claude".into(),
            bot: Some("42".into()),
        },
    )
    .await;
    let id = started["id"].as_str().unwrap().to_string();
    let deadline = Instant::now() + Duration::from_secs(30);
    let text = loop {
        let output = control(
            &fx.paths,
            ControlRequest::CommandOutput {
                run: id.clone(),
                offset: 0,
                max: None,
            },
        )
        .await;
        if output["done"] == true {
            break output["text"].as_str().unwrap().to_string();
        }
        assert!(Instant::now() < deadline, "the check didn't end");
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert_eq!(text.trim(), expected);

    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(10), daemon)
        .await
        .expect("daemon stops")
        .unwrap()
        .unwrap();
}

/// A bot's command starts without anyone approving it only where this
/// computer said so for that bot and folder.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_bots_unattended_commands_need_this_computers_yes() {
    if !command_sandbox_works() {
        return;
    }
    let fx = fixture();
    let mut server = FakeServer::start().await;
    pair_for_changes(&fx, &server, true, None);
    let mut config = Config::load(&fx.paths).unwrap();
    config.roots[0].commands = true;
    config.save(&fx.paths).unwrap();
    let shutdown = CancellationToken::new();
    let daemon = tokio::spawn(cww::daemon::run(fx.paths.clone(), shutdown.clone(), false));
    let s = connect(&mut server).await;

    let lend = |unattended| ControlRequest::RootsBot {
        root: "docs".into(),
        bot: "42".into(),
        name: None,
        lent: true,
        unattended,
    };
    control(&fx.paths, lend(false)).await;
    let mut s = connect_or_keep(&mut server, s).await;
    let refused = s
        .unattended_run(json!({ "command": "true", "path": "docs:" }), "42")
        .await;
    assert_eq!(error_code(&refused), "needs_approval", "{refused}");

    control(&fx.paths, lend(true)).await;
    let mut s = connect_or_keep(&mut server, s).await;
    let ran = s
        .unattended_run(json!({ "command": "true", "path": "docs:" }), "42")
        .await;
    assert_eq!(ran["isError"], false, "{ran}");

    let run = ran["structuredContent"]["id"].as_str().unwrap().to_string();
    let own = s.bot_call("run_status", json!({ "run": run }), "42").await;
    assert_eq!(own["isError"], false, "{own}");
    let other = s.bot_call("run_status", json!({ "run": run }), "7").await;
    assert_eq!(
        error_code(&other),
        "not_lent",
        "another bot can't follow it"
    );
    let stop = s.bot_call("run_stop", json!({ "run": run }), "7").await;
    assert_eq!(error_code(&stop), "not_lent", "or stop it");

    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(10), daemon)
        .await
        .expect("daemon stops")
        .unwrap()
        .unwrap();
}

/// A coding bot asks for Claude Code in a folder lent to it, never listed
/// and never granted by the server: the person answers on this computer,
/// Allow gives that loan `claude_code`, and the bot's `roots` then says
/// ready. Deny gives nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_coding_bot_asks_and_only_this_computer_allows_claude_code() {
    let fx = fixture();
    // A real installation on PATH also checks the fixture's sign-in.
    signed_in_claude_fixture(&fx);
    let mut server = FakeServer::start().await;
    pair_for_changes(&fx, &server, true, None);
    let mut config = Config::load(&fx.paths).unwrap();
    config.roots[0].commands = true;
    config.roots[0].network = true;
    config.save(&fx.paths).unwrap();
    let shutdown = CancellationToken::new();
    let daemon = tokio::spawn(cww::daemon::run(fx.paths.clone(), shutdown.clone(), false));
    let s = connect(&mut server).await;
    control(
        &fx.paths,
        ControlRequest::RootsBot {
            root: "docs".into(),
            bot: "42".into(),
            name: Some("Issue fixer".into()),
            lent: true,
            unattended: false,
        },
    )
    .await;
    let mut s = connect_or_keep(&mut server, s).await;
    let tools = s.request("tools/list", json!({})).await;
    assert!(!tool_names(&tools).contains(&"ask_claude_code".to_string()));
    let roots = s.bot_call("roots", json!({}), "42").await;
    assert_eq!(
        roots["structuredContent"]["roots"][0]["coding"]["claude_code"], "not_allowed",
        "{roots}"
    );

    let mine = s.call("ask_claude_code", json!({ "root": "docs" })).await;
    assert_eq!(error_code(&mine), "not_lent", "only a bot asks");
    let asked = s
        .bot_call("ask_claude_code", json!({ "root": "docs" }), "42")
        .await;
    assert_eq!(
        asked["structuredContent"],
        json!({ "status": "asked" }),
        "{asked}"
    );
    let status = control(&fx.paths, ControlRequest::Status).await;
    let asks = status["unattended_asks"].as_array().unwrap();
    assert_eq!(asks.len(), 1, "{status}");
    assert_eq!(asks[0]["kind"], "claude_code");
    assert_eq!(asks[0]["name"], "Issue fixer");

    let answer = |allow| ControlRequest::RootsUnattendedAnswer {
        root: "docs".into(),
        bot: "42".into(),
        allow,
        kind: cww::unattended_asks::AskKind::ClaudeCode,
        asked_at: None,
    };
    control(&fx.paths, answer(false)).await;
    let status = control(&fx.paths, ControlRequest::Status).await;
    assert_eq!(status["unattended_asks"], json!([]), "Deny drops it");
    assert!(!Config::load(&fx.paths).unwrap().roots[0].bots[0].claude_code);

    s.bot_call("ask_claude_code", json!({ "root": "docs" }), "42")
        .await;
    control(&fx.paths, answer(true)).await;
    let config = Config::load(&fx.paths).unwrap();
    assert!(config.roots[0].bots[0].claude_code);
    assert!(!config.roots[0].bots[0].unattended, "nothing else");
    let mut s = connect_or_keep(&mut server, s).await;
    let roots = s.bot_call("roots", json!({}), "42").await;
    assert_eq!(
        roots["structuredContent"]["roots"][0]["coding"]["claude_code"], "ready",
        "{roots}"
    );
    let already = s
        .bot_call("ask_claude_code", json!({ "root": "docs" }), "42")
        .await;
    assert_eq!(already["structuredContent"], json!({ "status": "already" }));

    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(10), daemon)
        .await
        .expect("daemon stops")
        .unwrap()
        .unwrap();
}

/// A bot can only ask for unattended commands; the person answers on this
/// computer, and Allow does what sharing with `unattended: true` does.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_bot_asks_and_only_this_computer_allows_unattended_commands() {
    let fx = fixture();
    let mut server = FakeServer::start().await;
    pair_for_changes(&fx, &server, true, None);
    let mut config = Config::load(&fx.paths).unwrap();
    config.roots[0].commands = true;
    config.save(&fx.paths).unwrap();
    let shutdown = CancellationToken::new();
    let daemon = tokio::spawn(cww::daemon::run(fx.paths.clone(), shutdown.clone(), false));
    let s = connect(&mut server).await;

    control(
        &fx.paths,
        ControlRequest::RootsBot {
            root: "docs".into(),
            bot: "42".into(),
            name: Some("Issue fixer".into()),
            lent: true,
            unattended: false,
        },
    )
    .await;
    let mut s = connect_or_keep(&mut server, s).await;
    let tools = s.request("tools/list", json!({})).await;
    assert!(
        !tool_names(&tools).contains(&"ask_unattended".to_string()),
        "never listed"
    );

    let asked = s
        .bot_call("ask_unattended", json!({ "root": "docs" }), "42")
        .await;
    assert_eq!(
        asked["structuredContent"],
        json!({ "status": "asked" }),
        "{asked}"
    );
    let again = s
        .bot_call("ask_unattended", json!({ "root": "docs" }), "42")
        .await;
    assert_eq!(again["structuredContent"], json!({ "status": "asked" }));
    let other = s
        .bot_call("ask_unattended", json!({ "root": "ro" }), "42")
        .await;
    assert_eq!(error_code(&other), "not_lent");

    let status = control(&fx.paths, ControlRequest::Status).await;
    let asks = status["unattended_asks"].as_array().unwrap();
    assert_eq!(asks.len(), 1, "{status}");
    assert_eq!(asks[0]["folder"], "Work docs");
    assert_eq!(asks[0]["name"], "Issue fixer");
    assert!(
        !status["unattended_asks"]
            .to_string()
            .contains(&*fx.base.to_string_lossy())
    );

    let answer = |allow| ControlRequest::RootsUnattendedAnswer {
        root: "docs".into(),
        bot: "42".into(),
        allow,
        kind: Default::default(),
        asked_at: None,
    };
    control(&fx.paths, answer(false)).await;
    let status = control(&fx.paths, ControlRequest::Status).await;
    assert_eq!(status["unattended_asks"], json!([]), "Not now drops it");
    assert_eq!(status["roots"][0]["bots"][0]["unattended"], Value::Null);
    let refused = control_error(&fx.paths, answer(true)).await;
    assert!(refused.contains("isn't waiting"), "{refused}");

    s.bot_call("ask_unattended", json!({ "root": "docs" }), "42")
        .await;
    control(&fx.paths, answer(true)).await;
    let status = control(&fx.paths, ControlRequest::Status).await;
    assert_eq!(status["unattended_asks"], json!([]));
    let loan = &status["roots"][0]["bots"][0];
    assert_eq!(loan["unattended"], true, "{loan}");
    assert_eq!(loan["name"], "Issue fixer", "the loan keeps its name");

    let mut s = connect_or_keep(&mut server, s).await;
    let already = s
        .bot_call("ask_unattended", json!({ "root": "docs" }), "42")
        .await;
    assert_eq!(already["structuredContent"], json!({ "status": "already" }));

    let log = cww::audit::tail(&fx.paths.audit_file(), 200).unwrap();
    let events: Vec<&str> = log.iter().map(|e| e.event.as_str()).collect();
    for event in [
        "root_bot_unattended_asked",
        "root_bot_unattended_declined",
        "root_bot_lent",
    ] {
        assert!(events.contains(&event), "{event} in {events:?}");
    }
    assert_eq!(
        events
            .iter()
            .filter(|e| **e == "root_bot_unattended_asked")
            .count(),
        2,
        "one per question, none for a repeat"
    );

    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(10), daemon)
        .await
        .expect("daemon stops")
        .unwrap()
        .unwrap();
}

/// The session again, or the daemon's new one if it reconnected after a
/// settings change.
async fn connect_or_keep(server: &mut FakeServer, session: Session) -> Session {
    match tokio::time::timeout(Duration::from_secs(2), server.sockets.recv()).await {
        Ok(Some(ws)) => Session {
            ws,
            next_id: 0,
            legacy: false,
        },
        _ => session,
    }
}

/// `path` as the Recycle Bin records it: without the `\\?\` prefix that
/// `canonicalize` adds.
#[cfg(windows)]
fn plain(path: &Path) -> String {
    let path = path.to_string_lossy();
    path.strip_prefix(r"\\?\").unwrap_or(&path).to_string()
}

/// The user's own `$Recycle.Bin\<SID>` on the drive holding `path`.
#[cfg(windows)]
fn recycle_bin_of(path: &Path) -> PathBuf {
    let out = std::process::Command::new("whoami")
        .args(["/user", "/fo", "csv", "/nh"])
        .output()
        .unwrap();
    let line = String::from_utf8_lossy(&out.stdout);
    let sid = line
        .trim()
        .rsplit(',')
        .next()
        .unwrap()
        .trim_matches('"')
        .to_string();
    let drive = plain(path).chars().take(2).collect::<String>();
    PathBuf::from(format!("{drive}\\$Recycle.Bin\\{sid}"))
}

/// The `$I` records in `bin` naming a path under `under`, with their `$R`s.
#[cfg(windows)]
fn recycled_from(bin: &Path, under: &Path) -> Vec<(PathBuf, PathBuf, String)> {
    let mut found = Vec::new();
    let under = plain(under).to_lowercase();
    for entry in std::fs::read_dir(bin).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        let Some(id) = name.strip_prefix("$I") else {
            continue;
        };
        let Ok(bytes) = std::fs::read(entry.path()) else {
            continue;
        };
        // Format 2: version, size, deletion time, name length, then UTF-16.
        if bytes.len() < 28 {
            continue;
        }
        let units: Vec<u16> = bytes[28..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .take_while(|u| *u != 0)
            .collect();
        let original = String::from_utf16_lossy(&units);
        if original.to_lowercase().starts_with(&under) {
            found.push((entry.path(), bin.join(format!("$R{id}")), original));
        }
    }
    found
}

/// The 8.3 short name Windows gave `path`, if the volume makes them.
#[cfg(windows)]
fn short_name(path: &Path) -> Option<String> {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut buf = vec![0u16; 1024];
    let n = unsafe {
        windows_sys::Win32::Storage::FileSystem::GetShortPathNameW(
            wide.as_ptr(),
            buf.as_mut_ptr(),
            buf.len() as u32,
        )
    } as usize;
    if n == 0 || n > buf.len() {
        return None;
    }
    let short = std::ffi::OsString::from_wide(&buf[..n]);
    let short = PathBuf::from(short)
        .file_name()?
        .to_string_lossy()
        .to_string();
    let long = path.file_name()?.to_string_lossy().to_string();
    (short != long).then_some(short)
}

/// What only Windows has: the Recycle Bin, Mark-of-the-Web, 8.3 short
/// names, case-insensitive names, junctions and programs without an
/// execute bit, through the real daemon. Items the test puts in the
/// Recycle Bin are taken out again at the end.
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn changes_files_on_windows() {
    let fx = fixture();
    let mut server = FakeServer::start().await;
    pair_for_changes(&fx, &server, true, None);
    let docs = fx.base.join("work/docs");
    // A folder shared read-only inside the writable one, and Git's folder.
    std::fs::create_dir_all(docs.join("Private")).unwrap();
    std::fs::write(docs.join("Private/salaries.md"), "private\n").unwrap();
    std::fs::create_dir_all(docs.join(".git")).unwrap();
    std::fs::write(docs.join(".git/config"), "[core]\n").unwrap();
    std::fs::write(docs.join("tool.dat"), b"MZ\x90\x00not really a program").unwrap();
    let mut config = Config::load(&fx.paths).unwrap();
    config.roots.push(Root {
        bots: Vec::new(),
        id: "private".into(),
        label: "Private".into(),
        path: docs.join("Private"),
        follow_symlinks: false,
        writable: false,
        commands: false,
        network: false,
        local_services: true,
        reach: Vec::new(),
        read_budget: None,
    });
    config.save(&fx.paths).unwrap();
    let bin = recycle_bin_of(&fx.base);

    let shutdown = CancellationToken::new();
    let daemon = tokio::spawn(cww::daemon::run(fx.paths.clone(), shutdown.clone(), false));
    let mut s = connect(&mut server).await;

    // A new file carries Mark-of-the-Web.
    let made = s
        .call(
            "create",
            json!({ "path": "docs:plans/q4.md", "content": "Q4: ship\n" }),
        )
        .await;
    assert_eq!(made["isError"], false, "{made}");
    let zone = std::fs::read_to_string(format!(
        "{}:Zone.Identifier",
        docs.join("plans/q4.md").display()
    ))
    .expect("a Zone.Identifier stream");
    assert!(zone.contains("ZoneId=3"), "{zone}");

    // A replace keeps the old version in the Recycle Bin; a delete moves
    // the file there, with a record Explorer can restore from.
    let replaced = s
        .call(
            "write",
            json!({ "path": "docs:plans/q4.md", "content": "Q4: ship it\n" }),
        )
        .await;
    assert_eq!(
        replaced["structuredContent"]["effect"], "replaced",
        "{replaced}"
    );
    assert_eq!(replaced["structuredContent"]["previous"]["in_trash"], true);
    assert_eq!(
        std::fs::read_to_string(docs.join("plans/q4.md")).unwrap(),
        "Q4: ship it\n"
    );
    let deleted = s
        .call("delete", json!({ "path": "docs:plans/q3.txt" }))
        .await;
    assert_eq!(
        deleted["structuredContent"]["effect"], "trashed",
        "{deleted}"
    );
    assert!(!docs.join("plans/q3.txt").exists());
    let recycled = recycled_from(&bin, &fx.base);
    let contents: Vec<String> = recycled
        .iter()
        .map(|(_, r, _)| std::fs::read_to_string(r).unwrap_or_default())
        .collect();
    assert!(contents.iter().any(|c| c == "Q4: ship\n"), "{recycled:?}");
    assert!(
        contents
            .iter()
            .any(|c| c == "Falcon launch moves to October.\n"),
        "{recycled:?}"
    );
    assert!(
        recycled
            .iter()
            .any(|(_, _, o)| o.ends_with("plans\\q3.txt")),
        "the record names where it was: {recycled:?}"
    );

    // Git's folder, by its 8.3 short name too.
    let git = s
        .call(
            "write",
            json!({ "path": "docs:.git/config", "content": "x" }),
        )
        .await;
    assert_eq!(error_code(&git), "denied", "{git}");
    match short_name(&docs.join(".git")) {
        Some(short) => {
            let by_short = s
                .call(
                    "write",
                    json!({ "path": format!("docs:{short}/config"), "content": "x" }),
                )
                .await;
            assert!(by_short["isError"] == true, "{short}: {by_short}");
            eprintln!("8.3 name {short} refused: {}", error_code(&by_short));
        }
        None => eprintln!("this volume makes no 8.3 names: short-name check skipped"),
    }
    assert_eq!(
        std::fs::read_to_string(docs.join(".git/config")).unwrap(),
        "[core]\n"
    );

    // The read-only folder inside, however its name is spelled.
    for path in [
        "docs:Private/x.md",
        "docs:PRIVATE/x.md",
        "docs:private/x.md",
    ] {
        let r = s
            .call("create", json!({ "path": path, "content": "x" }))
            .await;
        assert_eq!(r["isError"], true, "{path}: {r}");
    }
    let moved = s
        .call("move", json!({ "from": "docs:PRIVATE", "to": "docs:p2" }))
        .await;
    assert_eq!(moved["isError"], true, "{moved}");
    assert!(docs.join("Private/salaries.md").exists());

    // A junction out, a hard link, and a program without an execute bit.
    for path in ["docs:linked/new.md", "docs:hardlink.txt"] {
        let r = s
            .call("write", json!({ "path": path, "content": "x" }))
            .await;
        assert_eq!(r["isError"], true, "{path}: {r}");
    }
    assert_eq!(
        std::fs::read_to_string(fx.base.join("outside/secret.txt")).unwrap(),
        "supersecret-outside Falcon\n"
    );
    let program = s
        .call(
            "move",
            json!({ "from": "docs:tool.dat", "to": "docs:plans/tool.dat" }),
        )
        .await;
    assert_eq!(program["isError"], true, "{program}");

    shutdown.cancel();
    let _ = daemon.await;
    // Leave the person's Recycle Bin as it was.
    for (i, r, _) in recycled_from(&bin, &fx.base) {
        let _ = std::fs::remove_file(&i);
        let _ = std::fs::remove_file(&r).or_else(|_| std::fs::remove_dir_all(&r));
    }
}

/// Dictation uses device authentication; signed files never carry it and
/// never redirect. Clients cannot turn download into a generic HTTP proxy.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn relays_dictation_and_signed_downloads() {
    async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
        tokio::task::spawn_blocking(f).await.unwrap()
    }
    use cww::tui::chat::Chats;
    let fx = fixture();
    let mut server = FakeServer::start().await;
    pair(&fx, &server);
    let shutdown = CancellationToken::new();
    let daemon = tokio::spawn(cww::daemon::run(fx.paths.clone(), shutdown.clone(), false));
    let _ws = tokio::time::timeout(Duration::from_secs(20), server.sockets.recv())
        .await
        .unwrap()
        .unwrap();
    let chats = Chats::new(&fx.paths.socket_path());
    let c = chats.clone();
    assert_eq!(
        blocking(move || c.dictation()).await.unwrap_err().code,
        "chat_access_required"
    );
    // Access is checked before the helper can open a microphone.
    let c = chats.clone();
    let recording_paths = fx.paths.clone();
    let failure = blocking(move || {
        let (tx, rx) = std::sync::mpsc::channel();
        let _recording = cww::tui::dictation::Recording::start_at(
            c,
            "no-microphone-helper".into(),
            recording_paths,
            move |update| {
                tx.send(update).unwrap();
            },
        )
        .unwrap();
        rx.recv_timeout(Duration::from_secs(10)).unwrap()
    })
    .await;
    assert!(
        matches!(failure, cww::tui::dictation::Update::Finished(Err(f)) if f.code == "chat_access_required")
    );
    server.state.lock().unwrap().chat_access = true;
    let c = chats.clone();
    assert!(blocking(move || c.dictation()).await.unwrap().cloud);
    #[cfg(unix)]
    {
        // Exercise the recorder's pipe protocol and the real daemon relay,
        // with generated bytes. Tests never open a microphone.
        use cww::tui::dictation::{Recording, Update};
        let temp = tempfile::tempdir().unwrap();
        let helper = temp.path().join("recorder");
        test_process::write_script(
            &helper,
            "[ \"$1\" = --record-audio-progress ] || exit 9\nprintf '%s\\n' '{\"event\":\"ready\",\"version\":1}' '{\"event\":\"level\",\"elapsed_ms\":70,\"level\":500}'\nread command\n[ \"$command\" = stop ] || exit 0\nprintf '%s\\n' '{\"event\":\"audio\",\"bytes\":20000}'\ncat \"$(dirname \"$0\")/audio.wav\"",
        );
        let mut audio = b"RIFF1234WAVE".to_vec();
        audio.resize(20_000, 0);
        std::fs::write(temp.path().join("audio.wav"), audio).unwrap();
        let c = chats.clone();
        let recording_paths = fx.paths.clone();
        let text = blocking(move || {
            let (tx, rx) = std::sync::mpsc::channel();
            let recording = Recording::start_at(c, helper, recording_paths, move |update| {
                tx.send(update).unwrap();
            })
            .unwrap();
            assert_eq!(
                rx.recv_timeout(Duration::from_secs(10)).unwrap(),
                Update::Mode(cww::dictation::Mode::Cloud)
            );
            assert_eq!(
                rx.recv_timeout(Duration::from_secs(10)).unwrap(),
                Update::Recording
            );
            recording.stop();
            assert_eq!(
                rx.recv_timeout(Duration::from_secs(10)).unwrap(),
                Update::Level {
                    elapsed_ms: 70,
                    level: 500
                }
            );
            assert_eq!(
                rx.recv_timeout(Duration::from_secs(10)).unwrap(),
                Update::Transcribing
            );
            rx.recv_timeout(Duration::from_secs(10)).unwrap()
        })
        .await;
        assert_eq!(text, Update::Finished(Ok("Make a plan.".into())));
    }
    let c = chats.clone();
    let text = blocking(move || {
        c.dictate(
            format!("RIFF{}", "a".repeat(20_000)).as_bytes(),
            "audio/wav",
        )
    })
    .await
    .unwrap();
    assert_eq!(text, "Make a plan.");
    let c = chats.clone();
    assert_eq!(
        blocking(move || c.dictate(&[], "audio/wav"))
            .await
            .unwrap_err()
            .code,
        "invalid"
    );
    let c = chats.clone();
    assert_eq!(
        blocking(move || c.dictate(b"RIFF", "audio/wav\r\nInjected: yes"))
            .await
            .unwrap_err()
            .code,
        "bad_request"
    );
    let c = chats.clone();
    assert_eq!(
        blocking(move || c.dictate(&vec![0; cww::chats::MAX_AUDIO_BYTES + 1], "audio/wav"))
            .await
            .unwrap_err()
            .code,
        "too_large"
    );
    let c = chats.clone();
    let file = blocking(move || {
        c.download(
            "/rails/active_storage/blobs/proxy/signed-token/report.csv?disposition=attachment",
        )
    })
    .await
    .unwrap();
    assert_eq!(file.bytes, b"month,total\nApril,42");
    assert_eq!(file.content_type, "text/csv");
    let destination = fx.paths.config_dir.join("downloaded.csv");
    let c = chats.clone();
    blocking(move || {
        let path =
            "/rails/active_storage/blobs/proxy/signed-token/report.csv?disposition=attachment";
        c.save_download(path, &destination, false).unwrap();
        assert_eq!(
            std::fs::read(&destination).unwrap(),
            b"month,total\nApril,42"
        );
        std::fs::write(&destination, b"keep me").unwrap();
        assert_eq!(
            c.save_download(path, &destination, false).unwrap_err().code,
            "exists"
        );
        assert_eq!(std::fs::read(&destination).unwrap(), b"keep me");
        c.save_download(path, &destination, true).unwrap();
        assert_eq!(
            std::fs::read(&destination).unwrap(),
            b"month,total\nApril,42"
        );
    })
    .await;

    for (path, code) in [
        (
            "/rails/active_storage/blobs/proxy/signed-token/moved.csv?disposition=attachment",
            "unreachable",
        ),
        (
            "/rails/active_storage/blobs/proxy/signed-token/big.csv?disposition=attachment",
            "unreachable",
        ),
        (
            "/rails/active_storage/blobs/proxy/signed-token/missing.csv?disposition=attachment",
            "not_found",
        ),
    ] {
        let c = chats.clone();
        let error = blocking(move || c.download(path)).await.unwrap_err();
        assert_eq!(error.code, code);
        assert!(!error.message.contains("signed-token"));
    }
    let refused = control_error(
        &fx.paths,
        ControlRequest::ChatDownload {
            path: "/desktop/chats".into(),
        },
    )
    .await;
    assert!(refused.contains("isn't a chat file"));
    assert_eq!(server.state.lock().unwrap().assets_with_credentials, 0);
    server.state.lock().unwrap().old_api = true;
    let c = chats.clone();
    assert_eq!(
        blocking(move || c.dictation()).await.unwrap_err().code,
        "unsupported"
    );
    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(10), daemon)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn organization_control_connections_keep_writes_bound_to_the_original_grant() {
    let fx = fixture();
    let primary = FakeServer::start().await;
    pair(&fx, &primary);
    let original_config = std::fs::read(fx.paths.config_file()).unwrap();
    let original_secrets = std::fs::read(fx.paths.secrets_file()).unwrap();
    let mut servers = [FakeServer::start().await, FakeServer::start().await];
    let shutdown = CancellationToken::new();
    let mut tasks = Vec::new();
    let mut paths = Vec::new();
    let mut retained = None;
    let mut sockets = Vec::new();
    for server in &mut servers {
        server.state.lock().unwrap().chat_access = true;
        let (primary_paths, origin) = (fx.paths.clone(), server.origin.clone());
        let profile = tokio::task::spawn_blocking(move || {
            let options = cww::auth::LoginOptions {
                store: Some(SecretStore::File(primary_paths.secrets_file())),
                ..Default::default()
            };
            cww::auth::start_organization_login(&primary_paths, &origin, options)
                .unwrap()
                .wait_for_organization(&std::sync::atomic::AtomicBool::new(false))
                .unwrap()
        })
        .await
        .unwrap();
        let runtime_paths = profile.runtime_paths(&fx.paths).unwrap();
        tasks.push(tokio::spawn(cww::daemon::run_organization(
            fx.paths.clone(),
            profile,
            shutdown.child_token(),
        )));
        sockets.push(
            tokio::time::timeout(Duration::from_secs(20), server.sockets.recv())
                .await
                .unwrap()
                .unwrap(),
        );
        let status = control(&runtime_paths, ControlRequest::Status).await;
        assert_eq!(status["server"], server.origin);
        assert_eq!(status["roots"], json!([]));
        assert!(
            control_error(
                &runtime_paths,
                ControlRequest::RootsAdd {
                    path: fx.base.join("work/docs"),
                    label: None,
                    follow_symlinks: false,
                    i_know: false,
                    writable: false,
                }
            )
            .await
            .contains("folder settings")
        );
        for request in [
            ControlRequest::BrowserAskBeforeActions { ask: false },
            ControlRequest::BrowserAllSites { all_sites: true },
            ControlRequest::BrowserBlockedSite {
                site: "example.com".into(),
                blocked: false,
            },
        ] {
            assert!(
                control_error(&runtime_paths, request)
                    .await
                    .contains("folder settings")
            );
        }
        if retained.is_none() {
            let socket = runtime_paths.socket_path();
            retained =
                tokio::task::spawn_blocking(move || control::Client::connect(&socket).unwrap())
                    .await
                    .unwrap();
        }
        paths.push(runtime_paths);
    }
    // Same chat number on both servers. A client opened before the second
    // sign-in must keep sending its queued write to the original one.
    tokio::task::spawn_blocking(move || {
        retained
            .unwrap()
            .call(&ControlRequest::ChatRename {
                chat: "7".into(),
                title: "First organization".into(),
            })
            .unwrap()
    })
    .await
    .unwrap();
    control(
        &paths[1],
        ControlRequest::ChatRename {
            chat: "7".into(),
            title: "Second organization".into(),
        },
    )
    .await;
    assert_eq!(
        servers[0].state.lock().unwrap().decisions,
        [r#"rename 7 "First organization""#]
    );
    assert_eq!(
        servers[1].state.lock().unwrap().decisions,
        [r#"rename 7 "Second organization""#]
    );
    assert_eq!(
        std::fs::read(fx.paths.config_file()).unwrap(),
        original_config
    );
    assert_eq!(
        std::fs::read(fx.paths.secrets_file()).unwrap(),
        original_secrets
    );
    shutdown.cancel();
    for task in tasks {
        tokio::time::timeout(Duration::from_secs(10), task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn organization_cli_login_reports_the_chat_grant_without_repairing_folders() {
    let fx = fixture();
    let server = FakeServer::start().await;
    pair(&fx, &server);
    let config = std::fs::read(fx.paths.config_file()).unwrap();
    let secrets = std::fs::read(fx.paths.secrets_file()).unwrap();
    for json in [true, false] {
        let (base, origin) = (fx.base.join("cww"), server.origin.clone());
        let output = tokio::task::spawn_blocking(move || {
            let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_cww"));
            command.args([
                "login",
                "--organization",
                "--no-browser",
                "--no-daemon",
                "--server",
                &origin,
            ]);
            if json {
                command.arg("--json");
            }
            command
                .env("CWW_HOME", base)
                .env("CWW_SECRET_STORE", "file")
                .stdin(std::process::Stdio::null())
                .output()
                .unwrap()
        })
        .await
        .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8(output.stdout).unwrap();
        if json {
            let lines: Vec<Value> = stdout
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
            assert_eq!(lines.len(), 2);
            assert_eq!(lines[0]["event"], "code");
            assert_eq!(lines[0]["opened"], false);
            assert_eq!(lines[1]["event"], "paired");
            assert_eq!(lines[1]["organization"]["account"]["id"], "123456789");
            assert_eq!(lines[1]["daemon"], "not_running");
        } else {
            assert!(stdout.contains("Signed in to"));
            assert!(stdout.contains("Shared folders are unchanged."));
            assert!(!stdout.contains("Share your Documents"));
        }
        assert_eq!(std::fs::read(fx.paths.config_file()).unwrap(), config);
        assert_eq!(std::fs::read(fx.paths.secrets_file()).unwrap(), secrets);
        assert_eq!(server.state.lock().unwrap().pairing_scope, "desktop:chat");
        assert_eq!(cww::auth::organizations::list(&fx.paths).unwrap().len(), 1);
    }
    let profile = cww::auth::organizations::list(&fx.paths).unwrap().remove(0);
    let catalog = std::process::Command::new(env!("CARGO_BIN_EXE_cww"))
        .args(["organizations", "--json"])
        .env("CWW_HOME", fx.base.join("cww"))
        .output()
        .unwrap();
    assert!(catalog.status.success());
    let catalog: Value = serde_json::from_slice(&catalog.stdout).unwrap();
    assert_eq!(catalog[0]["id"], profile.id);
    assert_eq!(catalog[0]["account"]["id"], "123456789");
    assert!(catalog[0].get("access_token").is_none());
    let invalid = std::process::Command::new(env!("CARGO_BIN_EXE_cww"))
        .args(["tui", "--organization", "not signed in"])
        .env("CWW_HOME", fx.base.join("cww"))
        .output()
        .unwrap();
    assert!(!invalid.status.success());
    assert!(
        invalid.stdout.is_empty(),
        "invalid selection must fail before taking over the terminal"
    );
    let base = fx.base.join("cww");
    let output = tokio::task::spawn_blocking(move || {
        std::process::Command::new(env!("CARGO_BIN_EXE_cww"))
            .args(["logout", "--organization", &profile.id])
            .env("CWW_HOME", base)
            .env("CWW_SECRET_STORE", "file")
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    assert!(output.status.success());
    assert!(
        cww::auth::organizations::list(&fx.paths)
            .unwrap()
            .is_empty()
    );
    assert_eq!(std::fs::read(fx.paths.config_file()).unwrap(), config);
    assert_eq!(std::fs::read(fx.paths.secrets_file()).unwrap(), secrets);
}

/// Bubblewrap needs `bwrap` and unprivileged user namespaces; machines
/// without them skip the tests that run commands.
#[cfg(target_os = "linux")]
fn command_sandbox_works() -> bool {
    std::process::Command::new("bwrap")
        .args(["--ro-bind", "/", "/", "--unshare-user", "true"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// A `tools/call` with a progress token: the result, and every progress
/// notification that came before it.
#[cfg(target_os = "linux")]
async fn call_with_progress(s: &mut Session, tool: &str, arguments: Value) -> (Value, Vec<Value>) {
    s.next_id += 1;
    let id = s.next_id;
    let params = json!({
        "name": tool,
        "arguments": arguments,
        "_meta": {
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientInfo": { "name": "chatwithwork", "version": "test" },
            "io.modelcontextprotocol/clientCapabilities": {},
            "com.chatwithwork/chatId": "chat-7",
            "progressToken": "run-1",
        }
    });
    s.send_raw(json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call", "params": params }))
        .await;
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut progress = Vec::new();
    loop {
        let text = tokio::time::timeout_at(deadline.into(), next_text(&mut s.ws))
            .await
            .expect("response in time")
            .expect("socket open");
        let frame: Value = serde_json::from_str(&text).unwrap();
        let message: Value = serde_json::from_str(frame["data"].as_str().unwrap()).unwrap();
        if message["method"] == "notifications/progress" {
            progress.push(message["params"].clone());
        } else if message["id"] == json!(id) {
            return (message["result"].clone(), progress);
        }
    }
}

/// Commands over the wire: offered only where a folder allows them, run in
/// their folder with their output as progress, and followed and stopped
/// when left running.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn runs_commands_over_the_wire() {
    if !command_sandbox_works() {
        return;
    }
    let fx = fixture();
    let mut server = FakeServer::start().await;
    pair_for_changes(&fx, &server, true, None);
    let mut config = Config::load(&fx.paths).unwrap();
    config.roots[0].commands = true;
    config.save(&fx.paths).unwrap();
    let docs = fx.base.join("work/docs");

    let shutdown = CancellationToken::new();
    let daemon = tokio::spawn(cww::daemon::run(fx.paths.clone(), shutdown.clone(), false));
    let mut s = connect(&mut server).await;

    let tools = s.request("tools/list", json!({})).await;
    let names = tool_names(&tools);
    for name in ["run", "run_status", "run_output", "run_stop"] {
        assert!(names.contains(&name.to_string()), "{names:?}");
    }
    let tool = |name: &str| {
        tools["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == name)
            .unwrap()
            .clone()
    };
    assert_eq!(tool("run")["annotations"]["destructiveHint"], true);
    assert_eq!(tool("run")["annotations"]["openWorldHint"], true);
    assert_eq!(tool("run_output")["annotations"]["readOnlyHint"], true);
    assert_eq!(tool("run_stop")["annotations"]["destructiveHint"], false);

    let roots = s.call("roots", json!({})).await;
    let roots = &roots["structuredContent"]["roots"];
    assert_eq!(roots[0]["allows_commands"], true);
    assert!(roots[1].get("allows_commands").is_none(), "{roots}");

    // Only where commands are allowed.
    let refused = s
        .call("run", json!({ "command": "ls", "path": "ro:" }))
        .await;
    assert_eq!(error_code(&refused), "not_writable");

    // A dry run says what would run, and runs nothing.
    let preview = s
        .call(
            "run",
            json!({ "command": "touch ran.txt", "path": "docs:plans", "dry_run": true }),
        )
        .await;
    assert_eq!(preview["structuredContent"]["folder"], "Work docs");
    assert_eq!(preview["structuredContent"]["network"], false);
    assert!(!docs.join("plans/ran.txt").exists());

    // A command runs in its folder, its output comes as progress, and the
    // result says how it ended.
    let (result, progress) = call_with_progress(
        &mut s,
        "run",
        json!({
            "command": "for i in 1 2 3; do echo line$i; sleep 0.4; done; echo made > made.txt; echo warn >&2; exit 4",
            "path": "docs:plans",
        }),
    )
    .await;
    let run = &result["structuredContent"];
    assert_eq!(run["state"], "exited", "{result}");
    assert_eq!(run["exit_code"], 4);
    assert_eq!(run["stdout"], "line1\nline2\nline3\n");
    assert_eq!(run["stderr"], "warn\n");
    assert_eq!(
        std::fs::read_to_string(docs.join("plans/made.txt")).unwrap(),
        "made\n"
    );
    assert!(!progress.is_empty(), "no progress");
    assert!(
        progress
            .iter()
            .any(|p| p["message"].as_str().is_some_and(|m| m.starts_with("line"))),
        "{progress:?}"
    );

    // Left running, it's followed and stopped by its handle.
    let started = s
        .call(
            "run",
            json!({ "command": "echo serving; sleep 60", "path": "docs:", "background": true }),
        )
        .await;
    let handle = started["structuredContent"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(started["structuredContent"]["state"], "running");
    assert!(
        started["structuredContent"]["note"]
            .as_str()
            .unwrap()
            .contains("run_stop")
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let output = s.call("run_output", json!({ "run": handle })).await;
        if output["structuredContent"]["text"]
            .as_str()
            .unwrap()
            .contains("serving")
        {
            break;
        }
        assert!(Instant::now() < deadline, "{output}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let status = s.call("run_status", json!({ "run": handle })).await;
    assert_eq!(status["structuredContent"]["status"]["state"], "running");
    let stopped = s.call("run_stop", json!({ "run": handle })).await;
    assert_eq!(
        stopped["structuredContent"]["status"]["state"], "stopped",
        "{stopped}"
    );
    let unknown = s.call("run_status", json!({ "run": "0123456789ab" })).await;
    assert_eq!(error_code(&unknown), "not_found");

    // This computer's own windows list them, follow one and stop it.
    let started = s
        .call(
            "run",
            json!({ "command": "echo watching; sleep 60", "path": "docs:", "background": true }),
        )
        .await;
    let watcher = started["structuredContent"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let listed = control(&fx.paths, ControlRequest::Commands).await;
    let first = &listed["commands"][0];
    assert_eq!(first["id"], watcher.as_str(), "{listed}");
    assert_eq!(first["state"], "running");
    assert_eq!(first["command"], "echo watching; sleep 60");
    assert_eq!(first["root"], "docs");
    assert!(first["folder"].is_string(), "{listed}");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let output = control(
            &fx.paths,
            ControlRequest::CommandOutput {
                run: watcher.clone(),
                offset: 0,
                max: None,
            },
        )
        .await;
        if output["text"].as_str().unwrap_or("").contains("watching") {
            break;
        }
        assert!(Instant::now() < deadline, "{output}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    // The windows' follower sees it and what it printed, and stops it.
    let (tx, rx) = std::sync::mpsc::channel();
    let follow = cww::commands::follow::Follow::spawn(fx.paths.socket_path(), move |s| {
        let _ = tx.send(s);
    });
    follow.focus(Some(watcher.clone()));
    let seen = tokio::task::spawn_blocking(move || {
        loop {
            let snapshot = rx.recv_timeout(Duration::from_secs(10)).unwrap();
            if snapshot
                .printed
                .as_ref()
                .is_some_and(|p| p.text.contains("watching"))
            {
                return snapshot;
            }
        }
    })
    .await
    .unwrap();
    assert!(
        seen.commands
            .iter()
            .any(|c| c.id() == watcher && c.running())
    );
    let stopper = watcher.clone();
    tokio::task::spawn_blocking(move || follow.stop_run(&stopper))
        .await
        .unwrap()
        .unwrap();
    let status = s.call("run_status", json!({ "run": watcher })).await;
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut state = status["structuredContent"]["status"]["state"].clone();
    while state == "running" && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
        let status = s.call("run_status", json!({ "run": watcher })).await;
        state = status["structuredContent"]["status"]["state"].clone();
    }
    assert_eq!(state, "stopped");

    // Pausing the computer stops what runs.
    let started = s
        .call(
            "run",
            json!({ "command": "sleep 60", "path": "docs:", "background": true }),
        )
        .await;
    let sleeper = started["structuredContent"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    control(&fx.paths, ControlRequest::Pause).await;
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let listed = control(&fx.paths, ControlRequest::Commands).await;
        let entry = listed["commands"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["id"] == sleeper.as_str())
            .cloned()
            .unwrap();
        if entry["state"] == "stopped" {
            break;
        }
        assert!(Instant::now() < deadline, "{listed}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    control(&fx.paths, ControlRequest::Resume).await;

    // The audit log says what ran and how it ended.
    let audit = std::fs::read_to_string(fx.paths.audit_file()).unwrap();
    assert!(audit.contains("exit 4 · for i in 1 2 3"), "{audit}");

    // Turning commands off takes the tools away.
    let mut config = Config::load(&fx.paths).unwrap();
    config.roots[0].commands = false;
    config.save(&fx.paths).unwrap();
    control(&fx.paths, ControlRequest::Reload).await;
    let mut s = connect(&mut server).await;
    let names = tool_names(&s.request("tools/list", json!({})).await);
    assert!(!names.contains(&"run".to_string()), "{names:?}");

    shutdown.cancel();
    daemon.await.unwrap().unwrap();
}

/// The real thing: `cww daemon run` supervising a confined worker, which
/// can't execute anything in a shared folder itself, asks the supervisor
/// to run the command in a sandbox of its own.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_confined_worker_runs_commands_through_its_supervisor() {
    if !command_sandbox_works() {
        return;
    }
    let fx = fixture();
    let mut server = FakeServer::start().await;
    pair_for_changes(&fx, &server, true, None);
    let mut config = Config::load(&fx.paths).unwrap();
    config.roots[0].commands = true;
    config.save(&fx.paths).unwrap();
    let docs = fx.base.join("work/docs");
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_cww"))
        .args(["daemon", "run"])
        .env("CWW_HOME", fx.base.join("cww"))
        .env("CWW_SECRET_STORE", "file")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut s = connect(&mut server).await;
    let status = control(&fx.paths, ControlRequest::Status).await;
    assert_eq!(status["sandbox"]["state"], "enforced", "{status}");
    let result = s
        .call("run", json!({ "command": "pwd; echo made > made.txt; cat notes.md | head -1", "path": "docs:" }))
        .await;
    let run = &result["structuredContent"];
    assert_eq!(run["exit_code"], 0, "{result}");
    assert_eq!(run["stdout"], format!("{}\n# Notes\n", docs.display()));
    assert_eq!(
        std::fs::read_to_string(docs.join("made.txt")).unwrap(),
        "made\n"
    );
    // A background run stops with the daemon.
    let started = s
        .call("run", json!({ "command": "sleep 60; echo late > late.txt", "path": "docs:", "background": true }))
        .await;
    assert_eq!(
        started["structuredContent"]["state"], "running",
        "{started}"
    );
    // The supervisor keeps the runs; the worker lists them for the windows.
    let listed = control(&fx.paths, ControlRequest::Commands).await;
    assert_eq!(listed["commands"][0]["state"], "running", "{listed}");
    assert_eq!(
        listed["commands"][0]["command"],
        "sleep 60; echo late > late.txt"
    );
    let pid = rustix::process::Pid::from_raw(child.id().unwrap() as i32).unwrap();
    rustix::process::kill_process(pid, rustix::process::Signal::TERM).unwrap();
    let exit = tokio::time::timeout(Duration::from_secs(15), child.wait())
        .await
        .unwrap()
        .unwrap();
    assert!(exit.success(), "{exit}");
    let leftover = std::process::Command::new("pgrep")
        .args(["-f", "sleep 60; echo late"])
        .output()
        .unwrap();
    assert!(leftover.stdout.is_empty(), "a command outlived the daemon");
}

/// Custom exclusions apply to the live reader, not merely the stored settings.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn custom_exclusions_change_live_without_relaxing_builtin_protection() {
    let fx = fixture();
    let mut server = FakeServer::start().await;
    pair(&fx, &server);
    let shutdown = CancellationToken::new();
    let daemon = tokio::spawn(cww::daemon::run(fx.paths.clone(), shutdown.clone(), false));
    let mut session = connect(&mut server).await;
    assert_eq!(
        session.call("read", json!({"path":"docs:notes.md"})).await["isError"],
        false
    );
    let edit = |previous: Option<&str>, pattern: Option<&str>| ControlRequest::DenyExtra {
        previous: previous.map(str::to_owned),
        pattern: pattern.map(str::to_owned),
    };
    control(&fx.paths, edit(None, Some("notes.md"))).await;
    assert_eq!(
        error_code(&session.call("read", json!({"path":"docs:notes.md"})).await),
        "denied"
    );
    assert!(
        control_error(&fx.paths, edit(Some("notes.md"), Some("[")))
            .await
            .contains("glob")
    );
    assert_eq!(Config::load(&fx.paths).unwrap().deny.extra, ["notes.md"]);
    assert_eq!(
        error_code(&session.call("read", json!({"path":"docs:notes.md"})).await),
        "denied"
    );
    control(&fx.paths, edit(Some("notes.md"), Some("plans"))).await;
    assert_eq!(
        session.call("read", json!({"path":"docs:notes.md"})).await["isError"],
        false
    );
    assert_eq!(
        error_code(
            &session
                .call("read", json!({"path":"docs:plans/q3.txt"}))
                .await
        ),
        "denied"
    );
    assert!(
        control_error(&fx.paths, edit(Some(".env*"), None))
            .await
            .contains("custom exclusion")
    );
    control(&fx.paths, edit(Some("plans"), None)).await;
    assert_eq!(
        session
            .call("read", json!({"path":"docs:plans/q3.txt"}))
            .await["isError"],
        false
    );
    assert_eq!(
        error_code(&session.call("read", json!({"path":"docs:.env"})).await),
        "denied"
    );
    let config = Config::load(&fx.paths).unwrap();
    assert!(config.deny.extra.is_empty());
    assert!(config.deny.remove.is_empty());
    assert!(!config.deny.allow_hardlinks);
    let events = control(&fx.paths, ControlRequest::AuditTail { lines: Some(100) }).await;
    for name in ["exclusion_added", "exclusion_changed", "exclusion_removed"] {
        assert!(
            events["entries"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["event"] == name)
        );
    }
    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(10), daemon)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

/// Refusals must not turn the local exclusion list or protected app paths
/// into remote tool output, even through symlink or recursive-change checks.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn remote_file_refusals_keep_local_patterns_and_app_paths_private() {
    let fx = fixture();
    let mut server = FakeServer::start().await;
    pair_for_changes(&fx, &server, true, None);
    let mut config = Config::load(&fx.paths).unwrap();
    config.index.enabled = false;
    config.deny.extra = vec!["no*.md".into()];
    config.roots[0].follow_symlinks = true;
    let mut parent = config.roots[0].clone();
    parent.id = "workspace".into();
    parent.path = fx.base.clone();
    config.roots.push(parent);
    config.save(&fx.paths).unwrap();
    std::fs::write(
        fx.base.join("work/docs/plans/notes-private.md"),
        "private fixture",
    )
    .unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink("notes.md", fx.base.join("work/docs/alias.txt")).unwrap();
    let deny = cww::policy::DenyList::from_config(&config.deny, &fx.paths).unwrap();
    let own_rule = deny.denied_by(&fx.paths.config_file()).unwrap().to_owned();
    assert!(
        own_rule.starts_with('/'),
        "the protected rule names an absolute app directory"
    );
    let shutdown = CancellationToken::new();
    let daemon = tokio::spawn(cww::daemon::run(fx.paths.clone(), shutdown.clone(), false));
    let mut session = connect(&mut server).await;
    let calls = [
        ("read", json!({"path":"docs:notes.md"})),
        (
            "create",
            json!({"path":"docs:notes-copy.md","content":"new","dry_run":true}),
        ),
        ("delete", json!({"path":"docs:plans","dry_run":true})),
        ("read", json!({"path":"workspace:cww/config/config.toml"})),
        (
            "create",
            json!({"path":"workspace:cww/config/new.md","content":"new","dry_run":true}),
        ),
    ];
    for (tool, arguments) in calls {
        let result = session.call(tool, arguments).await;
        assert_eq!(error_code(&result), "denied", "{tool}: {result}");
        let wire = result.to_string();
        for private in [
            "no*.md".to_owned(),
            own_rule.clone(),
            fx.base.to_string_lossy().into_owned(),
        ] {
            let encoded = serde_json::to_string(&private).unwrap();
            assert!(
                !wire.contains(&encoded[1..encoded.len() - 1]),
                "{tool} leaked a local rule/path: {result}"
            );
        }
    }
    #[cfg(unix)]
    {
        let result = session.call("read", json!({"path":"docs:alias.txt"})).await;
        assert_eq!(error_code(&result), "denied");
        assert!(
            !result.to_string().contains("no*.md"),
            "real-path check leaked its rule: {result}"
        );
    }
    assert!(fx.base.join("work/docs/plans/notes-private.md").exists());
    assert!(!fx.paths.config_dir.join("new.md").exists());
    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(10), daemon)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

/// Thinking with a plan over the wire (docs/own-plans.md): `plans`,
/// `ask_plan` and `think` are never listed; only the person on this
/// computer gives the yes; a step's text comes as progress in pieces of at
/// most 200 characters and its calls come back with Claude Code's prefix
/// taken off, the agent stopped at them; turning the yes off refuses the
/// next step. With a stand-in `claude` that prints Claude Code's events.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_chat_thinks_with_a_plan_only_once_this_computer_said_yes() {
    if !command_sandbox_works() {
        return;
    }
    let fx = fixture();
    signed_in_claude_fixture(&fx);
    let mut server = FakeServer::start().await;
    pair_for_changes(&fx, &server, false, None);
    let install = fx.base.join("claude-install");
    std::fs::create_dir_all(&install).unwrap();
    let said = "word ".repeat(50);
    let events = [
        json!({ "type": "system", "subtype": "init", "model": "claude-test-1", "parent_tool_use_id": null }),
        json!({ "type": "stream_event", "parent_tool_use_id": null, "event": { "type": "message_start", "message": { "model": "claude-test-1" } } }),
        json!({ "type": "stream_event", "parent_tool_use_id": null, "event": { "type": "content_block_start", "index": 0, "content_block": { "type": "text", "text": "" } } }),
        json!({ "type": "stream_event", "parent_tool_use_id": null, "event": { "type": "content_block_delta", "index": 0, "delta": { "type": "text_delta", "text": said } } }),
        json!({ "type": "assistant", "parent_tool_use_id": null, "message": { "model": "claude-test-1", "content": [{ "type": "tool_use", "id": "toolu_1", "name": "mcp__cww__gmail_search", "input": { "query": "budget" } }] } }),
        json!({ "type": "stream_event", "parent_tool_use_id": null, "event": { "type": "message_delta", "delta": { "stop_reason": "tool_use" }, "usage": { "input_tokens": 10, "output_tokens": 20, "cache_read_input_tokens": 5 } } }),
        json!({ "type": "stream_event", "parent_tool_use_id": null, "event": { "type": "message_stop" } }),
    ];
    let lines: Vec<String> = events.iter().map(Value::to_string).collect();
    std::fs::write(install.join("events.jsonl"), lines.join("\n") + "\n").unwrap();
    let program = install.join("claude");
    std::fs::write(
        &program,
        format!(
            "#!/bin/sh\ncat {}\necho \"$(cat \"$HOME/.claude/.credentials.json\")\" >&2\nexec sleep 60\n",
            install.join("events.jsonl").display()
        ),
    )
    .unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let mut config = Config::load(&fx.paths).unwrap();
    config.coding.claude = Some(program);
    config.plans.offer_claude = true;
    config.save(&fx.paths).unwrap();

    let shutdown = CancellationToken::new();
    let daemon = tokio::spawn(cww::daemon::run(fx.paths.clone(), shutdown.clone(), false));
    let mut s = connect(&mut server).await;

    let tools = s.request("tools/list", json!({})).await;
    for name in ["plans", "ask_plan", "think"] {
        assert!(
            !tool_names(&tools).contains(&name.to_string()),
            "{name} listed"
        );
    }
    let plans = s.call("plans", json!({})).await;
    // ChatGPT isn't offered unless `[plans] offer_codex` was set by hand.
    let listed = plans["structuredContent"]["plans"].as_array().unwrap();
    assert_eq!(listed.len(), 1, "{plans}");
    let claude = &listed[0];
    let refused = s.call("ask_plan", json!({ "agent": "codex" })).await;
    assert_eq!(refused["isError"], true, "{refused}");
    assert!(refused.to_string().contains("isn't offered"), "{refused}");
    assert_eq!(claude["agent"], "claude_code", "{plans}");
    assert_eq!(claude["name"], "Claude");
    assert_eq!(claude["installed"], true, "{plans}");
    assert_eq!(claude["signed_in"], true);
    assert_eq!(claude["billing"], "plan");
    assert_eq!(claude["chats"], false);
    assert_eq!(claude["bot"], Value::Null);
    assert!(!plans.to_string().contains("e2ePLAN"));

    let step = json!({
        "agent": "claude_code",
        "instructions": "Be brief.",
        "transcript": "User: find the budget mail",
        "tools": [{ "name": "gmail_search", "description": "Search mail", "input_schema": { "type": "object" } }],
    });
    let refused = s.call("think", step.clone()).await;
    assert_eq!(error_code(&refused), "not_allowed", "{refused}");

    let asked = s.call("ask_plan", json!({ "agent": "claude_code" })).await;
    assert_eq!(
        asked["structuredContent"],
        json!({ "status": "asked" }),
        "{asked}"
    );
    let status = control(&fx.paths, ControlRequest::Status).await;
    let asks = status["unattended_asks"].as_array().unwrap();
    assert_eq!(asks.len(), 1, "{status}");
    assert_eq!(asks[0]["kind"], "plan");
    assert_eq!(asks[0]["root"], "claude_code");
    assert_eq!(asks[0]["bot"], "");
    control(
        &fx.paths,
        ControlRequest::RootsUnattendedAnswer {
            root: "claude_code".into(),
            bot: String::new(),
            allow: true,
            kind: cww::unattended_asks::AskKind::Plan,
            asked_at: None,
        },
    )
    .await;
    assert!(Config::load(&fx.paths).unwrap().plans.claude_code.chats);
    let mut s = connect_or_keep(&mut server, s).await;
    let already = s.call("ask_plan", json!({ "agent": "claude_code" })).await;
    assert_eq!(already["structuredContent"], json!({ "status": "already" }));
    // The owner's yes isn't a bot's.
    let bots = s.bot_call("think", step.clone(), "42").await;
    assert_eq!(error_code(&bots), "not_allowed", "{bots}");

    let started = Instant::now();
    let (result, progress) = call_with_progress(&mut s, "think", step.clone()).await;
    // A step needs the internet; where the sandbox can't give one (CI's
    // Ubuntu refuses network namespaces), there's nothing more to check.
    let message = result["structuredContent"]["error"]["message"]
        .as_str()
        .unwrap_or_default();
    if message == "the sandbox couldn't start it" || message.contains("its own network") {
        eprintln!("no network for commands here");
        shutdown.cancel();
        let _ = tokio::time::timeout(Duration::from_secs(10), daemon).await;
        return;
    }
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "stopped at its call"
    );
    assert_ne!(result["isError"], true, "{result}");
    let answer = &result["structuredContent"];
    assert_eq!(answer["stop"], "tool_use", "{answer}");
    assert_eq!(answer["text"], said);
    assert_eq!(answer["model"], "claude-test-1");
    assert_eq!(
        answer["tool_calls"],
        json!([{ "id": "toolu_1", "name": "gmail_search", "arguments": { "query": "budget" } }])
    );
    assert_eq!(
        answer["usage"],
        json!({ "input_tokens": 15, "output_tokens": 20, "cached_tokens": 5 })
    );
    let messages: Vec<&str> = progress
        .iter()
        .map(|p| p["message"].as_str().unwrap())
        .collect();
    assert!(
        messages.iter().all(|m| m.chars().count() <= 200),
        "{progress:?}"
    );
    assert_eq!(messages.concat(), said);
    let counts: Vec<u64> = progress
        .iter()
        .map(|p| p["progress"].as_f64().unwrap() as u64)
        .collect();
    assert!(counts.windows(2).all(|w| w[0] < w[1]), "{counts:?}");
    assert_eq!(counts.last().copied(), Some(250));
    assert!(!result.to_string().contains("e2ePLAN"));

    let entries = control(&fx.paths, ControlRequest::AuditTail { lines: Some(50) }).await;
    let entries = entries["entries"].as_array().unwrap();
    let think = entries
        .iter()
        .rev()
        .find(|e| e["event"] == "think")
        .unwrap();
    let detail = think["detail"].as_str().unwrap();
    assert!(
        detail.contains("claude_code for the owner: tool_use, 1 tool calls"),
        "{detail}"
    );
    assert!(
        !entries
            .iter()
            .any(|e| e.to_string().contains("find the budget mail"))
    );
    assert!(entries.iter().any(|e| e["event"] == "plan_asked"));
    assert!(entries.iter().any(|e| e["event"] == "plan_allowed"));

    control(
        &fx.paths,
        ControlRequest::PlansAllow {
            agent: "claude".into(),
            bot: None,
            allow: false,
        },
    )
    .await;
    let mut s = connect_or_keep(&mut server, s).await;
    let refused = s.call("think", step).await;
    assert_eq!(error_code(&refused), "not_allowed", "{refused}");
    assert!(
        std::fs::read_dir(fx.paths.data_dir.join("thinking"))
            .unwrap()
            .next()
            .is_none()
    );

    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(10), daemon)
        .await
        .expect("daemon stops")
        .unwrap()
        .unwrap();
}

/// The server takes back a yes to think with a plan over the wire
/// (`withdraw_plan`, PROTOCOL.md 7.2.2): never listed, it needs no yes here
/// and no offer of the agent, takes the owner's yes and then a bot's, says
/// "already" when there's none, and is audited.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_server_takes_back_a_plans_yes_without_asking() {
    let fx = fixture();
    let mut server = FakeServer::start().await;
    pair_for_changes(&fx, &server, false, None);
    let mut config = Config::load(&fx.paths).unwrap();
    config.plans.codex.chats = true;
    config.plans.codex.bots = vec!["42".into()];
    assert!(!config.plans.offer_codex, "withdrawing needs no offer");
    config.save(&fx.paths).unwrap();

    let shutdown = CancellationToken::new();
    let daemon = tokio::spawn(cww::daemon::run(fx.paths.clone(), shutdown.clone(), false));
    let mut s = connect(&mut server).await;

    let tools = s.request("tools/list", json!({})).await;
    assert!(!tool_names(&tools).contains(&"withdraw_plan".to_string()));

    let withdrawn = s.call("withdraw_plan", json!({ "agent": "codex" })).await;
    assert_eq!(
        withdrawn["structuredContent"],
        json!({ "status": "withdrawn" }),
        "{withdrawn}"
    );
    let config = Config::load(&fx.paths).unwrap();
    assert!(!config.plans.codex.chats);
    assert_eq!(
        config.plans.codex.bots,
        vec!["42".to_string()],
        "a bot's yes is its own"
    );

    let mut s = connect_or_keep(&mut server, s).await;
    let already = s.call("withdraw_plan", json!({ "agent": "codex" })).await;
    assert_eq!(already["structuredContent"], json!({ "status": "already" }));
    let bot = s
        .bot_call("withdraw_plan", json!({ "agent": "codex" }), "42")
        .await;
    assert_eq!(
        bot["structuredContent"],
        json!({ "status": "withdrawn" }),
        "{bot}"
    );
    assert!(Config::load(&fx.paths).unwrap().plans.codex.bots.is_empty());
    let mut s = connect_or_keep(&mut server, s).await;
    let refused = s.call("withdraw_plan", json!({ "agent": "gemini" })).await;
    assert_eq!(refused["isError"], true, "{refused}");

    let entries = control(&fx.paths, ControlRequest::AuditTail { lines: Some(50) }).await;
    let withdrawals: Vec<&str> = entries["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["event"] == "plan_withdrawn")
        .map(|e| e["detail"].as_str().unwrap())
        .collect();
    assert_eq!(withdrawals, ["codex for your chats", "codex for bot 42"]);

    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(10), daemon)
        .await
        .expect("daemon stops")
        .unwrap()
        .unwrap();
}

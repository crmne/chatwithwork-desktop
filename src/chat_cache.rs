//! The chats a client has read, kept on this computer, encrypted, so the
//! terminal UI can still show them without internet.
//!
//! The daemon relays every chat read (see [`crate::chats`]), so it keeps
//! the last answer to `chats` (the list) and to `chat` for each chat read,
//! and keeps the list current with the live list's changes. While Chat
//! with Work can't be reached, it answers those two reads from here,
//! marked with `cached_at`. Nothing else is answered offline.
//!
//! **Encryption.** Each file is sealed with AES-256-GCM under a key derived
//! with HKDF-SHA256 from the device's private key and the server origin
//! ([`crate::auth::key::DeviceKey::derive_aead_key`]): no new secret is
//! stored, and the sandboxed daemon never writes to the keychain. Each
//! write has a fresh random nonce, and the associated data binds the
//! format version, the server origin and what the file holds (`list` or
//! the chat's number), so a file can't be swapped for another chat's or
//! another server's. A file that fails to open is deleted, never trusted.
//! Logging out, re-pairing or a revocation deletes the device key, which
//! makes anything left unreadable; the files are deleted then too.
//!
//! **Files.** `chat-cache/` in the daemon's data directory (0700), one file
//! per chat and one for the list (0600), each written atomically:
//!
//! ```text
//! "CWWC" | version (1 byte) | nonce (12 bytes) | ciphertext | tag (16 bytes)
//! ```
//!
//! The plaintext is `{"saved_at": <RFC 3339>, "value": <the server's JSON>}`.
//! `check.cwwc` holds nothing but proves which key wrote the folder: when
//! it doesn't open, the folder belongs to an earlier pairing and is
//! emptied. The oldest files (by when they were last read or saved) go
//! first once the folder is over its size, and any not read for longer
//! than the age limit.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, anyhow};
use ring::aead::{Aad, LessSafeKey, NONCE_LEN, Nonce};
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::{Value, json};

use crate::auth::key::DeviceKey;
use crate::control::Refusal;
use crate::paths::Paths;

/// The folder's name in the data directory.
pub const DIR: &str = "chat-cache";

const MAGIC: &[u8; 4] = b"CWWC";
const VERSION: u8 = 1;
/// The HKDF label (and salt) the key is derived for.
const PURPOSE: &str = "cww chat cache v1";
const EXTENSION: &str = "cwwc";
const CHECK: &str = "check";
const LIST: &str = "list";
const TAG_LEN: usize = 16;

/// Refusal codes after which nothing cached may be kept: the computer was
/// revoked, or the owner took its chats back.
const PURGE_CODES: &[&str] = &[
    "revoked",
    "chat_access_required",
    "insufficient_scope",
    "invalid_token",
    "forbidden",
    "not_paired",
];

/// Where the cache lives.
pub fn dir(paths: &Paths) -> PathBuf {
    paths.data_dir.join(DIR)
}

/// Delete every cached chat, for `cww logout`, a new pairing and
/// `cww daemon uninstall --purge`. True when there was something to delete.
pub fn purge_dir(paths: &Paths) -> Result<bool> {
    let dir = dir(paths);
    match fs::remove_dir_all(&dir) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e).with_context(|| format!("removing {}", dir.display())),
    }
}

/// How much the cache may keep.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub max_bytes: u64,
    /// Files not read or saved for this long are deleted.
    pub max_age: Duration,
}

/// What a cached read is: the list, or one chat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Item {
    List,
    Chat(u64),
}

impl Item {
    // Only the lines read on screen and the navigation needed to find them.
    // A cached response is never a request to approve or resume a change.
    fn for_reading(&self, value: &Value) -> Value {
        match self {
            Item::Chat(_) => json!({
                "chat": summary(&value["chat"]),
                "entries": value["entries"],
            }),
            Item::List => {
                let mut list = select(
                    value,
                    &["projects", "account", "user", "pins", "copy_answers_as"],
                );
                list["chats"] = value["chats"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(summary)
                    .collect::<Vec<_>>()
                    .into();
                list
            }
        }
    }

    /// The name the file is saved and sealed under. Chat numbers are
    /// checked to be digits before they get here.
    fn name(&self) -> String {
        match self {
            Self::List => LIST.into(),
            Self::Chat(chat) => format!("chat-{chat}"),
        }
    }
}

fn select(value: &Value, fields: &[&str]) -> Value {
    Value::Object(
        fields
            .iter()
            .filter_map(|&name| {
                value
                    .get(name)
                    .map(|field| (name.to_owned(), field.clone()))
            })
            .collect(),
    )
}

fn summary(chat: &Value) -> Value {
    select(
        chat,
        &[
            "number",
            "title",
            "project",
            "mine",
            "updated_at",
            "created_at",
            "last_asked_at",
            "model",
        ],
    )
}

pub struct ChatCache {
    dir: PathBuf,
    origin: String,
    key: LessSafeKey,
    limits: Limits,
    /// Held for every file operation, so two writes of one file don't
    /// race and a purge leaves nothing behind. True once purged: nothing
    /// is read or written after that.
    purged: Mutex<bool>,
    /// A response in flight when access changed must never restore a deleted copy.
    revision: AtomicU64,
    /// The live list's changes, applied in order on a thread of their own.
    queue: Mutex<Option<mpsc::Sender<(u64, Value)>>>,
}

impl ChatCache {
    /// Open the cache in `dir` for the device `key` paired with `origin`.
    /// Files another key wrote are deleted, and so is anything over the
    /// limits.
    pub fn open(dir: &Path, key: &DeviceKey, origin: &str, limits: Limits) -> Result<Self> {
        crate::paths::ensure_private_dir(dir)?;
        let cache = Self {
            dir: dir.to_path_buf(),
            origin: origin.to_string(),
            key: key.derive_aead_key(PURPOSE, origin)?,
            limits,
            purged: Mutex::new(false),
            revision: AtomicU64::new(0),
            queue: Mutex::new(None),
        };
        let _lock = cache.purged.lock().expect("chat cache");
        let check = cache.file(CHECK);
        let ours = fs::read(&check)
            .ok()
            .is_some_and(|bytes| cache.unseal(CHECK, &bytes).is_some());
        if !ours {
            // An earlier pairing's files, or ones whose check was lost:
            // none of them can be trusted to be this device's.
            cache.remove_all()?;
            crate::paths::write_private_file(&check, &cache.seal(CHECK, b"{}")?)?;
        }
        cache.enforce_limits();
        drop(_lock);
        Ok(cache)
    }

    /// Only list and transcript GETs take this path. An HTTP refusal never
    /// falls back to local history, even if its message says "unreachable".
    pub fn read_through(&self, item: Item, get: impl FnOnce() -> Result<Value>) -> Result<Value> {
        let revision = self.revision.load(Ordering::Acquire);
        match get() {
            Ok(value) => {
                let valid = match item {
                    Item::List => value["chats"].is_array(),
                    Item::Chat(number) => {
                        value["chat"]["number"].as_u64() == Some(number)
                            && value["entries"].is_array()
                    }
                };
                if value["offline_copies"] != true {
                    self.clear();
                } else if valid {
                    self.keep(&item, &item.for_reading(&value), revision);
                } else if item == Item::List {
                    self.clear();
                } else {
                    self.remove(&item);
                }
                Ok(value)
            }
            Err(error) => {
                let Some(reason) = error.downcast_ref::<Refusal>() else {
                    return Err(error);
                };
                match reason.code.as_str() {
                    "unreachable" if reason.details.get("status").is_none() => {
                        if let Some(copy) = self.load(&item) {
                            return Ok(copy);
                        }
                    }
                    "not_found" if item != Item::List => self.remove(&item),
                    "not_found" | "unsupported" => self.clear(),
                    _ => self.check_refusal(reason),
                }
                Err(error)
            }
        }
    }

    /// Access can also be withdrawn during a write or token refresh.
    pub fn check_refusal(&self, refusal: &Refusal) {
        if PURGE_CODES.contains(&refusal.code.as_str())
            || matches!(refusal.details["status"].as_u64(), Some(401 | 403))
        {
            self.clear();
        }
    }

    /// Drop every copy. A later successful read needs fresh permission.
    pub fn clear(&self) {
        let purged = self.purged.lock().expect("chat cache");
        if *purged {
            return;
        }
        self.revision.fetch_add(1, Ordering::AcqRel);
        let _ = fs::remove_file(self.file(CHECK));
        if let Err(e) = self.remove_all() {
            tracing::warn!("can't clear offline copies: {e}");
            return;
        }
        // A missing check also makes a partial deletion fail closed on restart.
        if self
            .seal(CHECK, b"{}")
            .and_then(|bytes| crate::paths::write_private_file(&self.file(CHECK), &bytes))
            .is_err()
        {
            tracing::warn!("can't initialize the cleared chat cache");
        }
    }

    fn disallows_copies(update: &Value) -> bool {
        matches!(update["event"].as_str(), Some("refused" | "unsupported"))
            || (update["event"] == "account" && update["offline_copies"] != true)
    }

    /// The cached answer to `item`, with `cached_at` set to when it was
    /// saved, or `None`. Counts as a read for the age limit.
    pub fn load(&self, item: &Item) -> Option<Value> {
        let purged = self.purged.lock().expect("chat cache");
        if *purged || !self.file(CHECK).is_file() {
            return None;
        }
        let (saved_at, mut value) = self.read(&item.name())?;
        let path = self.file(&item.name());
        if let Ok(file) = fs::OpenOptions::new().write(true).open(&path) {
            let _ = file.set_modified(SystemTime::now());
        }
        drop(purged);
        if let Some(object) = value.as_object_mut() {
            object.insert("cached_at".into(), json!(saved_at));
        }
        Some(value)
    }

    #[cfg(test)]
    fn store(&self, item: &Item, value: &Value) {
        self.keep(item, value, self.revision.load(Ordering::Acquire));
    }

    fn keep(&self, item: &Item, value: &Value, revision: u64) {
        let purged = self.purged.lock().expect("chat cache");
        if *purged
            || !self.file(CHECK).is_file()
            || self.revision.load(Ordering::Acquire) != revision
        {
            return;
        }
        if item == &Item::List {
            // Revalidate access after reconnect. A list is bounded, so an
            // older chat outside it needs a fresh visit to be available again.
            let visible: HashSet<_> = value["chats"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|chat| chat["number"].as_u64())
                .collect();
            self.revision.fetch_add(1, Ordering::AcqRel);
            if let Ok(files) = fs::read_dir(&self.dir) {
                for file in files.flatten() {
                    let path = file.path();
                    if let Some(id) = path
                        .file_stem()
                        .and_then(|f| f.to_str())
                        .and_then(|name| name.strip_prefix("chat-"))
                        .and_then(|id| id.parse::<u64>().ok())
                        && !visible.contains(&id)
                    {
                        let _ = fs::remove_file(path);
                    }
                }
            }
        }
        if let Err(e) = self.write(&item.name(), value) {
            tracing::warn!("can't save the chat cache: {e:#}");
        }
        self.enforce_limits();
        drop(purged);
    }

    /// Forget one chat: it was deleted, or is out of the owner's sight.
    pub fn remove(&self, item: &Item) {
        let purged = self.purged.lock().expect("chat cache");
        if *purged {
            return;
        }
        self.revision.fetch_add(1, Ordering::AcqRel);
        let _ = fs::remove_file(self.file(&item.name()));
        // Titles may also appear in pins and in the nested sidebar.
        let _ = fs::remove_file(self.file(LIST));
    }

    /// A replacement client takes over this folder. A late reply or
    /// list event for this session must not change its contents.
    pub fn close(&self) {
        *self.purged.lock().expect("chat cache") = true;
        self.queue.lock().expect("chat cache").take();
    }

    /// Delete everything, and keep nothing more.
    pub fn purge(&self) {
        let mut purged = self.purged.lock().expect("chat cache");
        if *purged {
            return;
        }
        *purged = true;
        if let Err(e) = fs::remove_dir_all(&self.dir)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!("can't delete the chat cache: {e}");
        }
        self.queue.lock().expect("chat cache").take();
    }

    /// Apply a change the live list sent (CONTROL.md, the `chats` event)
    /// to the cached list, in the order they come, off the caller's thread.
    pub fn queue_list_event(self: &Arc<Self>, update: Value) {
        // Refusals take effect before the event reaches any reader.
        // Earlier live events must not reinsert a chat after its removal.
        if Self::disallows_copies(&update) || update["event"] == "removed" {
            self.apply_list_event(&update);
            return;
        }
        let mut queue = self.queue.lock().expect("chat cache");
        if queue.is_none() {
            let (tx, rx) = mpsc::channel::<(u64, Value)>();
            let cache = Arc::downgrade(self);
            let spawned = std::thread::Builder::new()
                .name("chat-cache".into())
                .spawn(move || {
                    for (revision, update) in rx {
                        let Some(cache) = cache.upgrade() else { break };
                        cache.update_list(&update, revision);
                    }
                });
            if spawned.is_err() {
                return;
            }
            *queue = Some(tx);
        }
        if let Some(tx) = queue.as_ref() {
            let _ = tx.send((self.revision.load(Ordering::Acquire), update));
        }
    }

    /// Apply one change of the live list to the cached list, if there is
    /// one: a chat started or changed, one removed (its transcript goes
    /// too), the projects, or the header.
    pub fn apply_list_event(&self, update: &Value) {
        self.update_list(update, self.revision.load(Ordering::Acquire));
    }

    fn update_list(&self, update: &Value, revision: u64) {
        if Self::disallows_copies(update) {
            self.clear();
            return;
        }
        let purged = self.purged.lock().expect("chat cache");
        if *purged
            || !self.file(CHECK).is_file()
            || (update["event"] != "removed" && self.revision.load(Ordering::Acquire) != revision)
        {
            return;
        }
        if update["event"] == "removed"
            && let Some(number) = update["number"].as_u64()
        {
            self.revision.fetch_add(1, Ordering::AcqRel);
            let _ = fs::remove_file(self.file(&Item::Chat(number).name()));
        }
        let Some((_, mut list)) = self.read(LIST) else {
            return;
        };
        if !apply_to_list(&mut list, update) {
            return;
        }
        if let Err(e) = self.write(LIST, &list) {
            tracing::warn!("can't save the chat cache: {e:#}");
        }
        drop(purged);
    }

    fn file(&self, name: &str) -> PathBuf {
        self.dir.join(format!("{name}.{EXTENSION}"))
    }

    /// The associated data of `name`'s file: the format, this server, and
    /// what the file holds.
    fn aad(&self, name: &str) -> Vec<u8> {
        let mut aad = Vec::with_capacity(32 + self.origin.len() + name.len());
        aad.extend_from_slice(MAGIC);
        aad.push(VERSION);
        aad.extend_from_slice(self.origin.as_bytes());
        aad.push(0);
        aad.extend_from_slice(name.as_bytes());
        aad
    }

    fn seal(&self, name: &str, plaintext: &[u8]) -> Result<Vec<u8>> {
        let mut nonce = [0u8; NONCE_LEN];
        SystemRandom::new()
            .fill(&mut nonce)
            .map_err(|_| anyhow!("no randomness for the chat cache"))?;
        let mut sealed = plaintext.to_vec();
        self.key
            .seal_in_place_append_tag(
                Nonce::assume_unique_for_key(nonce),
                Aad::from(self.aad(name)),
                &mut sealed,
            )
            .map_err(|_| anyhow!("sealing the chat cache"))?;
        let mut out = Vec::with_capacity(MAGIC.len() + 1 + NONCE_LEN + sealed.len());
        out.extend_from_slice(MAGIC);
        out.push(VERSION);
        out.extend_from_slice(&nonce);
        out.extend_from_slice(&sealed);
        Ok(out)
    }

    /// The plaintext of `name`'s file, or `None` for anything that isn't
    /// exactly what this key sealed under that name.
    fn unseal(&self, name: &str, bytes: &[u8]) -> Option<Vec<u8>> {
        let header = MAGIC.len() + 1 + NONCE_LEN;
        if bytes.len() < header + TAG_LEN
            || &bytes[..MAGIC.len()] != MAGIC
            || bytes[MAGIC.len()] != VERSION
        {
            return None;
        }
        let nonce = Nonce::try_assume_unique_for_key(&bytes[MAGIC.len() + 1..header]).ok()?;
        let mut sealed = bytes[header..].to_vec();
        let plain = self
            .key
            .open_in_place(nonce, Aad::from(self.aad(name)), &mut sealed)
            .ok()?;
        Some(plain.to_vec())
    }

    /// `(saved_at, value)` from `name`'s file. A file that doesn't open,
    /// or is past the age limit, is deleted. Call with the lock held.
    fn read(&self, name: &str) -> Option<(String, Value)> {
        let path = self.file(name);
        let bytes = fs::read(&path).ok()?;
        let stale = fs::metadata(&path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|at| at.elapsed().ok())
            .is_some_and(|age| age > self.limits.max_age);
        let entry = (!stale)
            .then(|| self.unseal(name, &bytes))
            .flatten()
            .and_then(|plain| serde_json::from_slice::<Value>(&plain).ok())
            .filter(|entry| entry["saved_at"].is_string() && entry["value"].is_object());
        match entry {
            Some(mut entry) => Some((
                entry["saved_at"].as_str().unwrap_or_default().to_string(),
                entry["value"].take(),
            )),
            None => {
                if !stale {
                    tracing::warn!("deleting {}: it doesn't open", path.display());
                }
                let _ = fs::remove_file(&path);
                None
            }
        }
    }

    /// Seal and save `value` as `name`. Call with the lock held.
    fn write(&self, name: &str, value: &Value) -> Result<()> {
        let plain = serde_json::to_vec(&json!({
            "saved_at": crate::audit::now(),
            "value": value,
        }))?;
        crate::paths::write_private_file(&self.file(name), &self.seal(name, &plain)?)
    }

    /// Delete every file in the folder. Call with the lock held.
    fn remove_all(&self) -> Result<()> {
        for entry in
            fs::read_dir(&self.dir).with_context(|| format!("reading {}", self.dir.display()))?
        {
            let entry = entry?;
            let path = entry.path();
            let removed = if entry.file_type().is_ok_and(|t| t.is_dir()) {
                fs::remove_dir_all(&path)
            } else {
                fs::remove_file(&path)
            };
            removed.with_context(|| format!("removing {}", path.display()))?;
        }
        Ok(())
    }

    /// Delete what's past the age limit, then the least recently used
    /// files until the folder fits. The check file always stays. Call with
    /// the lock held.
    fn enforce_limits(&self) {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return;
        };
        let check = self.file(CHECK);
        let mut files: Vec<(SystemTime, u64, PathBuf)> = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = entry.metadata() else { continue };
            if path == check || !meta.is_file() {
                continue;
            }
            let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            let leftover = path.extension().and_then(|e| e.to_str()) != Some(EXTENSION);
            let old = modified
                .elapsed()
                .is_ok_and(|age| age > self.limits.max_age);
            // A temporary file a crash left behind, or anything too old.
            if old
                || (leftover
                    && modified
                        .elapsed()
                        .is_ok_and(|a| a > Duration::from_secs(60)))
            {
                let _ = fs::remove_file(&path);
                continue;
            }
            files.push((modified, meta.len(), path));
        }
        let mut total: u64 = files.iter().map(|(_, len, _)| len).sum();
        files.sort();
        for (_, len, path) in files {
            if total <= self.limits.max_bytes {
                break;
            }
            if fs::remove_file(&path).is_ok() {
                total = total.saturating_sub(len);
            }
        }
    }
}

/// Apply a live list change to the list's JSON, as a client would. False
/// when it says nothing about the list.
fn apply_to_list(list: &mut Value, update: &Value) -> bool {
    match update["event"].as_str() {
        Some("chat") => {
            let chat = &update["chat"];
            let Some(number) = chat["number"].as_u64() else {
                return false;
            };
            let Some(chats) = list["chats"].as_array_mut() else {
                return false;
            };
            chats.retain(|c| c["number"].as_u64() != Some(number));
            chats.push(summary(chat));
            // Newest first, as the server lists them.
            chats.sort_by_key(|chat| std::cmp::Reverse(updated_at(chat)));
            true
        }
        Some("removed") => {
            let Some(number) = update["number"].as_u64() else {
                return false;
            };
            let Some(chats) = list["chats"].as_array_mut() else {
                return false;
            };
            chats.retain(|c| c["number"].as_u64() != Some(number));
            // An older sidebar can still include its title. Use the flat list
            // until the next authorized refresh reconstructs the tree.
            if let Some(fields) = list.as_object_mut() {
                fields.remove("sidebar");
                fields.remove("pins");
            }
            true
        }
        Some("projects") if update["projects"].is_array() => {
            list["projects"] = update["projects"].clone();
            true
        }
        Some("account") => {
            for key in ["account", "user", "copy_answers_as"] {
                if let Some(value) = update.get(key) {
                    list[key] = value.clone();
                }
            }
            true
        }
        _ => false,
    }
}

/// A chat's `updated_at` as a time, for sorting; unreadable ones sort last.
fn updated_at(chat: &Value) -> Option<time::OffsetDateTime> {
    use time::format_description::well_known::Rfc3339;
    time::OffsetDateTime::parse(chat["updated_at"].as_str()?, &Rfc3339).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SERVER: &str = "https://chatwithwork.com";

    fn limits() -> Limits {
        Limits {
            max_bytes: 10 * 1024 * 1024,
            max_age: Duration::from_secs(90 * 24 * 3600),
        }
    }

    fn open(dir: &Path, key: &DeviceKey) -> ChatCache {
        ChatCache::open(dir, key, SERVER, limits()).unwrap()
    }

    fn chat(n: u64) -> Item {
        Item::Chat(n)
    }

    fn files(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    fn age(path: &Path, by: Duration) {
        let file = fs::OpenOptions::new().write(true).open(path).unwrap();
        file.set_modified(SystemTime::now() - by).unwrap();
    }

    fn transcript(number: u64) -> Value {
        json!({
            "offline_copies": true, "chat": { "number":number, "title":"Budget",
                "can": {"delete": true}, "share":{"url":"https://example.test/secret"}},
            "entries": [{"kind":"message","text":"Projected costs"}],
            "questions": [{"field":"question"}], "approvals": [{"id":42}],
            "queued": [{"text":"Draft"}], "bot_draft": {"name":"My bot"}, "new_field": "sensitive"
        })
    }

    fn offline() -> Result<Value> {
        Err(Refusal::new("unreachable", "No connection").into())
    }

    #[test]
    fn only_a_transport_failure_can_return_a_read_only_copy() {
        let tmp = tempfile::tempdir().unwrap();
        let cache = open(tmp.path(), &DeviceKey::generate().unwrap());
        let reply = cache.read_through(chat(7), || Ok(transcript(7))).unwrap();
        assert_eq!(reply, transcript(7), "a live read still offers approvals");
        let copy = cache.read_through(chat(7), offline).unwrap();
        assert_eq!(copy["chat"]["title"], "Budget");
        assert_eq!(copy["entries"][0]["text"], "Projected costs");
        assert!(copy["cached_at"].is_string());
        assert_eq!(copy.as_object().unwrap().len(), 3);
        assert!(copy["chat"].get("share").is_none());
        assert!(copy["chat"].get("can").is_none());
        assert!(cache.read_through(chat(8), offline).is_err());
        let failed = || {
            Err(Refusal::new("unreachable", "HTTP failure")
                .with_details(json!({"status": 503}))
                .into())
        };
        assert!(cache.read_through(chat(7), failed).is_err());
        assert!(
            cache
                .read_through(chat(7), || Err(anyhow!("bad JSON")))
                .is_err()
        );
        assert!(cache.read_through(chat(7), offline).is_ok());
    }

    #[test]
    fn no_consent_missing_consent_and_revocations_all_clear_copies() {
        let tmp = tempfile::tempdir().unwrap();
        let cache = open(tmp.path(), &DeviceKey::generate().unwrap());
        for reply in [
            json!({"chats":[],"offline_copies":false}),
            json!({"chats":[]}),
            json!({"chats":[],"offline_copies":"true"}),
        ] {
            cache.read_through(chat(7), || Ok(transcript(7))).unwrap();
            cache.read_through(Item::List, || Ok(reply)).unwrap();
            assert!(cache.read_through(chat(7), offline).is_err());
            assert!(cache.read_through(Item::List, offline).is_err());
        }
        for code in PURGE_CODES.iter().copied().chain(["unsupported"]) {
            cache.read_through(chat(7), || Ok(transcript(7))).unwrap();
            let refused = || Err(Refusal::new(code, "Refused").into());
            assert!(cache.read_through(Item::List, refused).is_err());
            assert!(cache.read_through(chat(7), offline).is_err(), "{code}");
        }
        for status in [401, 403] {
            cache.read_through(chat(7), || Ok(transcript(7))).unwrap();
            let denied = || {
                Err(Refusal::new("other", "Denied")
                    .with_details(json!({"status": status}))
                    .into())
            };
            assert!(cache.read_through(chat(7), denied).is_err());
            assert!(cache.read_through(chat(7), offline).is_err());
        }
    }

    #[test]
    fn an_unavailable_list_and_a_missing_check_leave_no_readable_history() {
        let tmp = tempfile::tempdir().unwrap();
        let cache = open(tmp.path(), &DeviceKey::generate().unwrap());
        cache.read_through(chat(7), || Ok(transcript(7))).unwrap();
        let not_found = || Err(Refusal::new("not_found", "Missing list").into());
        assert!(cache.read_through(Item::List, not_found).is_err());
        assert!(cache.read_through(chat(7), offline).is_err());
        cache.read_through(chat(7), || Ok(transcript(7))).unwrap();
        fs::remove_file(cache.file(CHECK)).unwrap();
        assert!(cache.read_through(chat(7), offline).is_err());
        cache.read_through(chat(8), || Ok(transcript(8))).unwrap();
        assert!(!cache.file(&chat(8).name()).exists());
    }

    #[test]
    fn a_list_revalidates_chats_and_late_reads_cannot_restore_a_revoked_chat() {
        let tmp = tempfile::tempdir().unwrap();
        let cache = open(tmp.path(), &DeviceKey::generate().unwrap());
        let list = json!({"chats":[transcript(1)["chat"]],"offline_copies":true,"models":[1,2],"new_field":"secret"});
        for n in [1, 2] {
            cache.read_through(chat(n), || Ok(transcript(n))).unwrap();
        }
        cache.read_through(Item::List, || Ok(list.clone())).unwrap();
        assert!(cache.load(&chat(1)).is_some());
        assert!(cache.load(&chat(2)).is_none());
        let saved = cache.read_through(Item::List, offline).unwrap();
        assert!(saved.get("new_field").is_none());
        assert!(saved["chats"][0].get("share").is_none());
        cache
            .read_through(chat(1), || {
                cache.apply_list_event(&json!({"event":"removed","number":1}));
                Ok(transcript(1))
            })
            .unwrap();
        assert!(cache.load(&chat(1)).is_none());
        assert_eq!(cache.load(&Item::List).unwrap()["chats"], json!([]));
        cache
            .read_through(chat(1), || {
                cache.apply_list_event(&json!({"event":"account","offline_copies":false}));
                Ok(transcript(1))
            })
            .unwrap();
        assert!(cache.load(&chat(1)).is_none());
        assert!(cache.load(&Item::List).is_none());
    }

    #[test]
    fn a_changed_number_or_missing_chat_cannot_replay_its_previous_contents() {
        let tmp = tempfile::tempdir().unwrap();
        let cache = open(tmp.path(), &DeviceKey::generate().unwrap());
        cache.read_through(chat(7), || Ok(transcript(7))).unwrap();
        cache.read_through(chat(7), || Ok(transcript(2))).unwrap();
        assert!(cache.load(&chat(7)).is_none());
        assert!(cache.load(&chat(2)).is_none());
        cache.read_through(chat(7), || Ok(transcript(7))).unwrap();
        assert!(
            cache
                .read_through(chat(7), || Err(Refusal::new("not_found", "Deleted").into()))
                .is_err()
        );
        assert!(cache.load(&chat(7)).is_none());
    }

    #[test]
    fn a_round_trip_says_when_it_was_saved_and_hides_the_contents() {
        let tmp = tempfile::tempdir().unwrap();
        let key = DeviceKey::generate().unwrap();
        let cache = open(tmp.path(), &key);
        let transcript = json!({ "chat": { "number": 42, "title": "Q3 budget" }, "entries": [] });
        cache.store(&chat(42), &transcript);

        let loaded = cache.load(&chat(42)).unwrap();
        assert_eq!(loaded["chat"]["title"], "Q3 budget");
        assert!(loaded["cached_at"].as_str().unwrap().ends_with('Z'));
        assert!(cache.load(&Item::List).is_none());

        let bytes = fs::read(tmp.path().join("chat-42.cwwc")).unwrap();
        assert_eq!(&bytes[..5], b"CWWC\x01");
        assert!(
            !bytes.windows(9).any(|w| w == b"Q3 budget"),
            "the title is encrypted"
        );
        // A fresh nonce per write: the same value seals differently.
        cache.store(&chat(42), &transcript);
        assert_ne!(fs::read(tmp.path().join("chat-42.cwwc")).unwrap(), bytes);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(tmp.path()), 0o700);
            assert_eq!(mode(&tmp.path().join("chat-42.cwwc")), 0o600);
        }
    }

    #[test]
    fn a_tampered_file_is_deleted_not_trusted() {
        let tmp = tempfile::tempdir().unwrap();
        let key = DeviceKey::generate().unwrap();
        let cache = open(tmp.path(), &key);
        cache.store(&chat(7), &json!({ "entries": ["hello"] }));
        let path = tmp.path().join("chat-7.cwwc");
        let mut bytes = fs::read(&path).unwrap();
        let last = bytes.len() - 20;
        bytes[last] ^= 1;
        fs::write(&path, &bytes).unwrap();

        assert!(cache.load(&chat(7)).is_none());
        assert!(!path.exists(), "deleted");

        // Truncated, or not ours at all.
        for junk in [&b"CWWC"[..], b"not a cache file at all, just junk"] {
            fs::write(&path, junk).unwrap();
            assert!(cache.load(&chat(7)).is_none());
            assert!(!path.exists());
        }
    }

    #[test]
    fn a_file_swapped_between_chats_or_servers_doesnt_open() {
        let tmp = tempfile::tempdir().unwrap();
        let key = DeviceKey::generate().unwrap();
        let cache = open(tmp.path(), &key);
        cache.store(&chat(1), &json!({ "secret": "chat one" }));
        cache.store(&chat(2), &json!({ "secret": "chat two" }));
        fs::copy(
            tmp.path().join("chat-1.cwwc"),
            tmp.path().join("chat-2.cwwc"),
        )
        .unwrap();
        assert!(cache.load(&chat(2)).is_none(), "chat 1's file as chat 2");
        fs::copy(tmp.path().join("chat-1.cwwc"), tmp.path().join("list.cwwc")).unwrap();
        assert!(cache.load(&Item::List).is_none(), "a chat as the list");
        assert_eq!(cache.load(&chat(1)).unwrap()["secret"], "chat one");

        // The same key, paired with another server, opens nothing of it.
        let elsewhere = tempfile::tempdir().unwrap();
        let other =
            ChatCache::open(elsewhere.path(), &key, "https://other.example", limits()).unwrap();
        fs::copy(
            tmp.path().join("chat-1.cwwc"),
            elsewhere.path().join("chat-1.cwwc"),
        )
        .unwrap();
        assert!(other.load(&chat(1)).is_none());
    }

    #[test]
    fn a_new_device_key_empties_what_the_old_one_wrote() {
        let tmp = tempfile::tempdir().unwrap();
        let old = DeviceKey::generate().unwrap();
        let cache = open(tmp.path(), &old);
        cache.store(&Item::List, &json!({ "chats": [] }));
        cache.store(&chat(3), &json!({ "entries": [] }));
        drop(cache);

        // Re-paired: a new key can't read the files, and they're deleted
        // as soon as the cache opens.
        let new = DeviceKey::generate().unwrap();
        let cache = open(tmp.path(), &new);
        assert_eq!(files(tmp.path()), vec!["check.cwwc"]);
        assert!(cache.load(&Item::List).is_none());

        // The same key opens its own files again, after a restart.
        cache.store(&chat(3), &json!({ "entries": [1] }));
        drop(cache);
        let again = open(tmp.path(), &new);
        assert_eq!(again.load(&chat(3)).unwrap()["entries"][0], 1);
        let restored = DeviceKey::from_stored(&new.to_stored()).unwrap();
        assert!(open(tmp.path(), &restored).load(&chat(3)).is_some());
    }

    #[test]
    fn files_without_a_check_are_not_trusted() {
        let tmp = tempfile::tempdir().unwrap();
        let key = DeviceKey::generate().unwrap();
        let cache = open(tmp.path(), &key);
        cache.store(&chat(5), &json!({ "entries": [] }));
        drop(cache);
        fs::remove_file(tmp.path().join("check.cwwc")).unwrap();
        let cache = open(tmp.path(), &key);
        assert!(cache.load(&chat(5)).is_none());
        assert_eq!(files(tmp.path()), vec!["check.cwwc"]);
    }

    #[test]
    fn the_oldest_files_go_first_once_over_the_size() {
        let tmp = tempfile::tempdir().unwrap();
        let key = DeviceKey::generate().unwrap();
        let big = "x".repeat(4000);
        let cache = ChatCache::open(
            tmp.path(),
            &key,
            SERVER,
            Limits {
                max_bytes: 10_000,
                max_age: Duration::from_secs(3600),
            },
        )
        .unwrap();
        cache.store(&chat(1), &json!({ "text": big }));
        age(&tmp.path().join("chat-1.cwwc"), Duration::from_secs(30));
        cache.store(&chat(2), &json!({ "text": big }));
        age(&tmp.path().join("chat-2.cwwc"), Duration::from_secs(20));
        // Reading 1 makes it the most recently used.
        assert!(cache.load(&chat(1)).is_some());
        cache.store(&chat(3), &json!({ "text": big }));
        assert_eq!(
            files(tmp.path()),
            vec!["chat-1.cwwc", "chat-3.cwwc", "check.cwwc"]
        );
    }

    #[test]
    fn files_not_read_for_too_long_are_deleted() {
        let tmp = tempfile::tempdir().unwrap();
        let key = DeviceKey::generate().unwrap();
        let day = Duration::from_secs(24 * 3600);
        let limits = Limits {
            max_bytes: 1 << 20,
            max_age: 90 * day,
        };
        let cache = ChatCache::open(tmp.path(), &key, SERVER, limits).unwrap();
        cache.store(&chat(1), &json!({}));
        cache.store(&chat(2), &json!({}));
        age(&tmp.path().join("chat-1.cwwc"), 91 * day);
        age(&tmp.path().join("chat-2.cwwc"), 89 * day);
        assert!(cache.load(&chat(1)).is_none(), "too old to show");
        assert!(cache.load(&chat(2)).is_some());

        age(&tmp.path().join("chat-2.cwwc"), 100 * day);
        drop(cache);
        ChatCache::open(tmp.path(), &key, SERVER, limits).unwrap();
        assert_eq!(files(tmp.path()), vec!["check.cwwc"]);
    }

    #[test]
    fn a_purge_deletes_everything_and_keeps_nothing_after() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = Paths::under(tmp.path());
        let key = DeviceKey::generate().unwrap();
        let cache = open(&dir(&paths), &key);
        cache.store(&Item::List, &json!({ "chats": [] }));
        cache.purge();
        assert!(!dir(&paths).exists());
        cache.store(&chat(1), &json!({}));
        assert!(!dir(&paths).exists(), "nothing written after a purge");
        assert!(cache.load(&Item::List).is_none());

        let cache = open(&dir(&paths), &key);
        cache.store(&Item::List, &json!({ "chats": [] }));
        assert!(purge_dir(&paths).unwrap());
        assert!(!dir(&paths).exists());
        assert!(!purge_dir(&paths).unwrap());
    }

    #[test]
    fn the_live_list_keeps_the_cached_list_current() {
        let tmp = tempfile::tempdir().unwrap();
        let key = DeviceKey::generate().unwrap();
        let cache = open(tmp.path(), &key);
        // Nothing cached yet: changes have nothing to apply to.
        cache.apply_list_event(&json!({ "event": "projects", "projects": [] }));
        assert!(cache.load(&Item::List).is_none());

        cache.store(
            &Item::List,
            &json!({
                "chats": [
                    { "number": 2, "title": "Two", "updated_at": "2026-10-02T10:00:00Z" },
                    { "number": 1, "title": "One", "updated_at": "2026-10-01T10:00:00Z" },
                ],
                "projects": [],
                "account": { "name": "Acme" },
            }),
        );
        cache.store(&chat(2), &json!({ "entries": [] }));
        cache.apply_list_event(&json!({
            "event": "chat",
            "chat": { "number": 1, "title": "One, renamed", "updated_at": "2026-10-03T09:00:00Z" },
        }));
        cache.apply_list_event(&json!({
            "event": "chat",
            "chat": { "number": 3, "title": "Three", "updated_at": "2026-10-02T12:00:00Z" },
        }));
        cache.apply_list_event(&json!({ "event": "removed", "number": 2 }));
        cache.apply_list_event(
            &json!({ "event": "projects", "projects": [{ "id": 9, "name": "Ops" }] }),
        );
        cache.apply_list_event(&json!({
            "event": "account",
            "offline_copies": true,
            "account": { "name": "Acme" },
            "user": { "name": "Ada" },
            "credits": null,
            "locked_reason": "Out of credits",
        }));

        let list = cache.load(&Item::List).unwrap();
        let titles: Vec<&str> = list["chats"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["title"].as_str().unwrap())
            .collect();
        assert_eq!(titles, vec!["One, renamed", "Three"]);
        assert_eq!(list["projects"][0]["name"], "Ops");
        assert_eq!(list["user"]["name"], "Ada");
        assert!(list.get("locked_reason").is_none());
        assert!(list.get("credits").is_none());
        assert!(
            cache.load(&chat(2)).is_none(),
            "a removed chat's transcript goes"
        );
    }

    #[test]
    fn a_queued_change_cannot_restore_an_old_title_after_a_removal() {
        let tmp = tempfile::tempdir().unwrap();
        let cache = Arc::new(open(tmp.path(), &DeviceKey::generate().unwrap()));
        cache
            .read_through(Item::List, || {
                Ok(json!({
                    "offline_copies":true, "chats":[transcript(7)["chat"]], "pins":{"chats":[7]}
                }))
            })
            .unwrap();
        cache.read_through(chat(7), || Ok(transcript(7))).unwrap();
        let revision = cache.revision.load(Ordering::Acquire);
        let late = json!({"event": "chat","chat":transcript(7)["chat"]});
        cache.queue_list_event(json!({"event":"removed","number":7}));
        cache.update_list(&late, revision);
        let list = cache.load(&Item::List).unwrap();
        assert_eq!(list["chats"], json!([]));
        assert!(list.get("pins").is_none());
        assert!(cache.load(&chat(7)).is_none());
        cache.queue_list_event(json!({"event":"account","offline_copies": false}));
        assert!(cache.load(&Item::List).is_none());
    }

    #[test]
    fn queued_list_changes_apply_in_order() {
        let tmp = tempfile::tempdir().unwrap();
        let key = DeviceKey::generate().unwrap();
        let cache = Arc::new(open(tmp.path(), &key));
        cache.store(&Item::List, &json!({ "chats": [], "projects": [] }));
        for n in 0..20 {
            cache.queue_list_event(json!({ "event": "projects", "projects": [{ "id": n }] }));
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            let list = cache.load(&Item::List).unwrap();
            if list["projects"][0]["id"] == 19 {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "{list}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

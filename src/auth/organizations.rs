//! Independent chat grants. Saving or forgetting one never modifies the
//! primary device pairing, its secrets, or its shared-folder configuration.

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use super::client::{BOTS_SCOPE, CHAT_SCOPE, Organization, ServerUrl, TokenResponse};
use super::key::DeviceKey;
use super::secrets::{DEVICE_KEY, REFRESH_TOKEN, SecretStore};
use super::{Credentials, lock_pairing, next_generation};
use crate::config::ServerConfig;
use crate::paths::{Paths, write_private_file};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SavedOrganization {
    /// Fresh public key of this sign-in, also a safe local namespace.
    pub id: String,
    pub server: ServerConfig,
    pub account: Organization,
    pub secret_store: String,
}

impl SavedOrganization {
    /// Private control and runtime directories for this one grant. The GUI
    /// keeps folder/preferences controls on the primary installation paths.
    pub fn runtime_paths(&self, primary: &Paths) -> Result<Paths> {
        self.validate(primary)?;
        Ok(Paths {
            config_dir: primary.config_dir.join("organizations").join(&self.id),
            data_dir: primary.data_dir.join("organizations").join(&self.id),
            state_dir: primary.state_dir.join("organizations").join(&self.id),
            runtime_dir: primary.runtime_dir.join("organizations").join(&self.id),
            home_trash: None,
            // An organization's chats run no commands.
            person_home: None,
        })
    }

    pub fn credentials(&self, paths: &Paths) -> Result<Credentials> {
        self.saved_credentials(paths)?
            .context("Sign in to this organization again.")
    }

    /// The credentials, or `None` when only signing in again gets them back:
    /// the key is gone, damaged, or another's. An error is a store that
    /// couldn't answer, which may answer later.
    pub fn saved_credentials(&self, paths: &Paths) -> Result<Option<Credentials>> {
        self.validate(paths)?;
        let store = self.store(paths)?;
        let Some(stored) = store.get(DEVICE_KEY)? else {
            return Ok(None);
        };
        let Ok(key) = DeviceKey::from_stored(&stored) else {
            return Ok(None);
        };
        if key.public_key() != self.id {
            return Ok(None);
        }
        Ok(Some(Credentials {
            server: ServerUrl::parse(&self.server.url)?,
            device_id: self.server.device_id.clone(),
            key,
            store,
        }))
    }

    fn store(&self, paths: &Paths) -> Result<SecretStore> {
        SecretStore::for_organization(&self.secret_store, paths, &self.id)
    }

    fn validate(&self, paths: &Paths) -> Result<()> {
        self.account.validate()?;
        self.store(paths)?;
        ensure!(
            ServerUrl::parse(&self.server.url)?.origin() == self.server.url,
            "Invalid saved server origin."
        );
        ensure!(
            !self.server.device_id.is_empty() && self.server.device_id.len() <= 128,
            "Invalid saved device identifier."
        );
        Ok(())
    }

    fn forget_secrets(&self, paths: &Paths) -> Result<()> {
        let store = self.store(paths)?;
        store.delete(REFRESH_TOKEN)?;
        store.delete(DEVICE_KEY)?;
        crate::chat_cache::purge_dir(&self.runtime_paths(paths)?)?;
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Saved {
    version: u8,
    organizations: Vec<SavedOrganization>,
}

fn file(paths: &Paths) -> std::path::PathBuf {
    paths.config_dir.join("organizations.json")
}

pub fn list(paths: &Paths) -> Result<Vec<SavedOrganization>> {
    let bytes = match std::fs::read(file(paths)) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let saved: Saved = serde_json::from_slice(&bytes).context("Reading saved organizations")?;
    ensure!(
        saved.version == 1,
        "Unsupported saved organizations version."
    );
    for organization in &saved.organizations {
        organization.validate(paths)?;
    }
    let unique: std::collections::HashSet<_> = saved.organizations.iter().map(|p| &p.id).collect();
    ensure!(
        unique.len() == saved.organizations.len(),
        "Duplicate organization sign-ins."
    );
    Ok(saved.organizations)
}

/// A sign-in for chats, and maybe bots, that shares no folders.
fn chats_without_folders(scope: &str) -> bool {
    let scopes: Vec<&str> = scope.split_whitespace().collect();
    scopes.contains(&CHAT_SCOPE)
        && scopes
            .iter()
            .all(|scope| [CHAT_SCOPE, BOTS_SCOPE].contains(scope))
}

/// Select a saved sign-in by its local ID, account ID or unambiguous name.
pub fn resolve(paths: &Paths, selector: &str) -> Result<SavedOrganization> {
    let profiles = list(paths)?;
    if let Some(profile) = profiles.iter().find(|profile| profile.id == selector) {
        return Ok(profile.clone());
    }
    let matched: Vec<_> = profiles
        .into_iter()
        .filter(|profile| {
            profile.account.id == selector
                || profile.account.name.to_lowercase() == selector.to_lowercase()
        })
        .collect();
    ensure!(
        !matched.is_empty(),
        "No saved organization matches. Run cww organizations or cww login --organization."
    );
    ensure!(
        matched.len() == 1,
        "Several saved organizations match. Use the sign-in ID from cww organizations."
    );
    Ok(matched.into_iter().next().unwrap())
}

fn write(paths: &Paths, organizations: Vec<SavedOrganization>) -> Result<()> {
    write_private_file(
        &file(paths),
        &serde_json::to_vec_pretty(&Saved {
            version: 1,
            organizations,
        })?,
    )
}

/// Called only under the pairing lock, after its generation and cancellation
/// checks. Old servers that silently return a folder grant are refused.
pub(super) fn save_grant(
    paths: &Paths,
    server: &ServerUrl,
    key: &DeviceKey,
    token: TokenResponse,
    store_kind: &str,
) -> Result<SavedOrganization> {
    ensure!(
        token.scope.as_deref().is_some_and(chats_without_folders),
        "This server does not support signing in without folder sharing."
    );
    let account = token
        .account
        .context("Update the server to sign in to another organization.")?;
    let profile = SavedOrganization {
        id: key.public_key(),
        server: ServerConfig {
            url: server.origin(),
            device_id: token.device_id.context("Missing device identifier")?,
        },
        account,
        secret_store: store_kind.to_owned(),
    };
    profile.validate(paths)?;
    let refresh = token
        .refresh_token
        .filter(|r| !r.is_empty())
        .context("Missing refresh credential")?;
    let mut saved = list(paths)?;
    let replaced: Vec<_> = saved
        .iter()
        .filter(|p| p.server.url == profile.server.url && p.account.id == profile.account.id)
        .cloned()
        .collect();
    saved.retain(|p| p.server.url != profile.server.url || p.account.id != profile.account.id);
    saved.push(profile.clone());
    let store = profile.store(paths)?;
    store.set(DEVICE_KEY, &key.to_stored())?;
    if let Err(error) = store
        .set(REFRESH_TOKEN, &refresh)
        .and_then(|()| write(paths, saved))
    {
        let _ = profile.forget_secrets(paths);
        return Err(error);
    }
    for old in replaced {
        if old.id != profile.id {
            let _ = old.forget_secrets(paths);
        }
    }
    Ok(profile)
}

/// Forget a local chat grant. Any pending login is invalidated under the same
/// lock, so approving an older browser page cannot restore it afterwards.
pub fn forget(paths: &Paths, id: &str) -> Result<bool> {
    let lock = lock_pairing(paths)?;
    next_generation(paths, &lock)?;
    let mut saved = list(paths)?;
    let Some(index) = saved.iter().position(|p| p.id == id) else {
        return Ok(false);
    };
    let profile = saved.remove(index);
    // Retire the runtime even if the OS keychain refuses secret cleanup.
    write(paths, saved)?;
    profile.forget_secrets(paths)?;
    Ok(true)
}

/// Deletes every organization sign-in's keys, then the list, for a purge.
/// Unlike [`forget`], the list keeps each one until its keys are gone, so a
/// keychain that refuses leaves what a later purge needs to try again.
pub fn forget_all(paths: &Paths) -> Result<()> {
    let _lock = lock_pairing(paths)?;
    let saved = list(paths)?;
    for organization in &saved {
        organization.forget_secrets(paths)?;
    }
    if !saved.is_empty() {
        write(paths, Vec::new())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    #[test]
    fn a_saved_sign_in_shares_no_folders() {
        assert!(chats_without_folders("desktop:chat"));
        assert!(chats_without_folders("desktop:chat desktop:bots"));
        assert!(chats_without_folders("desktop:bots desktop:chat"));
        assert!(!chats_without_folders("desktop:serve desktop:chat"));
        assert!(!chats_without_folders("desktop:chat desktop:serve"));
        assert!(!chats_without_folders("desktop:bots"));
        assert!(!chats_without_folders(""));
    }

    fn token(account: &str) -> TokenResponse {
        serde_json::from_value(serde_json::json!({
            "access_token": "access", "token_type": "DPoP", "expires_in": 600,
            "refresh_token": format!("refresh-{account}"), "device_id": "42",
            "scope": CHAT_SCOPE, "account": {"id": account, "name": "Demo team", "role": "member"}
        }))
        .unwrap()
    }

    #[test]
    fn organizations_keep_separate_keys_without_changing_the_folder_pairing() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = Paths::under(tmp.path());
        let config = Config {
            server: Some(ServerConfig {
                url: "https://example.com".into(),
                device_id: "original".into(),
            }),
            ..Default::default()
        };
        config.save(&paths).unwrap();
        let primary = SecretStore::File(paths.secrets_file());
        primary.set(DEVICE_KEY, "primary").unwrap();
        primary.set(REFRESH_TOKEN, "original-refresh").unwrap();
        let origin = ServerUrl::parse("https://example.com").unwrap();
        let first = save_grant(
            &paths,
            &origin,
            &DeviceKey::generate().unwrap(),
            token("123456789"),
            "file",
        )
        .unwrap();
        let second = save_grant(
            &paths,
            &origin,
            &DeviceKey::generate().unwrap(),
            token("987654321"),
            "file",
        )
        .unwrap();
        assert_ne!(first.id, second.id);
        assert_eq!(Config::load(&paths).unwrap(), config);
        assert_eq!(primary.get(DEVICE_KEY).unwrap().as_deref(), Some("primary"));
        assert_eq!(
            primary.get(REFRESH_TOKEN).unwrap().as_deref(),
            Some("original-refresh")
        );
        assert_eq!(list(&paths).unwrap(), [first.clone(), second.clone()]);
        assert_eq!(
            first
                .credentials(&paths)
                .unwrap()
                .store
                .get(REFRESH_TOKEN)
                .unwrap()
                .as_deref(),
            Some("refresh-123456789")
        );
        let json = std::fs::read_to_string(file(&paths)).unwrap();
        assert!(!json.contains("refresh-") && !json.contains("access_token"));
        assert!(forget(&paths, &first.id).unwrap());
        assert!(first.credentials(&paths).is_err());
        assert!(second.credentials(&paths).is_ok());
        assert_eq!(list(&paths).unwrap(), std::slice::from_ref(&second));
        assert!(!forget(&paths, "missing").unwrap());
        assert_eq!(Config::load(&paths).unwrap(), config);
        // A purge forgets the rest, organizations and the computer's own,
        // from the store the config names (here the file).
        Config {
            secret_store: Some("file".into()),
            ..Config::load(&paths).unwrap()
        }
        .save(&paths)
        .unwrap();
        crate::auth::forget_all_secrets(&paths).unwrap();
        assert!(second.credentials(&paths).is_err());
        assert_eq!(primary.get(DEVICE_KEY).unwrap(), None);
        assert_eq!(primary.get(REFRESH_TOKEN).unwrap(), None);
        assert!(list(&paths).unwrap().is_empty());
    }

    #[test]
    fn forgetting_retires_the_runtime_even_if_secret_cleanup_fails() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = Paths::under(tmp.path());
        let origin = ServerUrl::parse("https://example.com").unwrap();
        let profile = save_grant(
            &paths,
            &origin,
            &DeviceKey::generate().unwrap(),
            token("123456789"),
            "file",
        )
        .unwrap();
        let SecretStore::File(secret) = profile.store(&paths).unwrap() else {
            panic!("file store");
        };
        std::fs::remove_file(&secret).unwrap();
        std::fs::create_dir(&secret).unwrap();
        assert!(forget(&paths, &profile.id).is_err());
        assert!(list(&paths).unwrap().is_empty());
    }

    #[test]
    fn a_damaged_list_stops_a_purge_before_its_keys_are_orphaned() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = Paths::under(tmp.path());
        Config {
            secret_store: Some("file".into()),
            ..Default::default()
        }
        .save(&paths)
        .unwrap();
        std::fs::write(file(&paths), b"{ damaged").unwrap();
        assert!(crate::auth::forget_all_secrets(&paths).is_err());
        assert!(file(&paths).exists());
        // So does a damaged config, which names where the keys are.
        std::fs::remove_file(file(&paths)).unwrap();
        std::fs::write(paths.config_file(), b"secret_store = [").unwrap();
        assert!(crate::auth::forget_all_secrets(&paths).is_err());
    }

    #[test]
    fn a_purge_keeps_a_sign_in_whose_keys_it_couldnt_delete() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = Paths::under(tmp.path());
        let origin = ServerUrl::parse("https://example.com").unwrap();
        let profile = save_grant(
            &paths,
            &origin,
            &DeviceKey::generate().unwrap(),
            token("123456789"),
            "file",
        )
        .unwrap();
        let SecretStore::File(secret) = profile.store(&paths).unwrap() else {
            panic!("file store");
        };
        let keys = std::fs::read(&secret).unwrap();
        std::fs::remove_file(&secret).unwrap();
        std::fs::create_dir(&secret).unwrap();
        assert!(forget_all(&paths).is_err());
        assert_eq!(list(&paths).unwrap(), std::slice::from_ref(&profile));
        // Once the keychain lets it, the next purge finishes.
        std::fs::remove_dir(&secret).unwrap();
        std::fs::write(&secret, keys).unwrap();
        forget_all(&paths).unwrap();
        assert!(list(&paths).unwrap().is_empty());
        assert!(profile.credentials(&paths).is_err());
    }

    #[test]
    fn old_server_grants_invalid_accounts_and_mixed_keys_fail_closed() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = Paths::under(tmp.path());
        let origin = ServerUrl::parse("https://example.com").unwrap();
        let key = DeviceKey::generate().unwrap();
        let mut old = token("123456789");
        old.scope = Some("desktop:serve desktop:chat".into());
        assert!(save_grant(&paths, &origin, &key, old, "file").is_err());
        let mut invalid = token("../escape");
        assert!(save_grant(&paths, &origin, &key, invalid.clone(), "file").is_err());
        invalid.account = None;
        assert!(save_grant(&paths, &origin, &key, invalid, "file").is_err());
        assert!(list(&paths).unwrap().is_empty());
        let profile = save_grant(&paths, &origin, &key, token("123456789"), "file").unwrap();
        profile
            .store(&paths)
            .unwrap()
            .set(DEVICE_KEY, &DeviceKey::generate().unwrap().to_stored())
            .unwrap();
        assert!(profile.credentials(&paths).is_err());
        assert!(SecretStore::for_organization("file", &paths, "../escape").is_err());
        std::fs::write(file(&paths), b"{broken").unwrap();
        assert!(list(&paths).is_err());
    }
    #[test]
    fn selection_names_are_unambiguous_and_ids_work_across_servers() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = Paths::under(tmp.path());
        let origin = ServerUrl::parse("https://example.com").unwrap();
        let first = save_grant(
            &paths,
            &origin,
            &DeviceKey::generate().unwrap(),
            token("123456789"),
            "file",
        )
        .unwrap();
        assert_eq!(resolve(&paths, &first.id).unwrap(), first);
        assert_eq!(resolve(&paths, "123456789").unwrap(), first);
        assert_eq!(
            resolve(&paths, &first.account.name.to_uppercase()).unwrap(),
            first
        );
        let mut same_name = token("987654321");
        same_name.account.as_mut().unwrap().name = first.account.name.clone();
        let second = save_grant(
            &paths,
            &ServerUrl::parse("https://second.example").unwrap(),
            &DeviceKey::generate().unwrap(),
            same_name,
            "file",
        )
        .unwrap();
        assert!(resolve(&paths, &first.account.name).is_err());
        assert_eq!(resolve(&paths, &second.id).unwrap(), second);
        assert!(resolve(&paths, "not signed in").is_err());
    }
}

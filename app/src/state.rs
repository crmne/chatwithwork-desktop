//! The app's own settings, next to the daemon's config (`app.json`).

use serde::{Deserialize, Serialize};

use crate::paths::Paths;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppState {
    /// The welcome page was finished or skipped.
    pub onboarded: bool,
    /// An earlier version asked for notification permission at first
    /// launch; nothing asks at launch now (first_launch.rs).
    pub notifications_asked: bool,
    /// The release whose update notice was dismissed (update.rs), for a
    /// copy a package manager updates.
    pub dismissed_update: Option<String>,
    /// Install updates automatically: `None` is on, the default.
    pub automatic_updates: Option<bool>,
    /// The newest version that ever ran here: a person who went back to an
    /// older one isn't updated past it on their behalf (update.rs).
    pub newest_run: Option<String>,
}

impl AppState {
    /// Whether updates install themselves, on unless turned off.
    pub fn installs_updates(&self) -> bool {
        self.automatic_updates.unwrap_or(true)
    }
}

impl AppState {
    pub fn load(paths: &Paths) -> Self {
        std::fs::read(paths.app_state_file())
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    /// Changes app.json under one lock, so two changes at once can't drop
    /// either: loads it, applies `change`, and saves it.
    pub fn update(paths: &Paths, change: impl FnOnce(&mut Self)) -> std::io::Result<()> {
        static WRITING: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _writing = WRITING
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut state = Self::load(paths);
        change(&mut state);
        state.save(paths)
    }

    pub fn save(&self, paths: &Paths) -> std::io::Result<()> {
        let file = paths.app_state_file();
        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&file, serde_json::to_vec_pretty(self).unwrap_or_default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saves_and_reads_back_and_ignores_older_fields() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::under(dir.path());
        assert!(!AppState::load(&paths).onboarded);
        AppState {
            onboarded: true,
            ..Default::default()
        }
        .save(&paths)
        .unwrap();
        assert!(AppState::load(&paths).onboarded);
        // The egui app also kept its title bar and chat choices here.
        std::fs::write(
            paths.app_state_file(),
            r#"{"onboarded":true,"custom_titlebar":false,"organization":null,"update_checks_off":true}"#,
        )
        .unwrap();
        assert_eq!(
            AppState::load(&paths),
            AppState {
                onboarded: true,
                ..Default::default()
            }
        );
    }
}

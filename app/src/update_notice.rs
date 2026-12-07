//! What a copy that can't replace itself says when a newer release is out.
//!
//! A package manager, a Flatpak, the AppImage (until a release signs it) or
//! the one-line installer updates these copies, never the app (update.rs).
//! They still hear about each release whose signed `checksums.txt`
//! verifies, on the same daily check: General shows one notice per version
//! with how this copy was installed, the exact command that updates it there
//! (copied with a button, never run here), the file to download when there
//! is one, and the release notes. The tray offers the same notice until
//! it's dismissed. fastframe-update finds the package manager, the package
//! and its command (`Updater::managed_update`); this file words them, and
//! knows what only Chat with Work Desktop's releases are: the `.deb`, the
//! release's own `.rpm` and the Flatpak bundle come as files, with no
//! repository to upgrade from, unless Plenty's package repository at
//! pkgs.plenty.is is added (the one-line installer adds it), and then the
//! package manager upgrades them from there.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use fastframe_update::{ManagedUpdate, Manager, Unsupported};
use serde::Serialize;

/// Where the release files are (update.rs passes its own).
#[cfg(test)]
const DOWNLOADS: &str = "https://github.com/crmne/chatwithwork-desktop/releases/download";

/// The README's one-line installer, for a copy it put there.
pub const INSTALLER: &str = "curl --proto '=https' --tlsv1.2 -LsSf https://github.com/crmne/chatwithwork-desktop/releases/latest/download/Chat-with-Work-Desktop-install.sh | sh";

/// Plenty's package repository, which every repository file this checks
/// names.
const PKGS_HOST: &str = "pkgs.plenty.is";

/// The Flatpak's app ID (native-packages.yaml).
const FLATPAK_ID: &str = "com.chatwithwork.desktop";

/// What the notice says for this copy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Notice {
    /// How this copy was installed and how it updates, in a sentence or two.
    pub how: String,
    /// The command that updates it, when the computer tells which one.
    pub command: Option<String>,
    /// The file to download first, when the update needs one.
    pub download: Option<String>,
}

/// fastframe-update's answer, kept as the parts the notice reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Managed {
    pub manager: Manager,
    pub command: Option<String>,
}

impl From<ManagedUpdate> for Managed {
    fn from(update: ManagedUpdate) -> Self {
        Self {
            manager: update.manager,
            command: update.command,
        }
    }
}

/// How this copy was installed, as far as the computer tells.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Installed {
    /// A package manager with a repository: pacman and the AUR,
    /// openSUSE's Build Service, Homebrew, Nix, Snap, cargo.
    Managed(Managed),
    /// From Plenty's package repository at pkgs.plenty.is (apt, dnf,
    /// zypper, pacman or Flatpak's `plenty` remote): the package manager
    /// upgrades it with the rest of the system.
    Repository(Managed),
    /// The release's `.deb`, with no APT repository to upgrade from.
    Deb,
    /// The release's own `.rpm`, installed from the file.
    Rpm,
    /// The release's Flatpak bundle: no remote publishes it yet.
    FlatpakBundle,
    /// The AppImage at this path, whose release doesn't sign it yet or
    /// which the user can't replace.
    AppImage(PathBuf),
    /// Linux, neither packaged nor marked portable: the one-line installer
    /// or the app archive.
    Installer,
    /// The Mac's `.pkg`, by its receipt.
    Pkg,
    /// Anything else, with fastframe-update's reason.
    Other(Unsupported),
}

/// What detection asks this computer beyond fastframe-update. Tests answer
/// with a fake.
pub trait Probe {
    fn var(&self, name: &str) -> Option<String>;
    /// The trimmed output of `program args`, when it ran and succeeded.
    fn run(&self, program: &str, args: &[&OsStr]) -> Option<String>;
    /// The start of a small text file, when it can be read.
    fn read(&self, path: &Path) -> Option<String>;
}

/// The real computer.
pub struct System;

impl Probe for System {
    fn var(&self, name: &str) -> Option<String> {
        std::env::var(name).ok().filter(|value| !value.is_empty())
    }

    fn run(&self, program: &str, args: &[&OsStr]) -> Option<String> {
        use std::io::Read;
        let mut child = std::process::Command::new(program)
            .args(args)
            .env("LC_ALL", "C")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .ok()?;
        // A package database that is locked gives no answer, not a stuck
        // update check.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let status = loop {
            if let Some(status) = child.try_wait().ok()? {
                break status;
            }
            if std::time::Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        };
        let mut output = String::new();
        child
            .stdout
            .take()?
            .take(4096)
            .read_to_string(&mut output)
            .ok()?;
        let output = output.trim().to_owned();
        (status.success() && !output.is_empty()).then_some(output)
    }

    fn read(&self, path: &Path) -> Option<String> {
        use std::io::Read;
        let mut text = String::new();
        std::fs::File::open(path)
            .ok()?
            .take(64 * 1024)
            .read_to_string(&mut text)
            .ok()?;
        Some(text)
    }
}

/// Whether Plenty's repository is set up for `manager` on this computer:
/// the file the one-line installer (or the documented steps) writes, naming
/// pkgs.plenty.is. With it there, the package manager upgrades this copy
/// from the repository, however it was first installed.
/// Only an active entry counts: commented lines are skipped, and a section
/// or stanza switched off (`enabled=0`, `Enabled: no`) names nothing.
fn plenty_repository(manager: Manager, probe: &dyn Probe) -> bool {
    let read = |path: &str| probe.read(Path::new(path));
    let ini = |path: &str, header: &str, url_key: &str, off_key: Option<&str>| {
        read(path).is_some_and(|text| {
            ini_section(&text, header).is_some_and(|entries| {
                entries
                    .iter()
                    .any(|(key, value)| key == url_key && value.contains(PKGS_HOST))
                    && !entries.iter().any(|(key, value)| {
                        Some(key.as_str()) == off_key && switched_off(value, key)
                    })
            })
        })
    };
    match manager {
        Manager::Apt => read("/etc/apt/sources.list.d/plenty.sources").is_some_and(|text| {
            deb822_stanzas(&text).iter().any(|entries| {
                entries
                    .iter()
                    .any(|(key, value)| key == "uris" && value.contains(PKGS_HOST))
                    // Binary packages come only from deb entries, not deb-src.
                    && entries.iter().any(|(key, value)| {
                        key == "types" && value.split_whitespace().any(|kind| kind == "deb")
                    })
                    && !entries
                        .iter()
                        .any(|(key, value)| key == "enabled" && switched_off(value, key))
            })
        }),
        Manager::Dnf => ini(
            "/etc/yum.repos.d/plenty.repo",
            "[plenty]",
            "baseurl",
            Some("enabled"),
        ),
        Manager::Zypper => ini(
            "/etc/zypp/repos.d/plenty.repo",
            "[plenty]",
            "baseurl",
            Some("enabled"),
        ),
        Manager::Pacman => ini("/etc/pacman.conf", "[plenty]", "Server", None),
        // The user installation's remotes (the documented flatpak
        // remote-add --user). Flatpak hides its own folder from the sandbox
        // even with the home folder shared, so native-packages.yaml's
        // finish_args let the app read this one file.
        Manager::Flatpak => probe.var("HOME").is_some_and(|home| {
            ini(
                &format!("{home}/.local/share/flatpak/repo/config"),
                "[remote \"plenty\"]",
                "url",
                Some("xa.disable"),
            )
        }),
        _ => false,
    }
}

/// Whether `value` switches an entry off: `enabled=0` (dnf, zypper),
/// `Enabled: no` (apt), `xa.disable=true` (Flatpak).
fn switched_off(value: &str, key: &str) -> bool {
    let value = value.trim().to_ascii_lowercase();
    if key == "xa.disable" {
        matches!(value.as_str(), "true" | "1" | "yes")
    } else {
        matches!(value.as_str(), "0" | "no" | "false")
    }
}

/// The `key=value` (or pacman's `Key = value`) lines of the INI section
/// `header`, without comments; None when no active section has it.
fn ini_section(text: &str, header: &str) -> Option<Vec<(String, String)>> {
    let mut inside = false;
    let mut found = false;
    let mut entries = Vec::new();
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') {
            inside = line == header;
            found |= inside;
        } else if inside && let Some((key, value)) = line.split_once('=') {
            entries.push((key.trim().to_owned(), value.trim().to_owned()));
        }
    }
    found.then_some(entries)
}

/// The fields of each deb822 stanza (`Key: value`), without comments:
/// keys in lowercase, since field names ignore case, and a value folded
/// onto indented lines joined back into one.
fn deb822_stanzas(text: &str) -> Vec<Vec<(String, String)>> {
    let mut stanzas: Vec<Vec<(String, String)>> = vec![Vec::new()];
    for line in text.lines() {
        if line.trim().is_empty() {
            stanzas.push(Vec::new());
        } else if line.starts_with('#') {
            continue;
        } else if line.starts_with(char::is_whitespace) {
            if let Some((_, value)) = stanzas.last_mut().and_then(|stanza| stanza.last_mut()) {
                if !value.is_empty() {
                    value.push(' ');
                }
                value.push_str(line.trim());
            }
        } else if let Some((key, value)) = line.split_once(':')
            && let Some(stanza) = stanzas.last_mut()
        {
            stanza.push((key.trim().to_ascii_lowercase(), value.trim().to_owned()));
        }
    }
    stanzas
}

/// The command that upgrades this copy from Plenty's repository:
/// fastframe-update's where it named one.
fn repository_command(managed: &Managed) -> Option<String> {
    let package = "chatwithwork-desktop";
    let command = match managed.manager {
        // The bundle's command would reinstall the file; the remote's is
        // an update.
        Manager::Flatpak => return Some(format!("flatpak update {FLATPAK_ID}")),
        _ if managed.command.is_some() => return managed.command.clone(),
        Manager::Apt => {
            format!("sudo apt update && sudo apt install --only-upgrade {package}")
        }
        Manager::Dnf => format!("sudo dnf upgrade --refresh {package}"),
        Manager::Zypper => format!("sudo zypper refresh && sudo zypper update {package}"),
        Manager::Pacman => format!("sudo pacman -Syu {package}"),
        _ => return None,
    };
    Some(command)
}

/// How the running copy was installed, given why it can't update itself
/// and fastframe-update's `managed_update`.
pub fn detect(
    reason: &Unsupported,
    pkg_receipt: bool,
    managed: Option<ManagedUpdate>,
) -> Installed {
    #[cfg(feature = "demo")]
    if let Some(installed) = demo() {
        return installed;
    }
    let executable = std::env::current_exe()
        .and_then(|path| path.canonicalize())
        .unwrap_or_default();
    installed(
        reason,
        &executable,
        pkg_receipt,
        managed.map(Managed::from),
        &System,
    )
}

/// [`detect`] for this executable on a given computer.
pub fn installed(
    reason: &Unsupported,
    executable: &Path,
    pkg_receipt: bool,
    managed: Option<Managed>,
    probe: &dyn Probe,
) -> Installed {
    if pkg_receipt {
        return Installed::Pkg;
    }
    // $APPDIR holding the executable says it runs from this AppImage, not
    // from a program one started.
    if let (Some(appimage), Some(appdir)) = (probe.var("APPIMAGE"), probe.var("APPDIR")) {
        let appdir = Path::new(&appdir);
        let appdir = appdir.canonicalize().unwrap_or_else(|_| appdir.to_owned());
        if Path::new(&appimage).is_absolute() && executable.starts_with(&appdir) {
            return Installed::AppImage(appimage.into());
        }
    }
    match managed {
        Some(
            managed @ Managed {
                manager:
                    Manager::Apt | Manager::Dnf | Manager::Zypper | Manager::Pacman | Manager::Flatpak,
                ..
            },
        ) if plenty_repository(managed.manager, probe) => Installed::Repository(managed),
        Some(Managed {
            manager: Manager::Apt,
            ..
        }) => Installed::Deb,
        Some(Managed {
            manager: Manager::Flatpak,
            ..
        }) => Installed::FlatpakBundle,
        Some(
            managed @ Managed {
                manager: Manager::Dnf | Manager::Zypper,
                ..
            },
        ) => {
            // The Build Service stamps its own vendor; the release's .rpm
            // says Plenty. The Fedora COPR isn't updated any more (it
            // stopped at 0.19.0), so its copies update from the release's
            // .rpm, which has the same package name.
            let vendor = probe
                .run(
                    "rpm",
                    &[
                        "-qf".as_ref(),
                        "--qf".as_ref(),
                        "%{VENDOR}".as_ref(),
                        executable.as_os_str(),
                    ],
                )
                .unwrap_or_default()
                .to_lowercase();
            if vendor == "plenty" || vendor.starts_with("fedora copr") {
                Installed::Rpm
            } else if vendor.is_empty() {
                // rpm didn't say: not known to be a repository install.
                Installed::Other(reason.clone())
            } else {
                Installed::Managed(managed)
            }
        }
        Some(managed) => Installed::Managed(managed),
        None if matches!(reason, Unsupported::NotPortable) && cfg!(target_os = "linux") => {
            Installed::Installer
        }
        None => Installed::Other(reason.clone()),
    }
}

/// The notice for `installed` and the release `version` (already checked to
/// be plain `X.Y.Z`), on a processor `arch` (`std::env::consts::ARCH`),
/// with downloads going to `downloads`.
#[cfg(test)]
pub fn notice(
    installed: &Installed,
    version: &str,
    arch: &str,
    downloads: Option<&Path>,
) -> Notice {
    notice_from(
        installed,
        version,
        arch,
        downloads,
        &format!("{DOWNLOADS}/v{version}"),
    )
}

/// [`notice`] with the release's files at `files` (a local test feed's
/// address, say).
pub fn notice_from(
    installed: &Installed,
    version: &str,
    arch: &str,
    downloads: Option<&Path>,
    files: &str,
) -> Notice {
    let file = |name: String| format!("{files}/{name}");
    let saved = |name: &str| match downloads {
        Some(folder) => shell_path(&folder.join(name), crate::paths::home_dir().as_deref()),
        None => format!("./{name}"),
    };
    let (how, command, download): (&str, Option<String>, Option<String>) = match installed {
        Installed::Managed(managed) => {
            let how = match (managed.manager, managed.command.is_some()) {
                (Manager::Aur, _) => "Installed from the AUR. Update it with your AUR helper.",
                (Manager::Pacman, _) => "Installed with pacman. Update it with pacman.",
                (Manager::Dnf, _) => "Installed with dnf. Update it with dnf.",
                (Manager::Zypper, _) => {
                    "Installed from openSUSE's Build Service. Update it with zypper."
                }
                (Manager::Homebrew | Manager::HomebrewCask, _) => {
                    "Installed with Homebrew. Update it with brew."
                }
                (Manager::Nix, true) => "Installed with nix profile. Update it with Nix.",
                (Manager::Nix, false) => {
                    "Installed with Nix. Update it the way you installed it, such as nixos-rebuild or Home Manager."
                }
                (Manager::Snap, _) => "Installed with Snap. Update it with snap.",
                (Manager::Cargo, _) => "Built with cargo. Install the new version the same way.",
                _ => "Installed with a package manager. Update it there.",
            };
            (how, managed.command.clone(), None)
        }
        Installed::Repository(managed) => {
            let how = match managed.manager {
                Manager::Apt => "Installed from Plenty's package repository. Update it with apt.",
                Manager::Dnf => "Installed from Plenty's package repository. Update it with dnf.",
                Manager::Zypper => {
                    "Installed from Plenty's package repository. Update it with zypper."
                }
                Manager::Pacman => {
                    "Installed from Plenty's package repository. Update it with pacman."
                }
                Manager::Flatpak => {
                    "Installed from Plenty's Flatpak repository. Update it with flatpak."
                }
                _ => "Installed from Plenty's package repository. Update it there.",
            };
            (how, repository_command(managed), None)
        }
        Installed::Deb => {
            let name = format!("Chat-with-Work-Desktop-{version}-Linux-{arch}.deb");
            (
                "Installed from a .deb package. Download the new one, then install it.",
                Some(format!("sudo apt install {}", saved(&name))),
                Some(file(name)),
            )
        }
        Installed::Rpm => (
            "Installed from an .rpm package. Install the new one with dnf.",
            Some(format!(
                "sudo dnf install {}",
                file(format!("Chat-with-Work-Desktop-{version}-Linux-{arch}.rpm"))
            )),
            None,
        ),
        Installed::FlatpakBundle => {
            let name = format!("Chat-with-Work-Desktop-{version}-Linux-{arch}.flatpak");
            (
                "Installed from a Flatpak bundle. Download the new one, then install it.",
                Some(format!("flatpak install --user {}", saved(&name))),
                Some(file(name)),
            )
        }
        Installed::AppImage(path) => (
            "An AppImage. Update it with AppImageUpdate or Gear Lever, or download the new one.",
            Some(format!(
                "appimageupdatetool {}",
                shell_path(path, crate::paths::home_dir().as_deref())
            )),
            Some(file(format!(
                "Chat-with-Work-Desktop-{version}-Linux-{arch}.AppImage"
            ))),
        ),
        Installed::Installer => (
            "Installed with the one-line installer or the app archive. Run the installer again.",
            Some(INSTALLER.into()),
            None,
        ),
        Installed::Pkg => (
            "Installed with the .pkg installer. Download the new one and open it.",
            None,
            Some(file(format!(
                "Chat-with-Work-Desktop-{version}-macOS-universal.pkg"
            ))),
        ),
        Installed::Other(Unsupported::SystemDirectory) => (
            "Installed system-wide. Update it with the package manager that installed it.",
            None,
            None,
        ),
        Installed::Other(reason) => {
            return Notice {
                how: crate::update::advice(reason),
                command: None,
                download: None,
            };
        }
    };
    Notice {
        how: how.into(),
        command,
        download,
    }
}

/// `path` as a shell reads it: `~/...` under the home folder when nothing
/// in it needs quoting, else single-quoted.
fn shell_path(path: &Path, home: Option<&Path>) -> String {
    let text = path.to_string_lossy();
    let plain = |s: &str| {
        s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/-_.+@,:".contains(&b))
    };
    if let Some(rest) = home.and_then(|home| path.strip_prefix(home).ok())
        && let Some(rest) = rest.to_str()
        && plain(rest)
    {
        return format!("~/{rest}");
    }
    if plain(&text) {
        return text.into_owned();
    }
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// `CWW_DEMO_INSTALLED` (`aur`, `deb`, `repository`, `obs`, `rpm`, `homebrew`,
/// `nix`, `flatpak`, `appimage`, `installer`, `pkg`) stands in for
/// detection in --demo builds, for pictures of each notice.
#[cfg(feature = "demo")]
fn demo() -> Option<Installed> {
    let managed = |manager, command: &str| {
        Installed::Managed(Managed {
            manager,
            command: Some(command.into()),
        })
    };
    Some(match std::env::var("CWW_DEMO_INSTALLED").ok()?.as_str() {
        "aur" => managed(Manager::Aur, "yay -Syu chatwithwork-desktop-bin"),
        "deb" => Installed::Deb,
        "repository" => Installed::Repository(Managed {
            manager: Manager::Apt,
            command: Some(
                "sudo apt update && sudo apt install --only-upgrade chatwithwork-desktop".into(),
            ),
        }),
        "obs" => managed(
            Manager::Zypper,
            "sudo zypper refresh && sudo zypper update chatwithwork-desktop",
        ),
        "rpm" => Installed::Rpm,
        "homebrew" => managed(Manager::Homebrew, "brew upgrade cww"),
        "nix" => managed(Manager::Nix, "nix profile upgrade chatwithwork-desktop"),
        "flatpak" => Installed::FlatpakBundle,
        "appimage" => Installed::AppImage(
            dirs::home_dir()?.join("Applications/chatwithwork-desktop-x86_64.AppImage"),
        ),
        "installer" => Installed::Installer,
        "pkg" => Installed::Pkg,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[derive(Default)]
    struct Fake {
        vars: HashMap<&'static str, String>,
        vendor: Option<String>,
        files: HashMap<&'static str, &'static str>,
    }

    impl Probe for Fake {
        fn var(&self, name: &str) -> Option<String> {
            self.vars.get(name).cloned()
        }
        fn run(&self, program: &str, _: &[&OsStr]) -> Option<String> {
            (program == "rpm").then(|| self.vendor.clone()).flatten()
        }
        fn read(&self, path: &Path) -> Option<String> {
            self.files
                .get(path.to_str()?)
                .map(|text| (*text).to_owned())
        }
    }

    fn managed(manager: Manager, command: &str) -> Option<Managed> {
        Some(Managed {
            manager,
            command: Some(command.into()),
        })
    }

    fn at(reason: Unsupported, managed: Option<Managed>, fake: &Fake) -> Installed {
        installed(&reason, Path::new("/usr/bin/cww-app"), false, managed, fake)
    }

    const PACKAGE: Unsupported =
        Unsupported::SystemPackage(fastframe_update::PackageManager::Pacman);

    #[test]
    fn fastframes_command_is_shown_for_repositories() {
        let fake = Fake::default();
        let aur = at(
            PACKAGE,
            managed(Manager::Aur, "yay -Syu chatwithwork-desktop-bin"),
            &fake,
        );
        let notice = notice(&aur, "0.12.0", "x86_64", None);
        assert_eq!(
            notice.command.as_deref(),
            Some("yay -Syu chatwithwork-desktop-bin")
        );
        assert!(notice.how.contains("AUR"));
        assert!(notice.download.is_none());
        let brew = at(
            Unsupported::Homebrew,
            managed(Manager::Homebrew, "brew upgrade cww"),
            &fake,
        );
        assert_eq!(
            super::notice(&brew, "0.12.0", "x86_64", None)
                .command
                .as_deref(),
            Some("brew upgrade cww")
        );
        let nix = at(
            Unsupported::Nix,
            Some(Managed {
                manager: Manager::Nix,
                command: None,
            }),
            &fake,
        );
        let nix = super::notice(&nix, "0.12.0", "x86_64", None);
        assert!(nix.command.is_none());
        assert!(nix.how.contains("nixos-rebuild"));
    }

    #[test]
    fn an_rpm_that_says_no_vendor_gets_no_repository_command() {
        let dnf = Unsupported::SystemPackage(fastframe_update::PackageManager::Dnf);
        let silent = Fake::default();
        let command = "sudo dnf upgrade --refresh chatwithwork-desktop";
        let installed = at(dnf.clone(), managed(Manager::Dnf, command), &silent);
        assert_eq!(installed, Installed::Other(dnf));
        assert!(
            notice(&installed, "0.12.0", "x86_64", None)
                .command
                .is_none()
        );
    }

    #[test]
    fn a_local_feed_names_its_own_files() {
        let notice = notice_from(
            &Installed::Deb,
            "0.12.0",
            "x86_64",
            None,
            "http://127.0.0.1:8799",
        );
        assert_eq!(
            notice.download.as_deref(),
            Some("http://127.0.0.1:8799/Chat-with-Work-Desktop-0.12.0-Linux-x86_64.deb")
        );
    }

    #[test]
    fn copr_copies_update_from_the_release_file() {
        let dnf = Unsupported::SystemPackage(fastframe_update::PackageManager::Dnf);
        let copr = Fake {
            vendor: Some("Fedora Copr - user paolino".into()),
            ..Fake::default()
        };
        let command = "sudo dnf upgrade --refresh chatwithwork-desktop";
        assert_eq!(
            at(dnf.clone(), managed(Manager::Dnf, command), &copr),
            Installed::Rpm
        );
        let file = Fake {
            vendor: Some("Plenty".into()),
            ..Fake::default()
        };
        let rpm = at(dnf, managed(Manager::Dnf, command), &file);
        assert_eq!(rpm, Installed::Rpm);
        assert_eq!(
            notice(&rpm, "0.12.0", "aarch64", None).command.as_deref(),
            Some(
                "sudo dnf install https://github.com/crmne/chatwithwork-desktop/releases/download/v0.12.0/Chat-with-Work-Desktop-0.12.0-Linux-aarch64.rpm"
            )
        );
    }

    // Linux and Unix paths: these installs don't exist on Windows.
    #[cfg(unix)]
    #[test]
    fn a_deb_and_a_flatpak_bundle_are_downloaded_then_installed() {
        let fake = Fake::default();
        let deb = at(
            Unsupported::SystemPackage(fastframe_update::PackageManager::Apt),
            managed(
                Manager::Apt,
                "sudo apt update && sudo apt install --only-upgrade chatwithwork-desktop",
            ),
            &fake,
        );
        assert_eq!(deb, Installed::Deb);
        let notice = notice(&deb, "0.12.0", "x86_64", Some(Path::new("/srv/dl")));
        assert_eq!(
            notice.download.as_deref(),
            Some(
                "https://github.com/crmne/chatwithwork-desktop/releases/download/v0.12.0/Chat-with-Work-Desktop-0.12.0-Linux-x86_64.deb"
            )
        );
        assert_eq!(
            notice.command.as_deref(),
            Some("sudo apt install /srv/dl/Chat-with-Work-Desktop-0.12.0-Linux-x86_64.deb")
        );
        let flatpak = at(
            Unsupported::Flatpak,
            managed(Manager::Flatpak, "flatpak update com.chatwithwork.desktop"),
            &fake,
        );
        assert_eq!(flatpak, Installed::FlatpakBundle);
        assert_eq!(
            super::notice(&flatpak, "0.12.0", "x86_64", Some(Path::new("/d")))
                .command
                .as_deref(),
            Some("flatpak install --user /d/Chat-with-Work-Desktop-0.12.0-Linux-x86_64.flatpak")
        );
    }

    // Linux and Unix paths: these installs don't exist on Windows.
    #[cfg(unix)]
    #[test]
    fn an_appimage_points_at_its_updater_and_its_download() {
        let mut fake = Fake::default();
        fake.vars
            .insert("APPIMAGE", "/home/me/Apps/Chat with Work.AppImage".into());
        fake.vars.insert("APPDIR", "/tmp/.mount_cwwXYZ".into());
        let appimage = installed(
            &Unsupported::MissingAsset,
            Path::new("/tmp/.mount_cwwXYZ/usr/bin/cww-app"),
            false,
            None,
            &fake,
        );
        assert_eq!(
            appimage,
            Installed::AppImage("/home/me/Apps/Chat with Work.AppImage".into())
        );
        let notice = notice(&appimage, "0.12.0", "x86_64", None);
        assert_eq!(
            notice.command.as_deref(),
            Some("appimageupdatetool '/home/me/Apps/Chat with Work.AppImage'")
        );
        assert!(
            notice
                .download
                .unwrap()
                .ends_with("/v0.12.0/Chat-with-Work-Desktop-0.12.0-Linux-x86_64.AppImage")
        );
        // A program an AppImage started isn't that AppImage.
        assert_ne!(
            installed(
                &Unsupported::NotPortable,
                Path::new("/usr/local/bin/cww-app"),
                false,
                None,
                &fake
            ),
            appimage
        );
    }

    #[test]
    fn the_installer_the_pkg_and_the_rest() {
        let fake = Fake::default();
        if cfg!(target_os = "linux") {
            assert_eq!(
                installed(
                    &Unsupported::NotPortable,
                    Path::new("/home/me/.local/bin/cww-app"),
                    false,
                    None,
                    &fake
                ),
                Installed::Installer
            );
        }
        assert_eq!(
            notice(&Installed::Installer, "0.12.0", "x86_64", None)
                .command
                .as_deref(),
            Some(INSTALLER)
        );
        let pkg = installed(
            &Unsupported::NotPortable,
            Path::new("/Applications/x"),
            true,
            None,
            &fake,
        );
        assert_eq!(pkg, Installed::Pkg);
        let pkg = notice(&pkg, "0.12.0", "aarch64", None);
        assert!(pkg.command.is_none());
        assert!(
            pkg.download
                .unwrap()
                .ends_with("/Chat-with-Work-Desktop-0.12.0-macOS-universal.pkg")
        );
        let system = notice(
            &Installed::Other(Unsupported::SystemDirectory),
            "0.12.0",
            "x86_64",
            None,
        );
        assert!(system.how.contains("package manager"));
        assert!(system.command.is_none());
    }

    // Linux and Unix paths: these installs don't exist on Windows.
    #[cfg(unix)]
    #[test]
    fn paths_are_quoted_for_the_shell_only_when_they_need_it() {
        let home = Some(Path::new("/home/me"));
        assert_eq!(
            shell_path(Path::new("/home/me/Downloads/a.deb"), home),
            "~/Downloads/a.deb"
        );
        assert_eq!(shell_path(Path::new("/srv/a.deb"), home), "/srv/a.deb");
        assert_eq!(
            shell_path(Path::new("/home/me/My Files/it's.deb"), home),
            r"'/home/me/My Files/it'\''s.deb'"
        );
    }

    // What the one-line installer writes for each package manager.
    const SOURCES: &str = "Types: deb\nURIs: https://pkgs.plenty.is/apt\nSuites: stable\nComponents: main\nSigned-By: /etc/apt/keyrings/plenty.gpg\n";
    const REPO: &str =
        "[plenty]\nname=plenty\nbaseurl=https://pkgs.plenty.is/rpm\nenabled=1\nrepo_gpgcheck=1\n";
    const PACMAN: &str = "[options]\nHoldPkg = pacman glibc\n\n[core]\nInclude = /etc/pacman.d/mirrorlist\n\n[plenty]\nSigLevel = Required\nServer = https://pkgs.plenty.is/arch/$arch\n";
    const REMOTES: &str = "[core]\nrepo_version=1\nmode=bare-user-only\n\n[remote \"plenty\"]\nurl=https://pkgs.plenty.is/flatpak\ngpg-verify=true\n";

    #[test]
    fn a_copy_from_plentys_repository_is_told_its_package_managers_command() {
        let apt = Fake {
            files: HashMap::from([("/etc/apt/sources.list.d/plenty.sources", SOURCES)]),
            ..Fake::default()
        };
        let command = "sudo apt update && sudo apt install --only-upgrade chatwithwork-desktop";
        let deb = at(
            Unsupported::SystemPackage(fastframe_update::PackageManager::Apt),
            managed(Manager::Apt, command),
            &apt,
        );
        assert!(matches!(deb, Installed::Repository(_)));
        // Field names ignore case, and a value may fold onto the next line.
        let folded = Fake {
            files: HashMap::from([(
                "/etc/apt/sources.list.d/plenty.sources",
                "types: deb-src\n deb\nuris: https://pkgs.plenty.is/apt\nsuites: stable\ncomponents: main\n",
            )]),
            ..Fake::default()
        };
        assert!(matches!(
            at(
                Unsupported::SystemPackage(fastframe_update::PackageManager::Apt),
                managed(Manager::Apt, command),
                &folded
            ),
            Installed::Repository(_)
        ));
        let notice = notice(&deb, "0.12.0", "x86_64", None);
        assert_eq!(notice.command.as_deref(), Some(command));
        assert!(notice.how.contains("Plenty's package repository"));
        assert!(notice.how.contains("apt"));
        assert!(notice.download.is_none());

        let dnf = Unsupported::SystemPackage(fastframe_update::PackageManager::Dnf);
        // The release's own .rpm says Plenty too: the repository file tells
        // them apart.
        let fedora = Fake {
            vendor: Some("Plenty".into()),
            files: HashMap::from([("/etc/yum.repos.d/plenty.repo", REPO)]),
            ..Fake::default()
        };
        let command = "sudo dnf upgrade --refresh chatwithwork-desktop";
        let rpm = at(dnf.clone(), managed(Manager::Dnf, command), &fedora);
        let rpm = super::notice(&rpm, "0.12.0", "x86_64", None);
        assert_eq!(rpm.command.as_deref(), Some(command));
        assert!(rpm.how.contains("dnf"));
        assert!(rpm.download.is_none());

        let opensuse = Fake {
            vendor: Some("Plenty".into()),
            files: HashMap::from([("/etc/zypp/repos.d/plenty.repo", REPO)]),
            ..Fake::default()
        };
        let command = "sudo zypper refresh && sudo zypper update chatwithwork-desktop";
        let zypper = at(dnf, managed(Manager::Zypper, command), &opensuse);
        assert_eq!(
            super::notice(&zypper, "0.12.0", "x86_64", None).how,
            "Installed from Plenty's package repository. Update it with zypper."
        );

        let arch = Fake {
            files: HashMap::from([("/etc/pacman.conf", PACMAN)]),
            ..Fake::default()
        };
        let pacman = at(
            PACKAGE,
            Some(Managed {
                manager: Manager::Pacman,
                command: None,
            }),
            &arch,
        );
        assert_eq!(
            super::notice(&pacman, "0.12.0", "x86_64", None)
                .command
                .as_deref(),
            Some("sudo pacman -Syu chatwithwork-desktop")
        );
    }

    #[test]
    fn a_flatpak_from_plentys_remote_is_told_flatpak_update() {
        let mut remote = Fake {
            files: HashMap::from([("/home/me/.local/share/flatpak/repo/config", REMOTES)]),
            ..Fake::default()
        };
        remote.vars.insert("HOME", "/home/me".into());
        let flatpak = at(
            Unsupported::Flatpak,
            managed(Manager::Flatpak, "flatpak update com.chatwithwork.desktop"),
            &remote,
        );
        assert!(matches!(flatpak, Installed::Repository(_)));
        let notice = notice(&flatpak, "0.12.0", "x86_64", None);
        assert_eq!(
            notice.command.as_deref(),
            Some("flatpak update com.chatwithwork.desktop")
        );
        assert!(notice.download.is_none());
        assert!(notice.how.contains("Flatpak repository"));
    }

    #[test]
    fn a_repository_file_that_names_another_host_or_another_manager_counts_for_nothing() {
        let elsewhere = Fake {
            files: HashMap::from([(
                "/etc/apt/sources.list.d/plenty.sources",
                "Types: deb\nURIs: https://example.com/apt\n",
            )]),
            ..Fake::default()
        };
        let apt = Unsupported::SystemPackage(fastframe_update::PackageManager::Apt);
        let command = "sudo apt update && sudo apt install --only-upgrade chatwithwork-desktop";
        assert_eq!(
            at(apt.clone(), managed(Manager::Apt, command), &elsewhere),
            Installed::Deb
        );
        // The pacman repository says nothing about a .deb, nor about the AUR.
        let arch = Fake {
            files: HashMap::from([("/etc/pacman.conf", PACMAN)]),
            ..Fake::default()
        };
        assert_eq!(
            at(apt, managed(Manager::Apt, command), &arch),
            Installed::Deb
        );
        assert!(matches!(
            at(
                PACKAGE,
                managed(Manager::Aur, "yay -Syu chatwithwork-desktop-bin"),
                &arch
            ),
            Installed::Managed(_)
        ));
        // A source that is switched off or commented out names nothing.
        for (path, text) in [
            (
                "/etc/apt/sources.list.d/plenty.sources",
                "Types: deb\nURIs: https://pkgs.plenty.is/apt\nSuites: stable\nComponents: main\nEnabled: no\n",
            ),
            (
                "/etc/apt/sources.list.d/plenty.sources",
                "# Types: deb\n# URIs: https://pkgs.plenty.is/apt\n",
            ),
            (
                "/etc/apt/sources.list.d/plenty.sources",
                "Types: deb-src\nURIs: https://pkgs.plenty.is/apt\nSuites: stable\nComponents: main\n",
            ),
            (
                "/etc/apt/sources.list.d/plenty.sources",
                "types: deb\nuris: https://pkgs.plenty.is/apt\nenabled: No\n",
            ),
            (
                "/etc/apt/sources.list.d/plenty.sources",
                "Types:\n deb\nURIs: https://pkgs.plenty.is/apt\nEnabled:\n no\n",
            ),
        ] {
            let off = Fake {
                files: HashMap::from([(path, text)]),
                ..Fake::default()
            };
            let apt = Unsupported::SystemPackage(fastframe_update::PackageManager::Apt);
            assert_eq!(
                at(apt, managed(Manager::Apt, command), &off),
                Installed::Deb,
                "{text}"
            );
        }
        let disabled = Fake {
            vendor: Some("Plenty".into()),
            files: HashMap::from([(
                "/etc/yum.repos.d/plenty.repo",
                "[plenty]\nbaseurl=https://pkgs.plenty.is/rpm\nenabled=0\n",
            )]),
            ..Fake::default()
        };
        assert!(!matches!(
            at(
                Unsupported::SystemPackage(fastframe_update::PackageManager::Dnf),
                managed(
                    Manager::Dnf,
                    "sudo dnf upgrade --refresh chatwithwork-desktop"
                ),
                &disabled
            ),
            Installed::Repository(_)
        ));
        let commented = Fake {
            files: HashMap::from([(
                "/etc/pacman.conf",
                "[options]\n\n#[plenty]\n#Server = https://pkgs.plenty.is/arch/$arch\n",
            )]),
            ..Fake::default()
        };
        assert!(!matches!(
            at(
                PACKAGE,
                Some(Managed {
                    manager: Manager::Pacman,
                    command: None,
                }),
                &commented
            ),
            Installed::Repository(_)
        ));
        // A Flatpak bundle with no plenty remote stays a bundle.
        assert_eq!(
            at(
                Unsupported::Flatpak,
                managed(Manager::Flatpak, "flatpak update com.chatwithwork.desktop"),
                &Fake::default()
            ),
            Installed::FlatpakBundle
        );
    }

    #[test]
    fn no_sentence_has_an_em_dash() {
        let mut installs = vec![
            Installed::Deb,
            Installed::Rpm,
            Installed::FlatpakBundle,
            Installed::AppImage("/a".into()),
            Installed::Installer,
            Installed::Pkg,
            Installed::Other(Unsupported::Cargo),
        ];
        for manager in [
            Manager::Pacman,
            Manager::Aur,
            Manager::Dnf,
            Manager::Zypper,
            Manager::Homebrew,
            Manager::HomebrewCask,
            Manager::Nix,
            Manager::Snap,
            Manager::Cargo,
        ] {
            installs.push(Installed::Managed(Managed {
                manager,
                command: None,
            }));
        }
        for manager in [
            Manager::Apt,
            Manager::Dnf,
            Manager::Zypper,
            Manager::Pacman,
            Manager::Flatpak,
        ] {
            installs.push(Installed::Repository(Managed {
                manager,
                command: None,
            }));
        }
        for installed in installs {
            let notice = notice(&installed, "0.12.0", "x86_64", None);
            assert!(!notice.how.contains('\u{2014}'), "{installed:?}");
        }
    }
}

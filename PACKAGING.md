# Packaging

Every way to install Chat with Work Desktop comes from one release: a `v*` tag on a commit already on `main`.

Every package installs the desktop app, terminal interface and daemon together. Portable Linux musl archives are the explicit terminal-only download for servers and systems without glibc.

| Platform | What users install | Built by |
|---|---|---|
| macOS | App disk image (`.dmg`), `.pkg` installer, or Homebrew cask or formula; no one-line installer, which is for Linux. The cask depends on the formula to expose `cww` on PATH without conflicting with existing formula installs. | `release.yml`, job `macos` |
| Windows | Per-user MSI, downloaded or through WinGet, with `cww.exe`, `cww-app.exe`, `cww-agent.exe` and the scanner helper. | `release.yml`, job `build` |
| Linux | Plenty's package repository at pkgs.plenty.is (apt, dnf and zypper, pacman, Flatpak), which the one-line installer adds; `.deb`, `.rpm`, the Flatpak bundle, the AppImage, openSUSE's Open Build Service (one more release), all three AUR variants, Homebrew, Nix, or the complete desktop archive. | `release.yml` (jobs `build` and `linux-app`), `packaging.yml`, `packaging/rpm/srpm.sh`, and `packaging/obs/submit.sh` |

The Linux archive `Chat-with-Work-Desktop-X.Y.Z-Linux-<arch>.tar.gz` (built as `cww-app-vX.Y.Z-<arch>-unknown-linux-gnu.tar.gz`) is the single input for native packages and binary AUR recipes. `packaging/linux/archive.sh` creates it with both executables, the systemd unit, launcher, icon, docs and licenses. `cww` itself remains static (musl); the GUI requires glibc 2.39 or newer, WebKitGTK 4.1 and GTK 3 for its windows (Tauri), the AppIndicator library for its tray item (loaded at run time), D-Bus, and ALSA (`libasound.so.2`) and PipeWire's client library (`libpipewire-0.3.so.0`) for the terminal's dictation helper, which records through PipeWire, then PulseAudio, then ALSA. Linux source builds need those development packages, clang and pkg-config (`libasound2-dev libpipewire-0.3-dev clang libclang-dev pkg-config libwebkit2gtk-4.1-dev libgtk-3-dev libayatana-appindicator3-dev librsvg2-dev libsoup-3.0-dev libdbus-1-dev` on Debian and Ubuntu, `alsa-lib libpipewire clang pkgconf webkit2gtk-4.1 gtk3 libayatana-appindicator` on Arch); the terminal-only musl binary has no audio or graphics library dependency. Release and packaging-test workflows build the GUI on Ubuntu 24.04: older releases ship a PipeWire too old for the bindings fastframe-audio builds. ELF inspection adds libc and libgcc dependencies; `native-packages.yaml` and the AUR recipes also declare WebKitGTK, GTK and the AppIndicator library loaded at run time. On Windows the window needs the WebView2 runtime, which Windows 11 and current Windows 10 include; the WinGet manifest depends on `Microsoft.EdgeWebView2Runtime` for the rest. Debian 12's glibc 2.36 and Rocky/RHEL 9's 2.34 are too old for this GUI, and Rocky/RHEL 10 ship no WebKitGTK 4.1, so the desktop package installs on neither; the terminal-only archive works there, and the one-line installer installs it there. The `.rpm` depends on libraries by their soname capability (`libwebkit2gtk-4.1.so.0()(64bit)`), as rpm's own dependency generator does, and on programs by names Fedora and openSUSE share, so the same file installs on both; the Arch package names its dependencies as the AUR's `-bin` recipe does.

Each app download carries `cww` beside the GUI (inside the bundle on macOS), so the app starts the matching daemon. Every file `release.yml` publishes is covered by `checksums.txt` and its signature; GitHub shows each file's SHA-256 on the release too, the `.deb` and `.rpm` files' included. The macOS app is signed and stapled before it is copied into the `.pkg` and the formula/shell-installer archive.

## Private browser engine

The browser action engine is bundled with the app, never installed or downloaded
at startup. `browser/engine/scripts/package.py stage` verifies an official Node
archive against the pinned SHA-256 in `runtime-platforms.json`, extracts only its
executable and aggregate `LICENSE`, and runs `npm ci --omit=dev --ignore-scripts
--bin-links=false`. The dependency is the unchanged registry
`@xmorse/playwright-core` 1.59.15; its original notices remain in `node_modules`,
with provenance and runtime notices under `notices/`.

The npm tree ships unchanged apart from files of kinds nothing loads at runtime,
which `stage` (and the Nix build, through `package.py prune`) leaves out before
sealing the manifest: TypeScript declarations and sources (`*.ts`, `*.mts`,
`*.cts`, so `*.d.ts` and friends too), source maps (`*.map`) and Markdown
(`*.md`, `*.markdown`). Every licence and notice stays whatever its extension
(names starting `LICENSE`, `LICENCE`, `NOTICE`, `COPYING`, `COPYRIGHT`,
`PATENTS`, `AUTHORS` or `third-party`), as do all JavaScript and `package.json`
files. That's 2,269 of the tree's 4,714 files (12 MB of 27): a Windows install checks
each file it writes, and the x64 MSI with all of them took 288 s on a test VM.
Packages point `main` and `exports` at JavaScript, and the few `.ts` targets
sit under custom export conditions the engine never sets. The packaged-engine
test runs real actions on the trimmed tree and fails if any licence npm
installed is missing (`browser/e2e/packaged-engine.spec.ts`).

Node 26.12.1 needs macOS 13.5 or later, so that is the app's minimum too
(`MACOSX_DEPLOYMENT_TARGET` in `.cargo/config.toml`, `LSMinimumSystemVersion`,
the installer, and the Homebrew cask and formula). Its Linux x64 musl build
lists kernel 6.12 and musl 1.2.5 or later. **Node 26 support ends on
30 April 2029**: update the pinned runtime and platform/support decision before
then, following the [official schedule](https://github.com/nodejs/Release/blob/main/schedule.json).
The runtime manifest names the exact protocol, app, engine and Node versions,
and hashes every regular file in the private tree. Each payload lives under the full
SHA-256 of that manifest, with a bounded `current.json` locator alongside it.
The daemon retains the resolved immutable path: upgrades never replace modules
at a path it already verified. The shell installer keeps the old payload until
its daemon restart succeeds; package removal may make an old payload unavailable
but can never turn it into a different version. Symlinks and unlisted files
are refused. Stage into a fresh directory, or use `--replace` to replace a prior
staged tree only after the new assembly succeeds; `validate` checks the final payload.
The npm executable and build-time packager are not copied into the payload;
the fixed entry never exposes upstream installation or download commands.

| Installation | Engine directory relative to the canonical `cww` executable |
|---|---|
| Portable Linux/Windows and Linux shell installer | `browser-engine/` beside `cww` |
| Windows MSI (including custom app paths) | OS Known Folder `LocalAppData/Programs/CwwBE/`, only with the MSI marker |
| DEB, RPM and all AUR variants | `../lib/chatwithwork/browser-engine/` |
| Linux Homebrew and Nix | `../libexec/chatwithwork/browser-engine/` |
| macOS bundle, including Homebrew, Nix, PKG and shell installer | `../Resources/browser-engine/` from `Contents/MacOS` |

The Windows MSI uses a short engine directory so the npm tree plus
its full 64-character identity stays within legacy MSI path limits for ordinary
and long user profiles. The daemon uses the Windows Known Folder API, not an
environment variable or a search; the app's custom `INSTALLFOLDER` is independent.
Portable ZIPs keep the sibling layout and should be extracted to a short path.
The MSI build also flattens its temporary cabinet inputs into short file IDs:
WiX 5's native cabinet builder cannot read long source paths, even when the
installed paths fit. Only build-time copies use those IDs. The generated WiX
directories and file names retain every runtime file, its full manifest identity
and its original bytes; both source and destination path limits are checked.

The macOS CLI links to the bundle's `cww`; an external duplicate would resolve
the wrong helper. `bundle.sh` replaces upstream Node's entitlements with only
`allow-jit` (no `get-task-allow`), signs the runtime, refreshes its manifest, then
seals the app. The scripts and their package tree live in `Resources`, following
[Apple's signing guidance](https://developer.apple.com/library/archive/technotes/tn2206/);
putting them under `Helpers` incorrectly treats data files as nested code.
Windows preserves the official runtime's Authenticode signature;
our MSI contains and signs the complete tree. Any future runtime re-signing must
refresh the manifest before building/signing the MSI. Nix fixes the runtime's
loader/RPATH before hashing, then copies the sealed tree after outer fixups.
AUR disables stripping, which would otherwise change the sealed runtime.

GNU Linux, macOS universal, Windows x64/ARM64 and x64 musl have pinned official
runtimes. ARM64 musl keeps the existing browser implementation until a supported
runtime exists. The static CLI remains usable without the x64 musl runtime's
dynamic loader or C++ libraries: a bounded confined runtime preflight selects
the existing path before admitting an operation. There is never a fallback
after an engine action starts. No package adds browser or site permissions.

Packaging regressions run with `python3 browser/engine/scripts/test_package.py`
and `python3 packaging/test-packaging.py`. Build machines need Python 3.9+ and
npm; users need neither. Platform CI verifies installed manifests and helper
startup. Full action, cancellation and policy tests remain separate requirements
before releasing this integration.

## Release assets

A release carries only what people download or something reads; anything else stays in the workflow's artifacts. Before adding a file, add it here with what reads it. People-facing files come first (GitHub lists assets by name, so the release notes' Download section, from [`packaging/release-notes/TEMPLATE.md`](packaging/release-notes/TEMPLATE.md), says which one to pick):

Every download is named `Chat-with-Work-Desktop-X.Y.Z-<system>.<extension>` (`packaging/release-names.sh`, run by `release.yml` and, for the Linux packages native-packages attaches, by its `sign-appimages` job; the builds keep their own names until then). The ones people pick also come without the version, so `https://github.com/crmne/chatwithwork-desktop/releases/latest/download/<name>` is a link that always gives the latest: the README's first table, the release notes and chatwithwork.com use those.

| File | Who it's for |
|---|---|
| `Chat-with-Work-Desktop-X.Y.Z-macOS-universal.dmg`, and `Chat-with-Work-Desktop-macOS-universal.dmg` | Mac users: drag the app to Applications. The Homebrew cask installs it too, and the Mac app's updater takes it. |
| `Chat-with-Work-Desktop-X.Y.Z-macOS-universal.pkg` | Mac users and admins who want `cww` on the PATH and the agent started by the installer. |
| `Chat-with-Work-Desktop-X.Y.Z-Windows-x64.msi`, and `Chat-with-Work-Desktop-Windows-x64.msi` | Windows users (x64). WinGet, Chocolatey, `test-windows-installer.yml` and the Windows app's updater use it too. |
| `Chat-with-Work-Desktop-X.Y.Z-Windows-arm64.msi`, and `Chat-with-Work-Desktop-Windows-arm64.msi` | Windows on Arm users. |
| `Chat-with-Work-Desktop-X.Y.Z-Linux-x86_64.deb`, `-aarch64.deb`, and the same without `X.Y.Z-` | Debian and Ubuntu users. |
| `Chat-with-Work-Desktop-X.Y.Z-Linux-x86_64.rpm`, `-aarch64.rpm`, and the same without `X.Y.Z-` | Fedora and openSUSE users: its dependencies are library sonames and program names both share, so `zypper install` takes the same file. |
| `Chat-with-Work-Desktop-X.Y.Z-Linux-x86_64.AppImage`, `-aarch64.AppImage`, the same without `X.Y.Z-`, and the versioned ones' `.zsync` files | Any Linux with WebKitGTK 4.1, GTK 3 and AppIndicator. The `.zsync` files are for AppImageUpdate and Gear Lever: the AppImage's embedded update information asks the latest release for `*-x86_64.AppImage.zsync` (or `*-aarch64`), which matches the new and the old names. |
| `chatwithwork-desktop-X.Y.Z-1-x86_64.pkg.tar.zst`, `-aarch64.pkg.tar.zst` | Arch users without the repository: `sudo pacman -U FILE`. It keeps native-packages' name, and is the package Plenty's pacman repository serves. `sign-appimages` adds it to `checksums.txt`. |
| `Chat-with-Work-Desktop-X.Y.Z-Linux-x86_64.flatpak`, `-aarch64.flatpak` | Flatpak users: `flatpak install --user FILE`. The agent can't start at login or run commands there ([docs/install.md](docs/install.md)). |
| `Chat-with-Work-Desktop-install.sh` | The one-line installer ([docs/install.md](docs/install.md)), for Linux only, at `releases/latest/download/`. Mac and Windows download the app. |
| `Chat-with-Work-Desktop-X.Y.Z-Linux-<arch>-terminal-only.tar.gz` | Terminal-only `cww` and `cww-notify` (musl, static), for servers and distributions older than glibc 2.39. |
| `Chat-with-Work-Desktop-X.Y.Z-Linux-<arch>.tar.gz` | The portable Linux app and `cww`. The input for the `.deb`, `.rpm`, Flatpak and AppImage builds and OBS; the Homebrew formula on Linux, AUR `-bin` and the shell installer download it. The folder inside keeps the build's name, `cww-app-vX.Y.Z-<target>`. |
| `Chat-with-Work-Desktop-X.Y.Z-macOS-universal.tar.gz` | The app and a signed `cww`, for the Homebrew formula and the shell installer. The folder inside is `cww-vX.Y.Z-macos-universal`. |
| `checksums.txt` | SHA-256 of every file above. `release.yml`'s `publish` job writes and signs it with what it builds; `sign-appimages` adds the Linux packages `packaging.yml` attached later: it checks the published signature, appends their lines, signs again and replaces `checksums.txt` and `checksums.txt.sig`. Both installers, native-packages, OBS and Chocolatey check downloads against it. Its name never changes: every installed version reads it. |
| `checksums.txt.sig` | Ed25519 signature of `checksums.txt` with the key in `app/assets/update-public-key.hex`. The desktop app's updater (`app/src/update.rs`, fastframe-update) refuses a release without a valid one, then checks its download against `checksums.txt`. |

Until the release that drops them, each release also carries the old names (below).

### Renaming the downloads

Up to 0.19.0 the downloads were called `chat-with-work-vX.Y.Z-macos-universal.dmg`, `cww-vX.Y.Z-<target>.msi`, `cww-vX.Y.Z-macos-universal.pkg`, `cww-app-vX.Y.Z-<target>.tar.gz`, `cww-vX.Y.Z-<target>.tar.gz`, `chatwithwork-desktop_X.Y.Z_<arch>.deb`, `chatwithwork-desktop-X.Y.Z-1.<arch>.rpm`, `chatwithwork-desktop-X.Y.Z-<arch>.{AppImage,flatpak}` and `cww-installer.{sh,ps1}`. Installed apps compute those names for every later release: the Mac and Windows updaters download the `.dmg` and `.msi` under them, the AppImage updates from its, every copy's update notice links the `.deb`, `.rpm`, Flatpak bundle, AppImage and `.pkg` by them and tells one-line installs to run `cww-installer.sh`, and an old AppImage's update information looks for `chatwithwork-desktop-*-<arch>.AppImage.zsync`. So the rename comes in two steps.

**Step one, 0.20.0.** Every download gets its new name, and `release-names.sh --legacy` keeps a copy under the old name of each file an installed app looks for (the `.dmg`, `.pkg`, both `.msi`, both Linux app archives, both installers; native-packages attaches the `.deb`, `.rpm`, Flatpak bundles, AppImages and their `.zsync` under the old names itself). The checksums sign both. 0.20.0's updater (fastframe-update's `asset_stem`, `update::asset_stem`) looks for the new names first and the old ones after, and its notices link the new names, so from 0.20.0 a release needs only the new names.

**Step two, later: drop the old names.** Remove `--legacy` from both calls in `release.yml`, and in the same release rename native-packages' Linux packages instead of copying them (or have native-packages name them). Do it no earlier than two months after 0.20.0 was published (so not before 2027-01-21): the Mac and Windows apps and the AppImage install 0.20.0 by themselves within a day of being opened, and package-manager copies move with their package managers, but nothing reports which versions are still out there, so a fixed date is the rule. A copy still on 0.19.0 or older after that never finds the next release under the names it looks for: General shows "Couldn't verify version X.Y.Z." where the update notice was (a Mac or Windows copy, an AppImage, or a package copy's notice), and the person updates by downloading the new version by hand from the release page or chatwithwork.com. Copies on 0.20.0 or later aren't affected.

Release-note screenshots and videos are synthetic app captures. From 0.20.0 they are not release assets, so the list holds only downloads: upload each with `gh-attachment <file> --repo crmne/chatwithwork-desktop` and put the printed `github.com/user-attachments/...` address in the notes, before tagging (earlier releases, 0.9.0 to 0.19.0, attached them as assets).

The browser extension is versioned separately. Its `browser-v*` releases carry
the public-key-preserving manual installation ZIP and must use
`--latest=false`, so Desktop's updater and the stable download links
(`releases/latest/download/...`) still see a Desktop release. See
[`browser/README.md`](browser/README.md#releasing-the-extension).
`keep-desktop-latest.yml` enforces it: whenever a `browser-v*` release is
published or edited, it marks that release not latest and the newest stable
`v*` release (`vX.Y.Z`, not a draft or prerelease) latest again
(`packaging/keep-desktop-latest.sh`; `DRY_RUN=1` says what it would change,
`packaging/test-keep-desktop-latest.sh` tests it). A release event runs the
workflow as the release's own tag has it, which a browser tag older than the
workflow doesn't, so it also runs from main once a day and by hand, putting
the newest Desktop release back as latest whatever moved it. It changes no
tag, asset, or note.
The AUR development recipe matches only `v[0-9]*` when deriving its version;
an independent `browser-v*` tag must not become the Desktop package version.

native-packages also attaches its rendered recipes (`chatwithwork-desktop-X.Y.Z-packaging.tar.xz`, `packaging-checksums.txt`); `packaging.yml`'s `tidy-release` job removes them, since the AUR and Homebrew are published from the run's own copy and `winget-submit.sh` renders WinGet's manifests itself. Releases up to 0.5.0 also carried a `.zip` of the macOS app and portable Windows zips; nothing read them, so they're no longer built. Scoop's recipe went with the zips: no bucket was ever published.

## Files

| Path | Role |
|---|---|
| [`native-packages.yaml`](native-packages.yaml) | The packaging configuration: `.deb`/`.rpm` contents, release assets, recipe templates, and the AUR and Homebrew destinations. |
| `.github/workflows/release.yml` | Builds, signs and packages every platform on a tag, then publishes the GitHub release. Run it by hand to try a change without publishing. |
| `.github/workflows/packaging.yml` | After a release: `.deb`, `.rpm`, AUR, Homebrew and WinGet recipes. On pushes and PRs that touch packaging: the same packages from the commit, installed in clean containers. |
| `packaging/systemd/cww.service` | The systemd user unit shipped by the Linux packages. |
| `packaging/linux/postinstall.sh` | Tells `.deb`/`.rpm` users how to start. Starts nothing: the daemon runs per user. |
| `packaging/arch/*/PKGBUILD.in`, `cww.install` | AUR recipes; `build-local.sh` builds the source recipe from the working tree. |
| `packaging/homebrew/cww.rb.in` | The formula, with a `brew services` definition. |
| `packaging/homebrew/chat-with-work.rb.in` | The desktop app's cask, from the notarized `.dmg`. |
| `packaging/macos/` | `bundle.sh` (the desktop app's bundle), `icon.sh` (its icon: `app/assets/macos/AppIcon.icon` compiled by actool into `Assets.car` for macOS 26 and later, which draw it as a tile of their own, and the committed `AppIcon.icns` for older macOS; both written by `app/assets/macos/icon.py`), `pkg.sh` (the installer package), its `postinstall`, `distribution.xml` and pages, and `import-installer-identity.sh` for CI. |
| `packaging/linux/cww-app.desktop` | Applications-menu entry and the `chatwithwork://` link handler (`Exec=cww-app %u`), installed with the `cww-app.svg` icon by every Linux package. |
| `packaging/linux/archive.sh` | Assembles the complete Linux package payload, shared by release and packaging-test builds. |
| `packaging/test-packaging.py` | Installer, archive and AUR package-layout regression tests, isolated from the user's account. |
| `.github/workflows/desktop-preview.yml` | By hand: the desktop app for macOS and Windows as a `desktop-preview-<run>` prerelease, to try a change between releases. |
| `packaging/windows/` | `cww.wxs` (WiX 5 MSI), `build-msi.ps1`, and `sign.ps1` for certificate signing. |
| `packaging/flatpak/` | The Flatpak's AppStream metadata and `appindicator.sh`, which stages its tray libraries. |
| `packaging/rpm/` | The openSUSE spec template, and `srpm.sh`, which builds the source RPM from a release for OBS. |
| `packaging/obs/` | `submit.sh`, which updates the openSUSE package on the Open Build Service from a release, with that spec. |
| `packaging/chocolatey/` | The Chocolatey package's templates and `render.sh`. |
| `packaging/winget/` | WinGet manifest templates. |
| `packaging/install.sh` | The one-line installer for Linux, attached to each release as `Chat-with-Work-Desktop-install.sh` (and, until step two of the rename, `cww-installer.sh`). Releases up to 0.21 also carried a PowerShell installer; it's gone, and Windows downloads the MSI. |
| `packaging/test-install.sh` | Installs, runs and removes Debian, RPM and Arch packages in clean containers. |
| `packaging/release-notes/vX.Y.Z.md` | Required for a stable tag. Start from `TEMPLATE.md`, whose Download section names the one file to pick per platform. |
| `flake.nix` | The Nix package (Linux and macOS) and a dev shell. |

## Updates

The app updates itself through [fastframe-update](https://github.com/crmne/fastframe/tree/43f0b3041700418a98e0a2a418300bb2ae06b5b7/crates/fastframe-update) (`app/src/update.rs`): the Mac app from the `.dmg` (bundle `com.chatwithwork.desktop`, asset `Chat-with-Work-Desktop-X.Y.Z-macOS-universal.dmg`, or before 0.20.0 `chat-with-work-vX.Y.Z-macos-universal.dmg`) and the Windows installer's app (`Chat-with-Work-Desktop-X.Y.Z-Windows-<x64|arm64>.msi`, before 0.20.0 `cww-vX.Y.Z-<target>.msi`, found by the `cww-installer.txt` marker the MSI installs beside `cww-app.exe`, installed per user into the folder the app runs from with `msiexec /i ... INSTALLFOLDER=...`). Keep the old names on releases until step two of the rename (above), and the bundle identifier, the marker, `INSTALLFOLDER`, and the Mac app's `--version` answer (`chat-with-work X.Y.Z`, which the running version's helper checks in the disk image before installing it): installed versions look for them. Homebrew, the AUR, `.deb`, `.rpm`, Nix, the Flatpak and the Mac `.pkg` (by its receipt, `com.chatwithwork.cww`) update through their own tools; the Linux archive has no marker, since the updater replaces one program and the archive carries `cww` beside the app.

Those copies still hear about each release, on the same daily check (`app/src/update_notice.rs`). Before announcing or downloading one, fastframe-update's `Updater::verify` fetches that release's `checksums.txt` and `checksums.txt.sig` (never the package), verifies the signature with the compiled-in key, and requires `checksums.txt` to list a file of that version for this computer; a release that fails is not announced. `Updater::installable` then says whether this copy can install it, and `Updater::managed_update` names the package manager, the package and the command. General shows one notice per version, and so does a banner at the top right of the Chat with Work window (`app/src/banner.rs`, as ZapFast, Spotifast and TonePush show theirs, which on the Mac and Windows offers Restart to Update instead); the tray repeats it as **Update to X.Y.Z…**. Dismissing it hides them until the next version (`dismissed_update` in `app.json`). The notice says how the copy was installed and gives the command for it with a Copy button. The app never runs the command:

| Detected by | Command shown |
|---|---|
| `pacman -Qqo`, a package no sync repository has (the AUR) | `yay -Syu <that package>` (`paru` when only it is installed) |
| `dpkg-query -S` owns the app (no APT repository yet) | `sudo apt install ~/Downloads/Chat-with-Work-Desktop-X.Y.Z-Linux-<arch>.deb`, with a link to that file |
| `rpm -qf` on openSUSE (`/etc/os-release`) | `sudo zypper refresh && sudo zypper update chatwithwork-desktop` |
| `rpm -qf`, vendor `Plenty` (the release's own `.rpm`) | `sudo dnf install <the new .rpm's release URL>` |
| A Homebrew Cellar or Caskroom path | `brew upgrade cww`, or `brew upgrade --cask chat-with-work` |
| A Nix store path in the user's `nix profile` manifest | `nix profile upgrade <element>`; otherwise (NixOS, Home Manager) no command |
| Flatpak (only the release's bundle exists) | `flatpak install --user ~/Downloads/Chat-with-Work-Desktop-X.Y.Z-Linux-<arch>.flatpak`, with a link to that file |
| `$APPIMAGE`, with `$APPDIR` holding the app, when it can't update itself | `appimageupdatetool <the AppImage>`, with a link to the new AppImage |
| Linux, neither packaged nor marked portable | The one-line installer |
| The Mac `.pkg` receipt | No command; a link to the new `.pkg` |

Anything else says how in a sentence, with the release notes. Commands only ever carry a plain `X.Y.Z` version and package names made of letters, digits and `-_.+@`; paths are quoted for the shell. A copy from Plenty's repository (`/etc/apt/sources.list.d/plenty.sources`, `/etc/yum.repos.d/plenty.repo`, `/etc/zypp/repos.d/plenty.repo` or a `[plenty]` section in `/etc/pacman.conf` naming pkgs.plenty.is, or the user's Flatpak remote `plenty`) is told its package manager's command, such as `sudo apt update && sudo apt install --only-upgrade chatwithwork-desktop` or `flatpak update com.chatwithwork.desktop`, whether it came from the repository or from the release's file before the repository was added. `--demo` builds take `CWW_DEMO_INSTALLED` (`aur`, `deb`, `repository`, `obs`, `rpm`, `homebrew`, `nix`, `flatpak`, `appimage`, `installer`, `pkg`) in place of detection, for pictures of each notice.

The AppImage updates itself (`UpdateConfig::appimage`, fastframe-update's default, taking `Chat-with-Work-Desktop-X.Y.Z-Linux-<arch>.AppImage`, or the name native-packages gives it, `chatwithwork-desktop-X.Y.Z-<arch>.AppImage` (`appimage_name`), which releases before 0.20.0 have) once its release lists it in the signed `checksums.txt`, which `release.yml`'s `sign-appimages` job does after `packaging.yml` attaches it. That job reads the release signing key, so it waits for the same approval as publishing. A release without it (every release before this job) gives the AppImage the notice above instead: fastframe-update's `check` learns the AppImage isn't signed and `installation` answers `MissingAsset`. An AppImage's **Start Background Agent** still registers the `cww` inside its mount, which the agent's service can't see (see "Flatpak bundle and AppImage").

Updates install themselves: a downloaded release, whatever its major version, with **Install updates automatically** on (`automatic_updates` in `app.json`, on by default), installs at the next start, before any window opens (`update::install_kept`, which hands `Updater::kept` to the helper), unless the background agent is running a command; a person who went back to an older version isn't updated past it on their behalf (`newest_run` in `app.json`). The switch off waits for Restart to Update. Desktop leaves out the rule in fastframe-update's `policy` that a new major version asks: the app is tied to a website, not to anything a person paid for by version (`update::installs_on_its_own`). The background agent is restarted on the new version only once no command runs.

To try the updater without publishing a release, build two versions with a throwaway key (`CWW_UPDATE_PUBLIC_KEY=<64 hex digits>` at build time; release builds never set it), put the newer one's asset, `checksums.txt` and its signature (`openssl pkeyutl -sign -rawin`) with a `latest.json` shaped like GitHub's release on a loopback HTTP server, and start the older one with `CWW_UPDATE_FEED=http://127.0.0.1:<port>`. A Linux build updates itself in that test when `cww-app-portable.txt` (`cww-app-portable-v1`) sits beside it. `CWW_UPDATE_INSTALL_WHEN_READY=1` installs the update as soon as it's verified, for a machine driven over SSH where nobody clicks Restart to Update.

## Crash reports

The background agent's opt-in crash reports ([docs/configuration.md](docs/configuration.md#crash-reports)) go to the `cww-desktop` project on our Bugsink server. Its address is compiled in from `src/crash_reports.rs`. Set `CWW_CRASH_REPORTS_DSN` at build time to send them somewhere else, or to an empty value to build a version that can't send them and never asks. Release builds need nothing set.

## Releasing

1. Bump `version` in `Cargo.toml`, `app/Cargo.toml`, `notification-broker/Cargo.toml` and `scan/Cargo.toml` (they move together) and run `mbx build` so `Cargo.lock` follows.
2. Write `packaging/release-notes/vX.Y.Z.md`, starting from `TEMPLATE.md`, and add the version and date to the `<releases>` of `packaging/flatpak/com.chatwithwork.desktop.metainfo.xml`, which software centers show for the Flatpak.
3. Push `main`, wait for CI, then tag: `git tag vX.Y.Z && git push origin vX.Y.Z`.
4. Once the release is published, update WinGet (below). For the first release with Plenty's package repository only, also `packaging/obs/submit.sh X.Y.Z --submit`: OBS's last version, which points its users at the repository (see "openSUSE").
5. After the first release that publishes to pkgs.plenty.is, check that `flatpak remote-ls plenty` (after `flatpak remote-add --user --if-not-exists plenty https://pkgs.plenty.is/flatpak/plenty.flatpakrepo`) lists `com.chatwithwork.desktop`, that `packaging.yml`'s repository job passed, and, on an openSUSE machine with the Build Service's copy, that the one-line installer leaves `rpm -q --qf '%{VENDOR}\n' chatwithwork-desktop` saying `Plenty` before you remove `home_plenty`.

`release.yml` checks the tag matches `Cargo.toml` and is on `main`, builds every target and the desktop app, signs what it has credentials for (the app bundle and its disk image are notarized and stapled too), attests the archives (`gh attestation verify <file> --repo crmne/chatwithwork-desktop`), and publishes the release with `checksums.txt` and the installers (see [Release assets](#release-assets)). Tags with a `-` (`v1.2.0-beta.1`) become prereleases, never latest; see [Prereleases](#prereleases).

`packaging.yml` then runs the shared [native-packages](https://github.com/crmne/native-packages/tree/v0.17.0) workflow: it downloads the Linux archives, verifies them against `checksums.txt`, builds and attaches the `.deb`, `.rpm`, Arch package, Flatpak and AppImage, renders every recipe with the published checksums, pushes the AUR and Homebrew ones when enabled, and publishes the packages to Plenty's repositories (below) when `PUBLISH_HOSTED` is true. Its `repository` job then installs the release from pkgs.plenty.is with `packaging/install.sh` in clean Debian, Ubuntu, Fedora, openSUSE and Arch containers (`packaging/test-install-repository.sh`). It attaches the rendered recipes too, as `chatwithwork-desktop-X.Y.Z-packaging.tar.xz`; `tidy-release` takes them off the release again, and they stay in the run's `native-packages` artifact.

### Prereleases

A tag with a `-` (`v1.2.0-alpha.N`, `-beta.N`, `-rc.N`) runs the same workflows as a prerelease: everything is built, signed and notarized, and the GitHub release is published marked a prerelease, never latest, so the updater and `releases/latest/download/...` keep giving the stable release. Its notes are `packaging/release-notes/v1.2.0-beta.1.md` if committed, else one placeholder line.

Its Linux packages are the `.deb`, `.rpm`, Arch package and AppImage, built from the same [`native-packages.yaml`](native-packages.yaml), attached to the prerelease under native-packages' names (`sign-appimages` runs for stable releases only, so they aren't renamed or added to `checksums.txt`), and, when `PUBLISH_HOSTED` is true, the first three are published to the **beta channel** of the repositories at pkgs.plenty.is. The beta channel is a repository of its own in each stable one's `beta/` folder (`apt/beta`, `rpm/beta`, `arch/beta`), named `plenty-beta` and signed with the same key (`beta: true` on `apt`, `dnf` and `pacman`). A stable release goes to the stable channel and then to the beta one, so beta always offers the newest release of either kind.

Nobody gets a prerelease without asking: native-packages builds no Flatpak and renders no recipe for one, so the stable channel, the Flatpak repository, the AUR, the Homebrew tap, WinGet, the Nix flake and the stable download links never see it, and the `repository` job, which installs from the stable channel, is skipped. `packaging/install.sh` adds the stable repository only; a machine reads the beta one after adding it by hand:

```sh
# Debian, Ubuntu
sudo install -d -m 0755 /etc/apt/keyrings
sudo curl -fsSLo /etc/apt/keyrings/plenty-beta.gpg https://pkgs.plenty.is/apt/beta/plenty-beta.gpg
sudo curl -fsSLo /etc/apt/sources.list.d/plenty-beta.sources https://pkgs.plenty.is/apt/beta/plenty-beta.sources
sudo apt update && sudo apt install chatwithwork-desktop

# Fedora
sudo curl -fsSLo /etc/yum.repos.d/plenty-beta.repo https://pkgs.plenty.is/rpm/beta/plenty-beta.repo
sudo dnf install chatwithwork-desktop

# Arch: [plenty-beta] goes above [plenty] in /etc/pacman.conf
curl -fsSL https://pkgs.plenty.is/arch/beta/plenty-beta.asc | sudo pacman-key --add -
sudo pacman-key --lsign-key B0B95BF2B3E883399AD408210F7B5D50F63E25E8
printf '\n[plenty-beta]\nSigLevel = Required\nServer = https://pkgs.plenty.is/arch/beta/$arch\n' | sudo tee -a /etc/pacman.conf
sudo pacman -Syu chatwithwork-desktop
```

The repositories are shared with Plenty's other apps. Every app that publishes there must use native-packages 0.16.1 or later, or its stable release indexes the beta RPMs into the stable repository.

Delete a test prerelease with `gh release delete v1.2.0-beta.1 --cleanup-tag`. That leaves its packages in the beta repositories.

### Trying changes before a tag

- `gh workflow run release.yml` builds and signs everything, uploading the files as workflow artifacts without publishing.
- Any push or PR that touches packaging runs `packaging.yml` against the commit: static daemon and glibc GUI builds, `.deb`/`.rpm`/Arch packages, all recipes (with stand-ins for the macOS and Windows assets), and install tests on Ubuntu 24.04, Debian 13, Fedora 41 and latest, openSUSE Tumbleweed and Leap 16.0 (the `.rpm`), on amd64 and arm64, and Arch on amd64.
- `CWW_PACKAGE=zapfast bash packaging/test-install-repository.sh debian:13-slim` runs the one-line installer against the live pkgs.plenty.is with another of its packages, before Chat with Work Desktop's is there.
- Locally, with `gem install native-packages --version 0.17.0`, nFPM 2.47.0 and `bsdtar`:

  ```sh
  python3 packaging/test-packaging.py
  native-packages validate
  # dist/ needs release-shaped inputs; see the "inputs" job in packaging.yml
  native-packages build --version 0.3.0 --target linux-amd64 --output dist/np
  bash packaging/test-install.sh ubuntu:24.04 dist/np
  packaging/arch/build-local.sh                 # makepkg from the working tree
  nix build .#default
  ```

## Signing

The MSI, WinGet manifests and Linux package metadata display **Plenty** as the
publisher or vendor. Signing identities retain the company's full name as
issued on the certificates.

A complete set of secrets turns each kind of signing on. With none, the release is built unsigned; an incomplete set fails the build.

### macOS

The same secrets as ZapFast and TonePush. `native-packages notarize-macos` signs the universal binary with the hardened runtime and a timestamp, and notarizes it; the Homebrew formula uses that archive. The same Developer ID Application identity signs the desktop app (`bundle.sh` signs the `cww` inside it first, then the bundle), and the app and its `.dmg` are each notarized and stapled, so both open offline without warnings. A bare binary can't carry a stapled ticket, so Gatekeeper checks it online the first time.

- `APPLE_CERTIFICATE_P12`: base64 PKCS#12 Developer ID **Application** certificate and private key.
- `APPLE_CERTIFICATE_PASSWORD`: its export password.
- `APPLE_SIGNING_IDENTITY`: `Developer ID Application: PlentyLabs UG (haftungsbeschrankt) & Co. KG (JPL7999US3)`.
- `APPLE_ID`, `APPLE_TEAM_ID`, `APPLE_APP_PASSWORD`: Apple ID email, Team ID and an app-specific password, for notarization.

The `.pkg` needs a Developer ID **Installer** certificate as well, which a Developer ID Application certificate doesn't cover. With it, `pkg.sh` signs the package, notarizes it and staples the ticket, so it installs offline too. Without it the `.pkg` is built unsigned, which Gatekeeper refuses to open with a double-click; the Homebrew formula and the one-line installer don't need it.

#### Getting the Developer ID Installer certificate

Only the Apple Developer account holder can create Developer ID certificates.

1. On a Mac, open Keychain Access → Certificate Assistant → *Request a Certificate From a Certificate Authority*. Enter the account holder's email, choose *Saved to disk*, and save the `.certSigningRequest`.
2. At [developer.apple.com/account/resources/certificates](https://developer.apple.com/account/resources/certificates/add), choose **Developer ID Installer**, keep the *G2 Sub-CA* profile, upload the request and download the `.cer`.
3. Double-click the `.cer` so Keychain Access pairs it with the private key from step 1. It appears under *My Certificates* as `Developer ID Installer: PlentyLabs UG (haftungsbeschrankt) & Co. KG (JPL7999US3)`.
4. Right-click that certificate → *Export*, save as `.p12` with a strong password. Keep the `.p12` and its password in the 1Password item "Apple Notarization", next to the Application certificate.
5. Set the secrets:

   ```sh
   base64 -i developer-id-installer.p12 | gh secret set APPLE_INSTALLER_CERTIFICATE_P12
   gh secret set APPLE_INSTALLER_CERTIFICATE_PASSWORD   # paste the export password
   gh secret set APPLE_INSTALLER_SIGNING_IDENTITY --body "Developer ID Installer: PlentyLabs UG (haftungsbeschrankt) & Co. KG (JPL7999US3)"
   ```

6. Run `gh workflow run release.yml` and check that the `macos` job signs, notarizes and staples the `.pkg`. `pkgutil --check-signature` and `spctl -a -vv -t install` on the downloaded artifact should both report the Developer ID Installer identity.

The notarization secrets (`APPLE_ID`, `APPLE_TEAM_ID`, `APPLE_APP_PASSWORD`) are shared with the binary and need no change.

### Windows

Unsigned Windows binaries that register a logon task are what Microsoft Defender's behaviour models look for, and SmartScreen warns about any unsigned MSI or program a browser downloaded. `cww.exe`, `cww-agent.exe`, `cww-app.exe` and the MSI are all signed with SHA-256 and an RFC 3161 timestamp once one of these is set up. Sign releases before publishing them to WinGet.

#### What SmartScreen needs

- **A signature.** Unsigned downloads always get the full-screen warning.
- **Reputation for the publisher.** A signature alone doesn't silence SmartScreen: since 2024 no certificate type, EV included, is trusted instantly. Reputation builds as people download and run releases signed by the same publisher identity, so keep signing every release with the same identity and don't rotate it needlessly.
- The warning only applies to files with the Mark of the Web, meaning downloaded by a browser. `winget install` doesn't trigger it; Defender still scans them.

#### Option A: Azure Artifact Signing (formerly Trusted Signing), set up

This is the one in use. The signatures name the publisher **PlentyLabs UG (haftungsbeschränkt) & Co. KG**. PlentyLabs' Basic account, `plentylabs` in West Europe (`https://weu.codesigning.azure.net/`), signs Carmine's other Windows apps too, and is managed in `crmne/terraform` (`azure/signing.tf`, its README's "Code signing"). There is no client secret anywhere:

- A tag's Windows build jobs run in this repository's `windows-signing` environment, which deploys only from `v*` tags. An Entra app registration, `GitHub chatwithwork-desktop Windows signing`, trusts GitHub's OIDC tokens for exactly `repo:crmne@106617/chatwithwork-desktop@1386440334:environment:windows-signing` (GitHub's immutable subject, with the owner's and repository's ids; the plain `repo:crmne/chatwithwork-desktop:...` form fails with `AADSTS700213`), and holds the **Artifact Signing Certificate Profile Signer** role on the account.
- The jobs sign in with `azure/login`, then native-packages signs (`windows.signing` in `native-packages.yaml`): `native-packages sign-windows` signs `cww.exe`, `cww-agent.exe`, `cww-app.exe` and `cww-scan-helper.exe` before the MSI is built, then the MSI, with SHA-256 and Microsoft's RFC 3161 timestamp, and checks that every signature is `Valid`, timestamped and PlentyLabs'. See native-packages' [Windows code signing](https://github.com/crmne/native-packages/blob/v0.12.0/docs/_guides/windows-signing.md).
- The environment's variables (none secret): `AZURE_CLIENT_ID`, `AZURE_TENANT_ID`, `AZURE_SUBSCRIPTION_ID`, `AZURE_SIGNING_ENDPOINT`, `AZURE_SIGNING_ACCOUNT` and `AZURE_SIGNING_PROFILE`. Signing turns on when `AZURE_SIGNING_PROFILE` is set; without it, releases stay unsigned (or use Option B's certificate).

`AZURE_SIGNING_PROFILE` names the Public Trust certificate profile `plentylabs`, created once PlentyLabs' identity validation completed (2026-10-26), so every tag release signs.

Running `release.yml` by hand never signs with Azure, even on a tag: only tag pushes enter the environment. After the first signed release, check a downloaded MSI on Windows: `Get-AuthenticodeSignature` reports `Valid` and the PlentyLabs subject.

#### Option B: a certificate from a CA with cloud signing

If Option A's validation fails, buy an **OV** code signing certificate for the organization (or for yourself as an individual) from a CA that offers cloud signing usable in CI, such as SSL.com (eSigner) or Certum (SimplySign). Since June 2023, publicly trusted code signing keys must live in a hardware or cloud HSM, so a new certificate can't be exported as a `.pfx`. The `WINDOWS_CERTIFICATE_PFX` path in `sign.ps1` only works for older exportable certificates. Using a cloud-signing CA needs a small change to `packaging/windows/sign.ps1` to call the CA's signing tool instead. EV costs more and no longer buys instant SmartScreen trust, so OV is enough.

#### Option C: the Microsoft Store

Individual developer accounts are free. Microsoft signs Store packages itself, so they never hit SmartScreen, and `winget install` can install from the Store. It needs an MSIX package with a full-trust startup task for the agent, which `cww.wxs` doesn't produce yet.

## Flatpak bundle and AppImage

native-packages builds both from the same Linux archive as the `.deb` and `.rpm` (`formats: [deb, rpm, flatpak, appimage]` in `native-packages.yaml`), and `packaging.yml` attaches them to the release. Neither is compiled again.

- **Flatpak** (`com.chatwithwork.desktop`, the Tauri identifier): the package's files under `/app`, on `org.gnome.Platform` 51, which carries WebKitGTK 4.1 and PipeWire, with the permissions in `flatpak.finish_args` (network, display, GPU, audio for dictation, the home folder for shared folders, notifications, the keyring and the tray). The runtime has no AppIndicator library, and the desktop app stops without it, so `packaging/flatpak/appindicator.sh` stages Ubuntu 24.04's builds of it and its four dependencies, pinned by the SHA-256 apt verified against Ubuntu's signed index, and `native-packages.yaml` adds them to the Flatpak only (`packager: flatpak`), with their copyright files. `flatpak build-finish` rejects a non-square icon, which is why `app/assets/mark.svg` has a square view box.
- **AppImage**: one file, using the system's libraries like the `.deb`, with update information for `*-ARCH.AppImage.zsync` on the latest release (the new name and native-packages' own).

Tested on 0.11.0 (x86_64, Arch Linux with Hyprland, 2026-11-04): the Flatpak installs, `cww --version` and `cww status` work, `cww daemon run` starts with Landlock enforced, and the desktop app opens its window with the bundled tray libraries. `cww daemon install` fails (`running systemctl: No such file or directory`; its unit would also name `/app/bin/cww`), so **Start Background Agent** can't work, and nested `bwrap` is refused (`No permissions to create a new namespace`), so commands can't run. The AppImage opens on the system's WebKitGTK; its window class is the AppImage's file name rather than `cww-app`. Its **Start Background Agent** registers `cww` inside the AppImage's mount (`/tmp/.mount_*`), which the service's `PrivateTmp=yes` hides and which disappears when the AppImage exits, so the agent can't start from it. The app checks that an AppIndicator library loads before it creates the tray (`tray_library_loads` in `app/src/desktop.rs`), since `libappindicator-sys` panics without one and an AppImage can't depend on it. Not yet tested: either on aarch64, or pairing and sharing a folder from the Flatpak. Making the agent start at login in a sandbox is [#138](https://github.com/crmne/chatwithwork-desktop/issues/138).

FlatPark, the community Flatpak remote, packages releases from their download (extra-data); its packaging is prepared from this bundle's description, and its pull request needs Carmine's OK under FlatPark's own rules.

## Package managers

| Destination | How it's published | Needs |
|---|---|---|
| GitHub release (`.deb`, `.rpm`, Arch package, Flatpak, AppImage) | Automatic | Nothing |
| Plenty's package repository, https://pkgs.plenty.is: apt, dnf (zypper reads it too), pacman and Flatpak, shared with ZapFast, Takt and Plenty's other apps under the name `plenty` | Automatic when `PUBLISH_HOSTED=true`: stable releases to every repository, and to the beta channel of apt, dnf and pacman, which is all a prerelease reaches (`apt`, `dnf`, `pacman` and `flatpak.repository` in `native-packages.yaml`, each an R2 bucket prefix; apt, dnf and pacman keep the last five versions, the Flatpak repository only the newest) | `NATIVE_PACKAGES_GPG_KEY` (the repositories' OpenPGP key, fingerprint `B0B95BF2B3E883399AD408210F7B5D50F63E25E8`, armored secret key), `NATIVE_PACKAGES_GPG_PASSPHRASE` if it has one, and `AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY` (an R2 token with Object Read & Write on the `pkgs` bucket alone) |
| Homebrew, `crmne/homebrew-tap` `Formula/cww.rb` and `Casks/chat-with-work.rb` | Automatic when `PUBLISH_HOMEBREW=true` | `HOMEBREW_TAP_SSH_KEY` (a deploy key with write access to the tap only) or `HOMEBREW_TAP_GITHUB_TOKEN` |
| AUR `chatwithwork-desktop`, `-bin`, `-git` | Automatic when `PUBLISH_AUR=true` | `AUR_SSH_KEY`, `AUR_KNOWN_HOSTS`, and the three AUR packages registered to that key (the publish step clones them, so a new package needs a first push by hand) |
| WinGet, `ChatWithWork.Desktop` | By hand, below | A fork of `microsoft/winget-pkgs` |
| openSUSE, [`home:plenty/chatwithwork-desktop`](https://build.opensuse.org/package/show/home:plenty/chatwithwork-desktop) on the Open Build Service, one more release | `packaging/obs/submit.sh`, below | The OBS account `plenty` (1Password vault "Plenty", item "openSUSE"; the script reads it through `op-cache`, or from `OBS_USERNAME` and `OBS_PASSWORD`), `osc`, and Docker or Podman |
| Chocolatey, [`chatwithwork-desktop`](https://community.chocolatey.org/packages/chatwithwork-desktop) | By hand, below; 0.11.0 is waiting for moderation | The community account `plenty` and its API key (1Password, "community.chocolatey.org") |
| Nix | `nix profile install github:crmne/chatwithwork-desktop` works from the repository; nixpkgs is a separate submission | - |
| Flathub, Snap | Not yet: the background agent registers a systemd user service and runs commands in its own bubblewrap sandbox, neither of which works inside their sandboxes. The plan is in [#138](https://github.com/crmne/chatwithwork-desktop/issues/138). Plenty's own Flatpak repository has the same limits, so the one-line installer never picks it. | - |

`PUBLISH_AUR`, `PUBLISH_HOMEBREW` and `PUBLISH_HOSTED` are repository **variables**; the rest are secrets. The repositories' signing key and bucket token can publish any of Plenty's apps, and repository secrets reach every workflow a push to this repository runs, so a change to `.github/workflows/` must not reach `main` unreviewed.

**The desktop app** is included in every package recipe alongside the terminal agent. Updating the existing package upgrades users to the complete installation; there is no separate Linux GUI package to discover.

**openSUSE.** Plenty's repository serves openSUSE with the same `.rpm` as Fedora (the one-line installer adds it with zypper), so the Build Service is being retired: the first release with the repository is submitted there one last time, and its spec's description and `%post` tell OBS's users that it's the last version there and how to switch (the one-line installer, then `zypper removerepo`). After that release, delete `packaging/obs/`, `packaging/rpm/`, the OBS tests in `test-packaging.py`, the `obs` demo notice, and this paragraph; keep the `zypper` wording in `app/src/update_notice.rs` for copies still installed from OBS. `packaging/obs/submit.sh X.Y.Z --submit` runs `packaging/rpm/srpm.sh`, which downloads the release's complete Linux archives, checks `checksums.txt` against its signature and the release key (`packaging/verify-checksums.sh`) and the archives against it, renders `packaging/rpm/chatwithwork-desktop.spec.in` from the tag with their SHA-256s (`%prep` checks them again), and builds the source RPM in a Fedora container (`dist/srpm`). The spec repackages the archive rather than building from source, like AUR `-bin`, so the packages carry the release's own binaries; it turns off RPM's post-install scripts, which would strip and rewrite the sealed browser engine, and lets RPM require the linked libraries by soname. OBS builds it in `home:plenty` for Tumbleweed (x86_64, aarch64), Slowroll and Leap 16.0 (x86_64, aarch64): the script checks out the OBS package into `dist/obs`, replaces the spec and the previous version's archives with the new ones, and commits them; OBS rebuilds and publishes them (`osc results home:plenty chatwithwork-desktop` shows the builds). Without `--submit` it stops at the staged checkout and shows the change. The login goes into a temporary osc config only you can read, removed when the script ends. Leap 15 is too old (glibc 2.38). Fedora gets the release's `.rpm`; the Fedora COPR `paolino/chatwithwork-desktop` stopped at 0.19.0 and isn't updated any more.

**Chocolatey.** `packaging/chocolatey/render.sh X.Y.Z` renders `chatwithwork-desktop.nuspec` and its install script into `dist/chocolatey` with the MSIs' SHA-256s from `checksums.txt`, once its signature checks out. The package runs the release's signed per-user MSI (x64, or Arm64 on Windows on Arm), so it installs for the account that runs Chocolatey, and depends on `webview2-runtime`; uninstalling removes the MSI by its product code. Copy `dist/chocolatey` to Windows and, inside it: `choco pack`, `choco install chatwithwork-desktop --source "'.;https://community.chocolatey.org/api/v2/'"` to test (the community feed resolves its `webview2-runtime` dependency), then `choco push`. 0.11.0 installed and uninstalled cleanly through Chocolatey 2.7.5 on Windows 11. 0.11.0 was pushed to the community repository on 2026-11-03 and waits for Chocolatey's human moderation; until it's approved, the README doesn't offer `choco install`. Moderators write to hello@plenty.is.

**WinGet.** The first submission is [waiting for review](https://github.com/microsoft/winget-pkgs/pull/460095), so [docs/install.md](docs/install.md) and the release notes' template don't offer `winget install` yet. Once it's merged, add `packaging/winget/PUBLISHED` (`test-packaging.py` then lets them) and put the command back. `packaging/windows/winget-submit.sh X.Y.Z` renders the manifests from the tag's `packaging/winget/*.yaml.in` with the MSIs' SHA-256s from the release's `checksums.txt`, checks that every manifest names `ChatWithWork.Desktop` and the version and that each installer URL matches its hash, and prepares a branch in `crmne/winget-pkgs` with `manifests/c/ChatWithWork/Desktop/X.Y.Z/`. Validate it on Windows (`winget validate --manifest <dir>` and `winget install --manifest <dir>`), then run it again with `--open` to push and open the pull request. The manifests use the MSI's fixed UpgradeCode, so upgrades replace the previous version, 0.3 installs included. While the first submission is still open, replace its version directory on that pull request's existing branch and update its title and description instead of opening a duplicate. Verify the new release's installer hashes and run the same Windows validation before pushing. A fresh push starts Microsoft's validation again; a generic Defender failure label alone does not identify a threat, so inspect the linked validation artifacts for the actual failure.

## Existing releases

Starting with v0.3.0, packages include the desktop app. The published v0.2.0 Linux packages and MSI still contain only the terminal agent; its desktop archives are separate downloads. Do not republish old desktop archives in place: the new Linux package recipes need the service and documentation included by `packaging/linux/archive.sh`.

## Startup and removal

- **Windows MSI:** per-user install to `%LOCALAPPDATA%\Programs\Chat with Work Desktop`, on PATH, with separate **Chat with Work** and **Chat with Work (Terminal)** Start menu entries. It runs `cww daemon install`, registering and starting the logon task with `cww-agent.exe`, or a per-user Startup shortcut if Task Scheduler is unavailable. Neither path requires elevation. CI exercises installation, immediate startup, the fallback login shortcut, repeated startup and removal under a fresh standard account while a protected task with the same name exists. Uninstalling closes the desktop app and runs `cww daemon uninstall --purge`, which removes the task and everything kept for that user: shared folders and settings, the index, the activity log, keys, and the app's web view data (`%LOCALAPPDATA%\cww`, `%LOCALAPPDATA%\com.chatwithwork.desktop`), so a later install starts fresh. An upgrade only stops the agent and keeps all of it. `test-install.ps1` checks both. Preserve the UpgradeCode `{FBC69B33-161E-40DC-9D83-5B54DB1A9821}` so upgrades replace earlier versions. WinGet and PowerShell use this MSI.
- **Windows runtime:** the Windows binaries link the C runtime statically (`.cargo/config.toml`), since a fresh Windows install has no Visual C++ Redistributable. CI and the release check every Windows executable with `packaging/windows/check-runtime.ps1`, because GitHub's runners have the Redistributable installed and the installer tests there wouldn't notice.
- **macOS `.pkg`:** installs `/Applications/Chat with Work.app`, `/usr/local/bin/cww` and the `cww-app` command. It tries to register and start the LaunchAgent for the console user. The completion page explains `cww daemon install` when no user session is available or startup fails. To remove it, run `cww daemon uninstall` before deleting the app and commands.
- **Linux distro packages:** install both commands, the launcher and icon, and `/usr/lib/systemd/user/cww.service`. The root package transaction does not select a user account or start an agent as root. The install and upgrade messages tell each user to choose **Start Background Agent** in the app, or run `cww daemon install` without sudo. This enables and starts the packaged service. Check with `systemctl --user status cww.service`; restart after upgrading with `systemctl --user restart cww.service`. Before removing the package, run `cww daemon uninstall` as each user who enabled it.
- **Homebrew:** both the formula and cask carry the GUI and terminal tools. The cask registers the app in Applications; the formula keeps its macOS bundle under the formula prefix. Run `cww daemon install`, or choose **Start Background Agent** in the app. If using `brew services start cww` instead, stop that service before switching to the app-managed service to avoid running two daemons.
- **Nix:** builds the whole workspace, includes Linux desktop integration and the service, and wraps the GUI with its runtime graphics libraries. On Apple silicon macOS it carries an app bundle under `$out/Applications`. The pinned Nixpkgs no longer supports Intel macOS; use the universal native installer or Homebrew there. `nix profile install` does not enable services or register macOS Applications aliases; run `cww daemon install` and use your NixOS/Home Manager or nix-darwin configuration for declarative desktop integration.
- **One-line Linux installer** (`packaging/install.sh`, served as `https://chatwithwork.com/install`): on Debian, Ubuntu, Fedora, openSUSE and Arch it adds Plenty's repository, with the key's fingerprint pinned in the script and checked before anything trusts the key, and installs the package (then removes a copy an earlier run left in `~/.local/bin`); elsewhere it installs the portable archive, or the terminal-only one where the GUI can't run, and says it won't update through the package manager. On a Mac, Windows or any other system it changes nothing, says the app is a download there, prints https://chatwithwork.com/desktop-app and exits with an error. Everything is in functions called on the last line, so a download cut short runs nothing; `--dry-run` prints every command. It attempts `cww daemon install` for the invoking user. If startup is unavailable it leaves the installation usable and prints the recovery command. It never registers a daemon for root. Uninstall a portable copy with `cww daemon uninstall`, then remove the installed commands and the launcher and icon.

The daemon stays idle until pairing, and nothing is shared until the user chooses a folder. `cww status` checks it on every platform. Without a supported user service manager, `cww daemon run` runs in the foreground. Starting the app and enabling its tray icon at login are separate from enabling the background daemon.

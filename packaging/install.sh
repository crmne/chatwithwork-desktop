#!/bin/sh
# Install Chat with Work Desktop on Linux: the desktop app, the cww
# terminal interface and the background agent.
#
#   curl -fsSL https://chatwithwork.com/install | sh
#   curl -fsSL https://chatwithwork.com/install | sh -s -- --dry-run   # print the commands, run none
#
# Linux: on Debian 13+, Ubuntu 24.04+ and their derivatives (apt), Fedora
# (dnf), openSUSE Tumbleweed, Slowroll and Leap 16 (zypper) and Arch and its
# derivatives (pacman), adds Plenty's signed package repository at
# https://pkgs.plenty.is, with its signing key's fingerprint checked before
# anything trusts it, and installs the chatwithwork-desktop package, which
# then updates with the rest of the system. A copy the AUR installed stays
# with the AUR. A copy an earlier run of this installer put in ~/.local/bin
# is replaced by the package. Anything else (older releases, Red Hat
# Enterprise Linux and its rebuilds, image-based systems, no sudo) gets the
# portable app archive in ~/.local/bin, and where the desktop app can't run
# (glibc older than 2.39, no WebKitGTK 4.1) the terminal-only archive. Those
# don't update through the package manager; the installer says so.
#
# Linux only: on a Mac or Windows it changes nothing and points at the
# download, https://chatwithwork.com/desktop-app.
#
# Downloads are checked against the release's checksums.txt before anything
# is installed. sudo is used only to add the repository and install the
# package, and the installer says so first. Then it starts the background agent for you
# (cww daemon install). Nothing is shared until you pair and choose a folder.
#
# Options, passed after sh -s --:
#   --portable   install the portable archive in ~/.local/bin, without
#                root and without updates from a package manager
#   --dry-run    print the commands it would run, and run none
#
# Environment: CWW_VERSION=1.2.3 installs that release's archive,
# CWW_INSTALL_DIR puts the commands in another folder, and CWW_DOWNLOAD_BASE
# points at a mirror holding a release's files; each implies --portable.
# XDG_DATA_HOME and XDG_CACHE_HOME place the launcher and the downloads.
# For the lab and tests: CWW_PKGS_URL is another package repository signed
# by the same key, CWW_PACKAGE installs another of its packages,
# CWW_OS_RELEASE reads another os-release file, CWW_GLIBC stands in for
# the C library's version, and CWW_ROOT for /, where it looks for an
# image-based system's marker, Omarchy's, pacman.conf and the package's
# cww.
#
# Everything runs from main, called on the last line: a download cut short
# defines nothing it runs, and any step that fails stops the installer with
# a non-zero exit.
set -eu

REPO=crmne/chatwithwork-desktop
RELEASES="https://github.com/$REPO/releases"
DOCS="https://github.com/$REPO/blob/main/docs/install.md"
# Plenty's package repository, shared by its apps: one prefix for each
# package manager, and the fingerprint of the key that signs them all.
PKGS_URL="${CWW_PKGS_URL:-https://pkgs.plenty.is}"
REPO_NAME=plenty
KEY_FINGERPRINT=B0B95BF2B3E883399AD408210F7B5D50F63E25E8
PACKAGE="${CWW_PACKAGE:-chatwithwork-desktop}"
ROOT="${CWW_ROOT:-}"
PACMAN_CONF="$ROOT/etc/pacman.conf"
# Where Mac and Windows download the app.
DOWNLOAD_PAGE=https://chatwithwork.com/desktop-app
# The desktop app is built against Ubuntu 24.04's C library.
GLIBC_MAJOR=2
GLIBC_MINOR=39

say() { printf '%s\n' "$*"; }
paint() {
  if [ -n "$COLOR" ]; then printf '\033[%sm%s\033[0m' "$1" "$2"; else printf %s "$2"; fi
}
ok() { say "$(paint 32 '✓') $*"; }
note() { say "$(paint 33 '!') $*"; }
die() {
  printf '%s\n' "$(paint 31 "cww-installer: $1")" >&2
  shift
  for line in "$@"; do printf '%s\n' "$line" >&2; done
  exit 1
}
# show prints a command it runs, dim, as + command.
show() { say "$(paint 2 "+ $*")"; }
# run prints a command, then runs it unless this is a dry run.
run() {
  show "$*"
  [ -n "$DRY_RUN" ] || "$@"
}
# quiet runs a chatty command (a package manager): its output shows only
# when it fails. sudo still asks for a password on the terminal.
quiet() {
  show "$*"
  [ -z "$DRY_RUN" ] || return 0
  if ! "$@" >"$WORK/log" 2>&1; then
    cat "$WORK/log" >&2
    die "this step failed: $*" "Its output is above. Nothing after it ran; run the installer again once it's fixed."
  fi
}
# put_file writes standard input to a root-owned file; a dry run prints it.
put_file() {
  if [ -n "$DRY_RUN" ]; then
    show "write $1:"
    sed 's/^/    /'
    return 0
  fi
  cat >"$WORK/file"
  run $SUDO install -m 0644 "$WORK/file" "$1"
}

fetch() {
  if command -v curl >/dev/null 2>&1; then
    curl --proto '=https' --tlsv1.2 -fsSL "$1" -o "$2"
  else
    wget --https-only -q "$1" -O "$2"
  fi
}

sha256() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | cut -d' ' -f1
  else
    shasum -a 256 "$1" | cut -d' ' -f1
  fi
}

need() { command -v "$1" >/dev/null 2>&1 || die "needs $1"; }

# --- Linux: which way in ----------------------------------------------------

# os_release reads /etc/os-release (or CWW_OS_RELEASE) into ID, ID_LIKE and
# PRETTY_NAME, without running it.
os_release() {
  file="${CWW_OS_RELEASE:-/etc/os-release}"
  [ -f "$file" ] || file=/usr/lib/os-release
  ID="" ID_LIKE="" PRETTY_NAME=""
  [ -f "$file" ] || return 0
  ID=$(sed -n 's/^ID=//p' "$file" | tr -d '"' | head -n 1)
  ID_LIKE=$(sed -n 's/^ID_LIKE=//p' "$file" | tr -d '"' | head -n 1)
  PRETTY_NAME=$(sed -n 's/^PRETTY_NAME=//p' "$file" | tr -d '"' | head -n 1)
}

# glibc_version prints the C library's version, such as 2.41; nothing on a
# system without glibc (musl).
glibc_version() {
  # Set and empty stands in for a system without glibc.
  if [ -n "${CWW_GLIBC+set}" ]; then
    printf '%s\n' "$CWW_GLIBC"
    return 0
  fi
  getconf GNU_LIBC_VERSION 2>/dev/null | sed -n 's/^glibc \([0-9][0-9.]*\)$/\1/p'
}

glibc_new_enough() {
  major=${1%%.*}
  minor=${1#*.}
  minor=${minor%%.*}
  case "$major$minor" in '' | *[!0-9]*) return 1 ;; esac
  [ "$major" -gt "$GLIBC_MAJOR" ] || { [ "$major" -eq "$GLIBC_MAJOR" ] && [ "$minor" -ge "$GLIBC_MINOR" ]; }
}

# linux_route picks how to install: ROUTE is repository (with PM), app (the
# portable app archive) or terminal (the terminal-only archive), and WHY
# says why a fallback was taken.
linux_route() {
  os_release
  NAME="${PRETTY_NAME:-${ID:-this Linux}}"
  ROUTE=app PM="" WHY=""
  glibc=$(glibc_version)
  if [ -z "$glibc" ] || ! glibc_new_enough "$glibc"; then
    ROUTE=terminal
    WHY="The desktop app needs glibc $GLIBC_MAJOR.$GLIBC_MINOR or newer, and $NAME has ${glibc:+glibc }${glibc:-another C library}."
    return 0
  fi
  if [ -e "$ROOT/run/ostree-booted" ]; then
    WHY="$NAME is image-based: its /usr is read-only, so no package can be installed."
    return 0
  fi
  ids=" $ID $ID_LIKE "
  case "$ids" in
    *" steamos "*)
      WHY="SteamOS replaces its system files with each update, so a package wouldn't last."
      return 0 ;;
    *" rhel "* | *" centos "* | *" rocky "* | *" almalinux "* | *" ol "* | *" amzn "*)
      WHY="Red Hat Enterprise Linux and its rebuilds have no WebKitGTK 4.1, which the package needs."
      return 0 ;;
    *" debian "* | *" ubuntu "*) PM=apt ;;
    *" fedora "*) PM=dnf ;;
    *" suse "* | *" opensuse "* | *" opensuse-"*) PM=zypper ;;
    *" arch "*) PM=pacman ;;
  esac
  if [ -z "$PM" ]; then
    WHY="Plenty's package repository has packages for Debian, Ubuntu, Fedora, openSUSE and Arch Linux and the distributions built on them, not $NAME."
    return 0
  fi
  tool=$PM
  [ "$PM" = apt ] && tool=apt-get
  if ! command -v "$tool" >/dev/null 2>&1; then
    WHY="$NAME installs packages with $tool, which isn't here."
    PM=""
    return 0
  fi
  # Tested directly, so a dry run takes the route a real run would.
  if [ "$(id -u)" != 0 ] && ! command -v sudo >/dev/null 2>&1; then
    WHY="Adding the package repository needs root, and sudo isn't installed."
    PM=""
    return 0
  fi
  ROUTE=repository
}

# --- Linux: Plenty's package repository -------------------------------------

# check_key refuses a key whose primary key isn't the pinned one, or a file
# holding more than one key, before anything trusts it.
check_key() {
  if [ -n "$DRY_RUN" ]; then
    show "check that the key's fingerprint is $KEY_FINGERPRINT"
    return 0
  fi
  command -v gpg >/dev/null 2>&1 || die "gpg is needed to check the repository's signing key, and isn't installed."
  mkdir -m 700 "$WORK/gnupg"
  fprs=$(gpg --homedir "$WORK/gnupg" --batch --show-keys --with-colons "$1" 2>/dev/null |
    sed -n '/^pub:/{n;s/^fpr:\{9\}\([^:]*\):.*/\1/p;}')
  if [ "$fprs" != "$KEY_FINGERPRINT" ]; then
    die "the signing key at $2 isn't the one Chat with Work Desktop expects." \
      "Expected $KEY_FINGERPRINT, got ${fprs:-no key}. Nothing was trusted or installed." \
      "Report it at https://github.com/$REPO/issues."
  fi
}

# get_key downloads the repository's key, checks it, and leaves it at
# $WORK/key.
get_key() {
  show "curl -fsSL $1 -o $WORK/key"
  if [ -z "$DRY_RUN" ] && ! fetch "$1" "$WORK/key"; then
    die "couldn't download the signing key from $1." "Nothing was installed. Try again in a moment."
  fi
  check_key "$WORK/key" "$1"
}

added() {
  [ -n "$DRY_RUN" ] || ok "Added $PKGS_URL, its signing key checked ($(printf %s "$KEY_FINGERPRINT" | cut -c1-4)...$(printf %s "$KEY_FINGERPRINT" | cut -c37-40))"
}

install_apt() {
  if ! command -v gpg >/dev/null 2>&1; then
    quiet $SUDO apt-get update
    quiet $SUDO env DEBIAN_FRONTEND=noninteractive apt-get install -y gpg
  fi
  keyring=/etc/apt/keyrings/$REPO_NAME.gpg
  get_key "$PKGS_URL/apt/$REPO_NAME.gpg"
  run $SUDO install -d -m 0755 /etc/apt/keyrings
  run $SUDO install -m 0644 "$WORK/key" "$keyring"
  put_file "/etc/apt/sources.list.d/$REPO_NAME.sources" <<EOF
Types: deb
URIs: $PKGS_URL/apt
Suites: stable
Components: main
Signed-By: $keyring
EOF
  added
  quiet $SUDO apt-get update
  quiet $SUDO env DEBIAN_FRONTEND=noninteractive apt-get install -y "$PACKAGE"
  UPDATE="sudo apt update && sudo apt upgrade"
}

install_dnf() {
  if ! command -v gpg >/dev/null 2>&1; then
    quiet $SUDO dnf install -y gnupg2
  fi
  key_file=/etc/pki/rpm-gpg/RPM-GPG-KEY-$REPO_NAME
  # dnf trusts only the key checked here, from a local file, never one it
  # downloads itself, and the repository file is written here, so nothing
  # downloaded decides what dnf checks.
  get_key "$PKGS_URL/rpm/$REPO_NAME.asc"
  run $SUDO install -d -m 0755 /etc/pki/rpm-gpg
  run $SUDO install -m 0644 "$WORK/key" "$key_file"
  # repo_gpgcheck: the repository's metadata, which carries every
  # package's checksum, must carry the key's signature. The packages are
  # the release's own files, unsigned (gpgcheck=0).
  put_file "/etc/yum.repos.d/$REPO_NAME.repo" <<EOF
[$REPO_NAME]
name=Plenty
baseurl=$PKGS_URL/rpm
enabled=1
repo_gpgcheck=1
gpgcheck=0
gpgkey=file://$key_file
EOF
  added
  # dnf install leaves an installed package at its version, so running the
  # installer again to update it takes an upgrade too. The repositories'
  # lists are read again once, for both.
  quiet $SUDO dnf install -y --refresh "$PACKAGE"
  quiet $SUDO dnf upgrade -y "$PACKAGE"
  UPDATE="sudo dnf upgrade --refresh"
}

# install_zypper reads the same repository as dnf. rpm trusts the key
# checked here, and zypper trusts no other: its refresh fails on metadata
# another key signed. The metadata carries every package's checksum.
install_zypper() {
  get_key "$PKGS_URL/rpm/$REPO_NAME.asc"
  run $SUDO rpm --import "$WORK/key"
  # Written whole, like dnf's, so a plenty alias set up earlier can't keep
  # its signature checks off: the metadata must be signed, the packages
  # (the release's own files) needn't be.
  put_file "/etc/zypp/repos.d/$REPO_NAME.repo" <<EOF
[$REPO_NAME]
name=Plenty
enabled=1
autorefresh=1
baseurl=$PKGS_URL/rpm
type=rpm-md
gpgcheck=1
repo_gpgcheck=1
pkg_gpgcheck=0
EOF
  added
  quiet $SUDO zypper --non-interactive refresh "$REPO_NAME"
  # From this repository even where openSUSE's Build Service installed it:
  # zypper otherwise keeps a package with its vendor, and that copy would
  # stop updating once its repository is removed. The same version is
  # installed again only with --force.
  force=""
  if [ -z "$DRY_RUN" ] && vendor=$(rpm -q --qf '%{VENDOR}' "$PACKAGE" 2>/dev/null) && [ "$vendor" != Plenty ]; then
    force=--force
  fi
  quiet $SUDO zypper --non-interactive install --allow-vendor-change $force --from "$REPO_NAME" "$PACKAGE"
  UPDATE="sudo zypper refresh && sudo zypper update"
  if [ -z "$DRY_RUN" ]; then
    obs=$(zypper --non-interactive repos --uri 2>/dev/null | grep 'home:/plenty' | head -n 1 | cut -d'|' -f2 | tr -d ' ')
    if [ -n "$obs" ]; then
      note "openSUSE's Build Service repository ($obs) isn't updated any more. Remove it with:"
      say "    sudo zypper removerepo $obs"
    fi
  fi
}

# on_omarchy says whether this Arch is Omarchy, which wants every system
# upgrade to go through omarchy update and refuses pacman -Syu.
on_omarchy() {
  [ -e "$ROOT/usr/bin/omarchy-update-pacman-guard" ] && return 0
  pacman -Qq omarchy omarchy-dev 2>/dev/null | grep -q .
}

install_pacman() {
  get_key "$PKGS_URL/arch/$REPO_NAME.asc"
  quiet $SUDO pacman-key --init
  quiet $SUDO pacman-key --add "$WORK/key"
  quiet $SUDO pacman-key --lsign-key "$KEY_FINGERPRINT"
  if grep -qxF "[$REPO_NAME]" "$PACMAN_CONF" 2>/dev/null; then
    # A section from an earlier run, or from another of Plenty's apps: it
    # must require the key's signatures and point at the repository.
    awk -v section="[$REPO_NAME]" -v server="$PKGS_URL/arch/" '
      /^[ \t]*#/ { next }
      /^\[/ { inside = ($0 == section); next }
      inside && /^[ \t]*SigLevel[ \t]*=/ { level = $0 }
      inside && /^[ \t]*Server[ \t]*=/ && index($0, server) { found = 1 }
      END { exit !(found && level ~ /=[ \t]*Required([ \t]|$)/ && level !~ /Never|Optional|TrustAll/) }
    ' "$PACMAN_CONF" ||
      die "$PACMAN_CONF already has a [$REPO_NAME] section, but it doesn't require signatures (SigLevel = Required) or doesn't point at $PKGS_URL/arch." \
        "Nothing was installed. Fix or remove that section, then run the installer again."
  else
    show "append to $PACMAN_CONF:"
    # pacman expands $arch itself.
    # shellcheck disable=SC2016
    section=$(printf '\n[%s]\nSigLevel = Required\nServer = %s/arch/$arch\n' "$REPO_NAME" "$PKGS_URL")
    printf '%s\n' "$section" | sed '1d; s/^/    /'
    [ -n "$DRY_RUN" ] || printf '%s\n' "$section" | $SUDO tee -a "$PACMAN_CONF" >/dev/null
  fi
  added
  if on_omarchy; then
    # Only the repository's own list is refreshed: omarchy update upgrades
    # the rest, and Chat with Work Desktop with it from now on.
    only="$WORK/pacman-$REPO_NAME.conf"
    [ -n "$DRY_RUN" ] || {
      pacman-conf | awk '/^\[/ { keep = ($0 == "[options]") } keep' >"$only"
      # shellcheck disable=SC2016
      printf '[%s]\nSigLevel = Required\nServer = %s/arch/$arch\n' "$REPO_NAME" "$PKGS_URL" >>"$only"
    }
    quiet $SUDO pacman -Sy --config "$only"
    quiet $SUDO pacman -S --needed --noconfirm "$PACKAGE"
    UPDATE="omarchy update"
  else
    # Arch installs a package with the rest of the system up to date.
    quiet $SUDO pacman -Syu --needed --noconfirm "$PACKAGE"
    UPDATE="sudo pacman -Syu"
  fi
}

# from_the_aur says which AUR package holds Chat with Work Desktop, if one
# does: those copies keep updating from the AUR.
from_the_aur() {
  [ "$PM" = pacman ] || return 1
  for aur in chatwithwork-desktop-bin chatwithwork-desktop-git; do
    pacman -Qq "$aur" >/dev/null 2>&1 && { printf '%s\n' "$aur"; return 0; }
  done
  # The AUR's source package has the repository package's name. Its URL
  # tells them apart: the AUR recipe's is the GitHub repository, the
  # package Plenty builds (in the repository, or the release's file) says
  # https://chatwithwork.com.
  [ "$PACKAGE" = chatwithwork-desktop ] || return 1
  url=$(LC_ALL=C pacman -Qi "$PACKAGE" 2>/dev/null | sed -n 's/^URL *: *//p' | head -n 1)
  [ -n "$url" ] || return 1
  [ "$url" = https://chatwithwork.com ] && return 1
  printf '%s\n' "$PACKAGE"
}

# replace_file_install removes what an earlier run of this installer (or
# the app archive, set up by hand) put in the home folder, once the package
# is in and its agent runs: its commands and browser engine would come
# first on PATH and its launcher would open the old app. Only a folder the
# launcher it wrote names is touched, and only Chat with Work Desktop's
# files in it; a cww anywhere else is left alone, with a word.
replace_file_install() {
  data="${XDG_DATA_HOME:-$HOME/.local/share}"
  entry="$data/applications/cww-app.desktop"
  old=""
  if [ -f "$entry" ]; then
    old=$(sed -n -e 's/^Exec="\(.*\)\/cww-app" %u$/\1/p' -e 's/^Exec="\(.*\)\/cww"$/\1/p' "$entry" | head -n 1 | exec_path)
  fi
  case "$old" in /usr/* | /opt/*) old="" ;; esac
  if [ -z "$old" ]; then
    if [ -f "$HOME/.local/bin/cww" ] && [ ! -L "$HOME/.local/bin/cww" ]; then
      note "$HOME/.local/bin/cww isn't the package's, and may come before it on your PATH. If it's an older copy of Chat with Work Desktop, remove it:"
      say "    rm \"$HOME/.local/bin/cww\""
    fi
    return 0
  fi
  found=""
  for name in cww cww-app cww-notify; do
    [ -f "$old/$name" ] && [ ! -L "$old/$name" ] && found=1
  done
  [ -n "$found" ] || return 0
  say "Removing the copy the installer put in $old earlier; the package replaces it"
  for name in cww cww-app cww-notify; do
    if [ -f "$old/$name" ] && [ ! -L "$old/$name" ]; then run rm -f "$old/$name"; fi
  done
  if [ -f "$old/browser-engine/current.json" ]; then run rm -rf "$old/browser-engine"; fi
  run rm -f "$entry" "$data/icons/hicolor/scalable/apps/cww-app.svg"
  if [ -z "$DRY_RUN" ] && command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "$data/applications" 2>/dev/null || true
  fi
}

install_repository() {
  if aur=$(from_the_aur); then
    ok "Chat with Work Desktop is installed from the AUR ($aur), and keeps updating there with your AUR helper. Nothing changed."
    say "To switch to Plenty's repository, remove $aur first, then run this installer again."
    exit 0
  fi
  [ "$(id -u)" = 0 ] || note "Adding Plenty's package repository and installing $PACKAGE needs administrator rights: sudo may ask for your password."
  say "Installing Chat with Work Desktop on $NAME, with $PM"
  case "$PM" in
    apt) install_apt ;;
    dnf) install_dnf ;;
    zypper) install_zypper ;;
    pacman) install_pacman ;;
  esac
  CWW="$ROOT/usr/bin/cww"
  if [ -z "$DRY_RUN" ]; then
    ok "$("$CWW" --version 2>/dev/null || echo "$PACKAGE") installed from Plenty's package repository; it updates with the rest of the system ($UPDATE)"
  fi
  # Another of the repository's apps (CWW_PACKAGE) leaves this one's
  # copies alone, and a copy in the home folder stays until the agent runs
  # from the package: its service may still start the old cww.
  if start_agent; then
    [ "$(id -u)" = 0 ] || [ "$PACKAGE" != chatwithwork-desktop ] || replace_file_install
  elif [ "$(id -u)" != 0 ]; then
    say "Any copy an earlier run put in your home folder stays until then: run this installer again once the agent starts."
  fi
}

# --- Portable archives --------------------------------------------------------

# release_base says where the release's files are.
release_base() {
  if [ -n "${CWW_DOWNLOAD_BASE:-}" ]; then
    # A mirror, or a local copy of a release for testing.
    printf '%s\n' "${CWW_DOWNLOAD_BASE%/}"
  elif [ -n "${CWW_VERSION:-}" ]; then
    printf '%s\n' "$RELEASES/download/v${CWW_VERSION#v}"
  else
    printf '%s\n' "$RELEASES/latest/download"
  fi
}

# download_checked fetches the release asset matching an awk pattern (a
# legacy one second) into $WORK, checked against checksums.txt, and sets
# ASSET.
download_checked() {
  base=$(release_base)
  [ -f "$WORK/checksums.txt" ] || fetch "$base/checksums.txt" "$WORK/checksums.txt" || die "can't download checksums.txt from $base"
  ASSET=$(awk -v pattern="$1" '$2 ~ pattern { print $2; exit }' "$WORK/checksums.txt")
  if [ -z "$ASSET" ] && [ -n "${2:-}" ]; then
    ASSET=$(awk -v pattern="$2" '$2 ~ pattern { print $2; exit }' "$WORK/checksums.txt")
  fi
  [ -n "$ASSET" ] || return 1
  say "Downloading $ASSET"
  fetch "$base/$ASSET" "$WORK/$ASSET" || die "can't download $ASSET"
  expected=$(grep " $ASSET\$" "$WORK/checksums.txt" | cut -d' ' -f1 | head -n 1)
  actual=$(sha256 "$WORK/$ASSET")
  [ -n "$expected" ] && [ "$expected" = "$actual" ] || die "checksum mismatch for $ASSET"
}

# desktop_entry writes the launcher with an absolute Exec. Desktop Exec has
# its own quoting rules, including percent field codes.
desktop_entry() {
  CWW_DESKTOP_EXEC="$2" CWW_DESKTOP_ARGS="$3" awk '
    /^Exec=/ {
      path = ENVIRON["CWW_DESKTOP_EXEC"]
      quoted = ""
      for (i = 1; i <= length(path); i++) {
        c = substr(path, i, 1)
        if (c == "%") quoted = quoted "%%"
        else if (c == "\\") quoted = quoted "\\\\\\\\"
        else if (c == "\"" || c == "`" || c == "$") quoted = quoted "\\\\" c
        else quoted = quoted c
      }
      print "Exec=\"" quoted "\"" ENVIRON["CWW_DESKTOP_ARGS"]
      next
    }
    { print }
  ' "$1"
}

# exec_path undoes desktop_entry's quoting of a path, without evaluating it.
exec_path() {
  awk '{
    out = ""
    i = 1
    while (i <= length($0)) {
      c = substr($0, i, 1)
      if (substr($0, i, 2) == "%%") { out = out "%"; i += 2 }
      else if (substr($0, i, 4) == "\\\\\\\\") { out = out "\\"; i += 4 }
      else if (substr($0, i, 2) == "\\\\" && index("\"`$", substr($0, i + 2, 1)) > 0) { out = out substr($0, i + 2, 1); i += 3 }
      else { out = out c; i++ }
    }
    print out
  }'
}

# install_engine puts a release's browser engine beside the commands:
# immutable payloads first, then the tiny locator. A running daemon keeps
# its previous verified directory until daemon install restarts it.
install_engine() {
  engine_dir="$install_dir/browser-engine"
  mkdir -p "$engine_dir"
  engine_id=$(sed -n 's/.*"directory": "\([a-f0-9]\{64\}\)".*/\1/p' "$1/current.json")
  [ "${#engine_id}" -eq 64 ] || die "invalid browser engine locator"
  [ -f "$1/$engine_id/manifest.json" ] || die "missing browser engine payload"
  staged_engine=$(mktemp -d "$engine_dir/.install.XXXXXX")
  if [ ! -e "$engine_dir/$engine_id" ]; then
    cp -R "$1/$engine_id" "$staged_engine/$engine_id"
    mv "$staged_engine/$engine_id" "$engine_dir/$engine_id"
  fi
  cp "$1/current.json" "$staged_engine/current.json"
  mv -f "$staged_engine/current.json" "$engine_dir/current.json"
  rmdir "$staged_engine"
}

# put_command replaces a command in place; a running daemon keeps its old
# binary until the service restarts.
put_command() {
  cp "$1" "$install_dir/.$2.new"
  chmod 755 "$install_dir/.$2.new"
  mv -f "$install_dir/.$2.new" "$install_dir/$2"
}

# install_portable installs a release archive into the home folder: the
# desktop app (app) or, where it can't run, the terminal interface alone
# (terminal).
install_portable() {
  kind=$1
  install_dir="${CWW_INSTALL_DIR:-$HOME/.local/bin}"
  case "$(uname -m)" in
    x86_64 | amd64) target=x86_64-unknown-linux-gnu musl=x86_64-unknown-linux-musl system=Linux-x86_64 ;;
    aarch64 | arm64) target=aarch64-unknown-linux-gnu musl=aarch64-unknown-linux-musl system=Linux-aarch64 ;;
    *) die "no build for $(uname -m) Linux" ;;
  esac
  if [ -n "$DRY_RUN" ]; then
    if [ "$kind" = terminal ]; then
      show "download the release's Chat-with-Work-Desktop-X.Y.Z-$system-terminal-only.tar.gz, check it against checksums.txt, and put cww in $install_dir"
    else
      show "download the release's Chat-with-Work-Desktop-X.Y.Z-$system.tar.gz, check it against checksums.txt, and put cww and cww-app in $install_dir"
    fi
    show "cww daemon install"
    return 0
  fi
  # Chat-with-Work-Desktop-<version>-<system>.tar.gz from 0.20.0; earlier
  # releases (CWW_VERSION) named it <prefix>-v<version>-<target>.tar.gz.
  if [ "$kind" = terminal ]; then
    prefix=cww target=$musl
    download_checked "^Chat-with-Work-Desktop-[0-9][^ ]*-${system}-terminal-only\\.tar\\.gz$" "^cww-v[^ ]*-${target}\\.tar\\.gz$" ||
      die "the release has no terminal build for $target"
  else
    prefix=cww-app
    download_checked "^Chat-with-Work-Desktop-[0-9][^ ]*-${system}\\.tar\\.gz$" "^${prefix}-v[^ ]*-${target}\\.tar\\.gz$" ||
      die "the release has no build for $target"
  fi

  # The folder inside keeps the build's name (<prefix>-v<version>-<target>).
  folder=$(tar -tzf "$WORK/$ASSET" | head -n 1 | cut -d/ -f1)
  case "$folder" in
    "$prefix"-v*-"$target") ;;
    *) die "$ASSET has an unexpected layout" ;;
  esac
  tar -xzf "$WORK/$ASSET" -C "$WORK"
  dir="$WORK/$folder"
  [ -f "$dir/cww" ] || die "$ASSET has no cww binary"
  [ -f "$dir/cww-app.desktop" ] && [ -f "$dir/cww-app.svg" ] || die "$ASSET has no desktop launcher or icon"
  if [ "$kind" = app ]; then
    [ -f "$dir/browser-engine/current.json" ] || die "$ASSET has no bundled browser engine"
    if ! "$dir/cww-app" --version >/dev/null 2>&1; then
      WHY="The desktop app can't run here: Linux needs glibc $GLIBC_MAJOR.$GLIBC_MINOR or newer, WebKitGTK 4.1 and GTK 3."
      note "$WHY Installing the terminal interface and background agent instead."
      install_portable terminal
      return 0
    fi
  fi
  mkdir -p "$install_dir"
  # Use absolute paths in launchers, even with a relative CWW_INSTALL_DIR.
  install_dir=$(cd "$install_dir" && pwd)
  engine_id=""
  [ -f "$dir/browser-engine/current.json" ] && install_engine "$dir/browser-engine"
  put_command "$dir/cww" cww
  if [ "$kind" = app ]; then
    put_command "$dir/cww-app" cww-app
  else
    put_command "$dir/cww-notify" cww-notify
  fi
  data_dir="${XDG_DATA_HOME:-$HOME/.local/share}"
  mkdir -p "$data_dir/applications" "$data_dir/icons/hicolor/scalable/apps"
  if [ "$kind" = app ]; then
    desktop_entry "$dir/cww-app.desktop" "$install_dir/cww-app" " %u" > "$data_dir/applications/cww-app.desktop"
  else
    desktop_entry "$dir/cww-app.desktop" "$install_dir/cww" "" > "$data_dir/applications/cww-app.desktop"
  fi
  cp "$dir/cww-app.svg" "$data_dir/icons/hicolor/scalable/apps/cww-app.svg"
  if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "$data_dir/applications" || true
  fi
  say "Installed $("$install_dir/cww" --version) to $install_dir/cww"
  path_hint "$install_dir"
  CWW="$install_dir/cww"
  if start_agent && [ -n "$engine_id" ]; then
    # The old process is stopped now. Remove only our obsolete immutable payloads.
    for previous in "$engine_dir"/*; do
      name=${previous##*/}
      [ "${#name}" -eq 64 ] || continue
      case "$name" in *[!a-f0-9]*) continue ;; esac
      if [ "$name" != "$engine_id" ] && [ -d "$previous" ] && [ ! -L "$previous" ]; then
        rm -rf "$previous"
      fi
    done
  fi
  if [ "$kind" = terminal ]; then
    say "Run cww for the terminal interface."
  fi
}

path_hint() {
  case ":$PATH:" in
    *":$1:"*) ;;
    *) say ""
       say "$1 is not on your PATH. Add it, for example:"
       say "  echo 'export PATH=\"$1:\$PATH\"' >> ~/.profile" ;;
  esac
}

# start_agent starts the background agent for the person installing, never
# for root, and says how when it can't.
start_agent() {
  say ""
  if [ -n "$DRY_RUN" ]; then
    show "$CWW daemon install"
    return 0
  fi
  if [ "$(id -u)" -ne 0 ] && "$CWW" daemon install; then
    say "The background agent is running and will start at every login."
    return 0
  fi
  say "The background agent could not be started for your account."
  say "Choose Start Background Agent in Chat with Work, or run as your own user (without sudo):"
  say "  \"$CWW\" daemon install"
  say "Without a user service manager: \"$CWW\" daemon run"
  return 1
}

# --- main -------------------------------------------------------------------

main() {
  DRY_RUN=""
  PORTABLE=""
  while [ $# -gt 0 ]; do
    case "$1" in
      --dry-run) DRY_RUN=1 ;;
      --portable) PORTABLE=1 ;;
      -h | --help)
        say "Install Chat with Work Desktop: curl -fsSL https://chatwithwork.com/install | sh -s -- [--portable] [--dry-run]"
        say "  --portable   the portable archive in your home folder, without root or package-manager updates"
        say "  --dry-run    print the commands it would run, and run none"
        say "More: $DOCS"
        exit 0 ;;
      *) printf 'cww-installer: unknown argument %s (--portable, --dry-run)\n' "$1" >&2; exit 2 ;;
    esac
    shift
  done
  # A pinned version, a mirror or a folder of one's own means the archive.
  [ -z "${CWW_VERSION:-}${CWW_DOWNLOAD_BASE:-}${CWW_INSTALL_DIR:-}" ] || PORTABLE=1
  COLOR=""
  [ -t 1 ] && [ -z "${NO_COLOR:-}" ] && [ "${TERM:-}" != dumb ] && COLOR=1

  # Linux only. Mac and Windows download the app, which updates itself;
  # nothing here touches them.
  PLATFORM=$(uname -s 2>/dev/null || echo unknown)
  case "$PLATFORM" in
    Linux) ;;
    Darwin) die "this installer is for Linux. Chat with Work Desktop for Mac is a download: $DOWNLOAD_PAGE" "Nothing was changed." ;;
    MINGW* | MSYS* | CYGWIN* | Windows*) die "this installer is for Linux. Chat with Work Desktop for Windows is a download: $DOWNLOAD_PAGE" "Nothing was changed." ;;
    *) die "this installer is for Linux, and Chat with Work Desktop has no build for $PLATFORM. Mac and Windows: $DOWNLOAD_PAGE" "Nothing was changed." ;;
  esac

  need uname
  need tar
  need mkdir
  command -v curl >/dev/null 2>&1 || command -v wget >/dev/null 2>&1 || die "needs curl or wget"
  command -v sha256sum >/dev/null 2>&1 || command -v shasum >/dev/null 2>&1 || die "needs sha256sum or shasum"

  SUDO=""
  if [ "$(id -u)" != 0 ] && { command -v sudo >/dev/null 2>&1 || [ -n "$DRY_RUN" ]; }; then
    SUDO=sudo
  fi


  cache_dir="${XDG_CACHE_HOME:-$HOME/.cache}/cww-installer"
  mkdir -p "$cache_dir"
  WORK=$(mktemp -d "$cache_dir/download.XXXXXX")
  trap 'rm -rf "$WORK"' EXIT
  trap 'exit 130' INT TERM

  if [ -n "$PORTABLE" ]; then
    install_portable app
  else
    linux_route
    if [ "$ROUTE" = repository ]; then
      install_repository
    else
      note "$WHY"
      note "So this installs the portable archive in your home folder, which won't update through your package manager: run this installer again to update it. $DOCS"
      install_portable "$ROUTE"
    fi
  fi

  if [ -n "$DRY_RUN" ]; then
    say ""
    say "Dry run: nothing changed."
    exit 0
  fi
  say "Open Chat with Work from your applications menu, or run cww for the terminal interface."
  say "Check the agent with cww status. Nothing is shared until you pair and choose a folder."
}

main "$@"

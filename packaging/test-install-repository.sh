#!/usr/bin/env bash
# Install Chat with Work Desktop the way people do, with packaging/install.sh
# piped to sh as a person with sudo, from Plenty's package repository at
# pkgs.plenty.is, in a clean container; then run it again, which must
# change nothing. packaging.yml runs it after each stable release.
#
#   bash packaging/test-install-repository.sh debian:13-slim 0.22.0
#
# Before chatwithwork-desktop is published there, CWW_PACKAGE names another
# package of the repository's (zapfast, a desktop app too) to test the installer
# with: everything but the app's own checks runs.
set -euo pipefail
image=${1:?Supply a Debian, Ubuntu, Fedora, openSUSE or Arch container image}
version=${2:-}
package=${CWW_PACKAGE:-chatwithwork-desktop}
root=$(cd "$(dirname "$0")/.." && pwd)
docker run --rm --volume "$root/packaging/install.sh:/install.sh:ro" \
  --env "PACKAGE=$package" --env "VERSION=$version" "$image" sh -ec '
    if command -v apt-get >/dev/null; then
      pm=apt
      apt-get update -qq
      DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends sudo curl ca-certificates >/dev/null
    elif command -v dnf >/dev/null; then
      pm=dnf
      dnf install -y -q sudo >/dev/null
    elif command -v zypper >/dev/null; then
      pm=zypper
      zypper --non-interactive -q install sudo curl shadow >/dev/null
    else
      pm=pacman
      pacman -Syu --noconfirm --needed sudo >/dev/null
    fi
    useradd -m person
    echo "person ALL=(ALL) NOPASSWD: ALL" > /etc/sudoers.d/person
    as_person() { sudo -u person -H env "CWW_PACKAGE=$PACKAGE" sh -c "cat /install.sh | sh"; }
    as_person > /tmp/first.log 2>&1 || { cat /tmp/first.log; exit 1; }
    cat /tmp/first.log
    grep -q "Added https://pkgs.plenty.is, its signing key checked" /tmp/first.log
    grep -q "updates with the rest of the system" /tmp/first.log
    case "$pm" in
      apt) dpkg-query -W "$PACKAGE"; test -s /etc/apt/sources.list.d/plenty.sources; grep -q "^Signed-By: /etc/apt/keyrings/plenty.gpg" /etc/apt/sources.list.d/plenty.sources ;;
      dnf) rpm -q "$PACKAGE"; grep -q "^gpgkey=file:///etc/pki/rpm-gpg/RPM-GPG-KEY-plenty" /etc/yum.repos.d/plenty.repo ;;
      zypper) rpm -q "$PACKAGE"; test -s /etc/zypp/repos.d/plenty.repo ;;
      pacman) pacman -Q "$PACKAGE"; grep -qx "\[plenty\]" /etc/pacman.conf ;;
    esac
    if [ "$PACKAGE" = chatwithwork-desktop ]; then
      cww --version
      # Exactly the release asked for, so 0.22.0-beta.1 fails for 0.22.0.
      [ -z "$VERSION" ] || [ "$(cww --version | awk "{ print \$2 }")" = "$VERSION" ]
      test -x /usr/bin/cww-app
    fi
    # The repository as configured and the package installed.
    state() {
      case "$pm" in
        apt) cat /etc/apt/sources.list.d/plenty.sources /etc/apt/keyrings/plenty.gpg; dpkg-query -W "$PACKAGE" ;;
        dnf) cat /etc/yum.repos.d/plenty.repo; rpm -q "$PACKAGE" ;;
        zypper) zypper --non-interactive repos --uri plenty; rpm -q --qf "%{NAME} %{VERSION} %{VENDOR}\n" "$PACKAGE" ;;
        pacman) cat /etc/pacman.conf; pacman -Q "$PACKAGE" ;;
      esac | sha256sum
    }
    before=$(state)
    # Again: nothing new to add, the same package.
    as_person > /tmp/second.log 2>&1 || { cat /tmp/second.log; exit 1; }
    grep -q "updates with the rest of the system" /tmp/second.log
    [ "$(state)" = "$before" ] || { echo "The second run changed the repository or the package."; exit 1; }
    echo "Installed $PACKAGE from pkgs.plenty.is with $pm, twice."
  '

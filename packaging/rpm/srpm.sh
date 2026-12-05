#!/usr/bin/env bash
# Build Chat with Work Desktop's source RPM from a published release, for
# openSUSE's Build Service (packaging/obs/submit.sh).
#
#   srpm.sh 0.11.0              # render the spec and build the SRPM in dist/srpm
#
# checksums.txt is checked against its signature and the release key, the
# archives against checksums.txt, and the spec's %prep checks them again, so
# the packages built from it carry the same files as the release's .rpm. Builds run in a
# Fedora container; only Docker (or Podman) is needed on this machine.
set -euo pipefail
version="${1:?version, e.g. 0.11.0}"
version="${version#v}"
[ -z "${2:-}" ] || { echo "unknown argument: $2" >&2; exit 2; }
pkgrel="${PKGREL:-1}"
repo="crmne/chatwithwork-desktop"
root="$(cd "$(dirname "$0")/../.." && pwd)"
out="$root/dist/srpm"
engine="$(command -v podman || command -v docker)"
platform="linux/$(uname -m | sed -e s/x86_64/amd64/ -e s/aarch64/arm64/)"
rm -rf "$out" && mkdir -p "$out/SOURCES" "$out/SPECS"

# The Linux app archive, as the release names it: Chat-with-Work-Desktop-
# <version>-Linux-<arch>.tar.gz from 0.20.0, cww-app-v<version>-<target>
# before (packaging/release-names.sh).
archive() {
  if [ "$(printf '%s\n' 0.20.0 "$version" | sort -V | head -n 1)" = 0.20.0 ]; then
    echo "Chat-with-Work-Desktop-$version-Linux-$1.tar.gz"
  else
    echo "cww-app-v$version-$1-unknown-linux-gnu.tar.gz"
  fi
}
gh release download "v$version" -R "$repo" -D "$out/SOURCES" -p checksums.txt -p checksums.txt.sig \
  -p "$(archive x86_64)" -p "$(archive aarch64)"
"$root/packaging/verify-checksums.sh" "$out/SOURCES"
(cd "$out/SOURCES" && grep -E " ($(archive x86_64)|$(archive aarch64))$" checksums.txt | sha256sum -c -)
rm "$out/SOURCES/checksums.txt.sig"
sha256() {
  awk -v name="$(archive "$1")" '$2 == name { print $1 }' "$out/SOURCES/checksums.txt"
}
# The spec installs the browser engine, which archives before 0.8 don't carry.
for arch in x86_64 aarch64; do
  listing="$(tar -tzf "$out/SOURCES/$(archive $arch)")"
  grep -q "^cww-app-v$version-$arch-unknown-linux-gnu/browser-engine/" <<<"$listing" ||
    { echo "the $arch archive has no browser-engine/; this spec can't package v$version" >&2; exit 1; }
done

# The spec and post-install message at the release's tag, so the package
# matches what was released. Releases from before the spec existed (0.11.0)
# use this checkout's, and say so.
spec_in="$out/chatwithwork-desktop.spec.in"
# The spec moved from packaging/copr/ to packaging/rpm/ after 0.21.0.
if ! gh api -H "Accept: application/vnd.github.raw" \
    "repos/$repo/contents/packaging/rpm/chatwithwork-desktop.spec.in?ref=v$version" > "$spec_in" 2>/dev/null &&
   ! gh api -H "Accept: application/vnd.github.raw" \
    "repos/$repo/contents/packaging/copr/chatwithwork-desktop.spec.in?ref=v$version" > "$spec_in" 2>/dev/null; then
  echo "v$version has no rpm spec; using this checkout's" >&2
  # Its sources by the names that release has.
  sed -e "s|/Chat-with-Work-Desktop-%{version}-Linux-x86_64.tar.gz|/$(archive x86_64 | sed "s/$version/%{version}/g")|" \
      -e "s|/Chat-with-Work-Desktop-%{version}-Linux-aarch64.tar.gz|/$(archive aarch64 | sed "s/$version/%{version}/g")|" \
      "$root/packaging/rpm/chatwithwork-desktop.spec.in" > "$spec_in"
fi
postinstall="$out/postinstall.sh"
gh api -H "Accept: application/vnd.github.raw" \
  "repos/$repo/contents/packaging/linux/postinstall.sh?ref=v$version" > "$postinstall" ||
  { echo "couldn't read packaging/linux/postinstall.sh at v$version" >&2; exit 1; }
spec="$out/SPECS/chatwithwork-desktop.spec"
VERSION="$version" PKGREL="$pkgrel" AMD64="$(sha256 x86_64)" ARM64="$(sha256 aarch64)" \
  DATE="$(LC_ALL=C date -u +'%a %b %d %Y')" POSTINSTALL="$postinstall" \
  ruby -e '
    post = File.read(ENV["POSTINSTALL"]).lines.reject { _1.start_with?("#!") }.join.chomp
    text = STDIN.read
      .gsub("@VERSION@", ENV["VERSION"]).gsub("@PKGREL@", ENV["PKGREL"])
      .gsub("@LINUX_APP_AMD64_SHA256@", ENV["AMD64"]).gsub("@LINUX_APP_ARM64_SHA256@", ENV["ARM64"])
      .gsub("@CHANGELOG_DATE@", ENV["DATE"]).gsub("@POSTINSTALL@") { post }
    abort "unfilled placeholder: #{$&}" if text =~ /@[A-Z0-9_]+@/
    print text
  ' < "$spec_in" > "$spec"

"$engine" run --rm --platform "$platform" -v "$out:/root/rpmbuild:Z" registry.fedoraproject.org/fedora:latest bash -euc '
  dnf -q -y install rpm-build rpmlint systemd-rpm-macros >/dev/null 2>&1
  rpmlint /root/rpmbuild/SPECS/chatwithwork-desktop.spec || true
  rpmbuild -bs /root/rpmbuild/SPECS/chatwithwork-desktop.spec
'
# A rootful engine leaves the output owned by the host's root; hand it back.
# Rootless Docker or Podman already wrote it as the invoking user, and a
# chown inside would give it to a subordinate UID instead.
if [ "$(stat -c %u "$out/SRPMS")" = 0 ] && [ "$(id -u)" != 0 ]; then
  "$engine" run --rm --platform "$platform" -v "$out:/out:Z" registry.fedoraproject.org/fedora:latest \
    chown -R "$(id -u):$(id -g)" /out
fi
srpm="$(ls "$out"/SRPMS/chatwithwork-desktop-"$version"-"$pkgrel".*.src.rpm)"
echo "Built $srpm"


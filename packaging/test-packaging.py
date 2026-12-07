#!/usr/bin/env python3
"""Package layout and installer regressions, without touching the user's setup."""
import hashlib
import importlib.util
import json
import os
import plistlib
from pathlib import Path
import shutil
import subprocess
import tarfile
import tempfile
import re
import unittest

ROOT = Path(__file__).resolve().parent.parent
SCRATCH = ROOT / ".cache" / "packaging-tests"
spec = importlib.util.spec_from_file_location("engine_package", ROOT / "browser/engine/scripts/package.py")
engine_package = importlib.util.module_from_spec(spec)
spec.loader.exec_module(engine_package)


def run(*args, **kwargs):
    return subprocess.run(args, text=True, capture_output=True, **kwargs)


def executable(path, contents):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(contents)
    path.chmod(0o755)


class PackagingTest(unittest.TestCase):
    def setUp(self):
        SCRATCH.mkdir(parents=True, exist_ok=True)
        self.tmp = tempfile.TemporaryDirectory(dir=SCRATCH)
        self.addCleanup(self.tmp.cleanup)
        self.work = Path(self.tmp.name)
        self.bin = self.work / "bin"
        self.bin.mkdir()
        self.cww = self.bin / "cww"
        executable(self.cww, '''#!/bin/sh
if [ "$1" = --version ]; then echo 'cww 9.8.7'; exit; fi
printf '%s\\n' "$*" >> "$TEST_CALLS"
exit "${TEST_DAEMON_EXIT:-0}"
''')
        executable(self.bin / "cww-app", "#!/bin/sh\necho 'Chat with Work 9.8.7'\n")
        self.env = dict(os.environ, TEST_CALLS=str(self.work / "calls"))
        self.engine = self.work / "browser-engine"
        self.engine.mkdir()
        for name in ("entry.mjs", "engine.mjs", "script.mjs", "package-lock.json"):
            (self.engine / name).write_text("{}")
        (self.engine / "package.json").write_text(json.dumps({"dependencies": {"@xmorse/playwright-core": "1.59.13"}}))
        (self.engine / "node_modules/@xmorse/playwright-core").mkdir(parents=True)
        (self.engine / "node_modules/@xmorse/playwright-core/package.json").write_text('{"version":"1.59.13"}')
        (self.engine / "notices").mkdir()
        (self.engine / "notices/Node-LICENSE").write_text("Aggregate runtime license")
        executable(self.engine / "node", "#!/bin/sh\necho v26.12.1\n")
        engine_package.seal(self.engine, "9.8.7", "x86_64-unknown-linux-gnu", json.loads(engine_package.PLATFORMS.read_text()))

    def archive(self, target="x86_64-unknown-linux-gnu"):
        result = run("bash", str(ROOT / "packaging/linux/archive.sh"),
                     str(self.cww), str(self.bin / "cww-app"), "9.8.7", target,
                     str(self.work / "release"), str(self.engine))
        self.assertEqual(result.returncode, 0, result.stderr)
        return self.work / "release" / f"cww-app-v9.8.7-{target}.tar.gz"

    def test_complete_archive_for_each_architecture(self):
        for target in ("x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu"):
            with self.subTest(target=target), tarfile.open(self.archive(target)) as archive:
                base = f"cww-app-v9.8.7-{target}/"
                for name in ("cww", "cww-app", "cww-app.desktop", "cww-app.svg",
                             "packaging/systemd/cww.service", "README.md",
                             "PROTOCOL.md", "SECURITY.md", "LICENSE",
                             f"browser-engine/{engine_package.resolve(self.engine).name}/node",
                             f"browser-engine/{engine_package.resolve(self.engine).name}/entry.mjs",
                             "browser-engine/current.json"):
                    self.assertTrue(archive.getmember(base + name).isfile(), name)
                for name in ("cww", "cww-app"):
                    self.assertEqual(archive.getmember(base + name).mode, 0o755)

    def test_static_cli_archive_includes_native_helper_and_identity(self):
        helper = self.bin / "cww-notify"
        executable(helper, "#!/bin/sh\necho 'cww-notify 9.8.7'\n")
        for target in ("x86_64-unknown-linux-musl", "aarch64-unknown-linux-musl"):
            with self.subTest(target=target):
                result = run("ruby", str(ROOT / "packaging/linux/cli-archive.rb"),
                             str(self.cww), str(helper), "9.8.7", target,
                             str(self.work / "release"),
                             *([str(self.engine)] if target.startswith("x86_64") else []))
                self.assertEqual(result.returncode, 0, result.stderr)
                name = f"cww-v9.8.7-{target}"
                with tarfile.open(self.work / "release" / f"{name}.tar.gz") as archive:
                    for binary in ("cww", "cww-notify"):
                        self.assertEqual(archive.getmember(f"{name}/{binary}").mode, 0o755)
                    self.assertTrue(archive.getmember(f"{name}/cww-app.svg").isfile())
                    desktop = archive.extractfile(f"{name}/cww-app.desktop").read().decode()
                    self.assertIn("Icon=cww-app\n", desktop)
                    self.assertIn("NoDisplay=true\n", desktop)
                    self.assertIn("Exec=cww\n", desktop)
                    names = archive.getnames()
                    self.assertEqual(f"{name}/browser-engine/current.json" in names, target.startswith("x86_64"))

    def test_cli_archive_requires_the_helper(self):
        result = run("ruby", str(ROOT / "packaging/linux/cli-archive.rb"),
                     str(self.cww), str(self.bin / "missing"), "9.8.7",
                     "x86_64-unknown-linux-musl", str(self.work / "release"))
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse((self.work / "release").exists())

    def test_arch_package_functions_install_gui_cli_service_and_launcher(self):
        archive = self.archive()
        source = self.work / "src"
        source.mkdir()
        with tarfile.open(archive) as tar:
            tar.extractall(source, filter="data")
        for variant in ("chatwithwork-desktop-bin", "chatwithwork-desktop",
                        "chatwithwork-desktop-git"):
            with self.subTest(variant=variant):
                recipe = ROOT / "packaging/arch" / variant / "PKGBUILD.in"
                tree = source / (variant if variant.endswith("-git") else f"{variant}-9.8.7")
                if not variant.endswith("-bin"):
                    shutil.copytree(source / "cww-app-v9.8.7-x86_64-unknown-linux-gnu", tree)
                    (tree / "target/release").mkdir(parents=True)
                    shutil.copy(self.cww, tree / "target/release/cww")
                    shutil.copy(self.bin / "cww-app", tree / "target/release/cww-app")
                    (tree / "packaging/linux").mkdir(parents=True)
                    shutil.copy(ROOT / "packaging/linux/cww-app.desktop", tree / "packaging/linux")
                    (tree / "app/assets").mkdir(parents=True)
                    shutil.copy(ROOT / "app/assets/mark.svg", tree / "app/assets")
                package = self.work / variant
                result = run("bash", "-ec", 'source "$1"; pkgver=9.8.7; package',
                             "test", str(recipe), env=dict(self.env, srcdir=str(source),
                             pkgdir=str(package), CARCH="x86_64"))
                self.assertEqual(result.returncode, 0, result.stderr)
                for name in ("usr/bin/cww", "usr/bin/cww-app",
                             "usr/lib/systemd/user/cww.service",
                             "usr/lib/chatwithwork/browser-engine/current.json",
                             "usr/share/applications/cww-app.desktop",
                             "usr/share/icons/hicolor/scalable/apps/cww-app.svg"):
                    self.assertTrue((package / name).is_file(), name)

    APPINDICATOR = ROOT / "packaging/flatpak/appindicator.sh"

    def appindicator_fixture(self, arch):
        # A .deb shaped like Ubuntu's: a shared library, its soname link and
        # the copyright file, in a zstd data member.
        tree = self.work / f"deb-{arch}"
        multiarch = {"amd64": "x86_64", "arm64": "aarch64"}[arch] + "-linux-gnu"
        lib = tree / "usr/lib" / multiarch
        lib.mkdir(parents=True)
        (lib / "libfixture.so.1.0.0").write_bytes(b"\x7fELF fixture")
        (lib / "libfixture.so.1").symlink_to("libfixture.so.1.0.0")
        docs = {}
        deb = self.work / f"fixture_{arch}.deb"
        names = []
        for line in self.APPINDICATOR.read_text().splitlines():
            match = re.match(r'\s+"(pool/\S+_' + arch + r'\.deb) [0-9a-f]{64}"', line)
            if match:
                names.append(match.group(1))
        for name in names:
            package = Path(name).name.split("_")[0]
            doc = tree / "usr/share/doc" / package
            doc.mkdir(parents=True, exist_ok=True)
            (doc / "copyright").write_text(f"{package} copyright\n")
            docs[package] = doc
        data = self.work / f"data-{arch}.tar.zst"
        result = run("tar", "--zstd", "-cf", str(data), "-C", str(tree), "usr")
        self.assertEqual(result.returncode, 0, result.stderr)
        (self.work / "debian-binary").write_text("2.0\n")
        shutil.copy(data, self.work / "data.tar.zst")
        result = run("ar", "rc", str(deb), "debian-binary", "data.tar.zst", cwd=self.work)
        self.assertEqual(result.returncode, 0, result.stderr)
        return deb, names

    def run_appindicator(self, target, arch, *, corrupt=False):
        deb, names = self.appindicator_fixture(arch)
        sha = hashlib.sha256(deb.read_bytes()).hexdigest()
        # The script as written, with each pinned hash replaced by the
        # fixture's, so only the downloads are stood in for.
        script = self.work / "appindicator.sh"
        script.write_text(re.sub(r'(_' + arch + r'\.deb) [0-9a-f]{64}"', r'\1 ' + sha + '"',
                                 self.APPINDICATOR.read_text()))
        mocks = self.work / "mocks"
        served = self.work / ("junk.deb" if corrupt else deb.name)
        if corrupt:
            served.write_bytes(b"not the package")
        executable(mocks / "curl", f'''#!/bin/sh
while [ "$#" -gt 0 ]; do
  case "$1" in -o) shift; out=$1 ;; esac
  shift
done
cp "{served}" "$out"
''')
        out = self.work / f"staged-{arch}"
        env = dict(os.environ, PATH=f"{mocks}:{os.environ['PATH']}")
        return run("bash", str(script), target, str(out), env=env), out, names

    def test_appindicator_pins_five_packages_per_architecture(self):
        text = self.APPINDICATOR.read_text()
        for arch in ("amd64", "arm64"):
            pins = re.findall(r'"pool/\S+_' + arch + r'\.deb ([0-9a-f]{64})"', text)
            self.assertEqual(len(pins), 5, arch)
        result = run("bash", str(self.APPINDICATOR), "riscv64-unknown-linux-gnu", str(self.work / "x"))
        self.assertEqual(result.returncode, 2)

    def test_appindicator_stages_libraries_and_copyright_for_each_architecture(self):
        for target, arch in (("x86_64-unknown-linux-gnu", "amd64"), ("aarch64-unknown-linux-gnu", "arm64")):
            with self.subTest(arch=arch):
                result, out, names = self.run_appindicator(target, arch)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertTrue((out / "lib/libfixture.so.1.0.0").is_file())
                self.assertTrue((out / "lib/libfixture.so.1").is_symlink())
                for name in names:
                    package = Path(name).name.split("_")[0]
                    self.assertTrue((out / "doc" / package / "copyright").is_file(), package)

    def test_appindicator_refuses_a_download_with_another_hash(self):
        result, out, _ = self.run_appindicator("x86_64-unknown-linux-gnu", "amd64", corrupt=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(list((out / "lib").iterdir()) if (out / "lib").exists() else [], [])

    def test_rpm_spec_installs_what_the_arch_package_installs(self):
        # The spec's %install, with RPM's macros expanded as Fedora does, run
        # over each architecture's release archive: the same files as the AUR
        # package, every one listed in %files.
        spec = (ROOT / "packaging/rpm/chatwithwork-desktop.spec.in").read_text()
        # srpm.sh fills exactly these placeholders.
        self.assertEqual(set(re.findall(r"@[A-Z0-9_]+@", spec)),
                         {"@VERSION@", "@PKGREL@", "@LINUX_APP_AMD64_SHA256@", "@LINUX_APP_ARM64_SHA256@",
                          "@POSTINSTALL@", "@CHANGELOG_DATE@"})
        # Nothing may rewrite the sealed browser engine after %install.
        self.assertIn("%global __os_install_post %{nil}", spec)
        prep = spec.split("%prep\n", 1)[1].split("\n%install", 1)[0]
        targets = dict(re.findall(r"%ifarch (\S+)\n(?:.*\n)*?%global target (\S+)\n", prep))
        self.assertEqual(targets, {"x86_64": "x86_64-unknown-linux-gnu",
                                   "aarch64": "aarch64-unknown-linux-gnu"})
        for arch, target in targets.items():
            with self.subTest(arch=arch):
                archive = self.archive(target)
                build = self.work / f"rpm-build-{arch}"
                root = self.work / f"root-{arch}"
                build.mkdir()
                with tarfile.open(archive) as tar:
                    tar.extractall(build, filter="data")
                macros = {"%{buildroot}": str(root), "%{_bindir}": "/usr/bin",
                          "%{_datadir}": "/usr/share", "%{_userunitdir}": "/usr/lib/systemd/user",
                          "%{_docdir}": "/usr/share/doc", "%{_licensedir}": "/usr/share/licenses",
                          "%{name}": "chatwithwork-desktop", "%{version}": "9.8.7", "%{target}": target}

                def expand(text):
                    for macro, value in macros.items():
                        text = text.replace(macro, value)
                    return text

                install = expand(spec.split("%install\n", 1)[1].split("\n%post", 1)[0])
                result = run("bash", "-ec", install, cwd=build)
                self.assertEqual(result.returncode, 0, result.stderr)
                installed = {"/" + str(p.relative_to(root)) for p in root.rglob("*") if p.is_file()}
                for name in ("/usr/bin/cww", "/usr/bin/cww-app", "/usr/lib/systemd/user/cww.service",
                             "/usr/lib/chatwithwork/browser-engine/current.json",
                             "/usr/share/applications/cww-app.desktop",
                             "/usr/share/icons/hicolor/scalable/apps/cww-app.svg",
                             "/usr/share/licenses/chatwithwork-desktop/LICENSE"):
                    self.assertIn(name, installed)
                listed = [expand(line.split()[-1]) for line in
                          spec.split("%files\n", 1)[1].split("\n%changelog", 1)[0].splitlines() if line.strip()]
                for path in installed:
                    self.assertTrue(any(path == entry or path.startswith(entry.rstrip("/") + "/")
                                        for entry in listed), path)

    def installer(self, *, daemon_exit=0, uid="1000", corrupt=False, unusual_path=False, renamed=False):
        archive = self.archive()
        if renamed:
            # A release from 0.20.0, its build's folder inside the archive.
            new = archive.with_name("Chat-with-Work-Desktop-9.8.7-Linux-x86_64.tar.gz")
            shutil.copy(archive, new)
            terminal = archive.with_name("Chat-with-Work-Desktop-9.8.7-Linux-x86_64-terminal-only.tar.gz")
            terminal.write_bytes(b"not this one")
            archive.unlink()
            archive = new
        checksum = hashlib.sha256(archive.read_bytes()).hexdigest()
        lines = f"{checksum}  {archive.name}\n"
        if renamed:
            lines = f"{'0' * 64}  Chat-with-Work-Desktop-9.8.7-Linux-x86_64-terminal-only.tar.gz\n" + lines
        (archive.parent / "checksums.txt").write_text(lines)
        if corrupt:
            archive.write_bytes(b"broken download")
        mocks = self.work / "mocks"
        executable(mocks / "curl", '''#!/bin/sh
while [ "$#" -gt 0 ]; do
  case "$1" in
    https://*) name=${1##*/} ;;
    -o) shift; output=$1 ;;
  esac
  shift
done
cp "$TEST_RELEASE/$name" "$output"
''')
        executable(mocks / "uname", '#!/bin/sh\ncase "$1" in -s) echo Linux;; -m) echo x86_64;; esac\n')
        executable(mocks / "id", f"#!/bin/sh\necho {uid}\n")
        install = self.work / ('bin spaces $cash `tick` % "quote" \\ slash' if unusual_path else "installed")
        data = self.work / "data"
        env = dict(self.env, PATH=f"{mocks}:{os.environ['PATH']}",
                   CWW_DOWNLOAD_BASE="https://example.invalid/release",
                   CWW_INSTALL_DIR=str(install), XDG_DATA_HOME=str(data),
                   XDG_CACHE_HOME=str(self.work / "cache"),
                   TEST_RELEASE=str(archive.parent), TEST_DAEMON_EXIT=str(daemon_exit))
        result = run("sh", str(ROOT / "packaging/install.sh"), env=env)
        return result, install, data

    def obs_submit(self, *args, osc_fails=None):
        """Run packaging/obs/submit.sh against stand-ins for the source RPM script, osc and op-cache."""
        root = self.work / "obs-root"
        sources = root / "dist/srpm/SOURCES"
        executable(root / "packaging/rpm/srpm.sh", f"""#!/bin/sh
set -e
mkdir -p "{sources}" "{root}/dist/srpm/SPECS"
echo "spec $1" > "{root}/dist/srpm/SPECS/chatwithwork-desktop.spec"
for arch in x86_64 aarch64; do echo "$arch $1" > "{sources}/cww-app-v$1-$arch-unknown-linux-gnu.tar.gz"; done
""")
        log = self.work / "osc.log"
        executable(self.bin / "osc", f"""#!/bin/sh
echo "$* config=$OSC_CONFIG" >> "{log}"
grep -q "^cookiejar = $(dirname "$OSC_CONFIG")/cookiejar$" "$OSC_CONFIG" || {{ echo "shared cookie jar" >&2; exit 1; }}
[ "$1" = "{osc_fails}" ] && {{ echo "401 Unauthorized" >&2; exit 1; }}
case "$1" in
  checkout)
    mkdir -p "$3"
    echo "spec 0.13.1" > "$3/chatwithwork-desktop.spec"
    for arch in x86_64 aarch64; do echo old > "$3/cww-app-v0.13.1-$arch-unknown-linux-gnu.tar.gz"; done ;;
  status) ls ;;
esac
""")
        executable(self.bin / "op-cache", "#!/bin/sh\necho secret-$(basename \"$2\")\n")
        env = {**os.environ, "PATH": f"{self.bin}:{os.environ['PATH']}", "OBS_ROOT": str(root)}
        for name in ("OBS_USERNAME", "OBS_PASSWORD", "OBS_PROJECT", "OBS_APIURL"):
            env.pop(name, None)
        result = run(str(ROOT / "packaging/obs/submit.sh"), *args, env=env)
        calls = log.read_text().splitlines() if log.exists() else []
        return result, root / "dist/obs/chatwithwork-desktop", calls

    def test_obs_submit_stages_the_release_in_place_of_the_previous_one(self):
        result, work, calls = self.obs_submit("v0.16.2")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(sorted(p.name for p in work.iterdir()), [
            "chatwithwork-desktop.spec",
            "cww-app-v0.16.2-aarch64-unknown-linux-gnu.tar.gz",
            "cww-app-v0.16.2-x86_64-unknown-linux-gnu.tar.gz",
        ])
        self.assertEqual((work / "chatwithwork-desktop.spec").read_text(), "spec 0.16.2\n")
        self.assertEqual([c.split()[0] for c in calls], ["checkout", "addremove", "status"])
        self.assertNotIn("secret", result.stdout + result.stderr)
        config = Path(calls[0].split("config=")[1])
        self.assertFalse(config.parent.exists(), "the login outlived the run")

    def test_obs_submit_commits_only_when_asked(self):
        result, _, calls = self.obs_submit("0.16.2", "--submit")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(calls[-1].split(" config=")[0], "commit -m Update to 0.16.2")

    def test_obs_submit_stops_and_says_why_when_checkout_fails(self):
        result, work, calls = self.obs_submit("0.16.2", "--submit", osc_fails="checkout")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("401 Unauthorized", result.stderr)
        self.assertIn("couldn't check out home:plenty/chatwithwork-desktop", result.stderr)
        self.assertEqual([c.split()[0] for c in calls], ["checkout"])
        self.assertFalse(work.exists())

    def test_obs_submit_refuses_unknown_arguments(self):
        result, _, calls = self.obs_submit("0.16.2", "--sumbit")
        self.assertEqual(result.returncode, 2)
        self.assertEqual(calls, [])

    def test_arch_git_version_ignores_newer_browser_release_tags(self):
        tree = self.work / "chatwithwork-desktop-git"
        tree.mkdir()

        def git(*args):
            result = run("git", "-c", "user.name=Packaging Test",
                         "-c", "user.email=packaging@example.invalid",
                         "-c", "commit.gpgsign=false", "-C", str(tree), *args)
            self.assertEqual(result.returncode, 0, result.stderr)

        git("init", "-q")
        git("commit", "--allow-empty", "-qm", "Desktop release")
        git("tag", "v1.2.3")
        git("commit", "--allow-empty", "-qm", "Browser release")
        git("tag", "browser-v0.99.0")
        recipe = ROOT / "packaging/arch/chatwithwork-desktop-git/PKGBUILD.in"
        result = run("bash", "-ec", 'source "$1"; pkgver', "test", str(recipe),
                     env=dict(self.env, srcdir=str(self.work)))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertRegex(result.stdout.strip(), r"^1\.2\.3\.r1\.[0-9a-f]{7}$")

    def test_installer_starts_daemon_and_installs_desktop_entry(self):
        result, install, data = self.installer()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(os.access(install / "cww-app", os.X_OK))
        self.assertTrue(os.access(install / "cww", os.X_OK))
        engine_package.validate(install / "browser-engine")
        self.assertEqual((self.work / "calls").read_text(), "daemon install\n")
        self.assertIn("will start at every login", result.stdout)
        entry = (data / "applications/cww-app.desktop").read_text()
        self.assertIn(f'Exec="{install}/cww-app" %u', entry)
        self.assertIn("x-scheme-handler/chatwithwork;", entry)
        self.assertTrue((data / "icons/hicolor/scalable/apps/cww-app.svg").is_file())

    def test_installer_takes_the_renamed_archive(self):
        result, install, _ = self.installer(renamed=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("Downloading Chat-with-Work-Desktop-9.8.7-Linux-x86_64.tar.gz", result.stdout)
        self.assertTrue(os.access(install / "cww-app", os.X_OK))
        self.assertTrue(os.access(install / "cww", os.X_OK))

    def test_release_names_rename_keep_old_names_and_copy_without_the_version(self):
        built = [
            "chat-with-work-v1.2.3-macos-universal.dmg", "cww-v1.2.3-macos-universal.pkg",
            "cww-v1.2.3-macos-universal.tar.gz", "cww-v1.2.3-x86_64-pc-windows-msvc.msi",
            "cww-v1.2.3-aarch64-pc-windows-msvc.msi", "cww-app-v1.2.3-x86_64-unknown-linux-gnu.tar.gz",
            "cww-v1.2.3-x86_64-unknown-linux-musl.tar.gz", "chatwithwork-desktop_1.2.3_amd64.deb",
            "chatwithwork-desktop-1.2.3-1.aarch64.rpm", "chatwithwork-desktop-1.2.3-x86_64.AppImage",
            "chatwithwork-desktop-1.2.3-x86_64.flatpak", "cww-installer.sh",
            "checksums.txt",
        ]

        def named(*options):
            folder = self.work / ("names" + "".join(options))
            folder.mkdir()
            for name in built:
                (folder / name).write_text(name)
            result = run("bash", str(ROOT / "packaging/release-names.sh"), str(folder), "v1.2.3", *options)
            self.assertEqual(result.returncode, 0, result.stderr)
            return {p.name: p.read_text() for p in folder.iterdir()}

        plain = named()
        self.assertEqual(sorted(plain), sorted([
            "Chat-with-Work-Desktop-1.2.3-macOS-universal.dmg", "Chat-with-Work-Desktop-1.2.3-macOS-universal.pkg",
            "Chat-with-Work-Desktop-1.2.3-macOS-universal.tar.gz", "Chat-with-Work-Desktop-1.2.3-Windows-x64.msi",
            "Chat-with-Work-Desktop-1.2.3-Windows-arm64.msi", "Chat-with-Work-Desktop-1.2.3-Linux-x86_64.tar.gz",
            "Chat-with-Work-Desktop-1.2.3-Linux-x86_64-terminal-only.tar.gz",
            "Chat-with-Work-Desktop-1.2.3-Linux-x86_64.deb", "Chat-with-Work-Desktop-1.2.3-Linux-aarch64.rpm",
            "Chat-with-Work-Desktop-1.2.3-Linux-x86_64.AppImage", "Chat-with-Work-Desktop-1.2.3-Linux-x86_64.flatpak",
            "Chat-with-Work-Desktop-install.sh", "checksums.txt",
        ]))
        self.assertEqual(plain["Chat-with-Work-Desktop-1.2.3-Windows-x64.msi"], "cww-v1.2.3-x86_64-pc-windows-msvc.msi")

        everything = named("--stable", "--legacy")
        # What installed apps (0.19.0 and older) look for stays.
        for old in ("chat-with-work-v1.2.3-macos-universal.dmg", "cww-v1.2.3-macos-universal.pkg",
                    "cww-v1.2.3-x86_64-pc-windows-msvc.msi", "cww-v1.2.3-aarch64-pc-windows-msvc.msi",
                    "chatwithwork-desktop-1.2.3-x86_64.AppImage", "chatwithwork-desktop_1.2.3_amd64.deb",
                    "chatwithwork-desktop-1.2.3-1.aarch64.rpm", "chatwithwork-desktop-1.2.3-x86_64.flatpak",
                    "cww-app-v1.2.3-x86_64-unknown-linux-gnu.tar.gz", "cww-installer.sh"):
            self.assertIn(old, everything)
        # Nothing reads the old names of the other archives.
        for gone in ("cww-v1.2.3-macos-universal.tar.gz", "cww-v1.2.3-x86_64-unknown-linux-musl.tar.gz"):
            self.assertNotIn(gone, everything)
        # releases/latest/download/<name> for each download people pick.
        for stable, source in (("Chat-with-Work-Desktop-macOS-universal.dmg", "chat-with-work-v1.2.3-macos-universal.dmg"),
                               ("Chat-with-Work-Desktop-Windows-x64.msi", "cww-v1.2.3-x86_64-pc-windows-msvc.msi"),
                               ("Chat-with-Work-Desktop-Windows-arm64.msi", "cww-v1.2.3-aarch64-pc-windows-msvc.msi"),
                               ("Chat-with-Work-Desktop-Linux-x86_64.AppImage", "chatwithwork-desktop-1.2.3-x86_64.AppImage"),
                               ("Chat-with-Work-Desktop-Linux-x86_64.deb", "chatwithwork-desktop_1.2.3_amd64.deb"),
                               ("Chat-with-Work-Desktop-Linux-aarch64.rpm", "chatwithwork-desktop-1.2.3-1.aarch64.rpm")):
            self.assertEqual(everything[stable], source)
        self.assertNotIn("Chat-with-Work-Desktop-macOS-universal.pkg", everything)

    def test_installer_reports_failed_service_setup_without_failing_install(self):
        result, install, _ = self.installer(daemon_exit=1)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue((install / "cww-app").is_file())
        self.assertIn("could not be started", result.stdout)
        self.assertIn("daemon install", result.stdout)
        self.assertIn("daemon run", result.stdout)

    def test_upgrade_replaces_engine_tree_without_retaining_removed_modules(self):
        (engine_package.resolve(self.engine) / "node_modules/obsolete.js").write_text("old code")
        engine_package.refresh(self.engine)
        result, install, _ = self.installer()
        self.assertEqual(result.returncode, 0, result.stderr)
        previous = engine_package.resolve(install / "browser-engine")
        (engine_package.resolve(self.engine) / "node_modules/obsolete.js").unlink()
        engine_package.refresh(self.engine)
        result, _, _ = self.installer()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertFalse((engine_package.resolve(install / "browser-engine") / "node_modules/obsolete.js").exists())
        self.assertFalse(previous.exists())
        engine_package.validate(install / "browser-engine")

    def test_failed_restart_retains_previous_immutable_payload_without_mixing_files(self):
        result, install, _ = self.installer()
        self.assertEqual(result.returncode, 0, result.stderr)
        previous = engine_package.resolve(install / "browser-engine")
        original = (previous / "entry.mjs").read_bytes()
        (engine_package.resolve(self.engine) / "entry.mjs").write_text("new code")
        engine_package.refresh(self.engine)
        result, _, _ = self.installer(daemon_exit=1)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertNotEqual(previous, engine_package.resolve(install / "browser-engine"))
        self.assertEqual((previous / "entry.mjs").read_bytes(), original)
        engine_package.validate_payload(previous)
        engine_package.validate(install / "browser-engine")

    def test_installer_changes_nothing_off_linux_and_points_at_the_download(self):
        # The one line is for Linux. A Mac or Windows downloads the app.
        for system, name in (("Darwin", "Mac"), ("MINGW64_NT-10.0", "Windows"), ("FreeBSD", "Mac and Windows")):
            mocks = self.work / f"mocks-{system}"
            executable(mocks / "uname", f'#!/bin/sh\necho {system}\n')
            home = self.work / f"home-{system}"
            home.mkdir()
            result = run("sh", str(ROOT / "packaging/install.sh"), env=dict(self.env,
                PATH=f"{mocks}:{os.environ['PATH']}", HOME=str(home),
                XDG_CACHE_HOME=str(home / ".cache"), XDG_DATA_HOME=str(home / ".local/share")))
            self.assertNotEqual(result.returncode, 0, system)
            self.assertIn("this installer is for Linux", result.stderr)
            self.assertIn(name, result.stderr)
            self.assertIn("https://chatwithwork.com/desktop-app", result.stderr)
            self.assertIn("Nothing was changed.", result.stderr)
            self.assertEqual(list(home.iterdir()), [], system)

    def test_windows_fragment_includes_every_file_and_stable_user_components(self):
        from xml.etree import ElementTree
        first, second = self.work / "first.wxs", self.work / "second.wxs"
        for output in (first, second):
            result = run("python3", str(ROOT / "packaging/windows/engine-fragment.py"), str(self.engine), str(output), str(output.with_suffix(".files")))
            self.assertEqual(result.returncode, 0, result.stderr)
        document = ElementTree.parse(first)
        again = ElementTree.parse(second)
        # Staging paths differ; component identities and installed names do not.
        for tree in (document, again):
            for item in tree.iter("{http://wixtoolset.org/schemas/v4/wxs}File"):
                item.set("Source", str(first.with_suffix(".files") / Path(item.get("Source")).name))
        self.assertEqual(ElementTree.tostring(document.getroot()), ElementTree.tostring(again.getroot()))
        ns = {"w": "http://wixtoolset.org/schemas/v4/wxs"}
        directory = document.find(".//w:DirectoryRef", ns)
        self.assertEqual(directory.get("Id"), "ProgramsFolder")
        self.assertEqual(directory.find("w:Directory", ns).get("Name"), "CwwBE")
        # The helper stays in the Known Folder even with INSTALLFOLDER=D:\Custom.
        self.assertNotIn("INSTALLFOLDER", first.read_text())
        components = document.findall(".//w:Component", ns)
        expected = set(engine_package.inventory(self.engine))
        reconstructed = self.work / "reconstructed"
        def install_files(node, destination):
            if node.tag == f"{{{ns['w']}}}Directory":
                destination /= node.get("Name")
            elif node.tag == f"{{{ns['w']}}}File":
                destination.mkdir(parents=True, exist_ok=True)
                source = Path(node.get("Source"))
                self.assertEqual(source.parent, first.with_suffix(".files"))
                self.assertLessEqual(len(str(source)), 259)
                shutil.copyfile(source, destination / node.get("Name"))
            for child in node:
                install_files(child, destination)
        install_files(directory, reconstructed)
        installed = reconstructed / "CwwBE"
        self.assertEqual(set(engine_package.inventory(installed)), expected)
        self.assertEqual(engine_package.inventory(installed), engine_package.inventory(self.engine))
        engine_package.validate(installed)
        for component in components:
            key = component.find("w:RegistryValue", ns)
            self.assertEqual((key.get("Root"), key.get("KeyPath")), ("HKCU", "yes"))

    def test_windows_packaging_refuses_paths_that_would_fail_in_long_profiles(self):
        payload = engine_package.resolve(self.engine)
        (payload / ("x" * 140)).write_text("a future long dependency")
        engine_package.refresh(self.engine)
        result = run("python3", str(ROOT / "packaging/windows/engine-fragment.py"), str(self.engine), str(self.work / "engine.wxs"), str(self.work / "engine.files"))
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("MSI path limits", result.stderr)

    def test_windows_cabinet_staging_flattens_long_build_paths_without_changing_sources(self):
        from xml.etree import ElementTree
        source = self.work / ("a" * 80) / ("b" * 80) / "browser-engine"
        shutil.copytree(self.engine, source)
        before = engine_package.inventory(source)
        self.assertTrue(any(len(str(path)) > 259 for path in source.rglob("*") if path.is_file()))
        output, cabinet = self.work / "engine.wxs", self.work / "flat"
        result = run("python3", str(ROOT / "packaging/windows/engine-fragment.py"), str(source), str(output), str(cabinet))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(engine_package.inventory(source), before)
        files = ElementTree.parse(output).findall(".//{http://wixtoolset.org/schemas/v4/wxs}File")
        self.assertEqual(len(files), len(before))
        for item in files:
            staged = Path(item.get("Source"))
            self.assertEqual(staged.parent, cabinet)
            self.assertLessEqual(len(str(staged)), 259)
            self.assertEqual(staged.name, item.get("Id"))
        self.assertCountEqual((hashlib.sha256(path.read_bytes()).hexdigest() for path in cabinet.iterdir()), before.values())

    def test_windows_cabinet_staging_refuses_overlong_temporary_directory(self):
        cabinet = self.work / ("x" * 200)
        result = run("python3", str(ROOT / "packaging/windows/engine-fragment.py"), str(self.engine), str(self.work / "engine.wxs"), str(cabinet))
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("cabinet source directory is too long", result.stderr)
        self.assertFalse(cabinet.exists())

    def test_root_installer_does_not_register_a_root_daemon(self):
        result, _, _ = self.installer(uid="0")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertFalse((self.work / "calls").exists())
        self.assertIn("without sudo", result.stdout)

    def test_bad_checksum_does_not_install_or_start_anything(self):
        result, install, data = self.installer(corrupt=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("checksum mismatch", result.stderr)
        self.assertFalse(install.exists())
        self.assertFalse(data.exists())
        self.assertFalse((self.work / "calls").exists())

    def test_launcher_handles_spaces_and_desktop_reserved_characters(self):
        result, install, data = self.installer(unusual_path=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        entry = (data / "applications/cww-app.desktop").read_text()
        # First decode Desktop Entry string escapes, then quoted Exec escapes
        # and percent field codes. The result must be precisely the binary path.
        command = next(line[5:] for line in entry.splitlines() if line.startswith("Exec="))
        command = command.replace("\\\\", "\\")
        self.assertTrue(command.endswith(' %u'))
        command = command.removesuffix(' %u')
        self.assertTrue(command.startswith('"') and command.endswith('"'))
        command = command[1:-1]
        for char in ('"', '`', '$', '\\'):
            command = command.replace("\\" + char, char)
        self.assertEqual(command.replace("%%", "%"), str(install / "cww-app"))

    def test_every_place_names_the_same_macos_minimum(self):
        # The bundled Node runtime sets the minimum (Node 26: macOS 13.5).
        # A build, installer or listing that allows an older macOS installs an
        # app whose browser engine can't start.
        import tomllib
        cargo = tomllib.loads((ROOT / ".cargo/config.toml").read_text())
        minimum = cargo["env"]["MACOSX_DEPLOYMENT_TARGET"]
        self.assertEqual(minimum, "13.5")

        plist = plistlib.loads((ROOT / "packaging/macos/Info.plist").read_bytes())
        self.assertEqual(plist["LSMinimumSystemVersion"], minimum)

        from xml.etree import ElementTree
        distribution = ElementTree.parse(ROOT / "packaging/macos/distribution.xml").getroot()
        self.assertEqual(distribution.find(".//allowed-os-versions/os-version").get("min"), minimum)

        # Homebrew names macOS by release: 13 is Ventura.
        cask = (ROOT / "packaging/homebrew/chat-with-work.rb.in").read_text()
        self.assertIn('depends_on macos: ">= :ventura"', cask)
        formula = (ROOT / "packaging/homebrew/cww.rb.in").read_text()
        self.assertIn("depends_on macos: :ventura", formula)

        install = (ROOT / "docs/install.md").read_text(encoding="utf-8")
        self.assertIn(f"| macOS {minimum} or later |", install)

    def test_every_platform_registers_the_same_link_schemes(self):
        source = (ROOT / "app/src/links.rs").read_text()
        schemes = re.search(r'pub const SCHEMES: \[&str; 3\] = \[(.+?)\]', source).group(1)
        schemes = re.findall(r'"([a-z-]+)"', schemes)
        self.assertEqual(schemes, ["chatwithwork", "cww-staging", "cww-dev"])

        entry = (ROOT / "packaging/linux/cww-app.desktop").read_text()
        self.assertIn("Exec=cww-app %u\n", entry)
        mime = next(line[9:] for line in entry.splitlines() if line.startswith("MimeType="))
        self.assertEqual(mime, "".join(f"x-scheme-handler/{s};" for s in schemes))

        plist = plistlib.loads((ROOT / "packaging/macos/Info.plist").read_bytes())
        self.assertEqual(plist["CFBundleURLTypes"][0]["CFBundleURLSchemes"], schemes)

        from xml.etree import ElementTree
        wxs = ElementTree.parse(ROOT / "packaging/windows/cww.wxs").getroot()
        ns = {"w": "http://wixtoolset.org/schemas/v4/wxs"}
        keys = [k.get("Key") for k in wxs.iterfind(".//w:RegistryKey", ns)
                if k.get("Key").startswith("Software\\Classes\\")]
        self.assertEqual(keys, [f"Software\\Classes\\{s}" for s in schemes])
        for key in wxs.iterfind(".//w:RegistryKey", ns):
            values = {(v.get("Name"), v.get("Key")): v.get("Value") for v in key}
            self.assertEqual(values[("URL Protocol", None)], "")
            self.assertEqual(values[(None, "shell\\open\\command")], '"[#CwwAppExe]" "%1"')

    def test_linux_postinstall_and_arch_upgrade_explain_per_user_startup(self):
        for command in (("sh", str(ROOT / "packaging/linux/postinstall.sh")),
                        ("bash", "-ec", 'source "$1"; post_upgrade', "test",
                         str(ROOT / "packaging/arch/cww.install"))):
            result = run(*command)
            self.assertEqual(result.returncode, 0, result.stderr)
            for text in ("applications menu", "without sudo", "cww daemon install",
                         "systemctl --user restart", "cww daemon run"):
                self.assertIn(text, result.stdout)


    def test_windows_install_instructions_work_before_winget_has_the_package(self):
        # ChatWithWork.Desktop is waiting for review in microsoft/winget-pkgs;
        # until packaging/winget/PUBLISHED exists, no install instruction
        # may offer `winget install`, and each names a download that works.
        if (ROOT / "packaging/winget/PUBLISHED").exists():
            self.skipTest("the WinGet package is published")
        for path in ("README.md", "docs/install.md", "packaging/release-notes/TEMPLATE.md"):
            text = (ROOT / path).read_text(encoding="utf-8")
            self.assertTrue([line for line in text.splitlines() if line.startswith("| Windows")], path)
            self.assertNotIn("winget install", text, path)
            self.assertNotIn("`winget upgrade`", text, path)
        install = (ROOT / "docs/install.md").read_text(encoding="utf-8")
        row = next(line for line in install.splitlines() if line.startswith("| Windows 10 and 11"))
        self.assertIn("releases/latest", row)
        # Windows downloads the MSI: there is no command-line installer for it.
        for path in ("README.md", "docs/install.md", "PACKAGING.md"):
            text = (ROOT / path).read_text(encoding="utf-8")
            self.assertNotIn("Chat-with-Work-Desktop-install.ps1", text, path)
            self.assertNotIn("chatwithwork.com/install.ps1", text, path)
            self.assertNotIn("irm ", text, path)
        self.assertIn("winget-pkgs/pull/460095", install)

    def test_readme_names_the_windows_that_runs_commands(self):
        # Commands need a BaseContainer: Windows 11 24H2 with its August 2026
        # update or later (docs/commands.md). Every mention says so.
        found = False
        for path in ("README.md", "docs/install.md", "docs/tools.md", "docs/threat-model.md"):
            text = (ROOT / path).read_text(encoding="utf-8")
            for mention in re.finditer(r"Windows 11 24H2", text):
                found = True
                self.assertIn("August 2026 update", text[mention.start():mention.start() + 80], path)
        self.assertTrue(found)

    def test_installer_source_is_well_formed_and_purges_only_on_uninstall(self):
        from xml.etree import ElementTree
        wxs = ElementTree.parse(ROOT / "packaging/windows/cww.wxs").getroot()
        ns = {"w": "http://wixtoolset.org/schemas/v4/wxs", "u": "http://wixtoolset.org/schemas/v4/wxs/util"}
        actions = {c.get("Action"): c.get("Condition") for c in wxs.iterfind(".//w:Custom", ns)}
        self.assertIn("NOT UPGRADINGPRODUCTCODE", actions["PurgeDaemon"])
        self.assertNotIn("NOT", actions["UnregisterDaemon"])
        close = wxs.find(".//u:CloseApplication", ns)
        self.assertEqual(close.get("Target"), "cww-app.exe")

    def repository_installer(self, os_release, *args, glibc="2.41", served=None, pacman="", daemon_exit=0,
                             ostree=False, extra_env=None, before=None):
        """Run packaging/install.sh's Linux path with stand-ins for sudo and the package managers."""
        mocks = self.work / "repo-mocks"
        calls = self.work / "repo-calls"
        if calls.exists():
            calls.unlink()
        served = served or ROOT / "packaging/testdata"
        # Every download comes from the folder of served files, by name.
        executable(mocks / "curl", '''#!/bin/sh
while [ "$#" -gt 0 ]; do
  case "$1" in https://*) name=${1##*/};; -o) shift; output=$1;; esac
  shift
done
[ -f "$TEST_SERVED/$name" ] || exit 22
cp "$TEST_SERVED/$name" "$output"
''')
        executable(mocks / "uname", '#!/bin/sh\ncase "$1" in -s) echo Linux;; -m) echo x86_64;; esac\n')
        executable(mocks / "id", "#!/bin/sh\necho 1000\n")
        # sudo records what it would run as root, and runs nothing.
        for tool in ("sudo", "apt-get", "dnf", "zypper", "rpm"):
            executable(mocks / tool, f'#!/bin/sh\necho "{tool} $*" >> "$TEST_REPO_CALLS"\n')
        executable(mocks / "pacman", f'#!/bin/sh\necho "pacman $*" >> "$TEST_REPO_CALLS"\n{pacman}\nexit 1\n')
        # The system's own files, never this computer's: the package's cww
        # (a stand-in that records what it's asked) and the image-based
        # system's marker.
        root = self.work / "root"
        if root.exists():
            shutil.rmtree(root)
        executable(root / "usr/bin/cww", '#!/bin/sh\necho "cww $*" >> "$TEST_REPO_CALLS"\n'
                   f'[ "$1" = --version ] && echo "cww 0.0.0"\nexit {daemon_exit}\n')
        if ostree:
            (root / "run").mkdir()
            (root / "run/ostree-booted").touch()
        if before:
            before(root)
        release = self.work / "os-release"
        release.write_text(os_release)
        home = self.work / "home"
        home.mkdir(exist_ok=True)
        env = dict(self.env, PATH=f"{mocks}:{os.environ['PATH']}", HOME=str(home),
                   XDG_DATA_HOME=str(home / ".local/share"), XDG_CACHE_HOME=str(self.work / "cache"),
                   CWW_OS_RELEASE=str(release), CWW_GLIBC=glibc, CWW_ROOT=str(root), TEST_SERVED=str(served),
                   TEST_REPO_CALLS=str(calls))
        for name in ("CWW_VERSION", "CWW_DOWNLOAD_BASE", "CWW_INSTALL_DIR", "CWW_PKGS_URL", "CWW_PACKAGE"):
            env.pop(name, None)
        env.update(extra_env or {})
        result = run("sh", str(ROOT / "packaging/install.sh"), *args, env=env)
        return result, calls.read_text().splitlines() if calls.exists() else [], home

    DEBIAN = 'PRETTY_NAME="Debian GNU/Linux 13 (trixie)"\nID=debian\n'

    def test_installer_adds_the_repository_on_each_covered_distribution(self):
        for os_release, manager, line in (
            (self.DEBIAN, "apt", "/etc/apt/sources.list.d/plenty.sources"),
            ('PRETTY_NAME="Ubuntu 24.04 LTS"\nID=ubuntu\nID_LIKE=debian\n', "apt", "URIs: https://pkgs.plenty.is/apt"),
            ('PRETTY_NAME="Fedora Linux 43"\nID=fedora\n', "dnf", "/etc/yum.repos.d/plenty.repo"),
            ('PRETTY_NAME="openSUSE Tumbleweed"\nID="opensuse-tumbleweed"\nID_LIKE="opensuse suse"\n', "zypper", "/etc/zypp/repos.d/plenty.repo"),
            ('PRETTY_NAME="Arch Linux"\nID=arch\n', "pacman", "pacman-key --lsign-key B0B95BF2B3E883399AD408210F7B5D50F63E25E8"),
            ('PRETTY_NAME="EndeavourOS"\nID=endeavouros\nID_LIKE=arch\n', "pacman", "https://pkgs.plenty.is/arch/plenty.asc"),
        ):
            with self.subTest(manager=manager, os_release=os_release.splitlines()[0]):
                result, calls, _ = self.repository_installer(os_release, "--dry-run")
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertIn(f"with {manager}", result.stdout)
                self.assertIn(line, result.stdout)
                self.assertIn("check that the key's fingerprint is B0B95BF2B3E883399AD408210F7B5D50F63E25E8", result.stdout)
                self.assertIn("chatwithwork-desktop", result.stdout)
                self.assertIn("/usr/bin/cww daemon install", result.stdout)
                self.assertIn("Dry run: nothing changed.", result.stdout)
                # Only pacman's own questions about what's installed run.
                self.assertFalse([c for c in calls if not c.startswith("pacman -Q")], calls)

    def test_installer_falls_back_to_the_archive_where_the_repository_does_not_reach(self):
        for os_release, glibc, why, archive in (
            ('PRETTY_NAME="Rocky Linux 10"\nID=rocky\nID_LIKE="rhel centos fedora"\n', "2.39",
             "Red Hat Enterprise Linux", "Linux-x86_64.tar.gz"),
            ('PRETTY_NAME="Debian GNU/Linux 12"\nID=debian\n', "2.36", "needs glibc 2.39", "terminal-only"),
            ('PRETTY_NAME="Alpine Linux"\nID=alpine\n', "", "another C library", "terminal-only"),
            ('PRETTY_NAME="Void Linux"\nID=void\n', "2.41", "Debian, Ubuntu, Fedora, openSUSE and Arch", "Linux-x86_64.tar.gz"),
            ('PRETTY_NAME="Fedora Linux 43 (Silverblue)"\nID=fedora\n', "2.41", "image-based", "Linux-x86_64.tar.gz"),
        ):
            with self.subTest(os_release=os_release.splitlines()[0]):
                result, calls, _ = self.repository_installer(os_release, "--dry-run", glibc=glibc,
                                                             ostree="Silverblue" in os_release)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertIn(why, result.stdout)
                self.assertIn("won't update through your package manager", result.stdout)
                self.assertIn(archive, result.stdout)
                self.assertNotIn("pkgs.plenty.is", result.stdout)
                self.assertEqual(calls, [])

    def test_installer_refuses_a_repository_key_with_another_fingerprint(self):
        served = self.work / "served"
        served.mkdir()
        gnupg = self.work / "gnupg"
        gnupg.mkdir(mode=0o700)
        made = run("gpg", "--homedir", str(gnupg), "--batch", "--passphrase", "", "--quick-gen-key",
                   "Someone else <else@example.invalid>", "ed25519", "sign", "never")
        self.assertEqual(made.returncode, 0, made.stderr)
        exported = subprocess.run(["gpg", "--homedir", str(gnupg), "--export"], capture_output=True, check=True)
        (served / "plenty.gpg").write_bytes(exported.stdout)
        result, calls, _ = self.repository_installer(self.DEBIAN, served=served)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("isn't the one Chat with Work Desktop expects", result.stderr)
        self.assertIn("Nothing was trusted or installed", result.stderr)
        self.assertEqual(calls, [])

    def test_installer_trusts_the_pinned_key_then_installs_and_replaces_an_earlier_file_install(self):
        home = self.work / "home"
        old = home / ".local/bin"
        old.mkdir(parents=True)
        for name in ("cww", "cww-app"):
            executable(old / name, "#!/bin/sh\n")
        (old / "browser-engine").mkdir()
        (old / "browser-engine/current.json").write_text("{}")
        executable(old / "someone-elses-tool", "#!/bin/sh\n")
        applications = home / ".local/share/applications"
        applications.mkdir(parents=True)
        (applications / "cww-app.desktop").write_text(f'[Desktop Entry]\nExec="{old}/cww-app" %u\n')
        result, calls, _ = self.repository_installer(self.DEBIAN)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("Added https://pkgs.plenty.is, its signing key checked (B0B9...25E8)", result.stdout)
        self.assertIn("sudo may ask for your password", result.stdout)
        self.assertIn("sudo env DEBIAN_FRONTEND=noninteractive apt-get install -y chatwithwork-desktop", calls)
        self.assertTrue(any(c.endswith("/etc/apt/keyrings/plenty.gpg") for c in calls), calls)
        self.assertTrue(any(c.endswith("/etc/apt/sources.list.d/plenty.sources") for c in calls), calls)
        self.assertIn("cww daemon install", calls)
        for name in ("cww", "cww-app", "browser-engine"):
            self.assertFalse((old / name).exists(), name)
        self.assertTrue((old / "someone-elses-tool").exists())
        self.assertFalse((applications / "cww-app.desktop").exists())

    def earlier_file_install(self):
        home = self.work / "home"
        old = home / ".local/bin"
        old.mkdir(parents=True)
        executable(old / "cww", "#!/bin/sh\n")
        return home, old

    def test_installer_finds_the_earlier_copy_in_a_folder_the_launcher_had_to_quote(self):
        home = self.work / "home"
        old = home / "bin%tools$x"
        old.mkdir(parents=True)
        executable(old / "cww", "#!/bin/sh\n")
        applications = home / ".local/share/applications"
        applications.mkdir(parents=True)
        quoted = str(old).replace("%", "%%").replace("$", "\\\\$")
        (applications / "cww-app.desktop").write_text(f'[Desktop Entry]\nExec="{quoted}/cww"\n')
        result, _, _ = self.repository_installer(self.DEBIAN)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertFalse((old / "cww").exists())
        self.assertFalse((applications / "cww-app.desktop").exists())

    def test_installer_keeps_the_earlier_copy_while_the_agent_does_not_start_from_the_package(self):
        home, old = self.earlier_file_install()
        applications = home / ".local/share/applications"
        applications.mkdir(parents=True)
        (applications / "cww-app.desktop").write_text(f'[Desktop Entry]\nExec="{old}/cww"\n')
        result, calls, _ = self.repository_installer(self.DEBIAN, daemon_exit=1)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("cww daemon install", calls)
        self.assertIn("stays until then", result.stdout)
        self.assertTrue((old / "cww").exists())
        self.assertTrue((applications / "cww-app.desktop").exists())

    def test_installer_removes_no_cww_its_launcher_does_not_name(self):
        home, old = self.earlier_file_install()
        result, _, _ = self.repository_installer(self.DEBIAN)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue((old / "cww").exists())
        self.assertIn(f'rm "{old}/cww"', result.stdout)

    def test_installer_installing_another_app_leaves_chat_with_works_copy_alone(self):
        home, old = self.earlier_file_install()
        applications = home / ".local/share/applications"
        applications.mkdir(parents=True)
        (applications / "cww-app.desktop").write_text(f'[Desktop Entry]\nExec="{old}/cww"\n')
        result, calls, _ = self.repository_installer(self.DEBIAN, extra_env={"CWW_PACKAGE": "zapfast"})
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("sudo env DEBIAN_FRONTEND=noninteractive apt-get install -y zapfast", calls)
        self.assertTrue((old / "cww").exists())

    def test_installer_leaves_an_aur_install_with_the_aur(self):
        result, calls, _ = self.repository_installer('PRETTY_NAME="Arch Linux"\nID=arch\n',
                                                     pacman='[ "$1 $2" = "-Qq chatwithwork-desktop-bin" ] && exit 0')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("installed from the AUR (chatwithwork-desktop-bin)", result.stdout)
        self.assertIn("Nothing changed", result.stdout)
        self.assertFalse(any(c.startswith("sudo") for c in calls), calls)

    def test_installer_keeps_a_plenty_section_that_requires_signatures_however_it_is_spaced(self):
        def conf(root):
            (root / "etc").mkdir(parents=True, exist_ok=True)
            (root / "etc/pacman.conf").write_text("[options]\n\n[plenty]\nSigLevel =\tRequired\nServer = https://pkgs.plenty.is/arch/$arch\n")
        served = self.work / "served-arch"
        served.mkdir(exist_ok=True)
        shutil.copy(ROOT / "packaging/testdata/plenty.gpg", served / "plenty.asc")
        result, calls, _ = self.repository_installer('PRETTY_NAME="Arch Linux"\nID=arch\n', before=conf,
                                                     served=served)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertNotIn("append to", result.stdout)

    def test_installer_refuses_a_plenty_section_that_does_not_require_signatures(self):
        def conf(root):
            (root / "etc").mkdir(parents=True, exist_ok=True)
            (root / "etc/pacman.conf").write_text("[options]\n\n[plenty]\nSigLevel = Never\nServer = https://pkgs.plenty.is/arch/$arch\n")
        served = self.work / "served-arch"
        served.mkdir(exist_ok=True)
        # The pinned key, under the name the pacman repository serves it.
        shutil.copy(ROOT / "packaging/testdata/plenty.gpg", served / "plenty.asc")
        result, calls, _ = self.repository_installer('PRETTY_NAME="Arch Linux"\nID=arch\n', before=conf,
                                                     served=served)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("doesn't require signatures", result.stderr)
        self.assertFalse(any("-S" in c.split() or "-Syu" in c.split() for c in calls), calls)

    def test_installer_tells_the_aurs_source_build_from_plentys_package_by_its_url(self):
        arch = 'PRETTY_NAME="Arch Linux"\nID=arch\n'
        for url, from_aur in (("https://github.com/crmne/chatwithwork-desktop", True),
                              ("https://chatwithwork.com", False)):
            with self.subTest(url=url):
                pacman = f'[ "$1 $2" = "-Qi chatwithwork-desktop" ] && {{ echo "Name            : chatwithwork-desktop"; echo "URL             : {url}"; exit 0; }}'
                result, calls, _ = self.repository_installer(arch, "--dry-run", pacman=pacman)
                self.assertEqual(result.returncode, 0, result.stderr)
                if from_aur:
                    self.assertIn("installed from the AUR (chatwithwork-desktop)", result.stdout)
                else:
                    self.assertIn("with pacman", result.stdout)
                    self.assertIn("--needed --noconfirm chatwithwork-desktop", result.stdout)

if __name__ == "__main__":
    unittest.main()

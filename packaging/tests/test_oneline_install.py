"""Unit tests for docs/install.sh, the one-line installer.

The script is piped to `sh` exactly as `curl ... | sh` does. Every command it
could use for a side effect (curl, wget, sudo, dnf, apt, pacman, uname, getconf,
id, ldconfig, ldd) is a small shell fake on a private PATH that appends its argv
to a log; the rest of the PATH is a directory of symlinks to the host tools the
script needs, so a real dnf, apt, curl or sudo on the host can never be reached.

The macOS tests run on Linux the same way: uname says Darwin, the macOS tools
(sysctl, shasum, hdiutil, ditto, pgrep) are fakes, and VAAKORA_APPLICATIONS
moves /Applications into the test's scratch directory.
"""
import fcntl
import hashlib
import os
from pathlib import Path
import pty
import shutil
import subprocess
import tempfile
import termios
import unittest

from roots import ROOT, SCRATCH

SCRIPT = ROOT / "docs/install.sh"
SH = shutil.which("sh") or "/bin/sh"
LATEST = "https://github.com/jugrajsingh/vaakora/releases/latest/download"
PINNED = "https://github.com/jugrajsingh/vaakora/releases/download/v9.9.9"
ASSETS = {
    "rpm": "Vaakora-9.9.9-1.x86_64.rpm",
    "deb": "Vaakora_9.9.9_amd64.deb",
    "arch": "vaakora-9.9.9-1-x86_64.pkg.tar.zst",
    "appimage": "Vaakora_9.9.9_amd64.AppImage",
}
HOST_TOOLS = (
    "basename cat chmod cp cut dirname grep head install ls mkdir mktemp mv "
    "rm sed sha256sum stat tail tr true wc"
).split()

FAKE_CURL = """#!/bin/sh
echo "curl $*" >> "$FAKE_LOG"
url=
out=
while [ $# -gt 0 ]; do
  case $1 in
    -o) out=$2; shift 2 ;;
    -*) shift ;;
    *) url=$1; shift ;;
  esac
done
cp "$FAKE_RELEASE/${url##*/}" "$out" || exit 22
"""
FAKE_WGET = """#!/bin/sh
echo "wget $*" >> "$FAKE_LOG"
out=
url=
while [ $# -gt 0 ]; do
  case $1 in
    -qO) out=$2; shift 2 ;;
    -*) shift ;;
    *) url=$1; shift ;;
  esac
done
cp "$FAKE_RELEASE/${url##*/}" "$out" || exit 8
"""
FAKE_SUDO = """#!/bin/sh
echo "sudo $*" >> "$FAKE_LOG"
if [ "${1:-}" = -n ]; then
  if [ -n "${FAKE_SUDO_PASSWORD:-}" ]; then
    echo "sudo: a password is required" >&2
    exit 1
  fi
  shift
fi
exec "$@"
"""
FAKE_PM = """#!/bin/sh
echo "FAKE_NAME $*" >> "$FAKE_LOG"
if [ -t 0 ]; then echo tty >> "$FAKE_STDIN"; else echo notty >> "$FAKE_STDIN"; fi
for arg in "$@"; do
  case $arg in
    /*)
      [ -r "$arg" ] || exit 5
      stat -c %a "$(dirname "$arg")" >> "$FAKE_MODES"
      ;;
  esac
done
exit "${FAKE_PM_EXIT:-0}"
"""
FAKE_UNAME = """#!/bin/sh
echo "uname $*" >> "$FAKE_LOG"
case $1 in
  -m) echo "${FAKE_UNAME_M:-x86_64}" ;;
  *) echo "${FAKE_UNAME_S:-Linux}" ;;
esac
"""
FAKE_GETCONF = """#!/bin/sh
echo "getconf $*" >> "$FAKE_LOG"
[ -z "${FAKE_NO_GETCONF:-}" ] || exit 1
echo "glibc ${FAKE_GLIBC:-2.39}"
"""
FAKE_LDD = """#!/bin/sh
echo "ldd $*" >> "$FAKE_LOG"
echo "ldd (GNU libc) ${FAKE_GLIBC:-2.39}"
"""
FAKE_ID = """#!/bin/sh
echo "id $*" >> "$FAKE_LOG"
echo "${FAKE_UID:-1000}"
"""
FAKE_LDCONFIG = """#!/bin/sh
echo "ldconfig $*" >> "$FAKE_LOG"
echo "	libc.so.6 (libc6,x86-64) => /lib64/libc.so.6"
[ -n "${FAKE_NO_FUSE:-}" ] || echo "	libfuse.so.2 (libc6,x86-64) => /lib64/libfuse.so.2"
"""

DMGS = {
    "aarch64": "Vaakora_9.9.9_aarch64.dmg",
    "x64": "Vaakora_9.9.9_x64.dmg",
}
# Prints 1 on Apple Silicon, also inside a Rosetta shell; an Intel Mac has no such key.
FAKE_SYSCTL = """#!/bin/sh
echo "sysctl $*" >> "$FAKE_LOG"
if [ -z "${FAKE_ARM64:-}" ]; then
  echo "sysctl: unknown oid 'hw.optional.arm64'" >&2
  exit 1
fi
echo "$FAKE_ARM64"
"""
FAKE_SHASUM = """#!/bin/sh
echo "shasum $*" >> "$FAKE_LOG"
[ "$1" = -a ] && [ "$2" = 256 ] || exit 2
shift 2
exec "$FAKE_REAL_SHA256SUM" "$@"
"""
# attach puts a Vaakora.app holding the image's bytes at the mount point; detach takes it away.
# FAKE_DETACH_FAIL=once refuses a plain detach, =always refuses -force too.
FAKE_HDIUTIL = """#!/bin/sh
echo "hdiutil $*" >> "$FAKE_LOG"
if [ "$1" = detach ]; then
  case "${FAKE_DETACH_FAIL:-}:$2" in
    always:* | once:/*) exit 16 ;;
  esac
  [ "$2" != -force ] || shift
  rm -rf "$2/Vaakora.app"
  exit 0
fi
[ "$1" = attach ] || exit 0
shift
mount=
image=
while [ $# -gt 0 ]; do
  case $1 in
    -mountpoint) mount=$2; shift 2 ;;
    -*) shift ;;
    *) image=$1; shift ;;
  esac
done
mkdir -p "$mount/Vaakora.app/Contents/MacOS"
cp "$image" "$mount/Vaakora.app/Contents/MacOS/vaakora"
"""
FAKE_DITTO = """#!/bin/sh
echo "ditto $*" >> "$FAKE_LOG"
if [ -n "${FAKE_DITTO_FAIL:-}" ]; then
  mkdir -p "$2"
  echo partial > "$2/partial"
  exit 1
fi
# An interrupt part-way through the copy: the script's shell gets TERM while ditto runs.
if [ -n "${FAKE_DITTO_INTERRUPT:-}" ]; then
  mkdir -p "$2"
  echo partial > "$2/partial"
  kill -TERM "$PPID"
  exit 0
fi
cp -R "$1" "$2"
"""
# Refuses to move the new copy into place when FAKE_MV_FAIL is set.
FAKE_MV = """#!/bin/sh
echo "mv $*" >> "$FAKE_LOG"
case $1 in
  */.Vaakora.app.new) [ -z "${FAKE_MV_FAIL:-}" ] || exit 1 ;;
esac
exec "$FAKE_REAL_MV" "$@"
"""
# Refuses the one call whose arguments are FAKE_RM_REFUSE.
FAKE_RM = """#!/bin/sh
echo "rm $*" >> "$FAKE_LOG"
[ "$*" != "${FAKE_RM_REFUSE:-}" ] || exit 1
exec "$FAKE_REAL_RM" "$@"
"""
FAKE_LN = """#!/bin/sh
echo "ln $*" >> "$FAKE_LOG"
exec "$FAKE_REAL_LN" "$@"
"""
FAKE_PGREP = """#!/bin/sh
echo "pgrep $*" >> "$FAKE_LOG"
[ -n "${FAKE_RUNNING:-}" ]
"""
# Root can write anywhere: the directories named in FAKE_SUDO_UNLOCK are writable while the command runs.
FAKE_ROOT_SUDO = """#!/bin/sh
echo "sudo $*" >> "$FAKE_LOG"
[ "${1:-}" != -n ] || shift
for dir in $FAKE_SUDO_UNLOCK; do chmod u+w "$dir"; done
"$@"
status=$?
for dir in $FAKE_SUDO_UNLOCK; do chmod u-w "$dir"; done
exit "$status"
"""


class OnelineInstallTests(unittest.TestCase):
    def setUp(self) -> None:
        base = SCRATCH / "oneline-install"
        base.mkdir(parents=True, exist_ok=True)
        self.scratch = Path(tempfile.mkdtemp(dir=base))
        self.addCleanup(shutil.rmtree, self.scratch, ignore_errors=True)
        self.bin = self.scratch / "bin"
        self.tools = self.scratch / "tools"
        self.release = self.scratch / "release"
        self.home = self.scratch / "home"
        self.tmp = self.scratch / "tmp"
        for path in (self.bin, self.tools, self.release, self.home, self.tmp):
            path.mkdir()
        self.log = self.scratch / "calls.log"
        self.stdin_log = self.scratch / "stdin.log"
        self.modes = self.scratch / "modes.log"
        for path in (self.log, self.stdin_log, self.modes):
            path.touch()
        self.os_release = self.scratch / "os-release"
        self.ostree = self.scratch / "ostree-booted"
        for name in HOST_TOOLS:
            found = shutil.which(name)
            self.assertIsNotNone(found, name)
            (self.tools / name).symlink_to(found)
        for name, body in (
            ("curl", FAKE_CURL),
            ("wget", FAKE_WGET),
            ("sudo", FAKE_SUDO),
            ("uname", FAKE_UNAME),
            ("getconf", FAKE_GETCONF),
            ("ldd", FAKE_LDD),
            ("id", FAKE_ID),
            ("ldconfig", FAKE_LDCONFIG),
        ):
            self.fake(name, body)
        for name in ("dnf", "apt", "pacman"):
            self.fake(name, FAKE_PM.replace("FAKE_NAME", name))
        self.write_release()
        self.env = {
            "HOME": str(self.home),
            "PATH": f"{self.bin}:{self.tools}",
            "TMPDIR": str(self.tmp),
            "LANG": "C",
            "WAYLAND_DISPLAY": "wayland-0",
            "VAAKORA_OS_RELEASE": str(self.os_release),
            "VAAKORA_OSTREE_BOOTED": str(self.ostree),
            "FAKE_LOG": str(self.log),
            "FAKE_STDIN": str(self.stdin_log),
            "FAKE_MODES": str(self.modes),
            "FAKE_RELEASE": str(self.release),
        }

    def fake(self, name: str, body: str) -> None:
        path = self.bin / name
        path.write_text(body)
        path.chmod(0o755)

    def write_release(self, skip: str | None = None) -> None:
        sums = []
        for kind, name in ASSETS.items():
            data = f"fixture {name}\n".encode()
            (self.release / name).write_bytes(data)
            if kind != skip:
                sums.append(f"{hashlib.sha256(data).hexdigest()}  {name}\n")
        (self.release / "SHA256SUMS").write_text("".join(sums))

    def run_script(
        self,
        *args: str,
        os_release: str = "ID=fedora\n",
        extra: dict[str, str] | None = None,
        drop: tuple[str, ...] = (),
    ) -> subprocess.CompletedProcess[str]:
        self.os_release.write_text(os_release)
        env = {**self.env, **(extra or {})}
        for key in drop:
            env.pop(key, None)
        return subprocess.run(
            [SH, "-s", "--", *args],
            input=SCRIPT.read_text(),
            capture_output=True,
            text=True,
            env=env,
            start_new_session=True,
        )

    def calls(self) -> list[str]:
        return self.log.read_text().splitlines()

    def called(self, tool: str) -> list[str]:
        return [line for line in self.calls() if line.startswith(tool + " ")]

    def reset(self) -> None:
        self.log.write_text("")
        self.stdin_log.write_text("")
        self.modes.write_text("")
        shutil.rmtree(self.home / ".local", ignore_errors=True)

    def assert_installed(self, result: subprocess.CompletedProcess[str]) -> None:
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(result.stdout.splitlines()[-1].startswith("Vaakora is installed"), result.stdout)

    def assert_install_command(
        self,
        result: subprocess.CompletedProcess[str],
        kind: str,
        tool: str,
        flag: str,
        *,
        sudo: bool = True,
    ) -> None:
        self.assert_installed(result)
        verb = "-U" if tool == "pacman" else "install"
        prefix = f"{'sudo ' if sudo else ''}{tool} {verb} {self.tmp}/vaakora."
        matches = [line for line in self.calls() if line.startswith(prefix)]
        self.assertEqual(len(matches), 1, self.calls())
        self.assertTrue(matches[0].endswith(f"/{ASSETS[kind]} {flag}"), matches[0])
        if not sudo:
            self.assertEqual(self.called("sudo"), [])

    def assert_appimage(self, result: subprocess.CompletedProcess[str]) -> None:
        self.assert_installed(result)
        target = self.home / ".local/bin/vaakora"
        self.assertTrue(os.access(target, os.X_OK))
        self.assertEqual(target.read_text(), f"fixture {ASSETS['appimage']}\n")
        for tool in ("sudo", "dnf", "apt", "pacman"):
            self.assertEqual(self.called(tool), [], tool)

    def downloads(self) -> list[str]:
        return [token for line in self.called("curl") for token in line.split() if "://" in token]

    def test_fedora_installs_rpm_with_sudo_dnf(self) -> None:
        result = self.run_script()
        self.assert_install_command(result, "rpm", "dnf", "-y")
        self.assertIn("sudo dnf remove vaakora", result.stdout)

    def test_id_like_picks_format(self) -> None:
        cases = (
            ("linuxmint", 'ID=linuxmint\nID_LIKE="ubuntu debian"\n', ("deb", "apt", "-y")),
            ("nobara", "ID=nobara\nID_LIKE=fedora\n", ("rpm", "dnf", "-y")),
            ("rocky", 'ID="rocky"\nID_LIKE="rhel centos fedora"\n', ("rpm", "dnf", "-y")),
            ("manjaro", "ID=manjaro\nID_LIKE=arch\n", ("arch", "pacman", "--noconfirm")),
            ("opensuse-tumbleweed", 'ID=opensuse-tumbleweed\nID_LIKE="opensuse suse"\n', None),
            ("debian", "ID=debian\n", ("deb", "apt", "-y")),
            ("arch", "ID=arch\n", ("arch", "pacman", "--noconfirm")),
        )
        for name, os_release, expected in cases:
            with self.subTest(name):
                self.reset()
                result = self.run_script(os_release=os_release)
                if expected is None:
                    self.assert_appimage(result)
                else:
                    self.assert_install_command(result, *expected)

    def test_rpm_distribution_without_dnf_gets_appimage(self) -> None:
        (self.bin / "dnf").unlink()
        self.assert_appimage(self.run_script())

    def test_missing_package_manager_gets_appimage(self) -> None:
        cases = (
            ("apt", "ID=debian\n"),
            ("apt", 'ID=linuxmint\nID_LIKE="ubuntu debian"\n'),
            ("pacman", "ID=arch\n"),
            ("pacman", "ID=manjaro\nID_LIKE=arch\n"),
        )
        for tool, os_release in cases:
            with self.subTest(tool=tool, os_release=os_release):
                self.reset()
                (self.bin / tool).unlink(missing_ok=True)
                self.assert_appimage(self.run_script(os_release=os_release))

    def test_image_based_system_gets_appimage(self) -> None:
        self.ostree.touch()
        result = self.run_script()
        self.assert_appimage(result)
        self.assertIn("read-only root", result.stdout)
        self.ostree.unlink()
        self.reset()
        result = self.run_script(os_release="ID=steamos\nID_LIKE=arch\n")
        self.assert_appimage(result)
        self.assertIn("read-only root", result.stdout)

    def test_appimage_flag_forces_appimage(self) -> None:
        self.assert_appimage(self.run_script("--appimage"))

    def test_unknown_option_is_refused(self) -> None:
        result = self.run_script("--frobnicate")
        self.assertEqual(result.returncode, 1)
        self.assertIn("vaakora: ", result.stderr)
        self.assertEqual(self.called("curl"), [])

    def test_root_runs_without_sudo(self) -> None:
        (self.bin / "sudo").unlink()
        result = self.run_script(extra={"FAKE_UID": "0"})
        self.assert_install_command(result, "rpm", "dnf", "-y", sudo=False)

    def test_non_root_without_sudo_refuses_before_download(self) -> None:
        (self.bin / "sudo").unlink()
        result = self.run_script()
        self.assertEqual(result.returncode, 1)
        self.assertIn("vaakora: ", result.stderr)
        self.assertIn("sudo", result.stderr)
        self.assertEqual(self.called("curl"), [])

    def test_sudo_password_without_a_terminal_refuses_before_download(self) -> None:
        result = self.run_script(extra={"FAKE_SUDO_PASSWORD": "1"})
        self.assertEqual(result.returncode, 1)
        self.assertIn("vaakora: ", result.stderr)
        self.assertIn("needs a password", result.stderr)
        self.assertIn("no terminal", result.stderr)
        self.assertEqual(self.called("curl"), [])
        self.assertEqual(self.called("dnf"), [])
        self.assertIn("sudo -n true", self.calls())

    def test_default_url_is_latest(self) -> None:
        self.assert_installed(self.run_script())
        self.assertEqual(self.downloads(), [f"{LATEST}/SHA256SUMS", f"{LATEST}/{ASSETS['rpm']}"])

    def test_version_pins_release(self) -> None:
        self.assert_installed(self.run_script(extra={"VAAKORA_VERSION": "9.9.9"}))
        self.assertEqual(self.downloads(), [f"{PINNED}/SHA256SUMS", f"{PINNED}/{ASSETS['rpm']}"])

    def test_version_accepts_a_leading_v(self) -> None:
        self.assert_installed(self.run_script(extra={"VAAKORA_VERSION": "v9.9.9"}))
        self.assertEqual(
            self.downloads(), [f"{PINNED}/SHA256SUMS", f"{PINNED}/{ASSETS['rpm']}"]
        )

    def test_release_url_overrides(self) -> None:
        base = "https://mirror.example/vaakora"
        self.assert_installed(self.run_script(extra={"VAAKORA_RELEASE_URL": base, "VAAKORA_VERSION": "1.2.3"}))
        self.assertEqual(self.downloads(), [f"{base}/SHA256SUMS", f"{base}/{ASSETS['rpm']}"])

    def test_wget_used_without_curl(self) -> None:
        (self.bin / "curl").unlink()
        self.assert_installed(self.run_script())
        self.assertEqual(len(self.called("wget")), 2, self.calls())
        self.assertIn("-qO", self.called("wget")[0])

    def test_needs_curl_or_wget(self) -> None:
        (self.bin / "curl").unlink()
        (self.bin / "wget").unlink()
        result = self.run_script()
        self.assertEqual(result.returncode, 1)
        self.assertIn("vaakora: ", result.stderr)
        self.assertIn("needs curl or wget", result.stderr)

    def test_checksum_mismatch_refuses(self) -> None:
        (self.release / ASSETS["rpm"]).write_text("tampered\n")
        result = self.run_script()
        self.assertEqual(result.returncode, 1)
        self.assertIn("vaakora: ", result.stderr)
        self.assertIn("checksum", result.stderr)
        self.assertEqual(self.called("dnf"), [])
        self.assertEqual(self.called("sudo dnf"), [])

    def test_refuses_other_systems_and_non_x86_64_linux(self) -> None:
        result = self.run_script(extra={"FAKE_UNAME_S": "FreeBSD"})
        self.assertEqual(result.returncode, 1)
        self.assertIn("vaakora: FreeBSD is not supported", result.stderr)
        self.assertIn("https://github.com/jugrajsingh/vaakora#install", result.stderr)
        self.assertEqual(self.called("curl"), [])
        result = self.run_script(extra={"FAKE_UNAME_M": "aarch64"})
        self.assertEqual(result.returncode, 1)
        self.assertIn("vaakora: ", result.stderr)
        self.assertEqual(self.called("curl"), [])
        self.assert_installed(self.run_script(extra={"FAKE_UNAME_M": "amd64"}))

    def test_old_glibc_refused_before_download(self) -> None:
        result = self.run_script(extra={"FAKE_GLIBC": "2.34"})
        self.assertEqual(result.returncode, 1)
        self.assertIn("2.35", result.stderr)
        self.assertEqual(self.called("curl"), [])
        self.assert_installed(self.run_script(extra={"FAKE_GLIBC": "2.35"}))

    def test_glibc_falls_back_to_ldd(self) -> None:
        result = self.run_script(extra={"FAKE_NO_GETCONF": "1", "FAKE_GLIBC": "2.34"})
        self.assertEqual(result.returncode, 1)
        self.assertIn("2.35", result.stderr)
        self.assertEqual(len(self.called("ldd")), 1)
        self.assertEqual(self.called("curl"), [])
        self.reset()
        self.assert_installed(self.run_script(extra={"FAKE_NO_GETCONF": "1", "FAKE_GLIBC": "2.39"}))

    def test_no_session_warns_and_continues(self) -> None:
        result = self.run_script(drop=("WAYLAND_DISPLAY", "DISPLAY"))
        self.assert_installed(result)
        self.assertIn("desktop app", result.stdout + result.stderr)
        self.reset()
        result = self.run_script()
        self.assertNotIn("desktop app", result.stdout + result.stderr)

    def test_missing_sums_entry_refuses(self) -> None:
        self.write_release(skip="deb")
        result = self.run_script(os_release="ID=debian\n")
        self.assertEqual(result.returncode, 1)
        self.assertIn("vaakora: ", result.stderr)
        self.assertEqual(self.called("apt"), [])

    def test_duplicate_sums_entry_refuses(self) -> None:
        sums = self.release / "SHA256SUMS"
        extra = "0" * 64 + "  Vaakora-9.9.8-1.x86_64.rpm\n"
        sums.write_text(sums.read_text() + extra)
        result = self.run_script()
        self.assertEqual(result.returncode, 1)
        self.assertIn("vaakora: ", result.stderr)
        self.assertIn("more than one", result.stderr)
        self.assertEqual(self.called("dnf"), [])

    def test_unusable_sums_name_refuses(self) -> None:
        data = b"outside the temp dir\n"
        (self.release / "x.x86_64.rpm").write_bytes(data)
        line = f"{hashlib.sha256(data).hexdigest()}  ../x.x86_64.rpm\n"
        (self.release / "SHA256SUMS").write_text(line)
        result = self.run_script()
        self.assertEqual(result.returncode, 1)
        self.assertIn("vaakora: ", result.stderr)
        self.assertIn("unusable file name", result.stderr)
        self.assertEqual(self.called("dnf"), [])
        self.assertEqual(self.called("sudo dnf"), [])
        self.assertEqual(list(self.tmp.iterdir()), [])
        self.assertFalse((self.scratch / "x.x86_64.rpm").exists())

    def test_failed_package_manager_is_reported(self) -> None:
        result = self.run_script(extra={"FAKE_PM_EXIT": "1"})
        self.assertEqual(result.returncode, 1)
        self.assertIn("vaakora: ", result.stderr)
        self.assertNotIn("Vaakora is installed", result.stdout)

    def test_failed_package_manager_hints_at_refresh_and_appimage(self) -> None:
        cases = (
            ("ID=fedora\n", "dnf", "sudo dnf makecache --refresh"),
            ("ID=debian\n", "apt", "sudo apt update"),
            ("ID=arch\n", "pacman", "sudo pacman -Syu"),
        )
        for os_release, tool, refresh in cases:
            with self.subTest(tool):
                result = self.run_script(os_release=os_release, extra={"FAKE_PM_EXIT": "1"})
                self.assertEqual(result.returncode, 1)
                self.assertIn(f"vaakora: {tool} could not install", result.stderr)
                self.assertIn(f'"{refresh}"', result.stderr)
                self.assertIn("install.sh | sh -s -- --appimage", result.stderr)

    def test_closing_line_names_how_to_start_it(self) -> None:
        package = self.run_script()
        self.assert_installed(package)
        self.assertEqual(
            package.stdout.splitlines()[-1],
            "Vaakora is installed. Start it from your apps menu, or run: vaakora",
        )
        self.reset()
        appimage = self.run_script("--appimage")
        self.assert_installed(appimage)
        self.assertEqual(
            appimage.stdout.splitlines()[-1],
            "Vaakora is installed. Start it by running: ~/.local/bin/vaakora",
        )
        self.assertNotIn("apps menu", appimage.stdout)

    def test_package_directory_is_readable_by_the_apt_user(self) -> None:
        self.assert_installed(self.run_script(os_release="ID=ubuntu\n"))
        self.assertEqual(self.modes.read_text().split(), ["755"])

    def test_without_a_tty_the_package_manager_gets_no_stdin(self) -> None:
        self.assert_installed(self.run_script())
        self.assertEqual(self.stdin_log.read_text().split(), ["notty"])

    def test_with_a_tty_prompts_read_from_it(self) -> None:
        self.os_release.write_text("ID=fedora\n")
        master, slave = pty.openpty()
        self.addCleanup(os.close, master)
        self.addCleanup(os.close, slave)

        def controlling_tty() -> None:
            fcntl.ioctl(slave, termios.TIOCSCTTY, 0)

        # preexec_fn runs after setsid(), so the child can adopt the pty as its controlling terminal.
        result = subprocess.run(
            [SH, "-s", "--"],
            input=SCRIPT.read_text(),
            capture_output=True,
            text=True,
            env={**self.env, "FAKE_SUDO_PASSWORD": "1"},
            start_new_session=True,
            preexec_fn=controlling_tty,
        )
        self.assert_installed(result)
        install = [line for line in self.calls() if line.startswith("sudo dnf install ")]
        self.assertEqual(len(install), 1)
        self.assertFalse(install[0].endswith(" -y"), install[0])
        self.assertEqual(self.stdin_log.read_text().split(), ["tty"])
        self.assertNotIn("sudo -n true", self.calls())

    def test_appimage_hints_for_path_and_fuse(self) -> None:
        result = self.run_script("--appimage", extra={"FAKE_NO_FUSE": "1"})
        self.assert_installed(result)
        self.assertIn("not on your PATH", result.stdout)
        self.assertIn("FUSE 2", result.stdout)
        self.assertIn("rm ~/.local/bin/vaakora", result.stdout)
        self.reset()
        result = self.run_script("--appimage", extra={"PATH": f"{self.home}/.local/bin:{self.bin}:{self.tools}"})
        self.assert_installed(result)
        self.assertNotIn("not on your PATH", result.stdout)
        self.assertNotIn("FUSE 2", result.stdout)

    def test_truncated_script_has_no_side_effects(self) -> None:
        text = SCRIPT.read_text()
        lines = text.splitlines(keepends=True)
        self.assertEqual(lines[-1].strip(), 'main "$@"')
        data = text.encode()
        starts = [0]
        for line in lines[:-1]:
            starts.append(starts[-1] + len(line.encode()))
        self.os_release.write_text("ID=fedora\n")
        for start in starts:
            with self.subTest(prefix=start):
                subprocess.run([SH, "-s", "--"], input=data[:start], capture_output=True, env=self.env, start_new_session=True, check=False)
                self.assertEqual(self.calls(), [])
                self.assertEqual(list(self.tmp.iterdir()), [])
                self.assertFalse((self.home / ".local").exists())

    def test_temp_dir_removed(self) -> None:
        self.assert_installed(self.run_script())
        self.assertEqual(list(self.tmp.iterdir()), [])
        (self.release / ASSETS["rpm"]).write_text("tampered\n")
        self.assertEqual(self.run_script().returncode, 1)
        self.assertEqual(list(self.tmp.iterdir()), [])
        self.write_release()
        self.assertEqual(self.run_script(extra={"FAKE_PM_EXIT": "1"}).returncode, 1)
        self.assertEqual(list(self.tmp.iterdir()), [])

    # macOS. Each test starts with darwin_setup and runs the script with run_darwin.

    def darwin_setup(self, archs: tuple[str, ...] = ("aarch64", "x64")) -> None:
        self.apps = self.scratch / "Applications"
        self.app = self.apps / "Vaakora.app"
        self.staged = self.apps / ".Vaakora.app.new"
        self.aside = self.apps / ".Vaakora.app.old"
        self.link = self.home / ".local/bin/vaakora"
        self.apps.mkdir()
        # A Mac has no glibc to report and no sha256sum.
        for name in ("getconf", "ldd"):
            (self.bin / name).unlink()
        (self.tools / "sha256sum").unlink()
        for name, body in (
            ("sysctl", FAKE_SYSCTL),
            ("shasum", FAKE_SHASUM),
            ("hdiutil", FAKE_HDIUTIL),
            ("ditto", FAKE_DITTO),
            ("ln", FAKE_LN),
            ("pgrep", FAKE_PGREP),
        ):
            self.fake(name, body)
        sums = self.release / "SHA256SUMS"
        lines = [sums.read_text()]
        for arch in archs:
            data = f"fixture {DMGS[arch]}\n".encode()
            (self.release / DMGS[arch]).write_bytes(data)
            lines.append(f"{hashlib.sha256(data).hexdigest()}  {DMGS[arch]}\n")
        sums.write_text("".join(lines))

    def run_darwin(self, *args: str, extra: dict[str, str] | None = None) -> subprocess.CompletedProcess[str]:
        env = {
            "FAKE_UNAME_S": "Darwin",
            "FAKE_UNAME_M": "arm64",
            "FAKE_ARM64": "1",
            "FAKE_REAL_LN": shutil.which("ln") or "",
            "FAKE_REAL_MV": shutil.which("mv") or "",
            "FAKE_REAL_RM": shutil.which("rm") or "",
            "FAKE_REAL_SHA256SUM": shutil.which("sha256sum") or "",
            "VAAKORA_APPLICATIONS": str(self.apps),
            **(extra or {}),
        }
        return self.run_script(*args, extra=env, drop=("WAYLAND_DISPLAY",))

    def old_app(self) -> None:
        (self.app / "Contents/MacOS").mkdir(parents=True)
        (self.app / "Contents/MacOS/vaakora").write_text("old version\n")

    def lock(self, *paths: Path) -> str:
        for path in paths:
            path.chmod(0o555)
            self.addCleanup(path.chmod, 0o755)
        return " ".join(str(path) for path in paths)

    def assert_app(self, result: subprocess.CompletedProcess[str], arch: str) -> None:
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.downloads(), [f"{LATEST}/SHA256SUMS", f"{LATEST}/{DMGS[arch]}"])
        self.assertTrue((self.app / "Contents/MacOS/vaakora").is_file(), sorted(self.app.rglob("*")))
        self.assertEqual((self.app / "Contents/MacOS/vaakora").read_text(), f"fixture {DMGS[arch]}\n")
        self.assertFalse(self.staged.exists())

    def test_darwin_arm_installs_the_aarch64_dmg(self) -> None:
        self.darwin_setup()
        self.old_app()
        result = self.run_darwin()
        self.assert_app(result, "aarch64")
        self.assertEqual(self.called("sysctl"), ["sysctl -n hw.optional.arm64"])
        self.assertEqual(len(self.called("shasum -a 256 -c")), 1, self.calls())
        self.assertEqual(len(self.called("hdiutil")), 2, self.calls())
        attach, detach = self.called("hdiutil")
        self.assertRegex(
            attach,
            rf"^hdiutil attach -nobrowse -readonly -mountpoint {self.tmp}/vaakora\.\w+/mount \S+/{DMGS['aarch64']}$",
        )
        mount = attach.split()[5]
        self.assertEqual(detach, f"hdiutil detach {mount}")
        self.assertEqual(self.called("ditto"), [f"ditto {mount}/Vaakora.app {self.staged}"])
        order = [line.split()[0] for line in self.calls() if line.split()[0] in ("hdiutil", "ditto")]
        self.assertEqual(order, ["hdiutil", "ditto", "hdiutil"])
        self.assertEqual(self.called("sudo"), [])
        self.assertEqual(list(self.tmp.iterdir()), [])
        # No Linux talk on a Mac: no glibc refusal, no display warning.
        self.assertEqual(result.stderr, "")
        # The note about the unsigned app closes the output.
        closing = result.stdout.splitlines()[-3:]
        self.assertTrue(closing[0].startswith("Vaakora is installed"), result.stdout)
        self.assertIn("not notarized", closing[1])
        self.assertIn("System Settings, Privacy & Security", closing[1])
        self.assertIn("Open Anyway", closing[1])
        self.assertIn("Accessibility", closing[2])
        self.assertIn("Microphone", closing[2])
        self.assertIn("after each update", closing[2])
        self.assertNotIn("quit", result.stdout.lower())

    def test_darwin_rosetta_shell_still_picks_aarch64(self) -> None:
        self.darwin_setup()
        self.assert_app(self.run_darwin(extra={"FAKE_UNAME_M": "x86_64", "FAKE_ARM64": "1"}), "aarch64")

    def test_darwin_intel_is_refused_even_when_the_release_lists_x64(self) -> None:
        # Guards the Apple Silicon check in plan_macos: an Intel Mac stops
        # before any download, with or without an x64 image in the release.
        self.darwin_setup()
        self.old_app()
        cases = (
            ({"FAKE_ARM64": ""}, "latest"),
            ({"FAKE_ARM64": "0"}, "latest"),
            ({"FAKE_ARM64": "", "VAAKORA_VERSION": "v9.9.9"}, "9.9.9"),
        )
        for extra, version in cases:
            with self.subTest(extra=extra):
                self.reset()
                result = self.run_darwin(extra={"FAKE_UNAME_M": "x86_64", **extra})
                self.assertEqual(result.returncode, 1)
                self.assertEqual(
                    result.stderr,
                    f"vaakora: no macOS build for Intel Macs in release {version}: "
                    "Vaakora for macOS needs Apple Silicon\n",
                )
                self.assertEqual(result.stdout, "")
                self.assertEqual(self.downloads(), [])
                for tool in ("hdiutil", "ditto", "ln", "sudo"):
                    self.assertEqual(self.called(tool), [], tool)
                self.assertEqual((self.app / "Contents/MacOS/vaakora").read_text(), "old version\n")
                self.assertFalse(self.link.is_symlink())
                self.assertEqual(list(self.tmp.iterdir()), [])

    def test_darwin_version_pins_release(self) -> None:
        self.darwin_setup()
        result = self.run_darwin(extra={"VAAKORA_VERSION": "v9.9.9"})
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.downloads(), [f"{PINNED}/SHA256SUMS", f"{PINNED}/{DMGS['aarch64']}"])

    def test_darwin_checksum_mismatch_installs_nothing(self) -> None:
        self.darwin_setup()
        self.old_app()
        (self.release / DMGS["aarch64"]).write_text("tampered\n")
        result = self.run_darwin()
        self.assertEqual(result.returncode, 1)
        self.assertIn("vaakora: checksum mismatch", result.stderr)
        for tool in ("hdiutil", "ditto", "ln", "sudo"):
            self.assertEqual(self.called(tool), [], tool)
        self.assertEqual((self.app / "Contents/MacOS/vaakora").read_text(), "old version\n")
        self.assertFalse(self.link.is_symlink())
        self.assertEqual(list(self.tmp.iterdir()), [])

    def test_darwin_release_without_macos_files_fails_cleanly(self) -> None:
        self.darwin_setup(archs=())
        result = self.run_darwin(extra={"VAAKORA_VERSION": "9.9.9"})
        self.assertEqual(result.returncode, 1)
        self.assertEqual(result.stderr, "vaakora: no macOS build in release 9.9.9\n")
        self.assertEqual(self.downloads(), [f"{PINNED}/SHA256SUMS"])
        self.assertEqual(self.called("hdiutil"), [])
        self.assertEqual(list(self.apps.iterdir()), [])
        self.reset()
        result = self.run_darwin()
        self.assertEqual(result.stderr, "vaakora: no macOS build in release latest\n")

    def test_darwin_failed_copy_keeps_the_old_app(self) -> None:
        self.darwin_setup()
        self.old_app()
        result = self.run_darwin(extra={"FAKE_DITTO_FAIL": "1"})
        self.assertEqual(result.returncode, 1)
        self.assertIn("vaakora: could not copy", result.stderr)
        self.assertNotIn("Vaakora is installed", result.stdout)
        self.assertTrue((self.app / "Contents/MacOS/vaakora").is_file(), sorted(self.app.rglob("*")))
        self.assertEqual((self.app / "Contents/MacOS/vaakora").read_text(), "old version\n")
        self.assertEqual([path.name for path in self.apps.iterdir()], ["Vaakora.app"])
        self.assertEqual(len(self.called("hdiutil detach")), 1, self.calls())
        self.assertEqual(self.called("ln"), [])
        self.assertEqual(list(self.tmp.iterdir()), [])

    def assert_old_app_only(self) -> None:
        self.assertEqual([path.name for path in self.apps.iterdir()], ["Vaakora.app"])
        self.assertTrue((self.app / "Contents/MacOS/vaakora").is_file(), sorted(self.app.rglob("*")))
        self.assertEqual((self.app / "Contents/MacOS/vaakora").read_bytes(), b"old version\n")

    def test_darwin_failed_swap_restores_the_old_app(self) -> None:
        # Guards the "mv $old $app" restore in install_macos.
        self.darwin_setup()
        self.old_app()
        self.fake("mv", FAKE_MV)
        result = self.run_darwin(extra={"FAKE_MV_FAIL": "1"})
        self.assertEqual(result.returncode, 1)
        self.assertEqual(result.stderr, f"vaakora: cannot replace {self.app}\n")
        self.assertNotIn("Vaakora is installed", result.stdout)
        self.assert_old_app_only()
        self.assertEqual(self.called("ln"), [])

    def test_darwin_removes_a_leftover_old_copy(self) -> None:
        # Guards "$old" in the "rm -rf $new $old" before the copy.
        self.darwin_setup()
        self.old_app()
        self.fake("mv", FAKE_MV)
        (self.aside / "Contents/MacOS").mkdir(parents=True)
        (self.aside / "Contents/MacOS/vaakora").write_text("left by an interrupted run\n")
        # A failed swap puts back the app that was installed, not the leftover.
        self.assertEqual(self.run_darwin(extra={"FAKE_MV_FAIL": "1"}).returncode, 1)
        self.assert_old_app_only()
        self.reset()
        self.aside.mkdir()
        self.assert_app(self.run_darwin(), "aarch64")
        self.assertEqual([path.name for path in self.apps.iterdir()], ["Vaakora.app"])

    def test_darwin_warns_when_the_old_copy_cannot_be_removed(self) -> None:
        # Guards the "|| warn" after the final "rm -rf $old" in install_macos.
        self.darwin_setup()
        self.old_app()
        self.fake("rm", FAKE_RM)
        result = self.run_darwin(extra={"FAKE_RM_REFUSE": f"-rf {self.aside}"})
        self.assert_app(result, "aarch64")
        self.assertEqual(result.stderr, f"vaakora: warning: could not remove {self.aside}; you can delete it\n")
        self.assertTrue(result.stdout.splitlines()[-3].startswith("Vaakora is installed"), result.stdout)

    def test_darwin_interrupted_copy_leaves_no_staged_copy(self) -> None:
        # Guards the removal of "$staged" in cleanup.
        self.darwin_setup()
        self.old_app()
        result = self.run_darwin(extra={"FAKE_DITTO_INTERRUPT": "1"})
        self.assertEqual(result.returncode, 143, result.stderr)
        self.assertEqual(len(self.called("ditto")), 1)
        self.assert_old_app_only()
        self.assertEqual(len(self.called("hdiutil detach")), 1, self.calls())
        self.assertEqual(self.called("ln"), [])
        self.assertEqual(list(self.tmp.iterdir()), [])

    def test_darwin_detach_failure_is_retried_with_force(self) -> None:
        # Guards the "hdiutil detach -force" retry in cleanup.
        self.darwin_setup()
        result = self.run_darwin(extra={"FAKE_DETACH_FAIL": "once"})
        self.assert_app(result, "aarch64")
        mount = self.called("hdiutil attach")[0].split()[5]
        self.assertEqual(self.called("hdiutil detach"), [f"hdiutil detach {mount}", f"hdiutil detach -force {mount}"])
        self.assertEqual(result.stderr, "")
        self.assertEqual(list(self.tmp.iterdir()), [])

    def test_darwin_still_mounted_image_is_not_removed(self) -> None:
        # Guards the second image_mounted check, and its return, in cleanup.
        self.darwin_setup()
        self.fake("rm", FAKE_RM)
        result = self.run_darwin(extra={"FAKE_DETACH_FAIL": "always"})
        self.assert_app(result, "aarch64")
        self.assertEqual(len(list(self.tmp.iterdir())), 1, "the temporary directory was removed")
        (left,) = self.tmp.iterdir()
        self.assertEqual(len(self.called("hdiutil detach")), 2, self.calls())
        self.assertEqual(result.stderr, f"vaakora: warning: could not unmount the disk image, so {left} was left behind\n")
        self.assertTrue((left / "mount/Vaakora.app/Contents/MacOS/vaakora").is_file())
        self.assertEqual([line for line in self.called("rm") if str(left) in line], [])

    def test_darwin_stale_partial_copy_is_replaced(self) -> None:
        self.darwin_setup()
        self.staged.mkdir()
        (self.staged / "left-over").write_text("from an interrupted run\n")
        self.assert_app(self.run_darwin(), "aarch64")
        self.assertEqual([path.name for path in self.app.iterdir()], ["Contents"])

    def test_darwin_links_the_command_line(self) -> None:
        self.darwin_setup()
        result = self.run_darwin()
        self.assert_app(result, "aarch64")
        target = f"{self.app}/Contents/MacOS/vaakora"
        self.assertEqual(self.called("ln"), [f"ln -sf {target} {self.link}"])
        self.assertEqual(os.readlink(self.link), target)
        self.assertEqual(self.link.read_text(), f"fixture {DMGS['aarch64']}\n")
        self.assertEqual(self.called("sudo"), [])
        # A link left by an older install is replaced.
        self.link.unlink()
        self.link.symlink_to("/nowhere/vaakora")
        self.log.write_text("")
        self.assert_app(self.run_darwin(), "aarch64")
        self.assertEqual(os.readlink(self.link), target)

    def test_darwin_says_when_local_bin_is_not_on_path(self) -> None:
        self.darwin_setup()
        result = self.run_darwin()
        self.assert_app(result, "aarch64")
        notes = [line for line in result.stdout.splitlines() if "PATH" in line]
        self.assertEqual(len(notes), 1, result.stdout)
        self.assertIn('export PATH="$HOME/.local/bin:$PATH"', notes[0])
        self.assertIn("~/.zshrc", notes[0])
        self.assertFalse((self.home / ".zshrc").exists())

    def test_darwin_is_quiet_when_local_bin_is_on_path(self) -> None:
        self.darwin_setup()
        result = self.run_darwin(extra={"PATH": f"{self.bin}:{self.home}/.local/bin:{self.tools}"})
        self.assert_app(result, "aarch64")
        self.assertNotIn("PATH", result.stdout)

    def test_darwin_uses_sudo_only_when_applications_is_not_writable(self) -> None:
        self.darwin_setup()
        self.old_app()
        self.fake("sudo", FAKE_ROOT_SUDO)
        result = self.run_darwin(extra={"FAKE_SUDO_UNLOCK": self.lock(self.apps)})
        self.assert_app(result, "aarch64")
        mount = self.called("hdiutil")[0].split()[5]
        sudo = [
            f"sudo rm -rf {self.staged} {self.aside}",
            f"sudo ditto {mount}/Vaakora.app {self.staged}",
            f"sudo mv {self.app} {self.aside}",
            f"sudo mv {self.staged} {self.app}",
            f"sudo rm -rf {self.aside}",
        ]
        self.assertEqual(self.called("sudo"), ["sudo -n true", *sudo])
        for line in sudo:
            self.assertIn(f"Running: {line}", result.stdout)
        # The link is in the user's home, so it never goes through sudo.
        self.assertEqual(os.readlink(self.link), f"{self.app}/Contents/MacOS/vaakora")

    def test_darwin_sudo_refusals_come_before_download(self) -> None:
        self.darwin_setup()
        self.lock(self.apps)
        result = self.run_darwin(extra={"FAKE_SUDO_PASSWORD": "1"})
        self.assertEqual(result.returncode, 1)
        self.assertIn("needs a password", result.stderr)
        self.assertIn("no terminal", result.stderr)
        self.assertEqual(self.called("curl"), [])
        self.reset()
        (self.bin / "sudo").unlink()
        result = self.run_darwin()
        self.assertEqual(result.returncode, 1)
        self.assertIn("vaakora: needs sudo", result.stderr)
        self.assertEqual(self.called("curl"), [])

    def test_darwin_running_app_is_told_to_restart(self) -> None:
        self.darwin_setup()
        result = self.run_darwin(extra={"FAKE_RUNNING": "1"})
        self.assert_app(result, "aarch64")
        self.assertEqual(self.called("pgrep"), ["pgrep -x vaakora"])
        self.assertEqual(len([line for line in result.stdout.splitlines() if "quit" in line.lower()]), 1, result.stdout)

    def test_darwin_rejects_appimage_flag(self) -> None:
        self.darwin_setup()
        result = self.run_darwin("--appimage")
        self.assertEqual(result.returncode, 1)
        self.assertIn("vaakora: --appimage", result.stderr)
        self.assertEqual(self.called("curl"), [])
        self.assertEqual(list(self.apps.iterdir()), [])
        self.assertFalse((self.home / ".local").exists())


if __name__ == "__main__":
    unittest.main()

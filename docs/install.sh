#!/bin/sh
# Vaakora one-line installer for Linux x86_64 and macOS.
#
#   curl -fsSL https://vaakora.jugraj.dev/install.sh | sh
#   wget -qO- https://vaakora.jugraj.dev/install.sh | sh
#
# Linux: installs or upgrades Vaakora with the system package manager (dnf, apt
# or pacman); every other distribution gets the AppImage in ~/.local/bin.
# Pass --appimage (sh -s -- --appimage when piped) to force the AppImage.
#
# macOS: downloads the disk image for Apple Silicon (there is no build for
# Intel Macs), installs or replaces /Applications/Vaakora.app and links the
# vaakora command into ~/.local/bin.
#
# Environment:
#   VAAKORA_VERSION      install this release (0.4.0 or v0.4.0) instead of the latest
#   VAAKORA_RELEASE_URL  download SHA256SUMS and the package from this base URL
#                        instead of GitHub Releases (mirrors, tests)
#   VAAKORA_OS_RELEASE   os-release file to read; defaults to /etc/os-release
#                        (test hook, not for users)
#   VAAKORA_OSTREE_BOOTED  file whose existence marks an image-based system;
#                        defaults to /run/ostree-booted (test hook, not for users)
#   VAAKORA_APPLICATIONS  folder that gets Vaakora.app on macOS; defaults to
#                        /Applications (test hook, not for users)
#
# Every statement lives inside main, and main is called on the last line, so a
# download that stops part-way is a syntax error and does nothing.
set -eu

main() {
  repo_url="https://github.com/jugrajsingh/vaakora"
  tmp=""
  mount=""
  staged=""
  sudo_cmd=""

  say() { printf '%s\n' "$*"; }
  warn() { printf 'vaakora: warning: %s\n' "$*" >&2; }
  die() {
    printf 'vaakora: %s\n' "$*" >&2
    exit 1
  }
  have() { command -v "$1" >/dev/null 2>&1; }
  # A terminal can be opened: with curl | sh stdin is the script, so prompts use /dev/tty.
  have_tty() { (: </dev/tty) 2>/dev/null; }
  # The macOS disk image is mounted: its mount point, created empty, has something in it.
  image_mounted() { [ -n "$mount" ] && [ -n "$(ls -A "$mount" 2>/dev/null)" ]; }
  cleanup() {
    # A copy that failed or was interrupted before it replaced the app.
    if [ -n "$staged" ]; then
      in_apps rm -rf "$staged" || warn "could not remove $staged"
    fi
    if image_mounted; then
      hdiutil detach "$mount" >/dev/null 2>&1 || hdiutil detach -force "$mount" >/dev/null 2>&1 || true
      if image_mounted; then
        # rm -rf must not walk into a mounted image.
        warn "could not unmount the disk image, so $tmp was left behind"
        return
      fi
    fi
    if [ -n "$tmp" ]; then
      rm -rf "$tmp"
    fi
  }
  # Appended to a failed package-manager install: stale lists are the usual cause.
  retry_hint() {
    printf 'refresh the package lists with "%s" and run this again, or install the AppImage instead: curl -fsSL https://vaakora.jugraj.dev/install.sh | sh -s -- --appimage' "$1"
  }
  fetch() {
    if [ "$downloader" = curl ]; then
      curl -fsSL "$1" -o "$2"
    else
      wget -qO "$2" "$1"
    fi
  }
  # sha256_check <checksum file>: macOS ships shasum, Linux sha256sum.
  sha256_check() {
    if [ "$kind" = dmg ]; then
      shasum -a 256 -c "$1"
    else
      sha256sum -c "$1"
    fi
  }
  # Without a terminal sudo cannot ask for a password, so fail before downloading anything.
  check_sudo() {
    if ! have_tty && ! sudo -n true 2>/dev/null; then
      die "sudo needs a password and there is no terminal to ask for it; run the install command in a terminal, or run it as root"
    fi
  }
  # run_pm <non-interactive flag> <command and arguments>: print the command,
  # then run it. With a terminal the package manager prompts on /dev/tty (stdin
  # is the script when piped); without one it gets the flag and no stdin.
  run_pm() {
    flag=$1
    shift
    if have_tty; then
      interactive=1
    else
      interactive=0
      set -- "$@" "$flag"
    fi
    if [ -n "$sudo_cmd" ]; then
      set -- sudo "$@"
    fi
    say "Running: $*"
    if [ "$interactive" = 1 ]; then
      "$@" </dev/tty
    else
      "$@" </dev/null
    fi
  }
  # in_apps <command and arguments>: run it, through sudo (printing the
  # command first) when the macOS applications folder is not writable.
  in_apps() {
    if [ -n "$sudo_cmd" ]; then
      set -- sudo "$@"
      say "Running: $*"
    fi
    "$@"
  }

  # Linux: x86_64, glibc, the package kind and whether it needs sudo.
  plan_linux() {
    arch=$(uname -m) || die "cannot run uname"
    case $arch in
      x86_64 | amd64) ;;
      *) die "only x86_64 is supported, found $arch. See $repo_url#install" ;;
    esac

    # glibc 2.35 or newer.
    glibc=$(getconf GNU_LIBC_VERSION 2>/dev/null | sed -n 's/^glibc \([0-9][0-9]*\.[0-9][0-9]*\).*/\1/p')
    if [ -z "$glibc" ]; then
      glibc=$(ldd --version 2>&1 | head -n 1 | sed -n 's/.* \([0-9][0-9]*\.[0-9][0-9]*\)$/\1/p')
    fi
    [ -n "$glibc" ] || die "could not detect glibc, and Vaakora needs glibc 2.35 or newer"
    glibc_major=${glibc%%.*}
    glibc_minor=${glibc#*.}
    if [ "$glibc_major" -lt 2 ] || { [ "$glibc_major" -eq 2 ] && [ "$glibc_minor" -lt 35 ]; }; then
      die "glibc $glibc is too old: Vaakora needs glibc 2.35 or newer"
    fi

    # Package kind from os-release: ID first, then each word of ID_LIKE.
    os_release=${VAAKORA_OS_RELEASE:-/etc/os-release}
    os_id=""
    os_like=""
    if [ -r "$os_release" ]; then
      os_id=$(sed -n 's/^ID=//p' "$os_release" | head -n 1 | tr -d "\"'" | tr '[:upper:]' '[:lower:]')
      os_like=$(sed -n 's/^ID_LIKE=//p' "$os_release" | head -n 1 | tr -d "\"'" | tr '[:upper:]' '[:lower:]')
    fi
    # Image-based systems (Fedora Atomic, Bazzite, Bluefin, SteamOS) have a read-only root.
    if [ -e "${VAAKORA_OSTREE_BOOTED:-/run/ostree-booted}" ] || [ "$os_id" = steamos ]; then
      if [ "$force_appimage" = 0 ]; then
        say "This system has a read-only root, so Vaakora is installed as an AppImage."
      fi
      force_appimage=1
    fi
    kind=appimage
    if [ "$force_appimage" = 0 ]; then
      for word in $os_id $os_like; do
        case $word in
          fedora | rhel | centos)
            if have dnf; then kind=rpm; fi
            break
            ;;
          debian | ubuntu)
            if have apt; then kind=deb; fi
            break
            ;;
          arch)
            if have pacman; then kind=arch; fi
            break
            ;;
        esac
      done
    fi

    # Privilege: system packages need root or sudo.
    uid=$(id -u) || die "cannot run id"
    if [ "$kind" != appimage ] && [ "$uid" != 0 ]; then
      have sudo || die "needs sudo (or a root shell) to install a system package; install sudo, or add --appimage to install into ~/.local/bin"
      sudo_cmd=sudo
      check_sudo
    fi
  }

  # macOS: the disk image for this Mac's processor, and whether the copy needs sudo.
  plan_macos() {
    [ "$force_appimage" = 0 ] || die "--appimage is for Linux: on macOS, run the installer without it"
    [ -n "${HOME:-}" ] || die "HOME is not set"
    kind=dmg
    # Ask the hardware, not the shell: uname says x86_64 in a Rosetta shell on
    # Apple Silicon. An Intel Mac has no such key, so sysctl fails there.
    if [ "$(sysctl -n hw.optional.arm64 2>/dev/null || true)" = 1 ]; then
      mac_arch=aarch64
    else
      mac_arch=x64
    fi
    apps_dir=${VAAKORA_APPLICATIONS:-/Applications}
    if [ ! -w "$apps_dir" ]; then
      have sudo || die "needs sudo (or a root shell) to copy Vaakora.app into $apps_dir"
      sudo_cmd=sudo
      check_sudo
    fi
  }

  # macOS: copy Vaakora.app out of the verified disk image and link the command line.
  install_macos() {
    app="$apps_dir/Vaakora.app"
    new="$apps_dir/.Vaakora.app.new"
    old="$apps_dir/.Vaakora.app.old"
    mkdir "$tmp/mount" || die "cannot create $tmp/mount"
    # Set before the attach, so an interrupt right after it still unmounts the image.
    mount="$tmp/mount"
    hdiutil attach -nobrowse -readonly -mountpoint "$mount" "$pkg" >/dev/null </dev/null || die "could not open $file"
    # Copy beside the installed app, then swap: a failed copy leaves the old app as it was.
    in_apps rm -rf "$new" "$old" || die "cannot remove $new and $old"
    # From here until the swap, cleanup removes the copy on every exit.
    staged=$new
    in_apps ditto "$mount/Vaakora.app" "$staged" || die "could not copy Vaakora.app into $apps_dir; nothing was changed"
    # Move the old app aside rather than delete it, so a failed swap can put it back.
    if [ -e "$app" ]; then
      in_apps mv "$app" "$old" || die "cannot replace $app"
    fi
    if ! in_apps mv "$staged" "$app"; then
      if [ ! -e "$old" ] || in_apps mv "$old" "$app"; then
        die "cannot replace $app"
      fi
      die "cannot replace $app; the version you had is in $old"
    fi
    staged=""
    in_apps rm -rf "$old" || warn "could not remove $old; you can delete it"

    bin_dir="$HOME/.local/bin"
    mkdir -p "$bin_dir" || die "cannot create $bin_dir"
    ln -sf "$app/Contents/MacOS/vaakora" "$bin_dir/vaakora" || die "Vaakora.app is installed, but $bin_dir/vaakora could not be linked"
    case ":${PATH:-}:" in
      *":$bin_dir:"*) ;;
      *) say "Note: ~/.local/bin is not on your PATH. Add it by putting this line in ~/.zshrc: export PATH=\"\$HOME/.local/bin:\$PATH\"" ;;
    esac
    if pgrep -x vaakora >/dev/null 2>&1; then
      say "Vaakora is running: quit it and start it again to use the new version."
    fi
  }

  force_appimage=0
  for arg in "$@"; do
    case $arg in
      --appimage) force_appimage=1 ;;
      *) die "unknown option: $arg (usage: sh install.sh [--appimage])" ;;
    esac
  done

  # Platform.
  os=$(uname -s) || die "cannot run uname"
  case $os in
    Linux) plan_linux ;;
    Darwin) plan_macos ;;
    *) die "$os is not supported: Vaakora installs on Linux and macOS. See $repo_url#install" ;;
  esac

  # Downloader and checksum tool.
  if have curl; then
    downloader=curl
  elif have wget; then
    downloader=wget
  else
    die "needs curl or wget"
  fi
  if [ "$kind" = dmg ]; then
    have shasum || die "needs shasum"
  else
    have sha256sum || die "needs sha256sum"
  fi

  # Temporary directory, readable by apt's _apt user, removed on every exit.
  trap cleanup EXIT
  trap 'exit 130' INT
  trap 'exit 143' TERM
  tmp=$(mktemp -d "${TMPDIR:-/tmp}/vaakora.XXXXXX") || die "cannot create a temporary directory"
  chmod 755 "$tmp"

  if [ -n "${VAAKORA_RELEASE_URL:-}" ]; then
    base=${VAAKORA_RELEASE_URL%/}
  elif [ -n "${VAAKORA_VERSION:-}" ]; then
    base="$repo_url/releases/download/v${VAAKORA_VERSION#v}"
  else
    base="$repo_url/releases/latest/download"
  fi

  # The package name and its checksum come from SHA256SUMS.
  say "Downloading the Vaakora checksums from $base"
  fetch "$base/SHA256SUMS" "$tmp/SHA256SUMS" || die "could not download $base/SHA256SUMS"
  case $kind in
    rpm) pattern='\.x86_64\.rpm$' ;;
    deb) pattern='_amd64\.deb$' ;;
    arch) pattern='-x86_64\.pkg\.tar\.zst$' ;;
    appimage) pattern='_amd64\.AppImage$' ;;
    dmg) pattern="_$mac_arch\\.dmg\$" ;;
  esac
  entry=$(grep -E -e "$pattern" "$tmp/SHA256SUMS" || true)
  if [ -z "$entry" ]; then
    if [ "$kind" = dmg ]; then
      release=${VAAKORA_VERSION:-latest}
      [ "$mac_arch" != x64 ] || die "no macOS build for Intel Macs in release ${release#v}: Vaakora for macOS needs Apple Silicon"
      die "no macOS build in release ${release#v}"
    fi
    die "SHA256SUMS lists no $kind package"
  fi
  [ "$(printf '%s\n' "$entry" | wc -l)" -eq 1 ] || die "SHA256SUMS lists more than one $kind package"
  sum=${entry%% *}
  file=$(printf '%s\n' "$entry" | sed 's/^[^ ]*  *\*\{0,1\}//')
  case $file in
    "" | */* | .*) die "SHA256SUMS has an unusable file name: $file" ;;
  esac

  say "Downloading $file"
  fetch "$base/$file" "$tmp/$file" || die "could not download $base/$file"
  printf '%s  %s\n' "$sum" "$file" >"$tmp/$file.sha256"
  if ! (cd "$tmp" && sha256_check "$file.sha256" >/dev/null 2>&1); then
    die "checksum mismatch for $file; refusing to install it"
  fi
  say "Checksum verified"
  chmod 644 "$tmp/$file"
  pkg="$tmp/$file"

  if [ "$os" = Linux ] && [ -z "${WAYLAND_DISPLAY:-}" ] && [ -z "${DISPLAY:-}" ]; then
    warn "no graphical session found. Vaakora is a desktop app, so you need a desktop login to start it. Installing anyway."
  fi

  start="Start it from your apps menu, or run: vaakora"
  case $kind in
    rpm)
      run_pm -y dnf install "$pkg" || die "dnf could not install $file; $(retry_hint 'sudo dnf makecache --refresh')"
      remove="sudo dnf remove vaakora"
      ;;
    deb)
      run_pm -y apt install "$pkg" || die "apt could not install $file; $(retry_hint 'sudo apt update')"
      remove="sudo apt remove vaakora"
      ;;
    arch)
      run_pm --noconfirm pacman -U "$pkg" || die "pacman could not install $file; $(retry_hint 'sudo pacman -Syu')"
      remove="sudo pacman -R vaakora"
      ;;
    appimage)
      [ -n "${HOME:-}" ] || die "HOME is not set"
      bin_dir="$HOME/.local/bin"
      mkdir -p "$bin_dir" || die "cannot create $bin_dir"
      # Install beside the target and rename, so a running Vaakora does not block an upgrade.
      if ! { install -m 0755 "$pkg" "$bin_dir/vaakora.new" && mv -f "$bin_dir/vaakora.new" "$bin_dir/vaakora"; }; then
        die "cannot install $bin_dir/vaakora"
      fi
      case ":${PATH:-}:" in
        *":$bin_dir:"*) ;;
        *) say "Note: ~/.local/bin is not on your PATH. Add it with: export PATH=\"\$HOME/.local/bin:\$PATH\"" ;;
      esac
      ldconfig_cmd=$(command -v ldconfig || true)
      [ -n "$ldconfig_cmd" ] || ldconfig_cmd=/sbin/ldconfig
      if [ -x "$ldconfig_cmd" ] && ! "$ldconfig_cmd" -p 2>/dev/null | grep -q 'libfuse\.so\.2'; then
        say "The AppImage needs FUSE 2 (libfuse2), which is not installed. Install it, or start Vaakora with: vaakora --appimage-extract-and-run"
      fi
      remove="rm ~/.local/bin/vaakora"
      start="Start it by running: ~/.local/bin/vaakora"
      ;;
    dmg)
      install_macos
      remove="${sudo_cmd:+sudo }rm -rf $app ~/.local/bin/vaakora"
      start="Start it from Launchpad or Spotlight, or run: vaakora"
      ;;
  esac

  say "To remove it later: $remove"
  say "Vaakora is installed. $start"
  if [ "$kind" = dmg ]; then
    say "Vaakora is not notarized, so macOS may refuse to open it the first time: open System Settings, Privacy & Security, and choose Open Anyway."
    say "macOS asks for Accessibility (and may ask for Microphone) again after each update."
  fi
}

main "$@"

# Build Instructions

This guide covers how to set up the development environment and build Vaakora from source across different platforms.

## Prerequisites

### All Platforms

- [Rust](https://rustup.rs/) (latest stable)
- [Bun](https://bun.sh/) package manager
- [Tauri Prerequisites](https://tauri.app/start/prerequisites/)

### Platform-Specific Requirements

#### macOS

- A Mac with Apple Silicon. Vaakora for macOS is built for `aarch64-apple-darwin` only.
- Xcode Command Line Tools. They are enough to build Vaakora.
- Install with: `xcode-select --install`
- Full Xcode is needed only for Apple Intelligence. With the Command Line Tools alone, `src-tauri/build.rs` prints a warning and builds a stub in its place. The GitHub Actions build uses full Xcode.
- `git` and `cmake` on `PATH`, and the Rust standard library for the target: `rustup target add aarch64-apple-darwin`.
- The steps are in [macOS build (Apple Silicon)](#macos-build-apple-silicon).

#### Windows

- Microsoft C++ Build Tools: Visual Studio 2019/2022 with C++ development
  tools, or Visual Studio Build Tools 2019/2022
- [CMake](https://cmake.org/download/) (must be on `PATH`):

  ```powershell
  winget install Kitware.CMake
  ```

- [Vulkan SDK](https://vulkan.lunarg.com/sdk/home) from LunarG - required to
  build the Vulkan GPU backend (`vulkan-shaders-gen` needs the SDK's headers
  and `glslc`):

  ```powershell
  winget install KhronosGroup.VulkanSDK
  ```

  Open a new terminal afterward so `VULKAN_SDK` is set.

> [!NOTE]
> Windows' 260-character path limit used to break the native Vulkan build in
> most checkouts. Since `transcribe-cpp` 0.1.3 the build works around it
> automatically (it compiles through a short NTFS junction - no admin rights
> or setup needed), so a normal checkout just builds. If you still hit
> path-limit errors, see
> [Windows build fails with path-limit errors](#windows-build-fails-with-path-limit-errors-msb3491--ftk1011--msb6003)
> in Troubleshooting.

#### Linux

- Build essentials
- ALSA development libraries
- Install with:

  ```bash
  # Ubuntu/Debian
  sudo apt update
  sudo apt install build-essential clang libclang-dev libevdev-dev libasound2-dev pkg-config libssl-dev libvulkan-dev vulkan-tools glslc spirv-headers glslang-tools libgtk-3-dev libwebkit2gtk-4.1-dev libayatana-appindicator3-dev librsvg2-dev libgtk-layer-shell0 libgtk-layer-shell-dev patchelf cmake libopenblas-dev

  # Fedora/RHEL
  sudo dnf groupinstall "Development Tools"
  sudo dnf install alsa-lib-devel pkgconf openssl-devel vulkan-devel glslc \
    clang clang-devel libevdev-devel \
    spirv-headers-devel spirv-tools-devel glslang \
    gtk3-devel webkit2gtk4.1-devel libappindicator-gtk3-devel librsvg2-devel \
    gtk-layer-shell gtk-layer-shell-devel \
    cmake openblas-devel

  # Arch Linux
  sudo pacman -S base-devel clang libevdev shaderc spirv-headers glslang alsa-lib pkgconf openssl vulkan-devel \
    gtk3 webkit2gtk-4.1 libappindicator-gtk3 librsvg gtk-layer-shell \
    cmake blas-openblas
  ```

## Setup Instructions

### 1. Clone the Repository

```bash
git clone git@github.com:jugrajsingh/vaakora.git
cd vaakora
```

### 2. Install Dependencies

```bash
bun install
```

### 3. Start Dev Server

```bash
bun tauri dev
```

### 4. Build for Production

```bash
bun run tauri build
```

This compiles a release binary and generates platform-specific bundles (deb, rpm, AppImage on Linux; msi on Windows). On macOS, follow [macOS build (Apple Silicon)](#macos-build-apple-silicon) instead: the app bundles two helpers that have to be built and signed first.

## macOS build (Apple Silicon)

These are the steps the `build` job of `.github/workflows/macos.yml` runs. That job is the only place this build has run: it is not tested on a real Mac. Run them from the repository root.

The runner has `CI=true` set, which makes `tauri build` skip the Finder styling of the `.dmg`. On your own Mac, without it, the `.dmg` step may ask for Automation permission. Set `CI=true` to skip the styling.

```bash
export MACOSX_DEPLOYMENT_TARGET=13.4
export CMAKE_POLICY_VERSION_MINIMUM=3.5

bun install --frozen-lockfile
bun run build

packaging/macos/llama-server.sh arm64 src-tauri/llm-bin
packaging/macos/tts-worker.sh aarch64-apple-darwin src-tauri/tts-bin
packaging/macos/sign.sh src-tauri/llm-bin/llama-server src-tauri/tts-bin/vaakora-tts

bun run tauri build --target aarch64-apple-darwin --bundles app,dmg
```

- `llama-server.sh` builds the local cleanup server with Metal, and `tts-worker.sh` builds the read aloud worker. `llama-server.sh` downloads the llama.cpp source. `tts-worker.sh` builds from this repository and downloads only licence files, and ONNX Runtime comes through the `ort` crate. So the first run needs network access.
- `sign.sh` signs the two helpers ad hoc. It runs before the Tauri build because Tauri copies the helpers into the app without signing them, then signs the app, which seals them in.
- The app is written to `target/aarch64-apple-darwin/release/bundle/macos/Vaakora.app` and the disk image to `target/aarch64-apple-darwin/release/bundle/dmg/Vaakora_<version>_aarch64.dmg`.
- To check the result as the workflow does, run `packaging/macos/smoke.sh` with the app path and the `.dmg` path. It also writes `SHA256SUMS` beside the `.dmg`.
- The app is signed ad hoc and not notarized. The first time you open it, macOS may refuse: open System Settings, Privacy & Security, and choose Open Anyway.

[packaging/README.md](packaging/README.md#macos-helpers) describes each script.

## Linux Install (from source)

The raw binary (`target/release/vaakora`) cannot run standalone - it needs Tauri resource files (tray icons, sounds, VAD model) to be co-located at the expected path.

**Install from the deb bundle** (works on any Linux distro):

```bash
cd /tmp
ar x /path/to/vaakora/target/release/bundle/deb/Vaakora_*_amd64.deb data.tar.gz
tar xzf data.tar.gz
sudo cp usr/bin/vaakora /usr/bin/
sudo cp -a usr/lib/. /usr/lib/
sudo cp -r usr/share/icons/hicolor/* /usr/share/icons/hicolor/
sudo cp usr/share/applications/Vaakora.desktop /usr/share/applications/
```

The runtime libraries live in the app-private `/usr/lib/Vaakora/` (on the binary's rpath), so no `ldconfig` step is needed.

After subsequent rebuilds, copy the binary and any refreshed runtime libraries:

```bash
sudo cp target/release/vaakora /usr/bin/
sudo mkdir -p /usr/lib/Vaakora
sudo cp -a src-tauri/transcribe-libs/. /usr/lib/Vaakora/
```

Resources only need re-copying if they change upstream (new icons, sounds, models, etc.).

## Troubleshooting

### macOS Accessibility remains enabled after a local rebuild

Local builds use the ad-hoc `signingIdentity: "-"`. A rebuild can have a new macOS code
identity while the old **System Settings > Privacy & Security > Accessibility** entry
remains visibly enabled, leaving Vaakora on `Waiting...`.

After installing the final bundle at `/Applications/Vaakora.app`, quit Vaakora, clear only its
stale Accessibility record, then reopen it:

```bash
osascript -e 'tell application id "dev.jugraj.vaakora" to quit' || true
tccutil reset Accessibility dev.jugraj.vaakora
open /Applications/Vaakora.app
```

Grant Accessibility again when prompted. This does not reset Microphone or other TCC
services. The build from GitHub Actions is signed ad hoc too, so the same can happen
after you update it.

For optional diagnosis, compare the designated requirements of the previous and rebuilt
bundles:

```bash
codesign -dr - /path/to/previous/Vaakora.app 2>&1
codesign -dr - /Applications/Vaakora.app 2>&1
```

An ad-hoc requirement contains a `cdhash`; a changed requirement confirms the rebuild is
not covered by the old grant. The reset procedure does not require this check.

See [issue #1618](https://github.com/cjpais/Handy/issues/1618) for the related onboarding
and stale-permission report.

### AppImage build fails on Arch / rolling-release distros

`linuxdeploy` bundles its own `strip` binary which is too old to process system libraries built with newer toolchains on rolling-release distros (Arch, CachyOS, Manjaro, EndeavourOS).

The error from Tauri:

```
Bundling Vaakora_*_amd64.AppImage
failed to bundle project `failed to run linuxdeploy`
```

Tauri swallows the real linuxdeploy error. To see it, run linuxdeploy manually:

```bash
cd target/release/bundle/appimage
~/.cache/tauri/linuxdeploy-x86_64.AppImage --appimage-extract-and-run \
  --appdir Vaakora.AppDir --plugin gtk --output appimage
```

**Workaround:** The binary, deb, and rpm bundles all build fine - only the AppImage step fails. To skip it:

```bash
bun run tauri build -- --bundles deb
```

Then install using the deb extraction method above.

### Windows build fails with path-limit errors (`MSB3491` / `FTK1011` / `MSB6003`)

On Windows the native build can fail partway through `transcribe-cpp-sys` with
any of these (all the same root cause):

```
error MSB3491: Could not write lines to file "...VCTargetsPath.tlog\VCTargetsPath.lastbuildstate".
Path: ... exceeds the OS max path limit. The fully qualified file name must be less than 260 characters.
```

```
FileTracker : error FTK1011: could not create the new file tracking log file:
...\vulkan-shaders-gen-build\...\cmTC_xxxxx.tlog\link.write.1.tlog.
The system cannot find the path specified.
```

```
error MSB6003: The specified task executable "CL.exe" could not be run.
System.IO.DirectoryNotFoundException: Could not find a part of the path ...
```

This is **not** a code or toolchain problem - it's Windows' legacy 260-character
path limit (`MAX_PATH`), overflowed by the Vulkan shader generator's nested
CMake build tree on top of Cargo's already-deep
`target\release\build\<crate>-<hash>\out\build\...` directory.

Since `transcribe-cpp` 0.1.3 this is mitigated automatically: the native build
compiles through a short NTFS junction under `%LOCALAPPDATA%\tcs` (created
without admin rights), so a normal checkout builds with no setup. Enabling
Windows long paths does **not** reliably help here - MSBuild's native
`FileTracker` (`tracker.exe`) ignores the long-paths flag - which is why the
junction, not the registry flag, is the fix.

If you still see the errors above, junction creation was likely blocked
(filesystem or corporate policy) - the failing build's log then contains a
`transcribe-cpp-sys: could not create short build junction ...` warning - or
your checkout is deep enough to overflow even the shortened layout. Work
around either case with a short Cargo target directory:

```powershell
# Per-shell:
$env:CARGO_TARGET_DIR = "C:\h"

# Or persist it for all future terminals (note: redirects ALL your
# Rust projects' build output, not just Vaakora):
[Environment]::SetEnvironmentVariable('CARGO_TARGET_DIR', 'C:\h', 'User')
```

Artifacts then land in `C:\h\release\...` instead of the repo's
`target\`. Open a **new terminal** if you persisted the variable -
it is only picked up by freshly started processes. Then `bun run tauri dev`
and `bun run tauri build` work normally.

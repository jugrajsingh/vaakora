#!/usr/bin/env bash
# Prove a built app bundle is signed and its programs run, then write SHA256SUMS beside the dmg.
set -euo pipefail

usage() {
  echo "usage: $0 <app-path> <dmg-path>" >&2
  exit 2
}

[[ $# -eq 2 && -n "$1" && -n "$2" ]] || usage
app="${1%/}"
dmg="$2"

system="$(uname -s)"
if [[ "$system" != Darwin ]]; then
  echo "refusing: $0 runs on macOS only, this is $system" >&2
  exit 1
fi
for tool in codesign plutil shasum; do
  if ! command -v "$tool" >/dev/null; then
    echo "refusing: $tool is not on PATH" >&2
    exit 1
  fi
done

# The log is the only view of a failed run, so every command is printed before it runs.
show() {
  printf '+'
  printf ' %q' "$@"
  printf '\n'
}
run() {
  show "$@"
  "$@"
}

contents="$app/Contents"
llama="$contents/Helpers/llm/llama-server"
tts="$contents/Helpers/tts/vaakora-tts"
main="$contents/MacOS/vaakora"

if [[ ! -d "$contents" ]]; then
  echo "refusing: $app is not an app bundle" >&2
  exit 1
fi
if [[ ! -f "$dmg" ]]; then
  echo "refusing: $dmg is not a file" >&2
  exit 1
fi
# Listed before any check, so a missing or misplaced file shows in the log.
run ls -lR "$contents/MacOS" "$contents/Helpers" "$contents/Resources/notices"
# The licences of what the worker links statically, by the names tts-worker.sh writes.
for notice in INDIC-TINY-TTS-CODE-LICENSE ONNXRUNTIME-LICENSE ONNXRUNTIME-ThirdPartyNotices.txt; do
  if [[ ! -f "$contents/Resources/notices/$notice" ]]; then
    echo "refusing: the app holds no Resources/notices/$notice" >&2
    exit 1
  fi
done
for program in "$main" "$llama" "$tts"; do
  if [[ ! -f "$program" || ! -x "$program" ]]; then
    echo "refusing: $program is not an executable file" >&2
    exit 1
  fi
done

show plutil -extract CFBundleShortVersionString raw -o - "$contents/Info.plist"
version="$(plutil -extract CFBundleShortVersionString raw -o - "$contents/Info.plist")"
echo "$version"
dmg_name="$(basename "$dmg")"
want_name="Vaakora_${version}_aarch64.dmg"
if [[ "$dmg_name" != "$want_name" ]]; then
  echo "refusing: the dmg is named $dmg_name, want $want_name" >&2
  exit 1
fi

# The identity and flags of each signature; flags that name "runtime" mean the hardened runtime is on.
for signed in "$app" "$llama" "$tts"; do
  run codesign -dvv "$signed"
done
run codesign -d --entitlements - "$app"
run codesign --verify --deep --strict --verbose=2 "$app"

run "$llama" --version

self_test_prefix='self-test: ok onnxruntime '
show "$tts" --self-test
if self_test="$("$tts" --self-test 2>&1)"; then
  status=0
else
  status=$?
fi
printf '%s\n' "$self_test"
if [[ "$status" -ne 0 ]]; then
  echo "refusing: $tts --self-test exited $status" >&2
  exit 1
fi
found=no
while IFS= read -r line; do
  if [[ "$line" == "$self_test_prefix"* ]]; then
    found=yes
  fi
done <<<"$self_test"
if [[ "$found" != yes ]]; then
  echo "refusing: $tts --self-test printed no line starting '$self_test_prefix'" >&2
  exit 1
fi

run "$main" --help

dmg_dir="$(cd "$(dirname "$dmg")" && pwd)"
cd "$dmg_dir"
echo "+ shasum -a 256 $dmg_name > SHA256SUMS (in $dmg_dir)"
shasum -a 256 "$dmg_name" >SHA256SUMS
run cat SHA256SUMS
run shasum -a 256 -c SHA256SUMS
echo "smoke: ok $app and $dmg_dir/$dmg_name"

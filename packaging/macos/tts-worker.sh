#!/usr/bin/env bash
# Build the read-aloud worker for one macOS target and install it, with its notices, into <out-dir>.
set -euo pipefail

usage() {
  echo "usage: $0 <aarch64-apple-darwin|x86_64-apple-darwin> <out-dir>" >&2
  exit 2
}

[[ $# -eq 2 && -n "$2" ]] || usage
triple="$1"
out_dir="$2"
case "$triple" in
  aarch64-apple-darwin | x86_64-apple-darwin) ;;
  *) usage ;;
esac

system="$(uname -s)"
if [[ "$system" != Darwin ]]; then
  echo "refusing: $0 runs on macOS only, this is $system" >&2
  exit 1
fi
for tool in cargo otool; do
  if ! command -v "$tool" >/dev/null; then
    echo "refusing: $tool is not on PATH" >&2
    exit 1
  fi
done

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$HERE/../.." && pwd)"
# An absolute <out-dir> keeps its meaning after the cd below.
mkdir -p "$out_dir"
out_dir="$(cd "$out_dir" && pwd)"
cd "$ROOT"

# The Linux packages link ONNX Runtime dynamically through these; unset, ort links its own static library, so the app ships no ONNX Runtime dylib.
unset ORT_LIB_PATH ORT_LIB_LOCATION ORT_PREFER_DYNAMIC_LINK
cargo build --locked --release --package handy-tts --bin vaakora-tts --target "$triple"

worker="${CARGO_TARGET_DIR:-$ROOT/target}/$triple/release/vaakora-tts"
if [[ ! -x "$worker" ]]; then
  echo "refusing: the build wrote no $worker" >&2
  exit 1
fi
libraries="$(otool -L "$worker" | tail -n +2)"
if [[ -z "$libraries" ]]; then
  echo "refusing: otool lists no library for $worker" >&2
  exit 1
fi
while IFS= read -r line; do
  case "$line" in
    *onnxruntime*)
      echo "refusing: $worker links ONNX Runtime dynamically: $line" >&2
      exit 1
      ;;
  esac
done <<<"$libraries"

install -m 0755 "$worker" "$out_dir/vaakora-tts"
mkdir -p "$out_dir/notices"
install -m 0644 "$ROOT/crates/handy-tts/INDIC-TINY-TTS-CODE-LICENSE" "$out_dir/notices/INDIC-TINY-TTS-CODE-LICENSE"
echo "staged: vaakora-tts ($triple) and its notices at $out_dir"

#!/usr/bin/env bash
# Build the read-aloud worker for one macOS target and install it, with its notices, into <out-dir>.
set -euo pipefail

usage() {
  echo "usage: $0 <aarch64-apple-darwin|x86_64-apple-darwin> <out-dir>" >&2
  echo "  x86_64-apple-darwin needs ORT_LIB_PATH set to a directory holding a static ONNX Runtime" >&2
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
for tool in cargo otool curl shasum; do
  if ! command -v "$tool" >/dev/null; then
    echo "refusing: $tool is not on PATH" >&2
    exit 1
  fi
done

# The Linux packages link ONNX Runtime dynamically through these; unset, ort links a static library, so the app ships no ONNX Runtime dylib.
unset ORT_LIB_LOCATION ORT_PREFER_DYNAMIC_LINK
if [[ "$triple" == aarch64-apple-darwin ]]; then
  unset ORT_LIB_PATH
elif [[ -z "${ORT_LIB_PATH:-}" ]]; then
  echo "refusing: ort-sys 2.0.0-rc.15 ships no ONNX Runtime for x86_64-apple-darwin; set ORT_LIB_PATH to a directory holding a static one" >&2
  exit 1
fi
# cargo, cc and the linker all read this, so the worker and the libraries built for it share one floor.
export MACOSX_DEPLOYMENT_TARGET="${MACOSX_DEPLOYMENT_TARGET:-13.4}"

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$HERE/../.." && pwd)"
# The release ort-sys 2.0.0-rc.15 builds its aarch64-apple-darwin library from; a statically linked runtime ships its licence.
ORT_TAG=v1.31.0
ORT_NOTICES=(
  "LICENSE 2f07c72751aed99790b8a4869cf2311df85a860b22ded05fa22803587a48922c"
  "ThirdPartyNotices.txt 143764b952fdb1a7c69ce653bfba74a7744d6a8a573bfb73e235fba356c83de3"
)

fetched="$(mktemp -d)"
trap 'rm -rf "$fetched"' EXIT
for notice in "${ORT_NOTICES[@]}"; do
  name="${notice%% *}"
  want="${notice##* }"
  url="https://raw.githubusercontent.com/microsoft/onnxruntime/$ORT_TAG/$name"
  if ! curl -fsSL --retry 3 --output "$fetched/$name" "$url"; then
    echo "refusing: could not download $url" >&2
    exit 1
  fi
  have="$(shasum -a 256 "$fetched/$name")"
  have="${have%% *}"
  if [[ "$have" != "$want" ]]; then
    echo "refusing: $url has sha256 $have, want $want" >&2
    exit 1
  fi
done

# An absolute <out-dir> keeps its meaning after the cd below.
mkdir -p "$out_dir"
out_dir="$(cd "$out_dir" && pwd)"
cd "$ROOT"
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
  library="${line#"${line%%[![:space:]]*}"}"
  case "$library" in
    *onnxruntime*)
      echo "refusing: $worker links ONNX Runtime dynamically: $line" >&2
      exit 1
      ;;
    /usr/lib/* | /System/Library/*) ;;
    *)
      echo "refusing: $worker links a library outside /usr/lib and /System/Library: $line" >&2
      exit 1
      ;;
  esac
done <<<"$libraries"

install -m 0755 "$worker" "$out_dir/vaakora-tts"
mkdir -p "$out_dir/notices"
install -m 0644 "$ROOT/crates/handy-tts/INDIC-TINY-TTS-CODE-LICENSE" "$out_dir/notices/INDIC-TINY-TTS-CODE-LICENSE"
for notice in "${ORT_NOTICES[@]}"; do
  name="${notice%% *}"
  install -m 0644 "$fetched/$name" "$out_dir/notices/ONNXRUNTIME-$name"
done
echo "staged: vaakora-tts ($triple) and its notices at $out_dir"

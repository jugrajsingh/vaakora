#!/usr/bin/env bash
# Build the pinned llama-server for one macOS architecture and install it into <out-dir>.
set -euo pipefail

usage() {
  echo "usage: $0 <arm64|x86_64> <out-dir>" >&2
  exit 2
}

[[ $# -eq 2 && -n "$2" ]] || usage
arch="$1"
out_dir="$2"
case "$arch" in
  arm64) arch_flags=(-DGGML_METAL=ON -DGGML_METAL_EMBED_LIBRARY=ON -DGGML_NATIVE=OFF) ;;
  # The instruction sets are named so the binary never depends on the build machine or on ggml's defaults; they match the Linux x86-64-v3 build.
  x86_64) arch_flags=(-DGGML_METAL=OFF -DGGML_NATIVE=OFF -DGGML_ACCELERATE=ON -DGGML_SSE42=ON -DGGML_AVX=ON -DGGML_AVX2=ON -DGGML_BMI2=ON -DGGML_FMA=ON -DGGML_F16C=ON) ;;
  *) usage ;;
esac

system="$(uname -s)"
if [[ "$system" != Darwin ]]; then
  echo "refusing: $0 runs on macOS only, this is $system" >&2
  exit 1
fi
for tool in git cmake otool lipo; do
  if ! command -v "$tool" >/dev/null; then
    echo "refusing: $tool is not on PATH" >&2
    exit 1
  fi
done

# cmake and the compilers it runs both read this, so every object shares one floor.
export MACOSX_DEPLOYMENT_TARGET="${MACOSX_DEPLOYMENT_TARGET:-11.0}"

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
WORK="${RUNNER_TEMP:-$(dirname "$HERE")/.work}"
LLAMA_TAG=b11260
LLAMA_COMMIT=e904318a2d3e2382e78c98b4353c5dd569c079f6
LLAMA_SRC="$WORK/llama.cpp-$LLAMA_COMMIT"
LLAMA_BUILD="$WORK/llama-build-macos-$LLAMA_COMMIT-$arch"
server="$LLAMA_BUILD/bin/llama-server"

if [[ ! -d "$LLAMA_SRC/.git" ]]; then
  mkdir -p "$WORK"
  git clone --depth 1 --branch "$LLAMA_TAG" https://github.com/ggml-org/llama.cpp "$LLAMA_SRC"
fi
llama_have="$(git -C "$LLAMA_SRC" rev-parse HEAD)"
if [[ "$llama_have" != "$LLAMA_COMMIT" ]]; then
  echo "refusing: $LLAMA_SRC is at $llama_have, want $LLAMA_TAG = $LLAMA_COMMIT" >&2
  exit 1
fi

cmake -S "$LLAMA_SRC" -B "$LLAMA_BUILD" -DCMAKE_BUILD_TYPE=Release \
  -DBUILD_SHARED_LIBS=OFF -DGGML_OPENMP=OFF -DGGML_BLAS=OFF \
  -DGGML_VULKAN=OFF -DLLAMA_OPENSSL=OFF \
  -DLLAMA_BUILD_TESTS=OFF -DLLAMA_BUILD_EXAMPLES=OFF \
  -DLLAMA_BUILD_UI=OFF -DLLAMA_USE_PREBUILT_UI=OFF \
  -DCMAKE_OSX_ARCHITECTURES="$arch" -DCMAKE_OSX_DEPLOYMENT_TARGET="$MACOSX_DEPLOYMENT_TARGET" \
  "${arch_flags[@]}"
cmake --build "$LLAMA_BUILD" --target llama-server -j "$(sysctl -n hw.ncpu)"

if [[ ! -x "$server" ]]; then
  echo "refusing: the build wrote no $server" >&2
  exit 1
fi
archs="$(lipo -archs "$server")"
if [[ "$archs" != "$arch" ]]; then
  echo "refusing: $server holds '$archs', want $arch" >&2
  exit 1
fi
# The app ships this one file, so it may load only what every Mac already has.
libraries="$(otool -L "$server" | tail -n +2)"
if [[ -z "$libraries" ]]; then
  echo "refusing: otool lists no library for $server" >&2
  exit 1
fi
while IFS= read -r line; do
  library="${line#"${line%%[![:space:]]*}"}"
  case "$library" in
    /usr/lib/* | /System/Library/*) ;;
    *)
      echo "refusing: $server links a library outside /usr/lib and /System/Library: $line" >&2
      exit 1
      ;;
  esac
done <<<"$libraries"

mkdir -p "$out_dir"
install -m 0755 "$server" "$out_dir/llama-server"
echo "staged: llama-server $LLAMA_TAG ($LLAMA_COMMIT, $arch) at $out_dir/llama-server"

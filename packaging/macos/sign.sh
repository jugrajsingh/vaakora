#!/usr/bin/env bash
# Ad-hoc sign each file with the hardened runtime, then verify every signature.
set -euo pipefail

usage() {
  echo "usage: $0 <file>..." >&2
  exit 2
}

[[ $# -ge 1 ]] || usage

system="$(uname -s)"
if [[ "$system" != Darwin ]]; then
  echo "refusing: $0 runs on macOS only, this is $system" >&2
  exit 1
fi
if ! command -v codesign >/dev/null; then
  echo "refusing: codesign is not on PATH" >&2
  exit 1
fi
for file in "$@"; do
  if [[ -L "$file" || ! -f "$file" || ! -x "$file" ]]; then
    echo "refusing: $file is not a regular executable file" >&2
    exit 1
  fi
done

for file in "$@"; do
  codesign --force --sign - --options runtime --timestamp=none "$file"
done
for file in "$@"; do
  codesign --verify --strict "$file"
  echo "signed: $file"
done

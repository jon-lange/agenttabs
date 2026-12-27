#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p target
cd target
archive=chrome-headless-shell-mac-arm64.zip
checksum="b08e7beaf02a19e2ee5ed6955f9c3853ab9176cd5bb57ba87afbb82e9f81cc29  $archive"
if ! shasum -a 256 -c - <<<"$checksum" >/dev/null 2>&1; then
  curl -fsSL --retry 3 "https://cdn.playwright.dev/builds/cft/159.0.8154.6/mac-arm64/$archive" -o "$archive"
  shasum -a 256 -c - <<<"$checksum"
fi
unzip -qo "$archive"

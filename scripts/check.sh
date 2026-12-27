#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/.."

refuse() {
  local message=$1 pattern=$2 found; shift 2
  local status=0
  found=$(git grep --untracked -nIE "$pattern" -- "$@") || status=$?
  if [ "$status" -ne 1 ]; then printf '%s\n%s\n' "$(cut -c1-160 <<<"$found")" "$message" >&2; exit 1; fi
}
refuse 'A home path is committed. Write the file name or a path inside the repository.' '/(Users|home)/[a-z]' . ':!package-lock.json'
refuse 'A test sleeps. Wait for the event it needs.' 'thread::sleep' tests ':!tests/ratchets.rs'
refuse 'A test waits without an end. Use until from tests/common.' 'yield_now|spin_loop|^ *while .*\{\}' tests ':!tests/common'
refuse 'The browser sandbox and site isolation stay on.' '"--(no-sandbox|disable-site-isolation-trials|disable-web-security)' src

while IFS= read -r -d "" file; do
  if [[ -f "$file" ]]; then echo "Python file refused: $file" >&2; exit 1; fi
done < <(git ls-files -z --cached --others --exclude-standard -- "*.py")

cargo fmt --check
cargo clippy --lib --bins --quiet -- -D warnings -D clippy::unwrap_used -D clippy::expect_used -D clippy::panic -D clippy::unreachable -D clippy::unimplemented
cargo clippy --all-targets --quiet -- -D warnings
cargo test --quiet

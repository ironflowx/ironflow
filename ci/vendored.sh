#!/usr/bin/env bash
# Usage: ci/vendored.sh
# vendor/foundation/ holds foundation's files that this repository runs but Cargo does not hand it:
# its feature files, the steps of its run files, and the test helpers the tests include. Each must
# match, byte for byte, the file at the same path in foundation at the tag of the version
# Cargo.lock pins, `v<version>`.
set -euo pipefail
cd "$(dirname "$0")/.."
# The version of each foundation crate Cargo.lock takes from crates.io; this workspace's own have
# no source.
versions=$(awk '
  /^\[\[package\]\]/ { name = ""; version = "" }
  /^name = "ironflowx/ { name = $3 }
  /^version = / { version = $3 }
  /^source = "registry\+/ && name != "" { gsub(/"/, "", version); print version }
' Cargo.lock | sort -u)
if [ -z "$versions" ] || [ "$(wc -l <<<"$versions")" -ne 1 ]; then
  echo "vendored: Cargo.lock pins foundation at '${versions//$'\n'/ }', not at one version"
  exit 1
fi
rev=v$versions
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
status=0
while IFS= read -r file; do
  path=${file#vendor/foundation/}
  if ! curl -fsSL -o "$work/upstream" \
    "https://raw.githubusercontent.com/ironflowx/foundation/$rev/$path"; then
    echo "vendored: $path is not in foundation at $rev"
    status=1
  elif ! cmp -s "$work/upstream" "$file"; then
    diff -u "$work/upstream" "$file" || true
    echo "vendored: $file differs from foundation's at $rev"
    status=1
  fi
done < <(find vendor/foundation -type f | sort)
[ "$status" -ne 0 ] || echo "vendored: every file matches foundation at $rev"
exit $status

#!/usr/bin/env bash
# Usage: ci/vendored.sh
# vendor/foundation/ holds foundation's files that this repository runs but Cargo does not hand it:
# its feature files, the scenario steps of its run files, the test helpers the tests include, and
# ci/stable.sh, which repeats a tagged run of the behaviors (BEHAVIORS_TAG). Each must
# match, byte for byte, the file at the same path in foundation at the tag of the version
# Cargo.lock pins, `v<version>`, or at the commit it pins while an app pair waits for foundation to
# publish (foundation's ci/README.md, "A change the app must follow").
set -euo pipefail
cd "$(dirname "$0")/.."
rev=$(ci/foundation-pin.sh)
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

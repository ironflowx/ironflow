#!/usr/bin/env bash
# Usage: ci/vendored.sh
# vendor/foundation/ holds foundation's files that this repository runs but Cargo does not hand it:
# its feature files, the steps of its run files, and the test helpers the tests include. Each must
# match, byte for byte, the file at the same path in foundation at the tag of the version
# Cargo.lock pins, `v<version>`, or at the commit it pins while an app pair waits for foundation to
# publish (foundation's ci/README.md, "A change the app must follow").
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
# The commit of each foundation git source, whatever it names (rev, tag, branch or none).
pin='^source = "git+https://github.com/ironflowx/foundation[^#"]*#\([0-9a-f]*\)"$'
commits=$(sed -n "s|$pin|\1|p" Cargo.lock | sort -u)
if [ -n "$commits" ] && [ -z "$versions" ] && [ "$(wc -l <<<"$commits")" -eq 1 ]; then
  rev=$commits
elif [ -z "$commits" ] && [ -n "$versions" ] && [ "$(wc -l <<<"$versions")" -eq 1 ]; then
  rev=v$versions
else
  pins="${versions//$'\n'/ } ${commits//$'\n'/ }"
  echo "vendored: Cargo.lock pins foundation at '${pins# }', not at one version or one commit"
  exit 1
fi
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

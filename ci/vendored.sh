#!/usr/bin/env bash
# Usage: ci/vendored.sh
# vendor/foundation/ holds foundation's files that this repository runs but Cargo does not hand it:
# its feature files, the steps of its run files, the test helpers the tests include, and
# ci/stable.sh, which repeats a tagged run of the behaviors (BEHAVIORS_TAG). Each must
# match, byte for byte, the file at the same path in foundation at the tag of the version
# Cargo.lock pins, `v<version>`, or at the commit it pins while an app pair waits for foundation to
# publish (foundation's ci/README.md, "A change the app must follow").
set -euo pipefail
cd "$(dirname "$0")/.."
# Where Cargo.lock takes each foundation crate from (this workspace's own have no source): a
# crates.io version as its tag, or a commit of foundation's repository, whatever the git source
# names (rev, tag, branch or none). Any other source is refused, as are two pins.
pins=$(awk '
  /^\[\[package\]\]/ { name = ""; version = "" }
  /^name = "ironflowx/ { name = $3 }
  /^version = / { version = $3; gsub(/"/, "", version) }
  /^source = / && name != "" {
    source = $3
    gsub(/"/, "", source)
    if (source ~ /^registry\+/) {
      print "v" version
    } else if (source ~ /^git\+https:\/\/github\.com\/ironflowx\/foundation(\?[^#]*)?#[0-9a-f]+$/) {
      sub(/.*#/, "", source)
      print source
    } else {
      print "unsupported " source
    }
  }
' Cargo.lock | sort -u)
if [ -n "$pins" ] && [ "$(wc -l <<<"$pins")" -eq 1 ] && [[ $pins != unsupported* ]]; then
  rev=$pins
else
  echo "vendored: Cargo.lock pins foundation at '${pins//$'\n'/, }', not at one version or one commit"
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

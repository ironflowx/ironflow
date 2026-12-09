#!/usr/bin/env bash
# Usage: ci/foundation-pin.sh
# Prints where Cargo.lock takes foundation from, as a ref of foundation's repository: the tag of
# a crates.io version, `v<version>`, or the commit it pins while an app pair waits for foundation
# to publish (foundation's ci/README.md, "A change the app must follow"). ci/vendored.sh and
# ci/verify-release-archive.sh compare this repository's copies of foundation's files with
# foundation's at that ref.
set -euo pipefail
cd "$(dirname "$0")/.."
# Each foundation crate's source (this workspace's own have none): a crates.io version as its
# tag, or a commit of foundation's repository, whatever the git source names (rev, tag, branch or
# none). Any other source is refused, as are two pins.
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
if [ -z "$pins" ] || [ "$(wc -l <<<"$pins")" -ne 1 ] || [[ $pins == unsupported* ]]; then
  echo "foundation-pin: Cargo.lock pins foundation at '${pins//$'\n'/, }', not at one version or one commit" >&2
  exit 1
fi
echo "$pins"

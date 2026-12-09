#!/usr/bin/env bash
# Usage: ci/release-script-builds.sh [<script>...]   (default: the scripts of a release archive)
# ci/no-release-fault-points.sh reads release.yml, and not the scripts its archive job runs. This
# keeps Cargo out of them but for two lines, word for word: the `cargo metadata` of
# ci/foundation-proto.sh, which builds nothing, and the one build of ci/descriptor-set.sh, which
# selects ironflowx-cli's descriptor_set example alone and no feature. Any other line that names
# cargo, a comment aside, is refused: a build belongs in release.yml, where the other check
# reads it.
set -euo pipefail
cd "$(dirname "$0")/.."
if [ $# -eq 0 ]; then
  # What release.yml's archive job runs, and what those run. Not this script, which names the
  # two lines.
  set -- ci/release-archive.sh ci/release-archive-fixtures.sh ci/release-checksum.sh \
    ci/release-static.sh ci/release-static-fixtures.sh ci/verify-release-archive.sh \
    ci/descriptor-set.sh ci/foundation-pin.sh ci/foundation-proto.sh ci/must-reject.sh
fi
found=$(awk '
  /^[[:space:]]*#/ { next }
  /(^|[^A-Za-z0-9_])cargo([^A-Za-z0-9_]|$)/ {
    line = $0
    sub(/^[[:space:]]+/, "", line)
    if (line == "manifest=$(cargo metadata --format-version 1 --locked \\") next
    if (line == "cargo run --quiet --release --locked -p ironflowx-cli --example descriptor_set --target \"$1\"") next
    print "release-script-builds: " FILENAME ":" FNR ": a Cargo command of its own"
  }
' "$@")
if [ -n "$found" ]; then
  echo "$found"
  exit 1
fi
echo "release-script-builds: the archive scripts build only the descriptor_set example"

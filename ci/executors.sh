#!/usr/bin/env bash
# Usage: ci/executors.sh [<dir>]   (default: examples)
# OPR-9, the app's half: the reference executors stay byte for byte the files ironflow#64 merged,
# which made them kit subjects, with the stop of ironflow#80 and the ps checks of ironflow#75 in
# executor.sh and a SIGTERM that always ends the wait in executor.py, so a change to the step
# protocol cannot hide in them.
# ci/executors.sha256 holds their digests.
# <dir> stands in for examples/, for the fixture.
set -euo pipefail
cd "$(dirname "$0")/.."
dir=${1:-examples}
status=0
while read -r sum name; do
  if [ "$(shasum -a 256 <"$dir/$name" | cut -d' ' -f1)" != "$sum" ]; then
    echo "executors: $dir/$name differs from the reference executor"
    status=1
  fi
done <ci/executors.sha256
[ "$status" -ne 0 ] || echo "executors: both match"
exit $status

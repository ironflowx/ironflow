#!/usr/bin/env bash
# Usage: ci/executors.sh [<dir> [<0.5-dir>]]   (default: examples ci/fixtures/executors-v0.5)
# OPR-9, the app's half: the reference executors stay byte for byte the files ironflow#64 merged,
# which made them kit subjects, with the stop of ironflow#80, the ps checks of ironflow#75 and the
# timeout's report before a refused heartbeat's in executor.sh, a SIGTERM that always ends the wait
# in executor.py, and the step timeout of ironflow#82 and the drain's reason of ironflow#99 in
# both, and in executor.py a step's cleanup that work() finishes when a raise cut it short, so a
# change to the step protocol cannot hide in them.
# TMR-9: the 0.5 executors stay byte for byte those of the tag v0.5.0, so what they prove is that
# an executor written for 0.5 still works.
# ci/executors.sha256 and ci/executors-v0.5.sha256 hold their digests.
# <dir> and <0.5-dir> stand in for the default directories, for the fixture.
set -euo pipefail
cd "$(dirname "$0")/.."
status=0

# check <dir> <digests> <whose>: each file <digests> names is, in <dir>, <whose> reference executor.
check() {
  local sum name
  while read -r sum name; do
    if [ "$(shasum -a 256 <"$1/$name" | cut -d' ' -f1)" != "$sum" ]; then
      echo "executors: $1/$name differs from $3 reference executor"
      status=1
    fi
  done <"$2"
}

check "${1:-examples}" ci/executors.sha256 "today's"
check "${2:-ci/fixtures/executors-v0.5}" ci/executors-v0.5.sha256 "release 0.5's"
[ "$status" -ne 0 ] || echo "executors: all four match"
exit $status

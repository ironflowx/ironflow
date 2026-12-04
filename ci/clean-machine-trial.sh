#!/usr/bin/env bash
# Usage: ci/clean-machine-trial.sh <ironflowx> [<functions-dir>]
# The clean-machine trial (#35, #47): with the released binary, bash, jq and python3 and nothing
# else, a three-step function runs with each reference executor, and again with the executor, then
# the engine, killed with SIGKILL during step 2. Each run must complete, and no step with a
# recorded outcome may run again: each step's work happens once, but step 2's twice after the
# executor's kill, since it had none. The function is executors.feature's, from <functions-dir>
# (default: its directory in crates/ironflowx-behaviors), which stands in for the fixture.
# ci/README.md, "Releases", says how to run it on a fresh machine.
set -euo pipefail
repo=$(cd "$(dirname "$0")/.." && pwd)
bin=$(command -v "${1:?usage: ci/clean-machine-trial.sh <ironflowx> [<functions-dir>]}") || {
  echo "trial: no binary $1"
  exit 2
}
bin_dir=$(cd "$(dirname "$bin")" && pwd)
bin=$bin_dir/$(basename "$bin")
functions=$(cd "${2:-$repo/crates/ironflowx-behaviors/tests/behaviors/executors}" && pwd)
for tool in bash jq python3 ps pgrep; do
  command -v "$tool" >/dev/null || {
    echo "trial: needs $tool"
    exit 2
  }
done
# Only this trial's settings reach the binary and the executors.
for name in "${!IRONFLOWX_@}"; do unset "$name"; done
# An exported SHELLOPTS would carry `set -m` into the supervisors, whose jobs would then leave
# the group cleanup kills.
export -n SHELLOPTS
# A template, so that macOS's mktemp also honors TMPDIR.
root=$(mktemp -d "${TMPDIR:-/tmp}/ironflow-trial.XXXXXXXX")
# The bash executor runs `ironflowx` from PATH: this one, not another installed copy.
mkdir "$root/bin"
ln -s "$bin" "$root/bin/ironflowx"
export PATH="$root/bin:$PATH"
groups=()
stop_all() {
  local group
  for group in ${groups[@]+"${groups[@]}"}; do kill -KILL -- "-$group" 2>/dev/null || true; done
  wait 2>/dev/null || true
  groups=()
}
finish() {
  local status=$?
  trap '' INT TERM
  stop_all
  if [ "$status" -eq 0 ]; then
    rm -rf "$root"
  else
    echo "trial: logs kept in $root"
  fi
}
trap finish EXIT
signals() {
  trap 'exit 130' INT
  trap 'exit 143' TERM
}
signals

# Starts its command in the background, in a group of its own led by `last`, a shell that stays
# until the group is killed, so that the group's ID is never another's; a signal that arrives
# before the group is in `groups` is acted on after, so that cleanup reaches it.
launch() {
  local pending=
  trap 'pending=130' INT
  trap 'pending=143' TERM
  # Job control for the fork alone: it makes the group; on, it would report each kill.
  set -m
  bash -c '"$@" & while :; do sleep 1; done' launch "$@" &
  last=$!
  set +m
  groups+=("$last")
  signals
  [ -z "$pending" ] || exit "$pending"
}

# Calls its command every 0.1 s until it succeeds, for $2 seconds; a call already under way when
# they pass ends within the CLI's 30-second deadline.
until_ok() {
  local what=$1 end=$((SECONDS + $2))
  shift 2
  while ! "$@" >/dev/null 2>&1; do
    if [ "$SECONDS" -ge "$end" ]; then
      echo "trial: $label: no $what"
      return 1
    fi
    sleep 0.1
  done
}

serve() {
  launch "$bin" serve --listen "$1" --data-dir "$dir/data" 2>>"$dir/serve.log"
  serve_pid=$last
}

listening() {
  url=$(jq -Rr 'fromjson? | select(.fields.message == "listening") | .fields.url' \
    "$dir/serve.log" | tail -n 1)
  [ -n "$url" ]
}

ready() { "$bin" whoami --url "$url" --key-file "$dir/data/admin.key"; }

executor() {
  local cmd
  case $lang in
  sh) cmd=(bash "$repo/examples/executor.sh" order@v1 "$functions/order.sh") ;;
  py) cmd=(python3 "$repo/examples/executor.py" order@v1 "$functions/order.py") ;;
  esac
  # 10-second leases: a killed executor's run is claimed again 10 seconds on.
  # In the environment, not on the supervisor's command line, where ps would show the key.
  IRONFLOWX_URL=$url IRONFLOWX_KEY=$key XTR_DIR=$dir XTR_PAY=$pay TMPDIR=$dir \
    launch "${cmd[@]}" 10 </dev/null >>"$dir/executor.log" 2>&1
  executor_pid=$last
}

written() { grep -qx pay "$dir/lines"; }

ended() {
  answer=$("$bin" runs get --url "$url" --key-file "$dir/data/admin.key" --run-id "$run")
  status=$(jq -r .status <<<"$answer")
  [ "$status" = completed ] || [ "$status" = failed ]
}

# One trial: executor $1 (sh or py), and SIGKILL to $2 (nothing, executor or engine) in step 2.
trial() {
  lang=$1
  label="$1, $2 killed"
  dir=$root/$1-$2
  pay=
  [ "$2" = nothing ] || pay="wait"
  mkdir "$dir"
  : >"$dir/lines"
  serve 127.0.0.1:0
  until_ok "listening line" 20 listening
  until_ok "ready engine" 20 ready
  admin=(--url "$url" --key-file "$dir/data/admin.key")
  "$bin" functions put "${admin[@]}" --name order --code v1 >/dev/null
  key=$("$bin" keys create "${admin[@]}" --scopes execute | jq -r .key)
  run=$("$bin" runs start "${admin[@]}" --function order --input '{"id": 7}' | jq -r .run_id)
  executor
  case $2 in
  executor)
    until_ok "step 2" 30 written
    # The executor's whole group, the step it was running too, as a crash of its machine would;
    # once reaped, the group is out of `groups`, whose IDs cleanup kills.
    kill -KILL -- "-$executor_pid"
    wait "$executor_pid" 2>/dev/null || true
    groups=("$serve_pid")
    touch "$dir/go"
    executor
    ;;
  engine)
    until_ok "step 2" 30 written
    kill -KILL -- "-$serve_pid"
    wait "$serve_pid" 2>/dev/null || true
    groups=("$executor_pid")
    serve "${url#http://}"
    until_ok "ready engine after the kill" 20 ready
    touch "$dir/go"
    ;;
  esac
  until_ok "end of run $run" 90 ended
  local lines output want="reserve pay notify"
  [ "$2" != executor ] || want="reserve pay pay notify"
  lines=$(paste -sd' ' "$dir/lines")
  output=$(jq -c .output <<<"$answer")
  if [ "$status" != completed ] || ! jq -e '.output == {"id": 7, "done": true}' \
    <<<"$answer" >/dev/null; then
    echo "trial: $label: run $run $status with $output, not completed with {\"id\":7,\"done\":true}"
    return 1
  fi
  if [ "$lines" != "$want" ]; then
    echo "trial: $label: steps' work ran as '$lines', not '$want'"
    return 1
  fi
  stop_all
  echo "trial: $label: run $run completed with $output, steps '$lines'"
}

"$bin" version
for lang in sh py; do
  for victim in nothing executor engine; do
    trial "$lang" "$victim"
  done
done
echo "trial: passed"

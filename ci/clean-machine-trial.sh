#!/usr/bin/env bash
# Usage: ci/clean-machine-trial.sh <ironflowx> [<functions-dir>]
# The clean-machine trial (#35, #47, #85): with the released binary, bash, jq and python3 and
# nothing else, a three-step function runs with each reference executor, and again with the
# executor, then the engine, killed with SIGKILL during step 2. Each run must complete, and no step
# with a recorded outcome may run again: each step's work happens once, but step 2's twice after the
# executor's kill, since it had none. Then the timers: with each executor a run sleeps and a step
# times out, and with none a run times out. The functions, but the one that sleeps, are
# executors.feature's, from <functions-dir> (default: its directory in crates/ironflowx-behaviors),
# which stands in for the fixture.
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
for tool in bash jq python3 ps; do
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

# A fresh engine in $root/$1, its admin flags and an executor's key.
engine() {
  dir=$root/$1
  mkdir "$dir"
  serve 127.0.0.1:0
  until_ok "listening line" 20 listening
  until_ok "ready engine" 20 ready
  admin=(--url "$url" --key-file "$dir/data/admin.key")
  key=$("$bin" keys create "${admin[@]}" --scopes execute | jq -r .key)
}

# An executor of function $1, whose code is $2.sh or $2.py.
executor() {
  local cmd
  case $lang in
  sh) cmd=(bash "$repo/examples/executor.sh" "$1@v1" "$2.sh") ;;
  py) cmd=(python3 "$repo/examples/executor.py" "$1@v1" "$2.py") ;;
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

# Whether no process is left in the group $1, a zombie neither. Only ESRCH says so: on macOS
# kill(2) gives EPERM for a group whose processes are zombies or still exiting, and an engine that
# SIGKILL ends there can still hold its listener then. By errno, not by message.
gone() {
  python3 -c '
import os, sys
try:
    os.killpg(int(sys.argv[1]), 0)
except ProcessLookupError:
    sys.exit(0)
except PermissionError:
    pass
sys.exit(1)' "$1"
}

# Kills the group $1 with SIGKILL, and waits for all of it, not its leader alone: an engine still
# dying holds its address. The group leaves `groups` as it is killed: once it has ended, the
# system can give its ID to another, which cleanup must not kill. A signal that arrives in between
# is acted on after.
crash() {
  local group kept=() pending=
  trap 'pending=130' INT
  trap 'pending=143' TERM
  kill -KILL -- "-$1"
  for group in ${groups[@]+"${groups[@]}"}; do [ "$group" = "$1" ] || kept+=("$group"); done
  groups=(${kept[@]+"${kept[@]}"})
  signals
  [ -z "$pending" ] || exit "$pending"
  wait "$1" 2>/dev/null || true
  until_ok "end of the killed processes" 20 gone "$1"
}

# One trial: executor $1 (sh or py), and SIGKILL to $2 (nothing, executor or engine) in step 2.
trial() {
  lang=$1
  label="$1, $2 killed"
  pay=
  [ "$2" = nothing ] || pay="wait"
  engine "$1-$2"
  : >"$dir/lines"
  "$bin" functions put "${admin[@]}" --name order --code v1 >/dev/null
  run=$("$bin" runs start "${admin[@]}" --function order --input '{"id": 7}' | jq -r .run_id)
  executor order "$functions/order"
  case $2 in
  executor)
    until_ok "step 2" 30 written
    # The executor's whole group, the step it was running too, as a crash of its machine would.
    crash "$executor_pid"
    touch "$dir/go"
    executor order "$functions/order"
    ;;
  engine)
    until_ok "step 2" 30 written
    crash "$serve_pid"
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

sleeping() { "$bin" runs explain "${admin[@]}" --run-id "$run" | jq -e '.reason == "sleeping"'; }

# A run that sleeps 5 seconds in step 1 holds no lease meanwhile, and then completes.
sleep_trial() {
  lang=$1
  label="$1, a sleep"
  pay=
  engine "$1-sleep"
  cat >"$dir/nap.sh" <<'E'
main() {
  step --sleep 5 nap || return
  step echo echo '"awake"' || return
  echo "$REPLY"
}
E
  cat >"$dir/nap.py" <<'E'
def main(value, step):
    step("nap", sleep_seconds=5)
    return step("echo", lambda: "awake")
E
  "$bin" functions put "${admin[@]}" --name nap --code v1 >/dev/null
  run=$("$bin" runs start "${admin[@]}" --function nap | jq -r .run_id)
  executor nap "$dir/nap"
  until_ok "sleep of run $run" 20 sleeping
  ended || true
  if ! jq -e '.status == "queued" and (has("lease_until") | not)' <<<"$answer" >/dev/null; then
    echo "trial: $label: run $run holds a lease, or is not queued, while it sleeps: $answer"
    return 1
  fi
  until_ok "end of run $run" 30 ended
  if ! jq -e '.status == "completed" and .output == "awake"' <<<"$answer" >/dev/null; then
    echo "trial: $label: run $run did not complete with \"awake\": $answer"
    return 1
  fi
  # In whole seconds: the sleep began after the run was made.
  if ! jq -e 'def s: .[0:19] + "Z" | fromdateiso8601; (.ended_at | s) - (.created_at | s) >= 5' \
    <<<"$answer" >/dev/null; then
    echo "trial: $label: run $run woke before its 5 seconds were up: $answer"
    return 1
  fi
  stop_all
  echo "trial: $label: run $run slept 5 seconds with no lease and completed"
}

# Whether every child process that a step of `child` started has ended.
childless() {
  local child
  while read -r child; do
    case $(ps -o stat= -p "$child" 2>/dev/null) in '' | Z*) ;; *) return 1 ;; esac
  done <"$dir/children"
}

# A step with a 2 second timeout and 2 attempts, whose child process sleeps 60 seconds. On this
# fresh engine the first attempt times out once the engine has been open for its lease's length,
# 10 seconds.
step_timeout_trial() {
  lang=$1
  label="$1, a step timeout"
  pay=
  engine "$1-step-timeout"
  : >"$dir/children"
  "$bin" functions put "${admin[@]}" --name child --code v1 --step-timeout-seconds 2 \
    --max-attempts 2 >/dev/null
  run=$("$bin" runs start "${admin[@]}" --function child | jq -r .run_id)
  executor child "$functions/child"
  until_ok "end of run $run" 20 ended
  local attempts
  attempts=$(grep -c . "$dir/children") || true
  if [ "$attempts" -ne 2 ] ||
    ! jq -e '.error.code == "ironflowx.step_timed_out"' <<<"$answer" >/dev/null; then
    echo "trial: $label: run $run, after $attempts attempts, did not time out on its second: $answer"
    return 1
  fi
  until_ok "end of the steps' child processes" 5 childless
  stop_all
  echo "trial: $label: run $run failed after 2 attempts, and no child process is left"
}

# A run with a 3 second timeout and no executor.
run_timeout_trial() {
  label="a run timeout"
  engine run-timeout
  "$bin" functions put "${admin[@]}" --name late --code v1 --run-timeout-seconds 3 >/dev/null
  run=$("$bin" runs start "${admin[@]}" --function late | jq -r .run_id)
  until_ok "end of run $run" 10 ended
  if ! jq -e '.error.code == "ironflowx.run_timed_out"' <<<"$answer" >/dev/null; then
    echo "trial: $label: run $run did not time out: $answer"
    return 1
  fi
  if ! "$bin" events list "${admin[@]}" --name ironflowx.run.failed |
    jq -e --arg run "$run" '[.events[].data.run_id] == [$run]' >/dev/null; then
    echo "trial: $label: run $run has no ironflowx.run.failed event, or more than one"
    return 1
  fi
  stop_all
  echo "trial: $label: run $run failed with no executor, and left its event"
}

"$bin" version
for lang in sh py; do
  for victim in nothing executor engine; do
    trial "$lang" "$victim"
  done
done
for lang in sh py; do
  sleep_trial "$lang"
  step_timeout_trial "$lang"
done
run_timeout_trial
echo "trial: passed"

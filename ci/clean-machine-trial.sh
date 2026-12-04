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
export PATH="$bin_dir:$PATH"
root=$(mktemp -d)
pids=()
finish() {
  local status=$?
  for pid in ${pids[@]+"${pids[@]}"}; do kill -KILL "$pid" 2>/dev/null || true; done
  wait 2>/dev/null || true
  if [ "$status" -eq 0 ]; then
    rm -rf "$root"
  else
    echo "trial: logs kept in $root"
  fi
}
trap finish EXIT

# Calls its command every 0.1 s until it succeeds, for at most $2 seconds.
until_ok() {
  local what=$1 tenths=$(($2 * 10))
  shift 2
  while ! "$@" >/dev/null 2>&1; do
    tenths=$((tenths - 1))
    if [ "$tenths" -le 0 ]; then
      echo "trial: $label: no $what"
      return 1
    fi
    sleep 0.1
  done
}

serve() {
  ironflowx serve --listen "$1" --data-dir "$dir/data" 2>>"$dir/serve.log" &
  serve_pid=$!
  pids+=("$serve_pid")
}

listening() {
  url=$(jq -Rr 'fromjson? | select(.fields.message == "listening") | .fields.url' \
    "$dir/serve.log" | tail -n 1)
  [ -n "$url" ]
}

ready() { ironflowx whoami --url "$url" --key-file "$dir/data/admin.key"; }

executor() {
  local cmd
  case $lang in
  sh) cmd=(bash "$repo/examples/executor.sh" order@v1 "$functions/order.sh") ;;
  py) cmd=(python3 "$repo/examples/executor.py" order@v1 "$functions/order.py") ;;
  esac
  # 10-second leases: a killed executor's run is claimed again 10 seconds on.
  IRONFLOWX_URL=$url IRONFLOWX_KEY=$key XTR_DIR=$dir XTR_PAY=$pay TMPDIR=$dir \
    "${cmd[@]}" 10 </dev/null >>"$dir/executor.log" 2>&1 &
  executor_pid=$!
  pids+=("$executor_pid")
}

written() { grep -qx pay "$dir/lines"; }

ended() {
  answer=$(ironflowx runs get --url "$url" --key-file "$dir/data/admin.key" --run-id "$run")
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
  serve 127.0.0.1:0
  until_ok "listening line" 20 listening
  until_ok "ready engine" 20 ready
  admin=(--url "$url" --key-file "$dir/data/admin.key")
  ironflowx functions put "${admin[@]}" --name order --code v1 >/dev/null
  key=$(ironflowx keys create "${admin[@]}" --scopes execute | jq -r .key)
  run=$(ironflowx runs start "${admin[@]}" --function order --input '{"id": 7}' | jq -r .run_id)
  executor
  case $2 in
  executor)
    until_ok "step 2" 30 written
    kill -KILL "$executor_pid"
    wait "$executor_pid" 2>/dev/null || true
    touch "$dir/go"
    executor
    ;;
  engine)
    until_ok "step 2" 30 written
    kill -KILL "$serve_pid"
    wait "$serve_pid" 2>/dev/null || true
    serve "${url#http://}"
    until_ok "ready engine after the kill" 20 ready
    touch "$dir/go"
    ;;
  esac
  until_ok "end of run $run" 90 ended
  local lines output done='{"id":7,"done":true}' want="reserve pay notify"
  [ "$2" != executor ] || want="reserve pay pay notify"
  lines=$(paste -sd' ' "$dir/lines")
  output=$(jq -c .output <<<"$answer")
  if [ "$status" != completed ] || [ "$lines" != "$want" ] || [ "$output" != "$done" ]; then
    echo "trial: $label: run $run $status with $output, steps '$lines';" \
      "want completed with $done, '$want'"
    return 1
  fi
  for pid in ${pids[@]+"${pids[@]}"}; do kill -KILL "$pid" 2>/dev/null || true; done
  wait 2>/dev/null || true
  pids=()
  echo "trial: $label: run $run completed with $output, steps '$lines'"
}

"$bin" version
for lang in sh py; do
  for victim in nothing executor engine; do
    trial "$lang" "$victim"
  done
done
echo "trial: passed"

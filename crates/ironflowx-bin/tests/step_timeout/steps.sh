# shellcheck shell=bash
# FILE for `examples/executor.sh` in `tests/step_timeout.rs`: `main` performs, in order, each step
# that the run's input, a JSON list of names, names, each by the function of that name. Each such
# function first adds its name, a line, to the file that `STEPS_STARTED` names.

# Says that the work of step $1 has started.
mark_started() {
  echo "$1" >>"$STEPS_STARTED"
}

# Ends at once.
quick() {
  mark_started quick
  echo null
}

# Works until it is stopped: its `sleep` is longer than any test.
hang() {
  mark_started hang
  sleep 600 &
  wait
}

# Works until it is killed: it ignores SIGTERM, and so does its `sleep`, so the executor ends it
# by SIGKILL, 10 s after it stops it.
stubborn() {
  mark_started stubborn
  trap '' TERM
  sleep 600 &
  wait
}

main() {
  local name
  for name in $(jq -r '.[]' <<<"$1"); do
    step "$name" "$name" || return
  done
  echo null
}

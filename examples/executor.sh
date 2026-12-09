#!/usr/bin/env bash
# A reference executor: bash, the ironflowx CLI and jq, and nothing else. It claims the runs of one
# function, asks the engine about each step and reports it. docs/executors.md explains the loop.
#
# Usage: executor.sh NAME@CODE FILE [LEASE_SECONDS]
#
# FILE is bash that defines `main`, the function's code. `main` gets the run's input as JSON in $1,
# an event's data or a started run's input, and prints the run's output as JSON. In it,
# `step [--once] NAME COMMAND...` performs one step: COMMAND prints the step's output as JSON and
# exits 0, or exits nonzero with the failure's message as its last line of stderr. `step` sets
# REPLY to the step's output, or to its error and returns 75. When `main` returns 75, as
# `step ... || return` does, the run fails with the last failed step's error; another nonzero
# status is a failure of the body. A step that starts processes should end them on SIGTERM.
# IRONFLOWX_URL and IRONFLOWX_KEY, a key with the `execute` scope, name the engine and the key, as
# for the CLI. Besides bash and jq it needs ps and pgrep.
set -u

if [ $# -lt 2 ] || [ $# -gt 3 ]; then
  echo "usage: executor.sh NAME@CODE FILE [LEASE_SECONDS]" >&2
  exit 2
fi
pair=$1
lease_seconds=${3:-}
# shellcheck source=/dev/null
. "$2" || exit 2
tmp=$(mktemp -d) || exit 1
trap 'rm -rf "$tmp"' EXIT

log() { printf 'executor: %s\n' "$*" >&2; }

# Whether process $1 has ended: gone, or a zombie its parent has yet to reap.
gone() {
  case $(ps -o stat= -p "$1" 2>/dev/null) in '' | Z*) return 0 ;; esac
  return 1
}

# Runs `ironflowx ARGS...`: its answer in `answer`, a refusal's message in `message`, the CLI's exit
# code returned. While the engine is unavailable (8), or its answer was lost (6), it sends the call
# again: an execution call sent again repeats no work, and the run of a claim whose answer was lost
# waits for its lease to lapse. A turn or heartbeat whose executor is gone calls nothing more.
call() {
  local code
  while :; do
    ! gone "$$" || exit 1
    answer=$(ironflowx "$@" 2>&1)
    code=$?
    [ "$code" -eq 8 ] || [ "$code" -eq 6 ] || break
    log "unavailable: $(jq -r .message <<<"$answer" 2>/dev/null)"
    sleep 1
    # Stopping: an idle claim need not wait for the engine.
    if [ -n "${stopping:-}" ] && [ "$2" = claim ]; then
      answer='{}'
      return 0
    fi
  done
  message=
  if [ "$code" -ne 0 ]; then
    message=$(jq -r .message <<<"$answer" 2>/dev/null) || message=$answer
  fi
  return "$code"
}

# In a run's turn: a conflict says stop working on the run; any other refusal stops the executor.
refused() {
  if [ "$1" -eq 9 ]; then
    log "conflict: $message"
    exit 0
  fi
  log "refused: $message"
  exit "$1"
}

must() { call "$@" || refused $?; }

# What an answer to a step's call means for the code.
outcome() {
  case $(jq -r 'keys[0]' <<<"$answer") in
    completed) REPLY=$(jq -c '.completed.output' <<<"$answer") ;;
    failed)
      REPLY=$(jq -c '.failed.error' <<<"$answer")
      failed_step=$position
      return 75
      ;;
    *) ended ;;
  esac
}

# The run's turn is over: it ended, or it waits for a retry.
ended() {
  if jq -e .retry >/dev/null <<<"$answer"; then
    log "retry at $(jq -r .retry.due_at <<<"$answer")"
  else
    log "run $(jq -r '.ended.run | "\(.run_id) \(.status)"' <<<"$answer")"
  fi
  exit 0
}

# Stops a process and every process under it, each frozen first so that it starts no other. Each
# is sent SIGTERM once the processes under it have ended, its parent still frozen, so that none
# outlives its parent: in launchd's session, where launchd's jobs run, macOS counts a process
# that ends after its parent as one leaving the group, and with a process of the group frozen it
# then sends the whole group, this executor too, SIGHUP (ironflow#69). Returns once all but $1
# have ended.
stop_tree() {
  local child children
  kill -STOP "$1" 2>/dev/null || return 0
  children=$(pgrep -P "$1")
  for child in $children; do
    stop_tree "$child"
  done
  for child in $children; do
    until gone "$child"; do sleep 0.1; done
  done
  kill -TERM "$1" 2>/dev/null
  kill -CONT "$1" 2>/dev/null
}

# Stops the turn, then waits until none of its processes is left, a step's shutdown handler
# included, so that no work goes on once the run is given back.
stop_turn() {
  stop_tree "$1"
  wait "$1"
  exit 143
}

step() {
  local once='' name code
  if [ "$1" = --once ]; then
    once=1
    shift
  fi
  name=$1
  shift
  position=$((position + 1))
  must executions begin-step --lease "$lease" --position "$position" --name="$name" ${once:+--once}
  if jq -e .run >/dev/null <<<"$answer"; then
    # A subshell, so that a step that calls `exit` still has its outcome recorded.
    ("$@") >"$tmp/step" 2>"$tmp/stderr"
    code=$?
    if [ "$code" -eq 0 ]; then
      [ -s "$tmp/step" ] || echo null >"$tmp/step"
      call executions complete-step --lease "$lease" --position "$position" --output "@$tmp/step"
      code=$?
      if [ "$code" -eq 2 ] || [ "$code" -eq 7 ]; then
        # The output was refused: record the failure, final, rather than run the step again.
        must executions fail-step --lease "$lease" --position "$position" --message="$message" --final
      elif [ "$code" -ne 0 ]; then
        refused "$code"
      fi
    else
      # The last line, within the engine's 8,192 bytes and valid UTF-8, with no NUL.
      message=$(tail -n 1 "$tmp/stderr" | tr -d '\000' | head -c 8192 | iconv -c -f UTF-8 -t UTF-8)
      must executions fail-step --lease "$lease" --position "$position" \
        --message="${message:-$name exited with status $code}"
    fi
  fi
  outcome
}

# The code, then the run's end.
turn() {
  local rc
  lease=$(jq -r .claim.lease <<<"$1")
  position=0
  failed_step=
  main "$(jq -c 'if .claim.event then .claim.event.data else .claim.input end' <<<"$1")" \
    >"$tmp/output"
  rc=$?
  if [ "$rc" -eq 75 ] && [ -n "$failed_step" ]; then
    must executions fail --lease "$lease" --failed-step "$failed_step"
  elif [ "$rc" -ne 0 ]; then
    must executions fail --lease "$lease" --message "main exited with status $rc"
  else
    [ -s "$tmp/output" ] || echo null >"$tmp/output"
    call executions complete --lease "$lease" --steps "$position" --output "@$tmp/output"
    rc=$?
    if [ "$rc" -eq 2 ] || [ "$rc" -eq 7 ]; then
      must executions fail --lease "$lease" --message="$message" --final
    elif [ "$rc" -ne 0 ]; then
      refused "$rc"
    fi
  fi
  ended
}

# One turn at a claimed run, in a subshell of its own, which exits 0 once the turn is over. The
# turn runs in the background, so that SIGTERM stops it, and whatever it runs, wherever it is.
perform() {
  local pid='' stop=''
  trap 'stop=1; [ -z "$pid" ] || stop_turn "$pid"' TERM
  turn "$1" &
  pid=$!
  [ -z "$stop" ] || stop_turn "$pid"
  wait "$pid"
}

# Renews the lease until a renewal is refused, which stops the turn ($3) and its step.
heartbeat() {
  while sleep "$2"; do
    call executions heartbeat --leases "$1" || {
      log "refused: $message"
      kill "$3" 2>/dev/null
      return
    }
    if jq -e '.results[0].error' >/dev/null <<<"$answer"; then
      log "$(jq -r '.results[0].error | "\(.kind): \(.message)"' <<<"$answer")"
      kill "$3" 2>/dev/null
      return
    fi
  done
}

stopping=
run_pid=
trap 'stopping=1; [ -z "$run_pid" ] || kill "$run_pid" 2>/dev/null' TERM INT
while [ -z "$stopping" ]; do
  log claiming
  call executions claim --functions="$pair" ${lease_seconds:+--lease-seconds "$lease_seconds"} || {
    code=$?
    log "refused: $message"
    exit "$code"
  }
  claim=$answer
  lease=$(jq -r '.claim.lease // empty' <<<"$claim")
  [ -n "$lease" ] || continue
  log "claimed $lease"
  status=143
  if [ -z "$stopping" ]; then
    perform "$claim" &
    run_pid=$!
    [ -z "$stopping" ] || kill "$run_pid" 2>/dev/null
    heartbeat "$lease" "$(jq -r '.claim.renew_after_seconds // 20' <<<"$claim")" "$run_pid" &
    beat_pid=$!
    wait "$run_pid"
    status=$?
    # A signal ends `wait` early; wait again for the turn to end.
    while kill -0 "$run_pid" 2>/dev/null; do
      wait "$run_pid"
      status=$?
    done
    run_pid=
    # Its sleep first, which would otherwise outlive it.
    stop_tree "$beat_pid"
    wait "$beat_pid"
  fi
  if [ -n "$stopping" ] && [ "$status" -ne 0 ]; then
    # SIGTERM gives the run back, due now, counting nothing against it.
    if call executions release --lease "$lease"; then
      log "released $lease"
    else
      log "refused: $message"
    fi
  elif [ "$status" -ne 0 ] && [ "$status" -ne 143 ]; then
    exit "$status"
  fi
done
log stopped

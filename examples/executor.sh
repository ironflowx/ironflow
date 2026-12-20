#!/usr/bin/env bash
# A reference executor: bash, the ironflowx CLI and jq, and nothing else. It claims runs, asks the
# engine about each step and reports it. docs/executors.md explains the loop.
#
# Usage: executor.sh NAME@CODE FILE [LEASE_SECONDS]
#        executor.sh
#
# FILE is bash that defines `main`, the function's code. `main` gets the run's input as JSON in $1,
# an event's data or a started run's input, and prints the run's output as JSON. In it,
# `step [--once] [--final] [--retry-after SECONDS] [--timeout SECONDS] NAME COMMAND...` performs one
# step: COMMAND prints the step's output as JSON and exits 0, or exits nonzero with the failure's
# message as its last line of stderr. With --final a failure of COMMAND is the step's last, and with
# --retry-after the engine waits that long before the retry. At the step's timeout, --timeout or the
# function's, COMMAND and every process under it are sent SIGTERM, and the engine fails the attempt;
# one that has not ended 10 seconds after a SIGTERM, then or when the executor stops, is sent
# SIGKILL. `step --sleep SECONDS NAME` is a sleep: the run waits in the engine, and the code goes on
# in a later turn. `step` sets REPLY to the step's output, or to its error and returns 75. When
# `main` returns 75, as `step ... || return` does, the run fails with the last failed step's error;
# another nonzero status is a failure of the body. A step that starts processes should end them on
# SIGTERM. FILE shares this script's names: a function it defines under one of them, as `step`,
# `call` or `log`, is replaced, and a variable such as `lease`, `position` or `answer` is the
# executor's.
# IRONFLOWX_URL and IRONFLOWX_KEY, a key with the `execute` scope, name the engine and the key, as
# for the CLI. Besides bash and jq it needs ps.
#
# With no argument it is a kit subject, for `ironflowx kit -- examples/executor.sh`
# (docs/executors.md, "The executor test kit"): it claims every pair IRONFLOWX_FUNCTIONS names,
# under 10-second leases, and the code of each is the `main` below, which performs the run's
# input as a step script.
set -u

if [ $# -eq 1 ] || [ $# -gt 3 ]; then
  echo "usage: executor.sh [NAME@CODE FILE [LEASE_SECONDS]]" >&2
  exit 2
fi
# Without ps, `gone` would ask for good.
command -v ps >/dev/null || {
  echo "executor: needs ps" >&2
  exit 2
}
if [ $# -eq 0 ]; then
  if [ -z "${IRONFLOWX_FUNCTIONS-}" ]; then
    echo "executor: IRONFLOWX_FUNCTIONS names the pairs a kit subject claims" >&2
    exit 2
  fi
  IFS=, read -r -a pairs <<<"$IRONFLOWX_FUNCTIONS"
  # The shortest lease makes the kit's run the shortest.
  lease_seconds=10

  # The work of a step of a step script, $1: it takes `work_seconds`, then fails or prints
  # `output`.
  script_step() {
    sleep "$(jq -r '.work_seconds // 0' <<<"$1")"
    if jq -e .fail >/dev/null <<<"$1"; then
      echo "the step script fails this step" >&2
      return 1
    fi
    jq -c .output <<<"$1"
  }

  # The code of a kit subject: it performs the run's input, a step script, in order, and prints
  # the last step's output (docs/executors.md, "The kit subject contract").
  main() {
    local count i entry name nap once final retry_after output=null
    count=$(jq length <<<"$1")
    for ((i = 0; i < count; i++)); do
      entry=$(jq -c ".[$i]" <<<"$1")
      name=$(jq -r .name <<<"$entry")
      if nap=$(jq -e '.sleep_seconds // empty' <<<"$entry"); then
        step --sleep "$nap" "$name" || return
      else
        once=$(jq -r 'if .once then 1 else empty end' <<<"$entry")
        final=$(jq -r 'if .fail.final then 1 else empty end' <<<"$entry")
        retry_after=$(jq -r '.fail.retry_after // empty' <<<"$entry")
        step ${once:+--once} ${final:+--final} ${retry_after:+--retry-after "$retry_after"} \
          "$name" script_step "$entry" || return
      fi
      output=$REPLY
    done
    printf '%s\n' "$output"
  }
else
  pairs=("$1")
  lease_seconds=${3:-}
  # shellcheck source=/dev/null
  . "$2" || exit 2
fi
tmp=$(mktemp -d) || exit 1
trap 'rm -rf "$tmp"' EXIT

log() { printf 'executor: %s\n' "$*" >&2; }

# Whether process $1 has ended: gone, or a zombie its parent has yet to reap. A ps that failed
# prints nothing either, so it is asked again while the process still takes signals, which a
# zombie does too (ironflow#75).
gone() {
  while :; do
    case $(ps -o stat= -p "$1" 2>/dev/null) in
      Z*) return 0 ;;
      '') kill -0 "$1" 2>/dev/null || return 0 ;;
      *) return 1 ;;
    esac
    sleep 0.1
  done
}

# Runs `ironflowx ARGS...`, a call that names a lease: its answer in `answer`, a refusal's message
# in `message`, the CLI's exit code returned. While the engine is unavailable (8), or its answer
# was lost (6), it sends the call again: an execution call sent again repeats no work. A turn or
# heartbeat whose executor is gone calls nothing more.
call() {
  local code
  while :; do
    ! gone "$$" || exit 1
    answer=$(ironflowx "$@" 2>&1)
    code=$?
    [ "$code" -eq 8 ] || [ "$code" -eq 6 ] || break
    log "unavailable: $(jq -r .message <<<"$answer" 2>/dev/null)"
    sleep 1
  done
  message=
  if [ "$code" -ne 0 ]; then
    message=$(jq -r .message <<<"$answer" 2>/dev/null) || message=$answer
  fi
  return "$code"
}

# Claims a run of the pairs: the claim in `answer`, `{}` when none was due, a refusal's message
# in `message`, the CLI's exit code returned. The CLI waits in the background, as `claim_pid`,
# so that SIGTERM, whose trap ends it, ends the wait at once. A claim the CLI had already printed
# is kept, and the run is released; one the engine answered and the CLI had yet to print is lost,
# and its run waits for the lease to lapse, as after any lost answer. A claim is sent again while
# the engine is unavailable or its answer was lost, but not once the engine says it is stopping:
# by the refusal's reason, `engine_stopping`, or, from an engine of 0.7.0 or earlier, which names
# no reason, in its message or, from a door that has stopped serving, in its hint
# (#unavailable-drain). A draining engine takes no more claims, so this sets `stopping`.
claim_run() {
  local code pair hint reason draining="the engine is stopping" args=()
  for pair in "${pairs[@]}"; do
    args+=(--functions="$pair")
  done
  [ -z "$lease_seconds" ] || args+=(--lease-seconds "$lease_seconds")
  answer='{}'
  message=
  while [ -z "$stopping" ]; do
    ironflowx executions claim "${args[@]}" >"$tmp/claim" 2>&1 &
    claim_pid=$!
    # A SIGTERM before `claim_pid` was set found nothing to end.
    [ -z "$stopping" ] || kill "$claim_pid" 2>/dev/null
    wait "$claim_pid"
    code=$?
    # SIGTERM cuts the wait short: the CLI's own status is the one to read.
    while kill -0 "$claim_pid" 2>/dev/null; do
      wait "$claim_pid"
      code=$?
    done
    claim_pid=
    if [ "$code" -eq 0 ]; then
      answer=$(cat "$tmp/claim")
      return 0
    fi
    [ -z "$stopping" ] || return 0
    message=$(jq -r .message "$tmp/claim" 2>/dev/null) || message=$(cat "$tmp/claim")
    [ "$code" -eq 8 ] || [ "$code" -eq 6 ] || return "$code"
    hint=$(jq -r '.hint // empty' "$tmp/claim" 2>/dev/null)
    reason=$(jq -r '.reason // empty' "$tmp/claim" 2>/dev/null)
    if [ "$code" -eq 8 ] && { [ "$reason" = engine_stopping ] || { [ -z "$reason" ] &&
      { [ "$message" = "$draining" ] || [ "$hint" = "$draining" ]; }; }; }; then
      log "$draining"
      stopping=1
      return 0
    fi
    log "unavailable: $message"
    sleep 1
  done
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

# The run's turn is over: it ended, or it waits for a retry or through a sleep. The run is the
# engine's again: nothing more is sent on the lease, and it is not released.
ended() {
  if jq -e .retry >/dev/null <<<"$answer"; then
    log "retry at $(jq -r .retry.due_at <<<"$answer")"
  elif jq -e .sleeping >/dev/null <<<"$answer"; then
    log "sleeping until $(jq -r .sleeping.due_at <<<"$answer")"
  else
    log "run $(jq -r '.ended.run | "\(.run_id) \(.status)"' <<<"$answer")"
  fi
  exit 0
}

# The processes $1 started that have not ended, one a line. ps lists a process that is exiting
# until it has ended; macOS's pgrep leaves it out (ironflow#80).
started_by() {
  local pid ppid stat
  ps -A -o pid=,ppid=,stat= | while read -r pid ppid stat; do
    case $stat in Z*) continue ;; esac
    [ "$ppid" != "$1" ] || echo "$pid"
  done
}

# Sends process $1 SIGSTOP until it holds: macOS loses one that lands while the process is still
# starting its program. One that has ended, or is exiting (E, on macOS), starts no other process.
freeze() {
  while kill -STOP "$1" 2>/dev/null; do
    case $(ps -o stat= -p "$1" 2>/dev/null) in [TtZ]* | *E*) return 0 ;; esac
    sleep 0.05
  done
  return 1
}

# Stops a process and every process under it, each frozen first so that it starts no other. Each
# is sent SIGTERM once the processes under it have ended, its parent still frozen, so that none
# outlives its parent: in launchd's session, where launchd's jobs run, macOS counts a process
# that ends after its parent as one leaving the group, and with a process of the group frozen it
# then sends the whole group, this executor too, SIGHUP (ironflow#69). The processes under it are
# listed again until none is left. With $2, KILL, each is sent that instead. Returns once all but
# $1 have ended. `stop_by` is when the whole tree must have ended: 10 seconds after the first call.
stop_tree() {
  local child children stop_by=${stop_by:-$((SECONDS + 10))}
  freeze "$1" || return 0
  while
    children=$(started_by "$1")
    [ -n "$children" ]
  do
    for child in $children; do
      stop_tree "$child" "${2-}"
    done
    # shellcheck disable=SC2086 # one word each
    wait_gone $children
  done
  kill -"${2:-TERM}" "$1" 2>/dev/null
  kill -CONT "$1" 2>/dev/null
}

# Waits until the processes "$@", each just stopped by `stop_tree`, have ended. One that has not by
# `stop_by`, or within a second if that has passed, is killed with every process under it, so that
# none that ignores SIGTERM holds the executor for good.
wait_gone() {
  local pid end=$((SECONDS + 1))
  [ "$end" -ge "$stop_by" ] || end=$stop_by
  for pid; do
    until gone "$pid"; do
      [ "$SECONDS" -le "$end" ] || stop_tree "$pid" KILL
      sleep 0.1
    done
  done
}

# Stops process $1 and every process under it, and returns once all have ended.
end_tree() {
  local stop_by=$((SECONDS + 10))
  stop_tree "$1"
  wait_gone "$1"
}

# Stops the turn, then waits until none of its processes is left, a step's shutdown handler
# included, so that no work goes on once the run is given back.
stop_turn() {
  end_tree "$1"
  wait "$1"
  exit 143
}

# Performs a step's work, "$@": its output in `$tmp/step`, its stderr in `$tmp/stderr`, its exit
# status returned. At the step's deadline, if the answer to its begin names one, the work is ended,
# with every process under it, and `step_overdue` ends the turn. From before the work starts until
# the step's fate is known, `$tmp/deadline.LEASE` holds the deadline and the line that says that
# the step timed out, for `said_refusal`. A variable that is local here or in `step` hides FILE's
# own of that name from the work, hence the prefixes. With no deadline, `step_left` is empty, not
# unset: under `set -u`, bash 5 stops at a local that has no value, and macOS's bash 3.2 does not.
step_work() {
  local step_deadline step_left='' step_pid step_timer step_code
  # The deadline in seconds since 1970.
  step_deadline=$(jq -r '.run.timeout_at // empty | capture("^(?<s>[^.Z]+)(?<f>[.][0-9]+)?Z$")
    | (.s + "Z" | fromdateiso8601) + ("0" + (.f // "") | tonumber)' <<<"$answer")
  rm -f "$tmp/overdue"
  if [ -n "$step_deadline" ]; then
    printf '%s\n' "$step_deadline" "timeout: step $position, $step_name" >"$tmp/deadline.$lease"
    # Seconds to the deadline, by this machine's clock: the engine decides when the step has timed
    # out, so a fast clock only ends the work early.
    step_left=$(jq -nr --argjson d "$step_deadline" '$d - now | if . < 0 then 0 else . end')
  fi
  # A subshell, so that a step that calls `exit` still has its outcome recorded.
  # `<&0` is the step's own stdin: bash gives a command in the background an empty one otherwise.
  ("$@") <&0 >"$tmp/step" 2>"$tmp/stderr" &
  step_pid=$!
  if [ -n "$step_left" ]; then
    (
      sleep "$step_left"
      : >"$tmp/overdue"
      end_tree "$step_pid"
    ) &
    step_timer=$!
  fi
  # Without bash's own line on stderr for a job that a signal ended.
  wait "$step_pid" 2>/dev/null
  step_code=$?
  if [ -n "$step_left" ]; then
    if [ -e "$tmp/overdue" ]; then
      # Until every process under the work has ended.
      wait "$step_timer"
      step_overdue
    fi
    # The work ended before the step timed out.
    : >"$tmp/deadline.$lease"
    stop_tree "$step_timer"
    wait "$step_timer" 2>/dev/null
  fi
  return "$step_code"
}

# The step's work was ended at its deadline. The engine fails the attempt, with
# `ironflowx.step_timed_out`: a failure sent before it does would stand in that one's place, so
# none is sent. It may do so late, up to the lease's length after its own start, so the lease is
# renewed until the engine says that the execution is over.
step_overdue() {
  log "timeout: step $position, $step_name"
  # Said: `said_refusal` does not say it again.
  : >"$tmp/deadline.$lease"
  while :; do
    must executions heartbeat --leases "$lease"
    if jq -e '.results[0].error' >/dev/null <<<"$answer"; then
      log "$(jq -r '.results[0].error | "\(.kind): \(.message)"' <<<"$answer")"
      exit 0
    fi
    sleep 1
  done
}

step() {
  local step_once='' step_final='' step_retry_after='' step_timeout='' step_nap='' step_name step_code
  while :; do
    case $1 in
      --once) step_once=1 ;;
      --final) step_final=1 ;;
      --retry-after)
        step_retry_after=$2
        shift
        ;;
      --timeout)
        step_timeout=$2
        shift
        ;;
      --sleep)
        step_nap=$2
        shift
        ;;
      *) break ;;
    esac
    shift
  done
  # The engine would refuse it, and a refusal stops the executor.
  if [ -n "$step_nap" ] && [ -n "$step_once$step_timeout" ]; then
    echo "a sleep takes no --once and no --timeout" >&2
    return 2
  fi
  step_name=$1
  shift
  position=$((position + 1))
  must executions begin-step --lease "$lease" --position "$position" --name="$step_name" \
    ${step_once:+--once} ${step_nap:+--sleep-seconds "$step_nap"} \
    ${step_timeout:+--timeout-seconds "$step_timeout"}
  if [ -n "$step_nap" ] && jq -e .run >/dev/null <<<"$answer"; then
    # An engine before 0.6 ignored the sleep. The wait is not done, so the step fails for good,
    # where it can be seen.
    must executions fail-step --lease "$lease" --position "$position" --final \
      --code sleep_unsupported --message "the engine ignored the sleep"
  elif jq -e .run >/dev/null <<<"$answer"; then
    step_work "$@"
    step_code=$?
    if [ "$step_code" -eq 0 ]; then
      [ -s "$tmp/step" ] || echo null >"$tmp/step"
      call executions complete-step --lease "$lease" --position "$position" --output "@$tmp/step"
      step_code=$?
      if [ "$step_code" -eq 2 ] || [ "$step_code" -eq 7 ]; then
        # The output was refused: record the failure, final, rather than run the step again.
        must executions fail-step --lease "$lease" --position "$position" --message="$message" --final
      elif [ "$step_code" -ne 0 ]; then
        refused "$step_code"
      fi
    else
      # The last line, within the engine's 8,192 bytes and valid UTF-8, with no NUL.
      message=$(tail -n 1 "$tmp/stderr" | tr -d '\000' | head -c 8192 | iconv -c -f UTF-8 -t UTF-8)
      must executions fail-step --lease "$lease" --position "$position" \
        --message="${message:-$step_name exited with status $step_code}" ${step_final:+--final} \
        ${step_retry_after:+--retry-after-seconds "$step_retry_after"}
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
  trap 'stop=1; [ -z "$pid" ] || stop_turn "$pid"' TERM HUP
  turn "$1" &
  pid=$!
  [ -z "$stop" ] || stop_turn "$pid"
  wait "$pid"
}

# Renews lease $1 until a renewal is refused, which stops the turn ($3) and its step. Each answer
# goes to `$tmp/beat.LEASE` before anything else, by builtins: the main loop reads it once the turn
# has ended, also when this was stopped before it went on. An error in it stops the turn, after
# `$tmp/refused.LEASE` holds the time this read it.
heartbeat() {
  local at
  while sleep "$2"; do
    call executions heartbeat --leases "$1" || {
      log "refused: $message"
      kill "$3" 2>/dev/null
      return
    }
    printf '%s\n' "$answer" >"$tmp/beat.$1"
    at=$(jq -r 'if .results[0].error then now else empty end' <<<"$answer")
    if [ -n "$at" ]; then
      printf '%s\n' "$at" >"$tmp/refused.$1"
      kill "$3" 2>/dev/null
      return
    fi
  done
}

# Logs the error in the heartbeat's last answer, once the turn and its heartbeat have ended, so
# that no line of the turn comes after it. Before it, the line in `$tmp/deadline.LEASE`, if the
# heartbeat read the error at or after that deadline: the step timed out, and the turn was stopped
# before `step_overdue` said so.
said_refusal() {
  local at deadline line
  if [ -s "$tmp/refused.$lease" ] && read -r at <"$tmp/refused.$lease" &&
    [ -s "$tmp/deadline.$lease" ] &&
    { read -r deadline && read -r line; } <"$tmp/deadline.$lease" &&
    jq -en --argjson at "$at" --argjson d "$deadline" '$at >= $d' >/dev/null; then
    log "$line"
  fi
  log "$(jq -r '.results[0].error | "\(.kind): \(.message)"' "$tmp/beat.$lease")"
}

stopping=
run_pid=
claim_pid=
# SIGHUP stops it too: a terminal sends one when it closes, and macOS can while the turn's
# processes are being stopped (`stop_tree`).
trap 'stopping=1; kill $run_pid $claim_pid 2>/dev/null' TERM INT HUP
while [ -z "$stopping" ]; do
  log claiming
  claim_run || {
    code=$?
    log "refused: $message"
    exit "$code"
  }
  claim=$answer
  lease=$(jq -r '.claim.lease // empty' <<<"$claim")
  [ -n "$lease" ] || continue
  log "claimed $lease"
  status=143
  lease_over=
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
    # An error in the heartbeat's last answer: the execution is over, and nothing more goes out on
    # its lease, not even a release. Read by builtins, which no signal can cut short; the CLI's
    # answer is one line, with the error first.
    last_beat=
    [ ! -s "$tmp/beat.$lease" ] || read -r last_beat <"$tmp/beat.$lease"
    case $last_beat in '{"results":[{"error":'*) lease_over=1 ;; esac
    [ ! -e "$tmp/refused.$lease" ] || lease_over=1
    [ -z "$lease_over" ] || said_refusal
    rm -f "$tmp/deadline.$lease" "$tmp/beat.$lease" "$tmp/refused.$lease"
  fi
  if [ -n "$stopping" ] && [ "$status" -ne 0 ] && [ -z "$lease_over" ]; then
    # SIGTERM gives the run back, due now, counting nothing against it.
    if call executions release --lease "$lease"; then
      log "released $lease"
    else
      log "refused: $message"
    fi
  elif [ "$status" -ne 0 ] && [ "$status" -ne 143 ]; then
    log "the turn exited with $status"
    exit "$status"
  fi
done
log stopped

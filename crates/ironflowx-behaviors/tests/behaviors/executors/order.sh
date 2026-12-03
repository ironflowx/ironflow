# The function of executors.feature, for examples/executor.sh: steps "reserve", "pay" and
# "notify", each writing a line to $XTR_DIR/lines. XTR_PAY says what "pay" does besides; "wait"
# and "once" wait for $XTR_DIR/go after the line, and "once" makes it a once step.

line() { echo "$1" >>"$XTR_DIR/lines"; }

reserve() {
  line reserve
  echo '{"reserved":true}'
}

pay() {
  line pay
  case ${XTR_PAY-} in
  wait | once) until [ -e "$XTR_DIR/go" ]; do sleep 0.1; done ;;
  fail-once)
    if [ "$(grep -c '^pay$' "$XTR_DIR/lines")" -eq 1 ]; then
      echo 'pay failed' >&2
      return 1
    fi
    ;;
  fail)
    echo 'pay failed' >&2
    return 1
    ;;
  slow) sleep 25 ;;
  large)
    head -c 600000 /dev/zero | tr '\0' a | jq -Rsc .
    return
    ;;
  esac
  echo '{"paid":true}'
}

notify() {
  line notify
  echo '{"notified":true}'
}

main() {
  step reserve reserve || return
  if [ "${XTR_PAY-}" = once ]; then
    step --once pay pay || return
  else
    step pay pay || return
  fi
  step notify notify || return
  jq -c '. + {done: true}' <<<"$1"
}

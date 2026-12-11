# The function of executors.feature, for examples/executor.sh and release 0.5's, whose `step`
# takes no option but --once: steps "reserve", "pay" and "notify", each writing a
# line to $XTR_DIR/lines. XTR_PAY says what "pay" does besides: "wait" waits for $XTR_DIR/go after
# the line, "fail" fails, and "large" prints more than a step's output may hold.

line() { echo "$1" >>"$XTR_DIR/lines"; }

reserve() {
  line reserve
  echo '{"reserved":true}'
}

pay() {
  line pay
  case ${XTR_PAY-} in
  wait) until [ -e "$XTR_DIR/go" ]; do sleep 0.1; done ;;
  fail)
    echo 'pay failed' >&2
    return 1
    ;;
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
  step pay pay || return
  step notify notify || return
  jq -c '. + {done: true}' <<<"$1"
}

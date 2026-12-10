# XTR-014's function of executors.feature, for examples/executor.sh: step "load", a sleep of 3
# seconds in step "nap", then step "send". A step that does work appends its name to
# $XTR_DIR/lines.

work() {
  echo "$1" >>"$XTR_DIR/lines"
  echo true
}

main() {
  step load work load || return
  step --sleep 3 nap || return
  step send work send || return
  echo null
}

# XTR-014's function of executors.feature, for examples/executor.sh: step "load", a sleep of 10
# seconds in step "nap", then step "send". A step that does work appends its name, which it reads
# from the stdin its step was given, to $XTR_DIR/lines.

work() {
  cat >>"$XTR_DIR/lines"
  echo true
}

main() {
  step load work <<<load || return
  step --sleep 10 nap || return
  step send work <<<send || return
  echo null
}

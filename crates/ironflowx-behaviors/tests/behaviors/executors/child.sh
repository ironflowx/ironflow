# XTR-015's and XTR-016's function of executors.feature, for examples/executor.sh: step "work"
# starts a child that sleeps 60 seconds, appends its process ID to $XTR_DIR/children and waits.

work() {
  sleep 60 &
  echo $! >>"$XTR_DIR/children"
  wait
}

main() { step work work; }

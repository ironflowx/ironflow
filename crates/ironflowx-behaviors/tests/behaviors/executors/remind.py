"""XTR-014's function of executors.feature, for examples/executor.py: step "load", a sleep of 3
seconds in step "nap", then step "send". A step that does work appends its name to
$XTR_DIR/lines."""

import os


def line(text):
    with open(os.path.join(os.environ["XTR_DIR"], "lines"), "a") as f:
        f.write(text + "\n")


def main(value, step):
    step("load", lambda: line("load"))
    step("nap", sleep_seconds=3)
    step("send", lambda: line("send"))

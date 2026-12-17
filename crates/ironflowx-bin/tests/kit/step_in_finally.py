"""Code for examples/executor.py (tests/drain.rs): a step that SIGTERM stops, and then a step that
main()'s `finally` starts, which must not begin. When SIGTERM comes, STEP_IN_FINALLY says:

- work: as the step's work begins;
- ending: as the work ends, after its deadline has passed."""

import os
import signal
import time


def term():
    signal.raise_signal(signal.SIGTERM)
    for _ in range(1000):
        pass


def work():
    if os.environ["STEP_IN_FINALLY"] == "work":
        term()
    try:
        time.sleep(60)
    finally:
        term()


def main(input, step):
    try:
        return step("a", work)
    finally:
        step("b", lambda: 1)

"""The function of executors.feature, for examples/executor.py: steps "reserve", "pay" and
"notify", each writing a line to $XTR_DIR/lines. XTR_PAY says what "pay" does besides; "wait"
and "once" wait for $XTR_DIR/go after the line, and "once" makes it a once step."""

import os
import time

DIR = os.environ["XTR_DIR"]
PAY = os.environ.get("XTR_PAY", "")


def line(text):
    with open(os.path.join(DIR, "lines"), "a") as f:
        f.write(text + "\n")


def reserve():
    line("reserve")
    return {"reserved": True}


def pay():
    line("pay")
    if PAY in ("wait", "once"):
        while not os.path.exists(os.path.join(DIR, "go")):
            time.sleep(0.1)
    elif PAY == "fail-once":
        with open(os.path.join(DIR, "lines")) as f:
            if f.read().split().count("pay") == 1:
                raise RuntimeError("pay failed")
    elif PAY == "fail":
        raise RuntimeError("pay failed")
    elif PAY == "slow":
        time.sleep(25)
    elif PAY == "large":
        return "a" * 600000
    return {"paid": True}


def notify():
    line("notify")
    return {"notified": True}


def main(value, step):
    step("reserve", reserve)
    step("pay", pay, once=PAY == "once")
    step("notify", notify)
    return {**value, "done": True}

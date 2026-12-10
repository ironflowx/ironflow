"""The function of executors.feature, for examples/executor.py and release 0.5's, which knows no
option of `step` but `once`: steps "reserve", "pay" and "notify", each writing a line to
$XTR_DIR/lines. XTR_PAY says what "pay" does besides: "wait" waits for $XTR_DIR/go after the line,
"fail" fails, and "large" returns more than a step's output may hold."""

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
    if PAY == "wait":
        while not os.path.exists(os.path.join(DIR, "go")):
            time.sleep(0.1)
    elif PAY == "fail":
        raise RuntimeError("pay failed")
    elif PAY == "large":
        return "a" * 600000
    return {"paid": True}


def notify():
    line("notify")
    return {"notified": True}


def main(value, step):
    step("reserve", reserve)
    step("pay", pay)
    step("notify", notify)
    return {**value, "done": True}

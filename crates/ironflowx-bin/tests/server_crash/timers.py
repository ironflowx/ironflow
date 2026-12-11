"""The crash test's timer functions, for examples/executor.py. The run's input says which. With
"sleep": step "reserve", a sleep of that many seconds in step "nap", then step "notify". With
"succeeds": one step, "reserve", under a timeout of 5 seconds, whose attempt number "succeeds" ends
and every other hangs; 0 hangs them all. A step appends "<tag> <name>" to $CRASH_WORK, outside the
engine, as it starts, and "<tag> <name> done" as it ends."""

import os
import time


def write(line):
    with open(os.environ["CRASH_WORK"], "a") as f:
        f.write(line + "\n")


def started(line):
    with open(os.environ["CRASH_WORK"]) as f:
        return f.read().splitlines().count(line)


def work(name, succeeds=None):
    def step():
        write(name)
        if succeeds is not None and started(name) != succeeds:
            time.sleep(600)
        write(f"{name} done")

    return step


def main(value, step):
    tag = value["tag"]
    if "sleep" in value:
        step("reserve", work(f"{tag} reserve"))
        step("nap", sleep_seconds=value["sleep"])
        step("notify", work(f"{tag} notify"))
    else:
        step("reserve", work(f"{tag} reserve", value["succeeds"]), timeout_seconds=5)
    return {"tag": tag, "done": True}

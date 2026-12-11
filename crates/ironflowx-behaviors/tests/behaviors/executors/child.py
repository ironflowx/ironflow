"""XTR-015's and XTR-016's function of executors.feature, for examples/executor.py: step "work"
starts a child that sleeps 60 seconds, appends its process ID to $XTR_DIR/children and waits. It
ends the child however it is stopped, as a step that starts a process must."""

import os
import subprocess


def work():
    child = subprocess.Popen(["sleep", "60"])
    try:
        with open(os.path.join(os.environ["XTR_DIR"], "children"), "a") as f:
            f.write(f"{child.pid}\n")
        child.wait()
    finally:
        child.kill()
        child.wait()


def main(value, step):
    step("work", work)

"""Usage: slow_exit.py SUBJECT [ARGUMENT...]: runs a Python kit subject, and makes the last part of
its exit take 1 s.

When Python exits, it first puts back the default action of each signal that it handles. Then it
destroys its modules. The default action of SIGALRM ends the process. So a timer that is still
armed can end the process with SIGALRM in that last part, and the exit status is lost. That part
is short: a tick lands in it only now and then, under load. Here it is certain: Python destroys
`slow` in that part, and that takes 1 s, two ticks of the subject's 0.5 s timer.
"""

import runpy
import sys
import time


class Slow:
    """Takes 1 s when Python destroys it."""

    def __init__(self):
        # Kept here: Python can destroy the module `time` before this object.
        self.sleep = time.sleep

    def __del__(self):
        self.sleep(1)


slow = Slow()
del sys.argv[0]
runpy.run_path(sys.argv[0], run_name="__main__")

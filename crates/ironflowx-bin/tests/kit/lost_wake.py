"""Usage: lost_wake.py EXECUTOR: runs a Python executor so that no SIGTERM interrupts its wait.

Python runs a signal's handler on the main thread, between two bytecodes. A SIGTERM that lands
just before a wait's system call begins interrupts nothing, and its handler waits for the call to
end. That takes a window of microseconds to hit. Here it is certain: the main thread blocks
SIGTERM, so another thread takes it, and the main thread's system call goes on.
"""

import runpy
import signal
import sys
import threading
import time


def take():
    signal.pthread_sigmask(signal.SIG_UNBLOCK, {signal.SIGTERM})
    while True:
        time.sleep(60)


signal.pthread_sigmask(signal.SIG_BLOCK, {signal.SIGTERM})
threading.Thread(target=take, daemon=True).start()
del sys.argv[0]
runpy.run_path(sys.argv[0], run_name="__main__")

"""Usage: lost_wake.py WAITING EXECUTOR: runs a Python executor so that no SIGTERM interrupts its
wait, and makes the file WAITING once that wait has begun.

Python runs a signal's handler on the main thread, between two bytecodes. A SIGTERM that lands
just before a wait's system call begins interrupts nothing, and its handler waits for the call to
end. That takes a window of microseconds to hit. Here it is certain: the main thread blocks
SIGTERM, so another thread takes it, and the main thread's system call goes on.

The test sends SIGTERM once WAITING exists. The main thread's first read, of the claim's answer,
sets `waiting` just before it begins, and only another thread makes the file, once it sees
`waiting`. From Python 3.11, with the GIL, nothing between the two lets another thread run, and
the read's system call lets go of the GIL as it begins: a thread that sees `waiting` sees the main
thread in its wait.
"""

import runpy
import signal
import socket
import sys
import threading
import time

file = sys.argv.pop(1)
waiting = False
read = socket.socket.recv_into


def reading(sock, *args):
    global waiting
    if threading.current_thread() is threading.main_thread():
        waiting = True
    return read(sock, *args)


def take():
    signal.pthread_sigmask(signal.SIG_UNBLOCK, {signal.SIGTERM})
    while not waiting:
        time.sleep(0.001)
    open(file, "w").close()
    while True:
        time.sleep(60)


socket.socket.recv_into = reading
signal.pthread_sigmask(signal.SIG_BLOCK, {signal.SIGTERM})
threading.Thread(target=take, daemon=True).start()
del sys.argv[0]
runpy.run_path(sys.argv[0], run_name="__main__")

"""Code for examples/executor.py (tests/drain.rs): one step whose work sends the executor SIGTERM
from inside a finalizer, where Python drops the Stopping that the handler raises, then tells the
door so with a call it names `Dropped`. What the work does next, DROP_IN_A_STEP says:

- sleep: works on for a minute;
- term: the same, and a second later SIGTERM reaches another of its threads, so that nothing but
  the executor wakes the main thread from its wait;
- close: the finalizer is a file object's, whose close() Python 3.12 and earlier drop an exception
  from without a word to sys.unraisablehook; the work then returns."""

import io
import os
import signal
import socket
import threading
import time
import urllib.parse


def term():
    signal.raise_signal(signal.SIGTERM)
    for _ in range(1000):
        pass


def term_later():
    """SIGTERM, a second from now, so that the main thread waits already, to this thread."""
    time.sleep(1)
    signal.pthread_kill(threading.get_ident(), signal.SIGTERM)


class Freed:
    def __del__(self):
        term()


class File(io.RawIOBase):
    def close(self):
        if not self.closed:
            term()
        super().close()


def work():
    mode = os.environ["DROP_IN_A_STEP"]
    if mode == "close":
        File()
    else:
        Freed()
    # No answer is read: the door has the call once it has its first line.
    door = urllib.parse.urlsplit(os.environ["IRONFLOWX_URL"])
    with socket.create_connection((door.hostname, door.port)) as stream:
        stream.sendall(b"POST /Dropped HTTP/1.1\r\n\r\n")
    if mode == "close":
        return 1
    if mode == "term":
        threading.Thread(target=term_later, daemon=True).start()
    time.sleep(60)


def main(input, step):
    return step("a", work)

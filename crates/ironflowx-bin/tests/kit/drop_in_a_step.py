"""Code for examples/executor.py (tests/drain.rs): one step whose work sends the executor SIGTERM
from inside a finalizer, where Python drops the Stopping that the handler raises, then tells the
door so with a call it names `Dropped`. What the work does next, DROP_IN_A_STEP says:

- sleep: works on for a minute;
- term: the same, and a second later SIGTERM reaches another of its threads, so that nothing but
  the executor wakes the main thread from its wait. The finalizer takes a second more after its
  SIGTERM, so the executor hears of the drop well after its signal;
- closed: the finalizer is a file object's, which reads its `closed`: Python drops an exception
  from there without a word to sys.unraisablehook. The work then returns;
- return: the work returns.

However the step ends, main()'s `finally` sends SIGTERM again, which must raise nothing there,
and then tells the door it has cleaned up, with a call it names `Cleaned`."""

import io
import os
import signal
import socket
import threading
import time
import urllib.parse

MODE = os.environ["DROP_IN_A_STEP"]


def term():
    signal.raise_signal(signal.SIGTERM)
    for _ in range(1000):
        pass


def term_later():
    """SIGTERM, a second from now, so that the main thread waits already, to this thread."""
    time.sleep(1)
    signal.pthread_kill(threading.get_ident(), signal.SIGTERM)


def tell(name):
    """Sends the door a call named `name`, and reads no answer: the door has the call once it has
    its first line."""
    door = urllib.parse.urlsplit(os.environ["IRONFLOWX_URL"])
    with socket.create_connection((door.hostname, door.port)) as stream:
        stream.sendall(f"POST /{name} HTTP/1.1\r\n\r\n".encode())


class Freed:
    def __del__(self):
        try:
            term()
        finally:
            if MODE == "term":
                time.sleep(1)


class File(io.RawIOBase):
    @property
    def closed(self):
        term()
        return True


def work():
    if MODE == "closed":
        File()
    else:
        Freed()
    tell("Dropped")
    if MODE in ("closed", "return"):
        return 1
    if MODE == "term":
        threading.Thread(target=term_later, daemon=True).start()
    time.sleep(60)


def main(input, step):
    try:
        return step("a", work)
    finally:
        term()
        tell("Cleaned")

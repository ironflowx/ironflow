"""Code for examples/executor.py (tests/drain.rs): one step whose work sends the executor SIGTERM
from inside a finalizer, where Python drops the Stopping that the handler raises, tells the door
so with a call it names `Dropped`, then works on for a minute."""

import os
import signal
import socket
import time
import urllib.parse


class Freed:
    def __del__(self):
        signal.raise_signal(signal.SIGTERM)
        for _ in range(1000):
            pass


def work():
    Freed()
    # No answer is read: the door has the call once it has its first line.
    door = urllib.parse.urlsplit(os.environ["IRONFLOWX_URL"])
    with socket.create_connection((door.hostname, door.port)) as stream:
        stream.sendall(b"POST /Dropped HTTP/1.1\r\n\r\n")
    time.sleep(60)


def main(input, step):
    return step("a", work)

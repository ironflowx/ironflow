"""Usage: term_in_finalizer.py [--while FLAG | --claimed | --stopped] SUBJECT

Runs SUBJECT, a Python kit subject, and sends it SIGTERM from inside a finalizer: that of the
second refusal it frees while its global FLAG, if one is named, is true, or one freed as it reads
a claim granted, with --claimed, which sends SIGTERM again as the subject is about to send
ReleaseRun, or no claim, with --stopped, which sends SIGTERM again as the subject logs that it
stopped. Python runs the handler there, between two of the finalizer's bytecodes, and drops the
exception the handler raises: the subject must stop all the same (tests/drain.rs). A run in which
no handler raised there, or in which --claimed or --stopped sent no second SIGTERM, exits 1: it
showed nothing.
"""

import json
import runpy
import signal
import sys
import tempfile
import urllib.request

flag = sys.argv[2] if sys.argv[1] == "--while" else None
claimed = sys.argv[1] == "--claimed"
stopped = sys.argv[1] == "--stopped"
subject = sys.argv[-1]
raised = False
# Whether --claimed or --stopped has sent SIGTERM again.
again = False


def term_again():
    global again
    again = True
    signal.raise_signal(signal.SIGTERM)
    for _ in range(1000):
        pass


def term():
    global raised
    try:
        signal.raise_signal(signal.SIGTERM)
        for _ in range(1000):
            pass
    except BaseException:
        # What leaves a finalizer, Python drops.
        raised = True
        raise


# A refusal is urllib's HTTPError, which keeps its body as a temporary file's wrapper.
free = tempfile._TemporaryFileCloser.__del__
freed = 0


def freeing(closer):
    global freed
    if not (claimed or stopped) and (flag is None or getattr(sys.modules["__main__"], flag, False)):
        freed += 1
        if freed == 2:
            term()
    free(closer)


class Freed:
    def __del__(self):
        term()


read = json.load


def reading(*args, **kwargs):
    answer = read(*args, **kwargs)
    granted = isinstance(answer, dict) and answer.get("claim")
    if (claimed and granted) or (stopped and answer == {}):
        Freed()
    return answer


class Request(urllib.request.Request):
    """A request of the subject's, which sends SIGTERM again before a ReleaseRun is sent."""

    def __init__(self, url, *args, **kwargs):
        if claimed and url.endswith("/ReleaseRun"):
            term_again()
        super().__init__(url, *args, **kwargs)


class Stderr:
    """The subject's stderr, which sends SIGTERM again as the subject logs that it stopped."""

    def write(self, text):
        sys.__stderr__.write(text)
        if "stopped" in text:
            term_again()

    def flush(self):
        sys.__stderr__.flush()


tempfile._TemporaryFileCloser.__del__ = freeing
json.load = reading
urllib.request.Request = Request
if stopped:
    sys.stderr = Stderr()
sys.argv = [subject]
try:
    runpy.run_path(subject, run_name="__main__")
finally:
    if not raised:
        sys.exit("term_in_finalizer: no handler raised inside a finalizer")
    if (claimed or stopped) and not again:
        sys.exit("term_in_finalizer: no second SIGTERM")

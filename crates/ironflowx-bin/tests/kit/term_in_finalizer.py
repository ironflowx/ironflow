"""Usage: term_in_finalizer.py [--while FLAG] SUBJECT

Runs SUBJECT, a Python kit subject, and sends it SIGTERM from inside the finalizer of the second
refusal it frees while its global FLAG, if one is named, is true. Python runs the handler there,
between two of the finalizer's bytecodes, and drops the exception the handler raises: the
subject must stop all the same (tests/drain.rs).
"""

import runpy
import signal
import sys
import tempfile

flag = sys.argv[2] if sys.argv[1] == "--while" else None
subject = sys.argv[-1]
# A refusal is urllib's HTTPError, which keeps its body as a temporary file's wrapper.
free = tempfile._TemporaryFileCloser.__del__
freed = 0


def freeing(closer):
    global freed
    if flag is None or getattr(sys.modules["__main__"], flag, False):
        freed += 1
        if freed == 2:
            signal.raise_signal(signal.SIGTERM)
            for _ in range(1000):
                pass
    free(closer)


tempfile._TemporaryFileCloser.__del__ = freeing
sys.argv = [subject]
runpy.run_path(subject, run_name="__main__")

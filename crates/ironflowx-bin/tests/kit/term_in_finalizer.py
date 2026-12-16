"""Usage: term_in_finalizer.py [--while FLAG] SUBJECT

Runs SUBJECT, a Python kit subject, and sends it SIGTERM from inside the finalizer of the second
refusal it frees while its global FLAG, if one is named, is true. Python runs the handler there,
between two of the finalizer's bytecodes, and drops the exception the handler raises: the
subject must stop all the same (tests/drain.rs). A run in which no handler raised there exits 1:
it showed nothing.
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
raised = False


def freeing(closer):
    global freed, raised
    if flag is None or getattr(sys.modules["__main__"], flag, False):
        freed += 1
        if freed == 2:
            try:
                signal.raise_signal(signal.SIGTERM)
                for _ in range(1000):
                    pass
            except BaseException:
                # What leaves a finalizer, Python drops.
                raised = True
                raise
    free(closer)


tempfile._TemporaryFileCloser.__del__ = freeing
sys.argv = [subject]
try:
    runpy.run_path(subject, run_name="__main__")
finally:
    if not raised:
        sys.exit("term_in_finalizer: no handler raised inside a finalizer")

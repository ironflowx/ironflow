"""Usage: term_in_cleanup.py LINE EXECUTOR

Runs EXECUTOR, examples/executor.py as a kit subject, with a SIGALRM handler of the code's own, and
sends it SIGTERM as the cleanup of a step with a deadline reaches the line of EXECUTOR that reads
LINE, or with LINE `--first` the first line of the cleanup in work(), whatever it reads: the
handler raises there, as Python 3.9 and older, or a trace function, can run one before any line of
a `finally`, and Python 3.10 and later after any call in it. As the run is given back, the step
timer must be stopped and SIGALRM must have the code's handler again (tests/drain.rs). A run that
gave the run back with either still the step's exits 3. A run in which the handler raised no
Stopping there, as after the deadline, or that did not give the run back, exits 1: it showed
nothing.
"""

import runpy
import signal
import sys
import urllib.request

line = sys.argv[1]
executor = sys.argv[2]
lines = [text.strip() for text in open(executor)]
# With --first: work(), whose step's code runs at a line that reads `return json.dumps(fn())`.
# The next line that the same call of work() runs is the cleanup's first.
find = "def work(fn, deadline):" if line == "--first" else line
at = [n for n, text in enumerate(lines, 1) if text == find]
if len(at) != 1:
    sys.exit(f"term_in_cleanup: {len(at)} lines of {executor} read {find}")
# With --first: the call of work() whose step's code ran last.
worked = None
sent = False
# Whether the handler raised Stopping there: a run in which it did not showed nothing.
stopped = False
# What the run was given back with: (the step timer's seconds left, SIGALRM's handler).
released = None


class Mine:
    """The code's SIGALRM handler. It is false, as a callable may be, so SIG_DFL in its place
    cannot pass for it."""

    def __call__(self, signum, frame):
        pass

    def __bool__(self):
        return False


mine = Mine()


def tracing(frame, event, arg):
    """Traces the executor's own lines while a step's deadline holds SIGALRM."""
    if frame.f_code.co_filename == executor:
        return reached


def due(frame):
    """Whether the handler is to raise at the line `frame` is about to run."""
    global worked
    if line != "--first":
        return frame.f_lineno == at[0]
    if frame.f_code.co_firstlineno != at[0]:
        return False
    if frame is worked:
        return True
    if lines[frame.f_lineno - 1] == "return json.dumps(fn())":
        worked = frame
    return False


def reached(frame, event, arg):
    global sent, stopped
    if not sent and event == "line" and due(frame):
        if signal.getsignal(signal.SIGALRM) is not mine:
            sent = True
            sys.settrace(None)
            try:
                signal.raise_signal(signal.SIGTERM)
                for _ in range(1000):
                    pass
            except BaseException as e:
                stopped = type(e).__name__ == "Stopping"
                raise
    return reached


class Request(urllib.request.Request):
    """A request of the executor's, which notes what ReleaseRun is sent with."""

    def __init__(self, url, *args, **kwargs):
        global released
        if url.endswith("/ReleaseRun"):
            released = (signal.getitimer(signal.ITIMER_REAL)[0], signal.getsignal(signal.SIGALRM))
        super().__init__(url, *args, **kwargs)


urllib.request.Request = Request
signal.signal(signal.SIGALRM, mine)
sys.argv = [executor]
sys.settrace(tracing)
try:
    runpy.run_path(executor, run_name="__main__")
finally:
    sys.settrace(None)
    # What the run was given back with is noted: a tick as Python exits would end the run by
    # SIGALRM, in place of the status that says so.
    signal.setitimer(signal.ITIMER_REAL, 0)
    if not stopped:
        sys.exit(f"term_in_cleanup: no Stopping at {line}")
    if released is None:
        sys.exit("term_in_cleanup: no ReleaseRun")
    if released[0] != 0 or released[1] is not mine:
        print(f"term_in_cleanup: the run was given back with {released}", file=sys.stderr)
        sys.exit(3)

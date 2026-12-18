"""Usage: term_after_main.py --returning | --returned | --exiting SENT SUBJECT

Runs SUBJECT, the kit's Python subject, and sends it SIGTERM once its main() is done, as when a
drain or a refusal has ended its claims: with --returning as main() returns or raises, so that the
handler runs with main() still on the stack, as at its last check for signals; with --returned as
the module calls a function after main() is done, where Python 3.9 and older can run a handler;
with --exiting from a finalizer that runs once Python, exiting, has put back each signal's default
action. It makes the file SENT just before it sends: a run without it showed nothing. Once the
subject's module is done, by an exception too, its timer must be stopped: if not, this exits 3.
The module must end by a return or by sys.exit(), the subject's own way to fail: if another
exception ends it, as a Stopping in place of the exit, this exits 4. The subject's exit status is
the test's to check (tests/drain.rs).
"""

import os
import runpy
import signal
import sys

mode, sent, subject = sys.argv[1:4]
returned = False


def send():
    sys.setprofile(None)
    open(sent, "w").close()
    signal.raise_signal(signal.SIGTERM)
    for _ in range(1000):
        pass


def in_module(frame):
    """Whether `frame` runs the subject's module code, not a function of it."""
    code = frame and frame.f_code
    return code is not None and code.co_filename == subject and code.co_name == "<module>"


def watch(frame, event, arg):
    global returned
    code = frame.f_code
    # Also as main() ends by an exception, with `arg` None.
    if event == "return" and code.co_name == "main" and code.co_filename == subject:
        returned = True
        if mode == "--returning":
            send()
    # A builtin's call is the caller's event; a call of Python code, as signal.signal is, the
    # callee's.
    elif returned and mode == "--returned" and event in ("call", "c_call"):
        if in_module(frame if event == "c_call" else frame.f_back):
            send()


class Exiting:
    """Sends SIGTERM as Python frees it, a global of this module: once Python, exiting, has put
    back each signal's default action. It holds what it calls: the modules are cleared by then."""

    def __init__(self):
        self.kill, self.pid, self.signal = os.kill, os.getpid(), signal.SIGTERM
        self.open, self.close, self.sent = os.open, os.close, sent
        self.flags = os.O_WRONLY | os.O_CREAT

    def __del__(self):
        self.close(self.open(self.sent, self.flags, 0o644))
        self.kill(self.pid, self.signal)


if mode == "--exiting":
    exiting = Exiting()
sys.argv = [subject]
sys.setprofile(watch)
ended = None
try:
    runpy.run_path(subject, run_name="__main__")
except BaseException as e:
    ended = e
    raise
finally:
    sys.setprofile(None)
    if signal.getitimer(signal.ITIMER_REAL) != (0.0, 0.0):
        print("term_after_main: the subject's timer still runs", file=sys.stderr)
        sys.exit(3)
    if ended is not None and not isinstance(ended, SystemExit):
        print(f"term_after_main: {type(ended).__name__} ended the subject", file=sys.stderr)
        sys.exit(4)

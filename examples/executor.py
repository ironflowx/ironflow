#!/usr/bin/env python3
"""A reference executor: Python's standard library over Connect JSON, and nothing else.

It claims runs, asks the engine about each step and reports it. It is also the walkthrough of
the loop that docs/executors.md points to: read main() first, then Turn. The comments numbered
1 to 5 are the loop's five parts, and an anchor such as #conflict-lease names the rule of
foundation's docs/protocol.md that the line beside it follows.

Usage: executor.py NAME@CODE FILE [LEASE_SECONDS]
       executor.py

FILE is Python that defines main(input, step), the function's code. `input` is the run's input,
an event's data or a started run's input, and what main returns is the run's output.
step(name, fn, once=False) performs one step: it returns what fn() returns, the step's output, or
raises StepFailed with the step's error. With final=True a failure of fn is the step's last, and
retry_after_seconds=N has the engine wait that long before the retry. At the step's timeout,
timeout_seconds=N or the function's, TimedOut is raised in fn, and the engine fails the attempt,
whatever fn does with it. It is raised again every 10 seconds until fn has ended, a `finally` of
fn's included. While a step has a timeout, SIGALRM and ITIMER_REAL are the executor's.
step(name, sleep_seconds=N) is a sleep: the run waits in the engine, and the code goes on in a
later turn. When main lets a StepFailed out, the run fails with that step's error. SIGTERM raises
Stopping wherever the turn is, in a step too: a step that starts processes should end them in a
`finally`. Once SIGTERM has raised Stopping, each later call of the turn raises it again: a step
that a `finally` starts is not begun. Python drops what a handler raises while a finalizer runs:
a Stopping so dropped is raised again at the step's next call or deadline, or at the next
SIGTERM, which is why sys.unraisablehook is the executor's while it runs. Python reports no drop
from a file object's `closed` there, and before 3.13 none from its close() except in development
mode (-X dev) or a debug build. After such a drop, only the next call raises the Stopping again.
IRONFLOWX_URL and IRONFLOWX_KEY, a key with the `execute` scope, name the engine and the key, as
for the CLI.

With no argument it is a kit subject, for `ironflowx kit -- examples/executor.py`
(docs/executors.md, "The executor test kit"): it claims every pair IRONFLOWX_FUNCTIONS names,
under 10-second leases, and the code of each is script(), which performs the run's input as a
step script.
"""

import base64
import calendar
import http.client
import json
import os
import runpy
import signal
import sys
import threading
import time
import urllib.error
import urllib.request

URL = os.environ.get("IRONFLOWX_URL", "http://127.0.0.1:9310").rstrip("/")
KEY = os.environ.get("IRONFLOWX_KEY", "").strip()


class NoRedirect(urllib.request.HTTPRedirectHandler):
    """A redirect would carry the key elsewhere: it is refused instead."""

    def redirect_request(self, *args):
        return None


OPENER = urllib.request.build_opener(NoRedirect)

# The HTTP status Connect gives each code an execution call can answer: an error whose status does
# not match is not the engine's.
STATUS = {
    "invalid_argument": 400,
    "failed_precondition": 400,
    "unauthenticated": 401,
    "permission_denied": 403,
    "not_found": 404,
    "resource_exhausted": 429,
    "internal": 500,
    "unknown": 500,
    "unavailable": 503,
}

# The reason of a claim's refusal by a draining engine, and what an engine of 0.7.0 or earlier,
# which names no reason, says instead.
ENGINE_STOPPING = "engine_stopping"
DRAINING = "the engine is stopping"

# What each answer holds one of; an answer with none of them is not the engine's.
ANSWERS = {
    "BeginStep": {"run", "completed", "failed", "ended", "sleeping"},
    "CompleteStep": {"completed", "failed"},
    "FailStep": {"retry", "failed", "completed"},
    "CompleteRun": {"ended"},
    "FailRun": {"retry", "ended"},
    "Heartbeat": {"results"},
    "ReleaseRun": {"due_at"},
}


def log(text):
    print(f"executor: {text}", file=sys.stderr, flush=True)


class Refused(Exception):
    """The engine refused a call: `code` is the Connect code."""

    def __init__(self, error):
        super().__init__(error.get("message", ""))
        self.code = error.get("code")


class StepFailed(Exception):
    """A step's recorded failure: `error` is the run error the engine holds for it."""

    def __init__(self, position, error):
        super().__init__(error["message"])
        self.position = position
        self.error = error


class Over(BaseException):
    """The run's turn is over: it ended, waits for a retry, or the engine said to stop."""


class Stopping(BaseException):
    """SIGTERM arrived."""


class TimedOut(BaseException):
    """A step's deadline passed while its work ran."""


class Draining(Exception):
    """A claim was refused because the engine is stopping."""


stopping = False
in_turn = False
# Doing the work of a step that has a deadline, and whether that has passed: until the work has
# ended, its cleanup included, only the deadline's own timer interrupts it.
working = False
timed_out = False
# The code's SIGALRM handler, in a tuple, while a step's deadline holds SIGALRM and ITIMER_REAL. A
# handler that raises as work() ends can cut one of its give_back() calls short: the other one
# runs before the code's own `finally` does.
held = None
# Waiting for a claim's answer, which SIGTERM gives up.
claiming = False
# Set as Stopping is raised at a SIGTERM, by on_term or overdue(). Python drops an exception that a
# handler raises while a finalizer runs, as one does when a refusal just read is freed: call()
# raises it again before each later call, until the turn's handler of Stopping sends the release.
unwinding = False
# A Stopping whose drop Python reported to sys.unraisablehook, the executor's: a second SIGTERM or
# the step's deadline raises it again too, for code that makes no call. Python reports none that a
# file object's `closed` dropped, and before 3.13 none that its close() dropped except under -X dev
# or in a debug build. Each site that raises it again clears this, as the turn's handler does: a
# later SIGTERM raises nothing in a cleanup or in the release.
dropped = False
# The lease of the current turn, and one whose renewal was refused.
current = None
lost = None


def on_term(signum, frame):
    global stopping, in_turn, dropped, unwinding
    stopping = True
    if (in_turn and not timed_out) or claiming or dropped:
        in_turn = dropped = False
        unwinding = True
        raise Stopping


def dropping(theirs):
    """An unraisablehook that notes a dropped Stopping in `dropped`, and passes the rest to
    theirs."""

    def hook(unraisable):
        global dropped
        if unraisable.exc_type is Stopping:
            dropped = True
        else:
            theirs(unraisable)

    return hook


def on_lost(signum, frame):
    """The heartbeat was refused: stop the turn, and the step it runs."""
    global in_turn
    if in_turn and lost == current and not timed_out:
        in_turn = False
        raise Over


def interrupt(ran):
    """Has the main thread run a signal's handler, until `ran` says it has. Python runs one between
    two bytecodes: a signal that lands just before a wait's system call begins interrupts nothing,
    and its handler waits too, 20 seconds in a claim. Any later signal ends that wait."""
    while not ran():
        signal.pthread_kill(threading.main_thread().ident, signal.SIGUSR1)
        time.sleep(0.1)


def watch(signals):
    """Reads the number of each signal as it arrives, whatever the main thread does then. At each
    SIGTERM or SIGINT it interrupts the main thread until the handler has run, and while a Stopping
    that was dropped waits to be raised again, which a later SIGTERM does."""
    while True:
        if os.read(signals, 1)[0] in (signal.SIGTERM, signal.SIGINT):
            interrupt(lambda: stopping and not dropped)


def on_deadline(signum, frame):
    """The deadline of the step passed: stop its work, unless the turn is stopping already. A
    Stopping that was dropped stops it now."""
    global timed_out, dropped
    if working and dropped:
        dropped = False
        raise Stopping
    if working and in_turn:
        timed_out = True
        raise TimedOut


def until(timestamp):
    """Seconds from now to a timestamp of the engine's, such as 2026-12-10T21:15:43.044Z."""
    whole, _, fraction = timestamp.rstrip("Z").partition(".")
    seconds = calendar.timegm(time.strptime(whole, "%Y-%m-%dT%H:%M:%S"))
    return seconds + float(f"0.{fraction or 0}") - time.time()


def give_back():
    """Ends the work of a step: stops the step timer and gives the code its SIGALRM handler back,
    if a deadline holds them. Called again, it does what a raise cut short."""
    global working, held
    working = False
    if held is not None:
        # The timer first: SIGALRM's default action ends the process.
        signal.setitimer(signal.ITIMER_REAL, 0)
        signal.signal(signal.SIGALRM, signal.SIG_DFL if held[0] is None else held[0])
        held = None


def work(fn, deadline):
    """What fn returns, as JSON. Raises TimedOut in fn once `deadline` has passed, if there is one,
    and sets `timed_out`, which holds whatever fn then returns or raises. The clock is this
    machine's: the engine decides when the step has timed out, so a fast clock only ends the work
    early."""
    global working, held
    if deadline is None:
        return json.dumps(fn())
    # Each `finally` gives the step back once: a raise before one call or in it leaves the other
    # to do it. on_term and on_lost raise once in a step, and the step timer ticks again only 10 s
    # later, so only a second signal in that moment can cut both short.
    try:
        try:
            # For this step alone: the code may have a handler of its own. One held already is
            # the code's: raises cut both calls of the last step's give_back() short.
            if held is None:
                held = (signal.getsignal(signal.SIGALRM),)
            signal.signal(signal.SIGALRM, on_deadline)
            working = True
            # At least a moment: 0 would set no timer. Then every 10 seconds, which is how long
            # the work has to end: cleanup that waits for good must not hold the executor.
            signal.setitimer(signal.ITIMER_REAL, max(until(deadline), 0.001), 10)
            return json.dumps(fn())
        finally:
            give_back()
    finally:
        give_back()


def well_formed(method, answer):
    """One of the method's outcomes, as an object, or a heartbeat's one result; a claim's answer
    may be empty, no claim."""
    if not isinstance(answer, dict):
        return False
    if method not in ANSWERS:
        return method == "ClaimRun" and isinstance(answer.get("claim", {}), dict)
    held = ANSWERS[method] & answer.keys()
    if len(held) != 1:
        return False
    value = answer[held.pop()]
    if method == "Heartbeat":
        return isinstance(value, list) and len(value) == 1 and isinstance(value[0], dict)
    return isinstance(value, str if method == "ReleaseRun" else dict)


def engines(error, status):
    """Whether an error body is the engine's: it carries the engine's ErrorInfo, or it is a
    refusal the Connect library makes of the request itself, under that code's HTTP status."""
    details = error.get("details") or []
    if any(isinstance(d, dict) and d.get("type") == "ironflowx.v1.ErrorInfo" for d in details):
        return True
    return error["code"] in ("invalid_argument", "resource_exhausted") and (
        STATUS.get(error["code"]) == status
    )


def info(error):
    """The engine's ErrorInfo of a refusal, as {field number: text}. Connect JSON carries it as
    Protobuf, and each of its fields is a string: kind 1, message 2, hint 3, reason 4."""
    fields = {}
    for detail in error.get("details") or []:
        if not isinstance(detail, dict) or detail.get("type") != "ironflowx.v1.ErrorInfo":
            continue
        try:
            value = detail["value"]
            data = base64.b64decode(value + "=" * (-len(value) % 4))
            at = 0
            while at < len(data):
                # A field of a known number is one byte of tag, then a length and that many bytes.
                number, kind = data[at] >> 3, data[at] & 7
                size, shift, at = 0, 0, at + 1
                while True:
                    size |= (data[at] & 0x7F) << shift
                    shift, at = shift + 7, at + 1
                    if data[at - 1] < 0x80:
                        break
                if kind != 2:
                    break
                fields[number] = data[at : at + size].decode(errors="replace")
                at += size
        except (KeyError, TypeError, ValueError, IndexError):
            pass
    return fields


def draining(error):
    """Whether a claim's refusal says the engine is stopping (#unavailable-drain): by its reason,
    or, from an engine of 0.7.0 or earlier, which names none, the engine in the refusal's message
    and a door that has stopped serving in its hint."""
    fields = info(error)
    reason = fields.get(4)
    if reason:
        return reason == ENGINE_STOPPING
    return DRAINING in (error.get("message"), fields.get(3))


def call(method, request):
    """Calls an ExecutionService method. While the engine is unavailable (#unavailable), or its
    answer was lost (#lost-answer), it sends the call again, unchanged: an execution call sent
    again repeats no work, and the run of a claim whose answer was lost waits for its lease to
    lapse. Any other refusal is Refused, which the caller reads by its code."""
    global dropped
    body = json.dumps(request).encode()
    if len(body) > 16 << 20:
        raise Refused({"code": "resource_exhausted", "message": "the request exceeds 16 MiB"})
    headers = {"Content-Type": "application/json", "Authorization": "Bearer " + KEY}
    while True:
        # A Stopping that was dropped, before the call is sent.
        if unwinding and threading.current_thread() is threading.main_thread():
            dropped = False
            raise Stopping
        url = f"{URL}/ironflowx.v1.ExecutionService/{method}"
        try:
            # A claim waits up to 20 seconds.
            with OPENER.open(urllib.request.Request(url, body, headers), timeout=60) as r:
                answer = json.load(r)
            if well_formed(method, answer):
                return answer
            log("unavailable: an answer that is not the engine's")
        except urllib.error.HTTPError as e:
            try:
                error = json.load(e)
                code = error["code"] if engines(error, e.code) else None
            except (ValueError, KeyError, TypeError, OSError, http.client.HTTPException):
                code = None
            # A draining engine refuses claims, and says so (#unavailable-drain).
            # Its other calls are still served, and are sent again like any other.
            if (code, method) == ("unavailable", "ClaimRun") and draining(error):
                raise Draining from None
            # Otherwise not the engine's answer: the call may or may not have landed.
            if code not in (None, "unavailable", "unknown"):
                raise Refused(error) from None
            # Only the status: a body that is not the engine's could echo anything.
            log(f"unavailable: HTTP {e.code} {code or ''}")
        except (OSError, ValueError, http.client.HTTPException) as e:
            log(f"unavailable: {type(e).__name__}")
        time.sleep(1)


def message(e, name):
    text = str(e).replace("\0", "").encode(errors="replace")[:8192].decode(errors="ignore")
    return text or f"{name} raised {type(e).__name__}"


def ended(answer):
    """The answers that end the turn (#fail-step-retry, #begin-sleeping, #begin-ended). The run
    is the engine's again: nothing more is sent on the lease, and it is not released."""
    if "retry" in answer:
        log(f"retry at {answer['retry']['due_at']}")
    elif "sleeping" in answer:
        log(f"sleeping until {answer['sleeping']['due_at']}")
    else:
        run = answer["ended"]["run"]
        log(f"run {run['run_id']} {run['status']}")
    raise Over


class Turn:
    """One turn at a claimed run: one execution, under one lease. It holds no history. The code
    runs from the top every turn, and the engine answers each step it has an outcome for."""

    def __init__(self, lease):
        global current
        current = lease
        self.lease = lease
        # The steps the code has reached this turn, counted from 1 again every turn (#steps).
        self.position = 0

    def ask(self, method, **request):
        """A call that names the lease. Conflict, `failed_precondition` on the wire, says the
        execution is over, whatever ended it: stop, at once (#conflict-lease)."""
        try:
            return call(method, {"lease": self.lease, **request})
        except Refused as e:
            if e.code != "failed_precondition":
                raise
            log(f"conflict: {e}")
            raise Over from None

    def overdue(self, name):
        """The step's work was ended at its deadline. The engine fails the attempt, with
        `ironflowx.step_timed_out`: a failure sent before it does would stand in that one's place,
        so none is sent. It may do so late, up to the lease's length after its own start, so the
        lease is renewed until the engine says that the execution is over."""
        global timed_out, working, in_turn, unwinding
        log(f"timeout: step {self.position}, {name}")
        # `working` too: the deadline may have passed just as the work ended.
        timed_out = working = False
        if stopping:
            # SIGTERM came while the work was ending: as after any Stopping, each later call of the
            # turn raises it again.
            in_turn = False
            unwinding = True
            raise Stopping
        while True:
            result = call("Heartbeat", {"leases": [self.lease]})["results"][0]
            if "error" in result:
                log(f"{result['error']['kind']}: {result['error']['message']}")
                raise Over
            time.sleep(1)

    def step(
        self,
        name,
        fn=None,
        once=False,
        final=False,
        retry_after_seconds=None,
        timeout_seconds=None,
        sleep_seconds=None,
    ):
        if sleep_seconds is not None and (once or timeout_seconds is not None):
            # The engine would refuse it, and a refusal stops the executor.
            raise ValueError("a sleep takes no once and no timeout_seconds")
        # 3. A step. Ask before doing anything: the answer says whether the work is still to do.
        self.position += 1
        position = self.position
        begin = {"position": position, "name": name}
        if sleep_seconds is None:
            begin["once"] = once
            if timeout_seconds is not None:
                begin["timeout_seconds"] = timeout_seconds
        else:
            # A sleep is a step with no work, and takes no `once` and no timeout (#steps).
            begin["sleep_seconds"] = sleep_seconds
        answer = self.ask("BeginStep", **begin)
        if "run" in answer:
            # 4. `run`: do the work now, then report its outcome at the same position
            # (#begin-run). The work may have run before, in a turn that never reported it.
            failure = {}
            if sleep_seconds is not None:
                # An engine before 0.6 ignored the sleep. The wait is not done, so the step fails
                # for good, where it can be seen (#begin-run-for-sleep).
                text = "the engine ignored the sleep"
                failure = {"code": "sleep_unsupported", "message": text, "final": True}
            else:
                try:
                    output = work(fn, answer["run"].get("timeout_at"))
                except TimedOut:
                    pass
                except Exception as e:
                    failure = {"message": message(e, name)}
                    if final:
                        failure["final"] = True
                    if retry_after_seconds is not None:
                        failure["retry_after_seconds"] = retry_after_seconds
                if timed_out:
                    self.overdue(name)
            if failure:
                answer = self.ask("FailStep", position=position, **failure)
            else:
                try:
                    answer = self.ask("CompleteStep", position=position, output=output)
                except Refused as e:
                    if e.code not in ("invalid_argument", "resource_exhausted"):
                        raise
                    # The output was refused: record the failure, final, rather than run the step
                    # again (#invalid).
                    answer = self.ask("FailStep", position=position, message=str(e), final=True)
        # A recorded outcome, this turn's or an earlier one's, is the step's result: the first
        # one reported stands (#begin-completed, #complete-step-completed).
        if "completed" in answer:
            return json.loads(answer["completed"].get("output") or "null")
        # A recorded failure goes to the code, which handles it or lets it end the run
        # (#begin-failed, #fail-step-failed).
        if "failed" in answer:
            raise StepFailed(position, answer["failed"]["error"])
        # `retry`, `sleeping` or `ended`: the turn is over.
        ended(answer)

    def perform(self, code, value):
        # 3. Run the code from the top.
        try:
            output = json.dumps(code(value, self.step))
        except StepFailed as e:
            # 5. The code let a step's failure through: the run ends with that step's recorded
            # error, named by its position alone (#ending).
            ended(self.ask("FailRun", failed_step=e.position))
        except Refused:
            raise
        except Exception as e:
            # 5. The code failed outside any step: a failure of the body, which the engine
            # retries by the function's policy.
            ended(self.ask("FailRun", message=message(e, "main")))
        try:
            # 5. The code returned: its output, and how many steps it reached (#ending).
            answer = self.ask("CompleteRun", steps=self.position, output=output)
        except Refused as e:
            if e.code not in ("invalid_argument", "resource_exhausted"):
                raise
            answer = self.ask("FailRun", message=str(e), final=True)
        ended(answer)


def heartbeat(lease, every, done):
    """2. Renews the lease every `renew_after_seconds` while the turn lasts, on a thread of its
    own, so that a long step keeps the run (#lease). A refused renewal stops the turn
    (#heartbeat-error)."""
    global lost
    while not done.wait(every):
        try:
            result = call("Heartbeat", {"leases": [lease]})["results"][0]
        except Refused as e:
            log(f"refused: {e}")
            result = None
        if result is None or "error" in result:
            if result:
                log(f"{result['error']['kind']}: {result['error']['message']}")
            if not done.is_set():
                lost = lease
                interrupt(done.is_set)
            return


def run_input(claim):
    """The run's input: a started run's `input`, or the data of the event that made it (#claim)."""
    event = claim.get("event")
    if event is None:
        return json.loads(claim.get("input") or "null")
    # An event with a content type holds that type's text, not JSON.
    return event["data"] if event.get("content_type") else json.loads(event["data"])


def script(steps, step):
    """The code of a kit subject: it performs the run's input, a step script, in order, and
    returns the last step's output (docs/executors.md, "The kit subject contract")."""
    output = None
    for entry in steps:
        if "sleep_seconds" in entry:
            output = step(entry["name"], sleep_seconds=entry["sleep_seconds"])
            continue
        fail = entry.get("fail")

        def work(entry=entry, fail=fail):
            time.sleep(entry.get("work_seconds", 0))
            if fail is not None:
                raise RuntimeError("the step script fails this step")
            return entry["output"]

        output = step(
            entry["name"],
            work,
            once=entry.get("once", False),
            final=bool(fail and fail.get("final")),
            retry_after_seconds=fail.get("retry_after") if fail else None,
        )
    return output


def claim_run(request):
    """1. Claim. The call waits up to 20 seconds for a run that is due, and answers a claim or
    none (#claim). SIGTERM gives the wait up: a claim the engine answered in that instant is
    lost, and its run waits for the lease to lapse, as after any lost answer."""
    global claiming
    claiming = True
    try:
        if stopping:
            raise Stopping
        return call("ClaimRun", request).get("claim")
    finally:
        claiming = False


def main():
    global in_turn, dropped, unwinding
    if len(sys.argv) not in (1, 3, 4):
        print("usage: executor.py [NAME@CODE FILE [LEASE_SECONDS]]", file=sys.stderr)
        sys.exit(2)
    if not KEY or not all("!" <= c <= "~" for c in KEY):
        print("executor: IRONFLOWX_KEY holds a character no key has", file=sys.stderr)
        sys.exit(2)
    if len(sys.argv) == 1:
        # A kit subject. The shortest lease makes the kit's run the shortest.
        code = script
        pairs = os.environ.get("IRONFLOWX_FUNCTIONS")
        if not pairs:
            log("IRONFLOWX_FUNCTIONS names the pairs a kit subject claims")
            sys.exit(2)
        request = {"functions": pairs.split(","), "lease_seconds": 10}
    else:
        code = runpy.run_path(sys.argv[2])["main"]
        # Each pair is a function and the label of the code held for it: a run under another
        # label is not this executor's to claim (#claim).
        request = {"functions": [sys.argv[1]]}
        if len(sys.argv) == 4:
            request["lease_seconds"] = int(sys.argv[3])
    signal.signal(signal.SIGTERM, on_term)
    signal.signal(signal.SIGINT, on_term)
    signal.signal(signal.SIGUSR1, on_lost)
    sys.unraisablehook = dropping(sys.unraisablehook)
    signals, arrived = os.pipe()
    os.set_blocking(arrived, False)
    signal.set_wakeup_fd(arrived, warn_on_full_buffer=False)
    threading.Thread(target=watch, args=(signals,), daemon=True).start()
    try:
        while not stopping:
            log("claiming")
            claim = claim_run(request)
            if not claim:
                # Nothing was due (#claim-empty): claim again.
                continue
            # Every later call about the run names the claim's lease.
            lease = claim["lease"]
            log(f"claimed {lease}")
            done = threading.Event()
            every = claim.get("renew_after_seconds", 20)
            threading.Thread(target=heartbeat, args=(lease, every, done), daemon=True).start()
            try:
                # From here SIGTERM, or a refused heartbeat, interrupts the turn wherever it is.
                try:
                    in_turn = True
                    if stopping:
                        raise Stopping
                    Turn(lease).perform(code, run_input(claim))
                finally:
                    in_turn = False
            except Over:
                # The turn is over, by an answer that said so: claim again.
                pass
            except Stopping:
                # SIGTERM gives the run back, due now, counting nothing against it (#ending).
                # The Stopping that was dropped, if one was, ends here too, however this one was
                # raised: the release is sent, whatever SIGTERM comes next.
                unwinding = dropped = False
                try:
                    call("ReleaseRun", {"lease": lease})
                    log(f"released {lease}")
                except Refused as e:
                    log(f"refused: {e}")
            finally:
                done.set()
    except Stopping:
        # SIGTERM while no run was held.
        pass
    except Draining:
        # Claim no more (#unavailable-drain). No run is held, so there is nothing left to do.
        log("the engine is stopping")
    except Refused as e:
        log(f"refused: {e}")
        sys.exit(1)
    finally:
        # No run is held: a later SIGTERM has nothing to stop.
        dropped = False
        # What raises cut short in both of a step's give_back() calls: no code runs after this. A
        # tick of a step timer once Python, exiting, has put SIGALRM's default action back would
        # end the executor by the signal.
        give_back()
    log("stopped")


if __name__ == "__main__":
    main()

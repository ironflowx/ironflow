#!/usr/bin/env python3
"""A reference executor: Python's standard library over Connect JSON, and nothing else.

It claims the runs of one function, asks the engine about each step and reports it.
docs/executors.md explains the loop.

Usage: executor.py NAME@CODE FILE [LEASE_SECONDS]

FILE is Python that defines main(input, step), the function's code. `input` is the run's input,
an event's data or a started run's input, and what main returns is the run's output.
step(name, fn, once=False) performs one step: it returns what fn() returns, the step's output, or
raises StepFailed with the step's error. When main lets a StepFailed out, the run fails with that
step's error. SIGTERM raises Stopping wherever the turn is, in a step too: a step that starts
processes should end them in a `finally`. IRONFLOWX_URL and IRONFLOWX_KEY, a key with the
`execute` scope, name the engine and the key, as for the CLI.
"""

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

# What each answer holds one of; an answer with none of them is not the engine's.
ANSWERS = {
    "BeginStep": {"run", "completed", "failed", "ended"},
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


stopping = False
in_turn = False
# The lease of the current turn, and one whose renewal was refused.
current = None
lost = None


def on_term(signum, frame):
    global stopping, in_turn
    stopping = True
    if in_turn:
        in_turn = False
        raise Stopping


def on_lost(signum, frame):
    """The heartbeat was refused: stop the turn, and the step it runs."""
    global in_turn
    if in_turn and lost == current:
        in_turn = False
        raise Over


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


def call(method, request):
    """Calls an ExecutionService method. While the engine is unavailable, or its answer was lost,
    it sends the call again: an execution call sent again repeats no work, and the run of a claim
    whose answer was lost waits for its lease to lapse."""
    body = json.dumps(request).encode()
    if len(body) > 16 << 20:
        raise Refused({"code": "resource_exhausted", "message": "the request exceeds 16 MiB"})
    headers = {"Content-Type": "application/json", "Authorization": "Bearer " + KEY}
    while True:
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
            # Otherwise not the engine's answer: the call may or may not have landed.
            if code not in (None, "unavailable", "unknown"):
                raise Refused(error) from None
            # Only the status: a body that is not the engine's could echo anything.
            log(f"unavailable: HTTP {e.code} {code or ''}")
        except (OSError, ValueError, http.client.HTTPException) as e:
            log(f"unavailable: {type(e).__name__}")
        time.sleep(1)
        # Stopping: an idle claim need not wait for the engine.
        if stopping and method == "ClaimRun":
            return {}


def message(e, name):
    text = str(e).replace("\0", "").encode(errors="replace")[:8192].decode(errors="ignore")
    return text or f"{name} raised {type(e).__name__}"


def ended(answer):
    if "retry" in answer:
        log(f"retry at {answer['retry']['due_at']}")
    else:
        run = answer["ended"]["run"]
        log(f"run {run['run_id']} {run['status']}")
    raise Over


class Turn:
    """One turn at a claimed run."""

    def __init__(self, lease):
        global current
        current = lease
        self.lease = lease
        self.position = 0

    def ask(self, method, **request):
        try:
            return call(method, {"lease": self.lease, **request})
        except Refused as e:
            if e.code != "failed_precondition":
                raise
            log(f"conflict: {e}")
            raise Over from None

    def step(self, name, fn, once=False):
        self.position += 1
        position = self.position
        answer = self.ask("BeginStep", position=position, name=name, once=once)
        if "run" in answer:
            try:
                output = json.dumps(fn())
            except Exception as e:
                answer = self.ask("FailStep", position=position, message=message(e, name))
            else:
                try:
                    answer = self.ask("CompleteStep", position=position, output=output)
                except Refused as e:
                    if e.code not in ("invalid_argument", "resource_exhausted"):
                        raise
                    # The output was refused: record the failure, final, rather than run the step
                    # again.
                    answer = self.ask("FailStep", position=position, message=str(e), final=True)
        if "completed" in answer:
            return json.loads(answer["completed"].get("output") or "null")
        if "failed" in answer:
            raise StepFailed(position, answer["failed"]["error"])
        ended(answer)

    def perform(self, code, value):
        try:
            output = json.dumps(code(value, self.step))
        except StepFailed as e:
            ended(self.ask("FailRun", failed_step=e.position))
        except Refused:
            raise
        except Exception as e:
            ended(self.ask("FailRun", message=message(e, "main")))
        try:
            answer = self.ask("CompleteRun", steps=self.position, output=output)
        except Refused as e:
            if e.code not in ("invalid_argument", "resource_exhausted"):
                raise
            answer = self.ask("FailRun", message=str(e), final=True)
        ended(answer)


def heartbeat(lease, every, done):
    """Renews the lease until a renewal is refused, which stops the turn."""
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
                os.kill(os.getpid(), signal.SIGUSR1)
            return


def run_input(claim):
    event = claim.get("event")
    if event is None:
        return json.loads(claim.get("input") or "null")
    # An event with a content type holds that type's text, not JSON.
    return event["data"] if event.get("content_type") else json.loads(event["data"])


def main():
    global in_turn
    if len(sys.argv) not in (3, 4):
        print("usage: executor.py NAME@CODE FILE [LEASE_SECONDS]", file=sys.stderr)
        sys.exit(2)
    if not KEY or not all("!" <= c <= "~" for c in KEY):
        print("executor: IRONFLOWX_KEY holds a character no key has", file=sys.stderr)
        sys.exit(2)
    code = runpy.run_path(sys.argv[2])["main"]
    request = {"functions": [sys.argv[1]]}
    if len(sys.argv) == 4:
        request["lease_seconds"] = int(sys.argv[3])
    signal.signal(signal.SIGTERM, on_term)
    signal.signal(signal.SIGINT, on_term)
    signal.signal(signal.SIGUSR1, on_lost)
    try:
        while not stopping:
            log("claiming")
            claim = call("ClaimRun", request).get("claim")
            if not claim:
                continue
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
                pass
            except Stopping:
                # SIGTERM gives the run back, due now, counting nothing against it.
                try:
                    call("ReleaseRun", {"lease": lease})
                    log(f"released {lease}")
                except Refused as e:
                    log(f"refused: {e}")
            finally:
                done.set()
    except Refused as e:
        log(f"refused: {e}")
        sys.exit(1)
    log("stopped")


if __name__ == "__main__":
    main()

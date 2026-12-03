#!/usr/bin/env python3
"""A reference executor: Python's standard library over Connect JSON, and nothing else.

It claims the runs of one function, asks the engine about each step and reports it.
docs/executors.md explains the loop.

Usage: executor.py NAME@CODE FILE [LEASE_SECONDS]

FILE is Python that defines main(input, step), the function's code. `input` is the run's input,
an event's data or a started run's input, and what main returns is the run's output.
step(name, fn, once=False) performs one step: it returns what fn() returns, the step's output, or
raises StepFailed with the step's error. When main lets a StepFailed out, the run fails with that
step's error. IRONFLOWX_URL and IRONFLOWX_KEY, a key with the `execute` scope, name the engine and
the key, as for the CLI.
"""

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
KEY = os.environ.get("IRONFLOWX_KEY", "")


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
in_step = False


def on_term(signum, frame):
    global stopping, in_step
    stopping = True
    if in_step:
        in_step = False
        raise Stopping


def call(method, request):
    """Calls an ExecutionService method. While the engine is unavailable it sends the call again:
    an execution call sent again repeats no work, and the run of a claim whose answer was lost
    waits for its lease to lapse."""
    body = json.dumps(request).encode()
    headers = {"Content-Type": "application/json", "Authorization": "Bearer " + KEY}
    while True:
        url = f"{URL}/ironflowx.v1.ExecutionService/{method}"
        try:
            # A claim waits up to 20 seconds.
            with urllib.request.urlopen(urllib.request.Request(url, body, headers), timeout=60) as r:
                return json.load(r)
        except urllib.error.HTTPError as e:
            try:
                error = json.load(e)
            except ValueError:
                error = {"code": "unavailable", "message": f"HTTP {e.code}"}
            if error.get("code") != "unavailable":
                raise Refused(error) from None
            log(f"unavailable: {error.get('message')}")
        except OSError as e:
            log(f"unavailable: {e}")
        time.sleep(1)


def message(e, name):
    text = (str(e) or f"{name} raised {type(e).__name__}").replace("\0", "")
    return text.encode()[:8192].decode(errors="ignore")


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
        global in_step
        if stopping:
            raise Stopping
        self.position += 1
        position = self.position
        answer = self.ask("BeginStep", position=position, name=name, once=once)
        if "run" in answer:
            try:
                in_step = True
                try:
                    output = json.dumps(fn())
                finally:
                    in_step = False
            except Exception as e:
                answer = self.ask("FailStep", position=position, message=message(e, name))
            else:
                try:
                    answer = self.ask("CompleteStep", position=position, output=output)
                except Refused as e:
                    if e.code != "invalid_argument":
                        raise
                    # The engine refused the output: record the failure, final, rather than run
                    # the step again.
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
            if e.code != "invalid_argument":
                raise
            answer = self.ask("FailRun", message=str(e), final=True)
        ended(answer)


def heartbeat(lease, every, done):
    """Renews the lease until a renewal is refused; the run's next call then answers conflict."""
    while not done.wait(every):
        try:
            result = call("Heartbeat", {"leases": [lease]})["results"][0]
        except Refused as e:
            log(f"refused: {e}")
            return
        if "error" in result:
            log(f"{result['error']['kind']}: {result['error']['message']}")
            return


def run_input(claim):
    event = claim.get("event")
    if event is None:
        return json.loads(claim.get("input") or "null")
    # An event with a content type holds that type's text, not JSON.
    return event["data"] if event.get("content_type") else json.loads(event["data"])


def main():
    if len(sys.argv) not in (3, 4):
        print("usage: executor.py NAME@CODE FILE [LEASE_SECONDS]", file=sys.stderr)
        sys.exit(2)
    code = runpy.run_path(sys.argv[2])["main"]
    request = {"functions": [sys.argv[1]]}
    if len(sys.argv) == 4:
        request["lease_seconds"] = int(sys.argv[3])
    signal.signal(signal.SIGTERM, on_term)
    signal.signal(signal.SIGINT, on_term)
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
                if stopping:
                    raise Stopping
                Turn(lease).perform(code, run_input(claim))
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

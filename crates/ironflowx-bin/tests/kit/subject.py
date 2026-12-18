#!/usr/bin/env python3
"""A kit subject for tests/kit.rs: an executor of step scripts, Python's standard library over
Connect JSON.

Usage: subject.py [--broken]

It follows the kit subject contract (docs/executors.md, "The executor test kit"): it claims the
pairs IRONFLOWX_FUNCTIONS names from the engine at IRONFLOWX_URL with IRONFLOWX_KEY, performs each
run's input as a step script, and exits 0 on SIGTERM.

With --broken it breaks one rule for each kit scenario, at the lines marked `flaw`, so that the
kit must fail every scenario and name its rule, and it exits 1 on SIGTERM, which the kit notes.
"""

import base64
import json
import os
import signal
import sys
import threading
import time
import urllib.error
import urllib.request

URL = os.environ["IRONFLOWX_URL"].rstrip("/")
KEY = os.environ["IRONFLOWX_KEY"]
PAIRS = os.environ["IRONFLOWX_FUNCTIONS"].split(",")
BROKEN = "--broken" in sys.argv[1:]
# The shortest lease: the kit's long step outlasts it in real time.
LEASE_SECONDS = 10


class Conflict(Exception):
    """The engine answered Conflict: this execution is over."""


class Draining(Exception):
    """A claim was refused because the engine is stopping."""


class Lost(Exception):
    """No answer, or one that is not the engine's: the call may have run."""


class Over(Exception):
    """The turn at this run is over."""


class Stopping(BaseException):
    """SIGTERM arrived."""


# Set by SIGTERM. Python drops an exception that a handler raises inside a finalizer, as of a
# refusal just read, so the loops that call again raise Stopping themselves.
stopping = False


def info(error):
    """A refusal's ErrorInfo as {field number: text}: kind 1, message 2, hint 3, reason 4."""
    fields = {}
    for detail in error.get("details") or []:
        if not isinstance(detail, dict) or detail.get("type") != "ironflowx.v1.ErrorInfo":
            continue
        try:
            value = detail["value"]
            data, at = base64.b64decode(value + "=" * (-len(value) % 4)), 0
            # Each field is a tag byte, a varint length and that many bytes of UTF-8.
            while at < len(data):
                number, kind, size, shift, at = data[at] >> 3, data[at] & 7, 0, 0, at + 1
                while True:
                    size |= (data[at] & 0x7F) << shift
                    shift, at = shift + 7, at + 1
                    if data[at - 1] < 0x80:
                        break
                if kind != 2:
                    break
                fields[number] = data[at : at + size].decode()
                at += size
        except (KeyError, TypeError, ValueError, IndexError):
            pass
    return fields


def post(method, request):
    """One call: its answer, or Conflict, Draining or Lost."""
    url = f"{URL}/ironflowx.v1.ExecutionService/{method}"
    headers = {"Content-Type": "application/json", "Authorization": "Bearer " + KEY}
    body = json.dumps(request).encode()
    try:
        with urllib.request.urlopen(urllib.request.Request(url, body, headers), timeout=60) as r:
            return json.load(r)
    except urllib.error.HTTPError as e:
        try:
            error = json.load(e)
            code = error["code"]
        except (ValueError, KeyError, TypeError):
            raise Lost from None
        if code == "failed_precondition":
            raise Conflict from None
        # A claim refused because the engine is stopping (#unavailable-drain): by the reason, or,
        # from an engine of 0.7.0 or earlier, which names none, by the text, in the message or in
        # the hint from a door that has stopped serving. A lease call refused so is sent again.
        if (code, method) == ("unavailable", "ClaimRun"):
            fields = info(error)
            reason = fields.get(4)
            text = "the engine is stopping" in (error.get("message"), fields.get(3))
            if reason == "engine_stopping" or (not reason and text):
                raise Draining from None
        if code in ("unavailable", "unknown"):
            raise Lost from None
        sys.exit(f"subject: {method} refused: {error}")
    except (OSError, ValueError):
        raise Lost from None


def call(method, request):
    """A lease call: sent again, unchanged, until the engine answers it."""
    while True:
        # A Stopping that a finalizer dropped (see `stopping`).
        if stopping:
            raise Stopping
        try:
            return post(method, request)
        except Lost:
            if BROKEN:
                # flaw: gives the run up when an answer is lost.
                raise Over from None
            time.sleep(0.2)


class Turn:
    """One execution of a claimed run."""

    def __init__(self, claim):
        self.lease = claim["lease"]
        self.every = claim["renew_after_seconds"]
        # Set when a renewal is refused, and when the turn ends.
        self.lost = threading.Event()
        self.done = threading.Event()

    def ask(self, method, **request):
        if self.lost.is_set():
            raise Over
        try:
            return call(method, {"lease": self.lease, **request})
        except Conflict:
            if BROKEN:
                # flaw: goes on with the run after Conflict.
                return {}
            raise Over from None

    def heartbeat(self):
        while not self.done.wait(self.every):
            try:
                result = post("Heartbeat", {"leases": [self.lease]})["results"][0]
            except Lost:
                continue
            except Conflict:
                result = {"error": {}}
            if "error" in result:
                self.lost.set()
                return

    def work(self, position, step):
        if "sleep_seconds" in step:
            # An engine before 0.6 ignored the sleep: the wait is not done.
            report = {"code": "sleep_unsupported", "message": "the engine ignored the sleep"}
            return self.ask("FailStep", position=position, final=True, **report)
        if self.lost.wait(step.get("work_seconds", 0)):
            raise Over
        fail = step.get("fail")
        if fail is None:
            output = json.dumps(step.get("output"))
            return self.ask("CompleteStep", position=position, output=output)
        report = {"message": "the step script fails this step"}
        if fail.get("final"):
            report["final"] = True
        if "retry_after" in fail:
            report["retry_after_seconds"] = fail["retry_after"]
        return self.ask("FailStep", position=position, **report)

    def perform(self, script):
        output = "null"
        for position, step in enumerate(script, 1):
            begin = {"position": position, "name": step["name"]}
            # flaw: never marks a step once.
            if step.get("once") and not BROKEN:
                begin["once"] = True
            if "sleep_seconds" in step:
                begin["sleep_seconds"] = step["sleep_seconds"]
            answer = self.ask("BeginStep", **begin)
            # flaw: does a step's work again though its outcome is recorded.
            if "run" in answer or answer == {} or (BROKEN and "completed" in answer):
                answer = self.work(position, step)
            if "sleeping" in answer:
                if BROKEN:
                    # flaw: releases the run the sleep queued.
                    self.ask("ReleaseRun")
                raise Over
            if "retry" in answer:
                if BROKEN:
                    # flaw: goes on with the run after a retry.
                    continue
                raise Over
            if "ended" in answer:
                raise Over
            if "failed" in answer:
                if BROKEN:
                    # flaw: ends the run with a failure of its own, not the step's recorded one.
                    self.ask("FailRun", message="the subject's own failure", final=True)
                else:
                    self.ask("FailRun", failed_step=position)
                raise Over
            if "completed" in answer:
                output = answer["completed"].get("output", "null")
        self.ask("CompleteRun", steps=len(script), output=output)


turn = None


def on_term(signum, frame):
    global stopping
    stopping = True
    # Only serve() is stopped. Before it begins, its first claim stops by `stopping`; once it is
    # done, as main() gives the run back or returns, nothing is left to stop. The stack says where
    # the handler runs, where a flag set as serve() begins or ends can be set too late.
    while frame is not None and frame.f_code is not serve.__code__:
        frame = frame.f_back
    if frame is not None:
        raise Stopping


def claims():
    pairs = list(PAIRS)
    if BROKEN:
        # flaw: claims a code label it was not given.
        pairs += [pair.split("@")[0] + "@v2" for pair in PAIRS]
    while True:
        # A Stopping that a finalizer dropped (see `stopping`).
        if stopping:
            raise Stopping
        try:
            claim = post("ClaimRun", {"functions": pairs, "lease_seconds": LEASE_SECONDS})
        except Lost:
            time.sleep(0.2)
            continue
        except Draining:
            if BROKEN:
                # flaw: keeps claiming from an engine that is stopping.
                time.sleep(0.5)
                continue
            return
        if claim.get("claim"):
            yield claim["claim"]


def serve():
    """Claims runs and performs them, until the engine stops."""
    global turn
    for claim in claims():
        turn = Turn(claim)
        # flaw: never renews its lease.
        if not BROKEN:
            threading.Thread(target=turn.heartbeat, daemon=True).start()
        try:
            turn.perform(json.loads(claim["input"]))
        except Over:
            pass
        finally:
            turn.done.set()
        turn = None


def main():
    signal.signal(signal.SIGTERM, on_term)
    # Python runs on_term between two bytecodes: a SIGTERM that lands just before a wait's system
    # call begins interrupts nothing, and on_term would run once a claim is answered, 20 seconds
    # later. The next tick ends the wait.
    signal.signal(signal.SIGALRM, lambda signum, frame: None)
    signal.setitimer(signal.ITIMER_REAL, 0.5, 0.5)
    try:
        serve()
    except Stopping:
        if BROKEN:
            # flaw: exits with an error when it is stopped.
            sys.exit(1)
        # SIGTERM gives a held run back.
        if turn is not None and not turn.lost.is_set():
            turn.done.set()
            try:
                post("ReleaseRun", {"lease": turn.lease})
            except (Conflict, Lost):
                pass


if __name__ == "__main__":
    try:
        main()
    finally:
        # Python, exiting, puts back the default action of each signal it handles, which ends the
        # subject by the signal, not with its exit status: SIGTERM is ignored from here, and so
        # stays, and the timer stops.
        signal.signal(signal.SIGTERM, signal.SIG_IGN)
        signal.setitimer(signal.ITIMER_REAL, 0)

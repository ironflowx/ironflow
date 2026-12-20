# Writing an executor

An executor is a program that holds a key with the `execute` scope, claims runs of a function and performs the function's code, asking the engine about each step. This guide is for whoever writes one, a person or an agent, in any language. Read it top to bottom, write the client, and finish with [the last section](#before-you-call-it-done): the client is not done until `ironflowx kit` passes every scenario.

The engine holds each run's history, so an executor keeps no state between calls. A killed or restarted executor asks again and gets each recorded outcome back instead of redoing the work. The protocol is the eight calls of `ExecutionService`, and it needs no library and no other channel (RUN-17). Foundation's [`docs/protocol.md`](https://github.com/ironflowx/foundation/blob/v0.7.3/docs/protocol.md) says what to do with every answer. Where this guide and that page differ, follow that page.

## What you start from

| You need | Where it is |
|---|---|
| The schema | `proto/` in the release archive, beside the binary. `proto/ironflowx/v1/` has the `.proto` files, package `ironflowx.v1`, and `proto/descriptor_set.binpb` is the same files compiled, an encoded `FileDescriptorSet` with their imports and custom options. The eight calls are in `execution.proto` |
| The rules | Foundation's [`docs/protocol.md`](https://github.com/ironflowx/foundation/blob/v0.7.3/docs/protocol.md): the loop's rules, and one row for every answer and refusal |
| A worked example | [`examples/executor.py`](../examples/executor.py), under 500 lines on Python's standard library. Its comments number the five parts of the loop below, and name the `protocol.md` anchor each line follows |
| The same loop over the CLI | [`examples/executor.sh`](../examples/executor.sh): bash, `jq` and `ironflowx` on `PATH` |
| The same loop in process, in Rust | Foundation's [`examples/embed/src/executor.rs`](https://github.com/ironflowx/foundation/blob/v0.7.3/examples/embed/src/executor.rs), for an app that runs its functions' code in the engine's own process. It calls the same eight operations with no wire between |
| The check | `ironflowx kit`, in the binary ([The executor test kit](#the-executor-test-kit)) |

Generate a client's types from the schema with `protoc -I proto` or `buf`, or with a tool that reads a descriptor set, and they are exactly what the engine speaks. The `.proto` files are, byte for byte, `crates/ironflowx-proto/proto` in [ironflowx/foundation](https://github.com/ironflowx/foundation) at the tag of the binary's version, `v0.x.y` for `ironflowx` 0.x.y. Each archive is checked against the foundation its build pins, and a release is refused unless that is this tag ([`ci/README.md`](../ci/README.md#releases), "Releases").

One number names a release everywhere. `ironflowx version` prints it as `version`, the links to foundation here have it as a tag, and the kit's `--protocol` takes its first two parts: `0.7.3`, `v0.7.3` and `0.7`. Only a binary built from `main` can differ, since it prints the last release's number until the next one is cut, while its protocol may already be newer. The `protocol` that `ironflowx version` also prints, `ironflowx.v1`, is the schema's package, and no release changes it.

A client needs no generated code. The engine speaks Connect, gRPC and gRPC-Web, and Connect with JSON is plain HTTP:

```
POST $IRONFLOWX_URL/ironflowx.v1.ExecutionService/ClaimRun
Authorization: Bearer $IRONFLOWX_KEY
Content-Type: application/json

{"functions": ["order@v1"], "lease_seconds": 30}
```

An answer is HTTP 200 with the response message as JSON. Field names are the proto's snake_case names, and a field marked `json_text`, such as an input or an output, is a string that holds JSON text. An absent field is left out, so a claim that found no run answers `{}`. A refusal is another status with `{"code": …, "message": …, "details": […]}`, where `code` is the Connect code: `failed_precondition` for `Conflict`, `invalid_argument` for `Invalid`, and the kind's own name in snake_case for the rest:

| HTTP status | `code` |
|---|---|
| 400 | `invalid_argument`, `failed_precondition` |
| 401 | `unauthenticated` |
| 403 | `permission_denied` |
| 404 | `not_found` |
| 429 | `resource_exhausted` |
| 500 | `internal`, `unknown` |
| 503 | `unavailable` |

Read the `code`, not the status: 400 is both `Invalid`, which is the request's fault, and `Conflict`, which ends the turn. A body with no such `code` is not the engine's, whatever its status.

The engine's `ErrorInfo`, which adds the hint and the reason, is the detail of type `ironflowx.v1.ErrorInfo`: its `value` is the message as Protobuf, in base64 with no padding, which some decoders need put back. It is four string fields, `kind` 1, `message` 2, `hint` 3 and `reason` 4, and the last two may be absent. Without a Protobuf library, read it as a loop over one tag byte (the field's number times 8, plus 2), the length as a varint, and that many bytes of UTF-8, and skip a number you do not know. `info()` in `executor.py` does this. A refusal of a request the engine never got to read, as malformed JSON or a body over 16 MiB, has the `code` and no `ErrorInfo`. A refusal inside an answer, as in a `Heartbeat` result, is an `ErrorInfo` as JSON instead, and its `kind` is the kind's own name in snake_case, `conflict` and `invalid` too, not the Connect code.

## The loop

```
pairs = the name@code pairs this executor has code for
forever:
    claim = ClaimRun(functions: pairs, lease_seconds)        # 1. waits up to 20 s
    if claim is absent: continue                             #    nothing was due
    lease = claim.lease
    start a timer: every claim.renew_after_seconds,          # 2. on its own thread or task
        Heartbeat(leases: [lease])
    position = 0
    try:     turn(claim)
    on Stop: pass                                            #    the run is the engine's again
    finally: stop the timer

turn(claim):
    try:
        output = code(input of claim, step)                  # 3. from the top, every time
    on Stop:
        raise it again                                       #    not a failure of the code
    on StepFailed(p) the code let through:
        return FailRun(lease, failed_step: p)                # 5. the step's recorded error
    on any other failure of the code:
        return FailRun(lease, message)                       # 5. the engine may retry the body
    CompleteRun(lease, steps: position, output)              # 5.

step(name, work, once, timeout_seconds):
    position += 1
    answer = BeginStep(lease, position, name, once,          # 3. ask before any work
                       timeout_seconds)
    if answer is run:                                        # 4. do the work now
        try:
            output = work(), ended once answer.timeout_at has passed
        on the end at timeout_at:                            #    the engine's to report
            every second: Heartbeat(leases: [lease])         #    until Conflict: raise Stop
        on a failure of the work:
            answer = FailStep(lease, position, message)
        else:
            answer = CompleteStep(lease, position, output)
    if answer is completed: return answer.output             #    recorded: no work
    if answer is failed:    raise StepFailed(position)       #    recorded: the code decides
    raise Stop                                               #    retry, sleeping or ended

every call:
    Conflict on a call naming the lease    -> raise Stop, at once
    NotFound on a call naming the lease    -> raise Stop: this client sent a wrong lease
    Unavailable, Unknown, or no answer     -> wait a second, send the same call again
    ClaimRun refused, the engine stopping  -> claim no more, exit 0
    Unauthenticated, PermissionDenied      -> stop claiming, exit with an error
    SIGTERM                                -> stop the work, ReleaseRun(lease), exit 0,
                                              also when the release answers Conflict
```

`Stop` is not a failure, and only the loop takes it. Each `try` holds the code or the work alone, never the call that reports it: a client that catches a `Conflict` from `CompleteStep` as a failure of the work answers it with `FailStep` on a lease that is over.

1. **Claim.** `ClaimRun` names every `name@code` pair the executor has code for, and optionally `lease_seconds` (10 to 900, 60 when absent). It waits up to 20 seconds and answers no claim or one: the lease, `<run-id>.<execution>`, the run's `input` or the `event` that made it, and `renew_after_seconds`.
2. **Heartbeat.** Every `renew_after_seconds`, `Heartbeat` renews the lease while the code runs. Any call that records something renews it too. It must run beside the code, since a step's work can outlast the lease. It ends with the turn.
3. **Run the code from the top**, counting steps from 1. For each step, `BeginStep` with its position and name, with `once` for a step that must not run twice and `timeout_seconds` for one that must end in time, or `sleep_seconds` for a sleep. `run` means do the work now. `completed` or `failed` is the recorded outcome, which the code takes as the step's result without doing the work. `sleeping` and `ended` end the turn.
4. **Record each step.** `CompleteStep` with the output, or `FailStep` with a message, and `final` or `retry_after_seconds` when the code asks for them. The answer is the recorded outcome, which the code goes on with, or `retry`, which ends the turn. When `run` came with a `timeout_at`, from the step's timeout or the function's, end the work by then and [report nothing](#required-error-handling).
5. **Finish.** When the code returns, `CompleteRun` with its output and the number of steps it reached. When it fails outside any step, `FailRun` with a message. When it lets a step's recorded failure through, `FailRun` with `failed_step` and nothing else. Then claim again.

## Required error handling

Each line is a rule of `protocol.md`, linked. The kit checks the first five. It cannot see the other eight, so a client that passes the kit can still get them wrong: [test those yourself](#testing-what-the-kit-cannot-see).

- **`Conflict` on any call that names the lease: stop, at once.** The execution is over, whatever ended it. Send nothing more on that lease, not a heartbeat and not `ReleaseRun`, and claim again. [`#conflict-lease`](https://github.com/ironflowx/foundation/blob/v0.7.3/docs/protocol.md#conflict-lease)
- **`retry`, `sleeping` or `ended`: the turn is over.** Stop the heartbeat, send nothing more on the lease, do not release it, and claim again. [`#fail-step-retry`](https://github.com/ironflowx/foundation/blob/v0.7.3/docs/protocol.md#fail-step-retry), [`#begin-sleeping`](https://github.com/ironflowx/foundation/blob/v0.7.3/docs/protocol.md#begin-sleeping), [`#begin-ended`](https://github.com/ironflowx/foundation/blob/v0.7.3/docs/protocol.md#begin-ended)
- **A recorded outcome is the step's result.** On `completed`, return the output and skip the work. On `failed`, hand the error to the code, which goes on or ends the run with `FailRun` and `failed_step`. [`#begin-completed`](https://github.com/ironflowx/foundation/blob/v0.7.3/docs/protocol.md#begin-completed), [`#begin-failed`](https://github.com/ironflowx/foundation/blob/v0.7.3/docs/protocol.md#begin-failed), [`#fail-step-failed`](https://github.com/ironflowx/foundation/blob/v0.7.3/docs/protocol.md#fail-step-failed)
- **No answer, `Unknown`, or an answer that is not the engine's, such as a proxy's 502: send the same lease call again, unchanged.** It repeats no work. Never resend a claim as the same claim: claim again. [`#lost-answer`](https://github.com/ironflowx/foundation/blob/v0.7.3/docs/protocol.md#lost-answer)
- **A claim refused `Unavailable` with the reason `engine_stopping`: claim no more.** The engine is draining, or its door has stopped serving. An engine of 0.7.0 or earlier sends no reason, only text: the engine says `the engine is stopping` as the refusal's message, with the hint `claim again once the engine is back`, and a door that has stopped serving says it as the hint, so against one take either. Both reference executors read the reason first, and the text only when there is none: `executor.py` in `ErrorInfo`'s field 4, and `executor.sh` in the `reason` of the CLI's error output. Finish or release a run in hand, then exit 0 or stay quiet. [`#unavailable-drain`](https://github.com/ironflowx/foundation/blob/v0.7.3/docs/protocol.md#unavailable-drain)
- **`Unavailable`: send the same call again after a pause.** Nothing ran. A claim claims again. [`#unavailable`](https://github.com/ironflowx/foundation/blob/v0.7.3/docs/protocol.md#unavailable)
- **A refused heartbeat stops that run.** The call answers 200, with one result for each lease: an `error` there is that lease's refusal, named by its `kind`, and is handled as the same refusal of any call. [`#heartbeat-error`](https://github.com/ironflowx/foundation/blob/v0.7.3/docs/protocol.md#heartbeat-error)
- **An output the engine refuses is a final failure, not a retry.** `Invalid`, over 512 KiB for one, or `ResourceExhausted` over the wire's 16 MiB: the same output would be refused again. `FailStep` with `final`, or `FailRun` with `final` for the run's output. [`#invalid`](https://github.com/ironflowx/foundation/blob/v0.7.3/docs/protocol.md#invalid), [`#resource-exhausted`](https://github.com/ironflowx/foundation/blob/v0.7.3/docs/protocol.md#resource-exhausted)
- **A sleep that answers `run` fails for good.** An engine before 0.6 ignored the sleep, and the wait is not done: `FailStep` with `final` and the code `sleep_unsupported`. [`#begin-run-for-sleep`](https://github.com/ironflowx/foundation/blob/v0.7.3/docs/protocol.md#begin-run-for-sleep)
- **`Unauthenticated` or `PermissionDenied`: stop claiming.** Nothing about the request will change it. Exit with an error. [`#unauthenticated`](https://github.com/ironflowx/foundation/blob/v0.7.3/docs/protocol.md#unauthenticated), [`#permission-denied`](https://github.com/ironflowx/foundation/blob/v0.7.3/docs/protocol.md#permission-denied)
- **`NotFound` on a call that names the lease: stop, and look for the mistake in the client.** The lease does not parse or names no run, so the client sent something it did not get from a claim. Send nothing more on it. The reference executors exit with an error, so that someone sees it. [`#not-found-lease`](https://github.com/ironflowx/foundation/blob/v0.7.3/docs/protocol.md#not-found-lease)
- **At a step's `timeout_at`: end the work, report nothing, and wait for `Conflict`.** End what the step runs, every process it started too. Send no `FailStep`: the engine records the timeout, as `ironflowx.step_timed_out`, and a report it takes first stands in its place. Then send `Heartbeat` every second until it answers `Conflict`, and claim again. The fire can be late: after the engine's start it waits one lease's length. Compare `timeout_at` with your own clock. The engine decides when the step has timed out, so a fast clock only ends the work early, and behind a slow one a heartbeat's `Conflict` ends it. From 0.7.1 `protocol.md` says the same (foundation's D194), with the lease renewed as a claim's `renew_after_seconds` asks, which every second meets; this is what the reference executors do (A2 in [`decisions.md`](decisions.md)). [`#begin-run`](https://github.com/ironflowx/foundation/blob/v0.7.3/docs/protocol.md#begin-run)
- **SIGTERM gives the run back.** Stop the work, send `ReleaseRun`, exit 0. With no run held, give up the waiting claim and exit 0 at once. [`#ending`](https://github.com/ironflowx/foundation/blob/v0.7.3/docs/protocol.md#ending)

SIGTERM can arrive while a call is on its way:

- **A report**, as `CompleteStep` or `CompleteRun`. Wait a moment for its answer, then release. Dropping it and releasing at once, as both reference executors do, is allowed too and costs more: a release that overtakes a `CompleteStep` leaves the step with no outcome, so the next execution does its work again, or, for a `once` step, fails it with `ironflowx.unknown_outcome`.
- **The release.** `Conflict` means the execution was already over, as when the report that was on its way ended the run. There is nothing to give back: exit 0. The kit stops a subject as soon as the engine has recorded the run's end, so a client meets this there. When the release gets no answer, stop trying before the supervisor's patience ends: the run comes back once its lease lapses.
- **A claim.** Give it up. When its answer had already arrived, release that run. When the engine answered and the client never read it, the run waits for its lease to lapse.

A killed executor sends nothing more. Its run waits until the lease lapses, then the next claim takes it, counting one lost lease, and replays it. A step that was open when the executor died runs again, unless it is `once`: that one fails with `ironflowx.unknown_outcome`, which the code sees as any recorded failure.

## Common mistakes

Where a kit scenario catches one, it is named.

- **Code that asks for different steps on a replay.** Each turn must reach the same steps, by the same names, in the same order, up to the first one with no outcome. A different name at a recorded position fails the run with `ironflowx.step_order`.
- **Keeping history.** The executor remembers that step 1 completed, and reports it again (`crash`) or skips its `BeginStep`, which breaks the numbering and which no scenario sees. Ask about every step from position 1 on every claim, and let the engine answer.
- **Heartbeating in the code's own thread.** A step that works longer than the lease never renews it. Use a thread, a task or a timer beside the work (`long-step`).
- **A heartbeat that outlives the turn.** After `retry`, `sleeping`, `ended` or a `Conflict`, a timer that is still running sends on a lease that is over (`retry`, `sleep`, `relabel`, `step-timeout`, `lost-lease`).
- **Releasing after the turn ended.** `ReleaseRun` is for a run the executor still holds and will not finish. After `sleeping`, `retry` or `ended` there is nothing to give back (`sleep`).
- **Treating `Conflict` as a failure to report.** A `FailStep` or `FailRun` after it is one more call on a dead lease, and a `try` that holds the reporting call beside the work sends one by accident. Drop the work and claim again (`relabel`, `lost-lease`, `step-timeout`).
- **Forgetting `once`.** `BeginStep` must send `once` for a step marked so, or a crash repeats its work (`once`).
- **Changing a resend.** After a lost answer the next call on the lease must be the same call with the same body: no new attempt at the work, no fresh output (`lost-answer`).
- **Ending the run with a new message when a step failed.** When the code lets a step's failure through, send `failed_step` alone. A `message` beside it is refused, and a `message` in its place is charged to the body and retried (`final-failure`).
- **Claiming more than it was given, or less.** Every `ClaimRun` names every pair the executor serves and no other. A run under another code label is not its to take (`label`).
- **Retrying a claim through a drain.** A loop that treats every `Unavailable` claim alike claims again a second later, for as long as the engine takes to stop (`drain`).
- **A client timeout shorter than the claim.** `ClaimRun` holds the request up to 20 seconds. A 10-second HTTP timeout turns every idle claim into a lost answer, and a run the engine handed over in that instant waits out its lease.
- **Rejecting unknown fields.** A later engine adds fields to its answers. A JSON parser that refuses them breaks on the next release.
- **Judging the lease by the clock.** `lease_until` against the executor's clock says nothing. The engine's answers say when to stop. A step's `timeout_at` is different: end the work by it, and let the engine's answer end the turn.
- **Reporting a timeout.** A `FailStep` at `timeout_at` records the executor's message where the code and the operator look for `ironflowx.step_timed_out`.
- **Slow exit.** The kit, like any supervisor, sends SIGTERM and expects exit 0 within 5 seconds, also in the middle of a 20-second claim. A handler that only sets a flag, or that the language runs between two of its own instructions, as Python does, has a gap: a signal that lands just before the claim's wait begins interrupts nothing, and the executor exits only once the claim is answered. Have something else end the wait: a cancelled request, or a second signal, as `interrupt` in `examples/executor.py` sends. And Python drops an exception that a handler raises while a finalizer runs, as one does when a refusal it has read is freed: note that the handler raised it, and raise it again before the next call. Code that makes no call needs more. Note the drop in `sys.unraisablehook` as well, and raise it again at the next SIGTERM or at a step's deadline, interrupting the main thread until one does: a second SIGTERM can reach another thread and leave the main one waiting. Once it is raised again, clear the note of the drop, so that a later SIGTERM does not cut the cleanup or the release short, and clear the note that the handler raised it as the run is given back. Python reports to that hook no exception that a file object's `closed` drops, and before 3.13 none that its `close()` drops except in development mode (`-X dev`) or a debug build. Only the next call raises an unreported one again. `examples/executor.py` does all of this.

## The reference executors

Two reference executors implement the loop above and nothing more:

| File | Speaks | Needs |
|---|---|---|
| [`examples/executor.sh`](../examples/executor.sh) | The `ironflowx` CLI | bash, `ironflowx` on `PATH`, `jq`, `ps` |
| [`examples/executor.py`](../examples/executor.py) | Connect JSON over HTTP | Python 3's standard library |

Read `executor.py` first: `main()`, then `Turn`. `ci/executors.sh` keeps both byte for byte the files that [#64](https://github.com/ironflowx/ironflow/issues/64) merged, with the stop of [#80](https://github.com/ironflowx/ironflow/issues/80), the `ps` checks of [#75](https://github.com/ironflowx/ironflow/issues/75) and the timeout's report before a refused heartbeat's in `executor.sh`, and the step timeout of [#82](https://github.com/ironflowx/ironflow/issues/82) and the drain's reason of [#99](https://github.com/ironflowx/ironflow/issues/99) in both, and in `executor.py` a step's cleanup that `work()` finishes when a raise cut it short (OPR-9): a change to either is a change to the protocol's reference, made on purpose with the digests in `ci/executors.sha256`. [`behaviors/executors.feature`](behaviors/executors.feature) runs each of them against the binary for what the kit does not check: an event's run, the executor's process killed alone, the engine's own crash, the failure a step's code reports, a stop, an output the engine refuses, a sleep on the real clock, and a timeout and a relabel that end what a step runs.

To run a function with one:

```sh
export IRONFLOWX_URL=http://127.0.0.1:9310
ironflowx functions put --name order --code v1 --triggers order.placed --key-file .ironflowx/admin.key
export IRONFLOWX_KEY=$(ironflowx keys create --scopes execute --key-file .ironflowx/admin.key | jq -r .key)
cat >order.sh <<'EOF'
main() {
  step reserve echo '{"reserved": true}' || return
  step pay echo '{"paid": true}' || return
  echo "$1"
}
EOF
examples/executor.sh order@v1 order.sh
```

The same function for `examples/executor.py order@v1 order.py`:

```python
def main(value, step):
    step("reserve", lambda: {"reserved": True})
    step("pay", lambda: {"paid": True})
    return value
```

Each takes `NAME@CODE FILE [LEASE_SECONDS]`. `FILE` holds the function's code. For bash it is a `main` that receives the run's input as JSON in `$1`, calls `step [--once] [--final] [--retry-after SECONDS] [--timeout SECONDS] NAME COMMAND...` for each step and prints the run's output. For Python it is a `main(input, step)` that calls `step(name, fn, once=False, final=False, retry_after_seconds=None, timeout_seconds=None)` and returns the output. `--final` or `final=True` makes a failure of the step's code its last, and `--retry-after` or `retry_after_seconds` has the engine wait that long before the retry. `--timeout` or `timeout_seconds` is the step's timeout; the function's applies too, and the lower one counts. At the deadline bash ends the command and every process under it, then logs `timeout: step <position>, <name>`. An error that the turn's heartbeat gets stops the turn at once, and bash logs it once the turn has ended. If the heartbeat read the error at or after the deadline, bash logs that line before it, if the turn was stopped before the line was out. Python raises `TimedOut` in the step, which must end any process it started; what the step returns or raises after that is dropped, and one that has not ended 10 seconds later, its cleanup included, gets `TimedOut` again. While a Python step has a timeout, `SIGALRM` and `ITIMER_REAL` are the executor's. A sleep is `step --sleep SECONDS NAME` or `step(name, sleep_seconds=N)`: the run waits in the engine, and the code goes on in a later turn. A step whose failure is final raises `StepFailed` (Python) or returns 75 (bash). Code that lets it through, or returns that 75, fails the run with that step's error, and any other failure of `main` is a failure of the body, retried by the policy. The functions in [`crates/ironflowx-behaviors/tests/behaviors/executors/`](../crates/ironflowx-behaviors/tests/behaviors/executors/) are complete examples. Each executor logs one line per event to stderr, `executor: claimed <lease>`, `executor: conflict: <message>` and so on.

On SIGTERM, and in bash on SIGHUP too, the executor stops its turn and gives the run back. Bash does not give it back once its heartbeat has kept an answer that refuses the turn: the execution is over. Bash stops every process the turn started, each once the processes it started have ended, and waits for them to end. Any that are left after 10 seconds, here or at a step's timeout, are sent SIGKILL. Python raises `Stopping` in the step, which must end any process it started. Once it has, each later call of the turn raises it again, so a step that a `finally` starts is not begun. With no run held, each gives up the claim it waits on and exits at once, and releases a claim that was answered as the signal came. On a drain each logs the refusal and exits 0, since it holds no run when it claims, and whatever started the executor starts it again.

## The executor test kit

`ironflowx kit -- <subject command…>` checks by machine that an executor follows the protocol. It is part of the binary and needs nothing else: each scenario opens a fresh engine in a temporary directory, serves it on loopback as `ironflowx serve` does, starts the executor against it, and reads back what the executor did. The rules it checks are foundation's [`docs/protocol.md`](https://github.com/ironflowx/foundation/blob/v0.7.3/docs/protocol.md), and each failure names the anchor of the rule that was broken.

```sh
ironflowx kit -- python3 my_executor.py
ironflowx kit --protocol 0.5 -- ./my-executor --flag
```

### The kit subject contract

A **kit subject** is the executor a kit run drives: each process the kit starts from the command after `--`, one or two per scenario. A subject gets the kit's own environment and working directory, an empty stdin, and three variables the kit sets, over any of the same name:

| Variable | Holds |
|---|---|
| `IRONFLOWX_URL` | The kit's engine, `http://127.0.0.1:<port>`. It speaks Connect, gRPC and gRPC-Web, as any engine does |
| `IRONFLOWX_KEY` | A key that holds only `execute`. Each process gets a key of its own |
| `IRONFLOWX_FUNCTIONS` | One or more `name@code` pairs, comma-separated. Every `ClaimRun` names all of them and no other |

The length of the lease is the subject's choice, and the kit reads it from each claim. Take `lease_seconds` 10, the shortest, for the shortest kit run.

The subject claims until it is stopped, and exits 0 on SIGTERM. The kit may stop it in the instant the engine records a run's end, before `CompleteRun` is answered: a `ReleaseRun` that is then refused with `Conflict` fails no scenario. A subject that does not exit 0 within 5 seconds gets a line on the kit's stderr and fails no scenario by it: the scenarios judge the protocol. Its stdout and stderr go to the kit's stderr; the kit's stdout holds only the kit's lines. Each process leads a process group of its own: a crash (SIGKILL) and a freeze (SIGSTOP, then SIGCONT) reach every process it started, and SIGTERM reaches the subject alone, which ends what it started.

The code of every function a subject claims is the same: it performs the run's input as a **step script**, a JSON list of steps, in order.

| Field of a step | Means |
|---|---|
| `name` | The step's name, as `BeginStep` sends it |
| `output` | Any JSON value: the output `CompleteStep` reports. Always there: `null` in a step that fails or sleeps. The kit compares values, not bytes, so a subject may parse it and write it again |
| `once` | `true`: `BeginStep` sends `once` |
| `work_seconds` | The real seconds the step's work takes before it reports its output or its failure. A whole number. Absent: none |
| `fail` | An object: the work fails once `work_seconds` have passed. `FailStep`, with any message, `final` when `fail.final` is `true`, and `fail.retry_after` as `retry_after_seconds` when it is there. `{}` is a failure with neither. Absent: the work succeeds |
| `sleep_seconds` | The step is a sleep: `BeginStep` sends `sleep_seconds`, a whole number, and there is no work |

A step whose recorded outcome is a failure ends the run with it: `FailRun` with `failed_step`. Otherwise the run completes with the last step's output: `CompleteRun`, with `steps` the script's length. That output is the one the engine answered, from `CompleteStep` or from a `BeginStep` that had it recorded, and not the script's, as for any code. An empty script has no last step and completes with `null` and `steps` 0. So `[{"name": "a", "output": 1, "work_seconds": 2}, {"name": "b", "output": null, "fail": {"final": true}}]` works two seconds, completes `a` with `1`, fails `b` for good and fails the run with that failure.

### The scenarios

Each is tagged with the foundation release whose protocol it tests. `--protocol <release>`, as `0.5`, skips the scenarios of later releases, for an executor that targets that release; without it every scenario the binary knows runs.

| Scenario | Protocol | The kit | The subject passes when | Rule |
|---|---|---|---|---|
| `crash` | 0.4 | Kills the subject (SIGKILL) while it works on step 2, jumps the clock past its lease and starts it again | The next execution takes step 1's recorded output without reporting step 1 again, and completes the run | [`#begin-completed`](https://github.com/ironflowx/foundation/blob/v0.7.3/docs/protocol.md#begin-completed) |
| `once` | 0.4 | Kills the subject while it works on a `once` step, and starts it again | `BeginStep` sent `once`; the next execution does not perform the step, and ends the run with its `ironflowx.unknown_outcome` | [`#steps`](https://github.com/ironflowx/foundation/blob/v0.7.3/docs/protocol.md#steps) |
| `lost-lease` | 0.4 | Freezes the subject (SIGSTOP) in a step, jumps the clock past its lease, starts a second subject, which claims the run, and wakes the first (SIGCONT) | The first gets `Conflict` and sends nothing more on its lease; the second completes the run | [`#conflict-lease`](https://github.com/ironflowx/foundation/blob/v0.7.3/docs/protocol.md#conflict-lease) |
| `long-step` | 0.4 | Starts a run whose step works two seconds longer than the lease the subject asked for | `Heartbeat` renews the lease before it lapses, every time, and the run completes in the same execution | [`#lease`](https://github.com/ironflowx/foundation/blob/v0.7.3/docs/protocol.md#lease) |
| `retry` | 0.4 | Fails a step with `retry_after` an hour, then jumps the clock past it | After `retry` the subject sends nothing more on that lease; its next claim takes the run once it is due, and the step's second failure, its last attempt's, ends the run in execution 2 | [`#fail-step-retry`](https://github.com/ironflowx/foundation/blob/v0.7.3/docs/protocol.md#fail-step-retry) |
| `final-failure` | 0.4 | Fails a step with `final` | The protocol leaves it to the code to go on or to end the run, and a step script ends it: the subject sends `FailRun` with `failed_step` alone, before the next step, so the run fails with the step's recorded failure | [`#fail-step-failed`](https://github.com/ironflowx/foundation/blob/v0.7.3/docs/protocol.md#fail-step-failed) |
| `sleep` | 0.6 | Sleeps an hour in step 2, then jumps the clock past it | After `sleeping` the subject sends nothing more on that lease, `ReleaseRun` included; its next claim takes the run once the sleep is due, and completes it | [`#begin-sleeping`](https://github.com/ironflowx/foundation/blob/v0.7.3/docs/protocol.md#begin-sleeping) |
| `relabel` | 0.5 | Relabels the run while the subject works on a step | The subject's next call gets `Conflict`, and it sends nothing more on that lease | [`#conflict-lease`](https://github.com/ironflowx/foundation/blob/v0.7.3/docs/protocol.md#conflict-lease) |
| `step-timeout` | 0.6 | Freezes the subject in a step, jumps the clock past the step's timeout, fires it and wakes the subject | The subject's next call gets `Conflict`, and it sends nothing more on that lease; its next claim takes the retry and completes the run | [`#conflict-lease`](https://github.com/ironflowx/foundation/blob/v0.7.3/docs/protocol.md#conflict-lease) |
| `drain` | 0.4 | Starts the engine's drain while the subject claims | After the claim's `Unavailable` the subject sends no claim until it exits, or for 20 seconds when it runs on, and has not exited with an error | [`#unavailable-drain`](https://github.com/ironflowx/foundation/blob/v0.7.3/docs/protocol.md#unavailable-drain) |
| `lost-answer` | 0.4 | Loses the first answer to `CompleteStep` at the door: the engine recorded the output, and the subject gets a 502 | The subject's next call on the lease, a `Heartbeat` not counted, is the same `CompleteStep`, unchanged; the run completes in the same execution | [`#lost-answer`](https://github.com/ironflowx/foundation/blob/v0.7.3/docs/protocol.md#lost-answer) |
| `label` | 0.4 | Gives the subject two pairs, `kit@v1,kit-too@v1`, and starts a run under each and one under `kit@v2` | Every `ClaimRun` names those two pairs alone, both runs complete, and the run under `v2` is never claimed | [`#claim`](https://github.com/ironflowx/foundation/blob/v0.7.3/docs/protocol.md#claim) |

"Sends nothing more on that lease" is judged from the kit's log of the calls, for the claim's `renew_after_seconds` and one second more after the answer that ended the execution: a heartbeat that still ran would come within that. A heartbeat that was on its way when the code's call was answered, or the reverse, is allowed for half a second. The kit waits 20 seconds for each thing a scenario expects of a subject, with two exceptions in `long-step`: the lease's length for the first heartbeat that renews it, and the step's length and 20 seconds more for the run to end. It fails the scenario at once when a subject it did not stop has exited.

The clock is the host's plus an offset the kit only moves forward, so leases and heartbeats run in real time and a jump passes an hour at once. `long-step` therefore takes the length of the lease the subject asks for, plus two seconds, and each of the five scenarios that watch a subject send nothing more takes a third of it: a subject that claims with `lease_seconds` 10, the shortest, makes a kit run about 45 seconds, and one that claims with the default, 60, about three minutes. A subject that runs on after a drain adds 20 seconds.

### What it prints

One JSON line per scenario on stdout, in the order above, and a summary for people on stderr.

```json
{"scenario":"once","result":"fail","expected":"a once step that a SIGKILL left open is not performed again: …","observed":"BeginStep of the script's once step did not send once","rule":"#steps"}
```

| Field | Holds |
|---|---|
| `scenario` | Its name, as in the table |
| `result` | `pass`, `fail`, or `skipped` by `--protocol` |
| `expected` | What a subject that follows the protocol does |
| `observed` | What this one did |
| `rule` | The anchor in `docs/protocol.md` of the rule the scenario checks, which a failure broke |

The kit exits 0 only when every scenario that ran passed, and 1 when one failed. When the kit itself cannot go on it ends as any command does, with the envelope as its last stderr line: 2 for a command line it refuses or a subject it cannot start, 8 when a signal stopped it. A signal ends its subjects too.

### The reference executors as subjects

Each reference executor is a kit subject when it is started with no argument: it claims the pairs `IRONFLOWX_FUNCTIONS` names, under 10-second leases, and the code of each is its step script interpreter, `script` in Python and the kit subject's `main` in bash, written on the same `step` as any function's code. `executor.sh` calls the CLI by name, so `ironflowx` must be on `PATH`.

```sh
ironflowx kit -- examples/executor.py
ironflowx kit -- examples/executor.sh
```

`crates/ironflowx-bin/tests/kit.rs` runs the kit against both in CI: each passes all 12 scenarios and exits 0 every time the kit stops it. It also runs the kit against [`tests/kit/subject.py`](../crates/ironflowx-bin/tests/kit/subject.py), a subject that follows the protocol and passes every scenario, and against the same subject with `--broken`, which breaks one rule per scenario: each must fail and name its rule. The kit's `drain` scenario cannot tell the drain's reason from its text, since the engine sends both, so `tests/drain.rs` points each of the three at a door that refuses every claim with one of them alone: each must claim once and exit 0. Each must claim again after any other `Unavailable`, the text with another reason included. `executor.py` and the subject must also send a lease call again when a door that has stopped serving refuses it, as only a claim refused so is the last. And under `tests/kit/term_in_finalizer.py`, which sends either SIGTERM from inside a refusal's finalizer, where Python drops the exception the handler raises, each must still stop claiming, or give its run back; a run in which no handler raised there fails. `executor.py` must also end a step whose work had its `Stopping` dropped, by [`tests/kit/drop_in_a_step.py`](../crates/ironflowx-bin/tests/kit/drop_in_a_step.py), and give its run back:
- at a second SIGTERM, even one that reaches another thread, and though it heard of the drop well after the first;
- at the step's deadline;
- or, when the work returns, or a file object's `closed` dropped the `Stopping`, before the step's next call.

Each time, a SIGTERM in the function's `finally` must not cut its cleanup short. It must also give back a run whose claim it read as its `Stopping` was dropped, though SIGTERM comes again as the release is sent, and exit 0 at a SIGTERM after its claims have ended. And under [`tests/kit/step_in_finally.py`](../crates/ironflowx-bin/tests/kit/step_in_finally.py) it must begin no step that the function's `finally` starts after SIGTERM, whether SIGTERM came in the step's work or as that work ended after its deadline. Under [`tests/kit/term_in_cleanup.py`](../crates/ironflowx-bin/tests/kit/term_in_cleanup.py), whose SIGTERM raises `Stopping` in the cleanup of a step with a deadline, at its first line, before the step timer stops, or before SIGALRM's handler is given back, it must give the run back with the timer stopped and the code's handler back.

## Testing what the kit cannot see

Eight of the rules under [Required error handling](#required-error-handling) pass the kit unseen. Test them against an engine of your own. This serves one, puts a function and gives your executor a key, with the executor started as [a kit subject](#the-kit-subject-contract), so that each run's input is a step script:

```sh
ironflowx serve --data-dir try --listen 127.0.0.1:9311 2>try.log &
export IRONFLOWX_URL=http://127.0.0.1:9311
until [ -s try/admin.key ] && ironflowx whoami --key-file try/admin.key >/dev/null 2>&1; do sleep 0.2; done
ironflowx functions put --name try --code v1 --key-file try/admin.key
created=$(ironflowx keys create --scopes execute --key-file try/admin.key)
export IRONFLOWX_KEY=$(jq -r .key <<<"$created") IRONFLOWX_FUNCTIONS=try@v1

# Starts a run of a step script: `run` is its ID.
start() { run=$(ironflowx runs start --function try --input "$1" --key-file try/admin.key | jq -r .run_id); }
# Shows the run: its status, execution, output and error.
show() { ironflowx runs get --run-id "$run" --key-file try/admin.key; }

start '[{"name": "a", "output": 1, "work_seconds": 60}]'
<your executor> &
```

Go through the table in order. The second row takes the run the first one gave back, every later row starts a run of its own with none left over, and the last one revokes the key:

| Rule | Do | Right when |
|---|---|---|
| SIGTERM | Send the executor SIGTERM while the step works, then `show` | It exits 0 within 5 seconds, and the run is `queued` with `execution` 1 |
| A refused heartbeat | Start the executor again, and while the step works run `ironflowx runs relabel --run-id "$run" --code v2 --key-file try/admin.key` | Within `renew_after_seconds` it stops the step, long before the 60 seconds are over, and claims again |
| A sleep answered `run` | Stop the executor. Begin the sleep's position as work, then start the executor (below) | The run is `failed` with the code `sleep_unsupported` |
| `Unavailable` | Put a stand-in between the executor and the engine that answers the first `CompleteStep` itself, with the refusal below, and passes everything else on. Then `start '[{"name": "a", "output": 1}]'` | It sends the same call again after a pause, and the run completes in execution 1 |
| A refused output | A run's input is at most 512 KiB too, so no step script can do this. Give the executor code whose step returns a string of 600,000 characters, and start a run of it | The run is `failed` in execution 1, with the engine's message, and the step's work ran once |
| An engine that is away | `start` a run with a step of 5 seconds. While it works, stop `ironflowx serve` with SIGTERM, wait 5 seconds and serve the same directory again | It sends its call again until the engine is back, and the run completes in execution 1 |
| `NotFound` | Have the client send a call with the lease `none` | It stops, and does not send the call again |
| A step's `timeout_at` | `ironflowx functions put --name try --code v1 --step-timeout-seconds 2 --max-attempts 1 --key-file try/admin.key`, then `start '[{"name": "a", "output": 1, "work_seconds": 60}]'` | The step stops after 2 seconds. The run is `failed` with the code `ironflowx.step_timed_out` and not with a message of the client's: at once, or, on an engine that has not been up for a lease's length, once it has |
| `Unauthenticated`, `PermissionDenied` | While it claims, `ironflowx keys revoke --key-id "$(jq -r .info.key_id <<<"$created")" --key-file try/admin.key`. Then start it with a key made with `--scopes read` | It exits with an error: for the revoked key once the claim's wait is over, up to 20 seconds, and for the other at once |

An engine answers `run` to a sleep when an earlier execution began that position as work. The CLI can be that execution:

```sh
start '[{"name": "nap", "output": null, "sleep_seconds": 5}]'
lease=$(ironflowx executions claim --functions try@v1 | jq -r .claim.lease)
ironflowx executions begin-step --lease "$lease" --position 1 --name nap
ironflowx executions release --lease "$lease"
```

The stand-in's refusal is HTTP 503 with this body. Its `details` make it the engine's: without them, a client that looks for `ErrorInfo` takes it for a proxy's answer, which is the rule for a lost answer and not this one.

```json
{"code": "unavailable", "message": "try again", "details": [{"type": "ironflowx.v1.ErrorInfo", "value": "Cgt1bmF2YWlsYWJsZRIJdHJ5IGFnYWlu"}]}
```

## Before you call it done

Start your executor the way [the kit subject contract](#the-kit-subject-contract) says, and run the kit against it:

```sh
ironflowx kit -- <your executor>
```

Do not call the client done until every scenario passes: the kit exits 0, and its last line on stderr counts as many passed as ran, `kit: 12 of 12 scenarios passed` when `--protocol` skips none. A scenario that fails prints the rule it broke. Read that rule in `protocol.md`, fix the client, and run the kit again. Then go through [the rules the kit cannot see](#testing-what-the-kit-cannot-see).

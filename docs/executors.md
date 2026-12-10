# Executors

An executor is any program that holds a key with the `execute` scope, claims runs of a function and performs the function's code, asking the engine about each step. The engine holds the run's history, so an executor holds no state between calls: a killed or restarted executor asks again and gets each recorded outcome back instead of redoing the work. The protocol is eight calls of `ExecutionService`; no library or other channel is needed (RUN-17). Foundation's [execution rules](https://github.com/ironflowx/foundation/blob/e309e438a36ca9e3ee3c14973c71905ae05ae818/docs/architecture.md#execution-rules), at the commit the root `Cargo.toml` pins, are the authority on every answer.

Two reference executors implement the loop below and nothing more:

| File | Speaks | Needs |
|---|---|---|
| [`examples/executor.sh`](../examples/executor.sh) | The `ironflowx` CLI | bash, `ironflowx` on `PATH`, `jq`, `ps` |
| [`examples/executor.py`](../examples/executor.py) | Connect JSON over HTTP | Python 3's standard library |

Each is also a kit subject: started with no argument, it performs step scripts, and it passes every scenario of [the executor test kit](#the-executor-test-kit), which CI runs against both. [`behaviors/executors.feature`](behaviors/executors.feature) runs each of them against the binary for what the kit does not check: an event's run, the executor's process killed alone, the engine's own crash, the failure a step's code reports, a stop, and an output the engine refuses. `executor.py` is the walkthrough: its comments number the five parts of the loop below and name, by its anchor, the rule of foundation's `docs/protocol.md` each line follows. `ci/executors.sh` keeps both byte for byte the files that [#64](https://github.com/ironflowx/ironflow/issues/64) merged, with the stop of [#80](https://github.com/ironflowx/ironflow/issues/80) in `executor.sh` (OPR-9): a change to either is a change to the protocol's reference, made on purpose with the digests in `ci/executors.sha256`.

## The schema

A release archive holds `proto/` beside the binary: the schema of the engine that binary serves. `proto/ironflowx/v1/` has the `.proto` files, package `ironflowx.v1`, and `proto/descriptor_set.binpb` is the same files compiled, an encoded `FileDescriptorSet` with their imports and custom options. Generate a client's types from either, with `protoc -I proto` or `buf`, or with a tool that reads a descriptor set, and they are exactly what the engine speaks. The `.proto` files are, byte for byte, `crates/ironflowx-proto/proto` in [ironflowx/foundation](https://github.com/ironflowx/foundation) at the tag of the binary's version, `v0.x.0` for `ironflowx` 0.x.0. Each archive is checked against the foundation its build pins, and a release is refused unless that is this tag ([`ci/README.md`](../ci/README.md#releases), "Releases").

## Running one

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

Each takes `NAME@CODE FILE [LEASE_SECONDS]`. `FILE` holds the function's code: for bash, a `main` that receives the run's input as JSON in `$1`, calls `step [--once] [--final] [--retry-after SECONDS] NAME COMMAND...` for each step and prints the run's output; for Python, a `main(input, step)` that calls `step(name, fn, once=False, final=False, retry_after_seconds=None)` and returns the output. `--final` or `final=True` makes a failure of the step's code its last, and `--retry-after` or `retry_after_seconds` has the engine wait that long before the retry. A sleep is `step --sleep SECONDS NAME` or `step(name, sleep_seconds=N)`: the run waits in the engine, and the code goes on in a later turn. A step whose code fails raises `StepFailed` (Python) or returns 75 (bash) once its failure is final; code that lets it through, or returns that 75, fails the run with that step's error, and any other failure of `main` is a failure of the body, retried by the policy. The functions in [`crates/ironflowx-behaviors/tests/behaviors/executors/`](../crates/ironflowx-behaviors/tests/behaviors/executors/) are complete examples. Each executor logs one line per event to stderr, `executor: claimed <lease>`, `executor: conflict: <message>` and so on.

## The loop

```mermaid
flowchart TD
    claim["ClaimRun name@code<br/>(waits up to 20 s)"] -->|no run| claim
    claim -->|claim: lease, input| code["run the code from the top"]
    code --> begin["BeginStep position, name"]
    begin -->|completed / failed| code
    begin -->|run| work["do the step's work"]
    work --> report["CompleteStep output<br/>or FailStep message"]
    report -->|completed / failed| code
    report -->|retry| claim
    code -->|code returns| finish["CompleteRun steps, output<br/>or FailRun"]
    finish --> claim
    begin -->|ended| claim
```

1. **Claim.** `ClaimRun` names the function as `name@code` and optionally `lease_seconds` (10–900, 60 when absent). It waits up to 20 seconds and answers no claim or one: the lease, `<run-id>.<execution>`, the run's event or input, and `renew_after_seconds`.
2. **Heartbeat.** Every `renew_after_seconds`, `Heartbeat` renews the lease while the code runs. Any call that records something renews it too.
3. **Run the code from the top**, counting steps from 1. For each step, `BeginStep` with its position and name, and `once` for a step that must not run twice, or `sleep_seconds` for a sleep. The answer says what to do: `run` means do the work now; `completed` or `failed` is the recorded outcome, which the code takes as the step's result without doing the work; `sleeping` means the run waits in the engine and this turn is over; `ended` means the run is over.
4. **Record each step.** `CompleteStep` with the output, or `FailStep` with a message. The answer is the recorded outcome, which the code goes on with, or `retry`: the engine queued the run for a later attempt, and this turn is over.
5. **Finish.** When the code returns, `CompleteRun` with its output and the number of steps it reached. When it fails outside any step, `FailRun` with a message; when it lets a step's final failure through, `FailRun` with `failed_step`. Then claim again.

## The rules

| Rule | Why | Each reference executor |
|---|---|---|
| Hold no history: run the code from the top on every claim | The engine answers every recorded step; only a step without an outcome runs | Starts the code fresh for each claim |
| Number steps in the order the code reaches them, with stable names | A different name at a recorded position fails the run with `ironflowx.step_order` | Counts positions as `step` is called |
| Take a recorded outcome as the step's result | Replay returns the first outcome, byte for byte; work after it would run twice | Returns the output, or raises or returns 75 with the error |
| Heartbeat every `renew_after_seconds` | Without renewals the lease lapses and another claim takes the run | A background loop (bash) or thread (Python); a refused renewal stops the turn and its step, and the bash loop stops once the executor is gone or a zombie |
| `Conflict` on any call naming the lease means stop working on the run | The execution was superseded, or is over; nothing it reports will count | Logs `conflict:` and claims again, with no further step |
| `retry`, `sleeping` or `ended` ends the turn | The run waits for its due time, or has ended | Logs it and claims again, with no `ReleaseRun` |
| A sleep that answers `run` fails for good | An engine before 0.6 ignored the sleep, and the wait is not done | `FailStep` with `final` and the code `sleep_unsupported` |
| `Unavailable`, or `Unknown` (a lost answer), means send the same call again | An execution call sent again repeats no work, after a lost reply too | Retries every second until the engine answers |
| A claim refused `Unavailable` that says `the engine is stopping`, as its message or as its hint, is the last | The engine is draining: it takes no more claims, and still serves the calls of the runs held | Logs it and exits 0, since it holds no run when it claims. Whatever started the executor starts it again |
| An output the engine refuses is a final failure, not a retry | The same output would be refused again, `invalid` over 512 KiB or `resource_exhausted` over the wire's 16 MiB, and the step's work would repeat | `FailStep`, or `FailRun` for the run's output, with the refusal's message and `final` |
| A `once` step left open fails, not repeats | Its work may have happened; the engine answers `failed` with `ironflowx.unknown_outcome` | Passes `--once` or `once=True`; the failure reaches the code |
| SIGTERM gives the run back | `ReleaseRun` makes it due now and counts nothing against it, so another executor takes it at once | Stops the turn wherever it is, starts no new step, sends `ReleaseRun`, exits 0. With no run held it gives up the claim it waits on and exits 0 at once; a claim that was answered as the signal came is released first. Bash stops every process the turn started, each once the processes it started have ended, and waits for them to end; Python raises `Stopping` in the step, which must end any process it started |

A killed executor sends nothing more, and what it started stops renewing: its run waits until the lease lapses, then the next claim takes it, counting one lost lease, and replays it. A step that was open when it died runs again, unless it is `once`. A frozen executor that wakes after another took its run gets `Conflict` from its next call and stops.

## The executor test kit

`ironflowx kit -- <subject command…>` checks by machine that an executor follows the protocol. It is part of the binary and needs nothing else: each scenario opens a fresh engine in a temporary directory, serves it on loopback as `ironflowx serve` does, starts the executor against it, and reads back what the executor did. The rules it checks are foundation's [`docs/protocol.md`](https://github.com/ironflowx/foundation/blob/535161b47b0f0e47e49fd05421eafb919cb9f7c8/docs/protocol.md), and each failure names the anchor of the rule that was broken.

```sh
ironflowx kit -- python3 my_executor.py
ironflowx kit --protocol 0.5 -- ./my-executor --flag
```

### The kit subject contract

A **kit subject** is the executor a kit run drives: each process the kit starts from the command after `--`, one or two per scenario. A subject is started with three variables and nothing else of the kit's:

| Variable | Holds |
|---|---|
| `IRONFLOWX_URL` | The kit's engine, `http://127.0.0.1:<port>`. It speaks Connect, gRPC and gRPC-Web, as any engine does |
| `IRONFLOWX_KEY` | A key that holds only `execute`. Each process gets a key of its own |
| `IRONFLOWX_FUNCTIONS` | One or more `name@code` pairs, comma-separated. Every `ClaimRun` names all of them and no other |

The subject claims until it is stopped, and exits 0 on SIGTERM. One that does not within 5 seconds gets a line on the kit's stderr and fails no scenario by it: the scenarios judge the protocol. Its stdout and stderr go to the kit's stderr; the kit's stdout holds only the kit's lines. Each process leads a process group of its own: a crash (SIGKILL) and a freeze (SIGSTOP, then SIGCONT) reach every process it started, and SIGTERM reaches the subject alone, which ends what it started.

The code of every function a subject claims is the same: it performs the run's input as a **step script**, a JSON list of steps, in order.

| Field of a step | Means |
|---|---|
| `name` | The step's name, as `BeginStep` sends it |
| `output` | Any JSON value: the output `CompleteStep` reports. Always there: `null` in a step that fails or sleeps |
| `once` | `true`: `BeginStep` sends `once` |
| `work_seconds` | The real seconds the step's work takes before it reports. Absent: none |
| `fail` | The work fails: `FailStep`, with any message, `final` when `fail.final` is `true`, and `fail.retry_after` as `retry_after_seconds` when it is there |
| `sleep_seconds` | The step is a sleep: `BeginStep` sends `sleep_seconds`, and there is no work |

A step whose recorded outcome is a failure ends the run with it: `FailRun` with `failed_step`. Otherwise the run completes with the last step's output: `CompleteRun`, with `steps` the script's length. So `[{"name": "a", "output": 1, "work_seconds": 2}, {"name": "b", "output": null, "fail": {"final": true}}]` works two seconds, completes `a` with `1`, fails `b` for good and fails the run with that failure.

### The scenarios

Each is tagged with the foundation release whose protocol it tests. `--protocol <release>`, as `0.5`, skips the scenarios of later releases, for an executor that targets that release; without it every scenario the binary knows runs.

| Scenario | Protocol | The kit | The subject passes when | Rule |
|---|---|---|---|---|
| `crash` | 0.4 | Kills the subject (SIGKILL) while it works on step 2, jumps the clock past its lease and starts it again | The next execution takes step 1's recorded output without reporting step 1 again, and completes the run | [`#begin-completed`](https://github.com/ironflowx/foundation/blob/535161b47b0f0e47e49fd05421eafb919cb9f7c8/docs/protocol.md#begin-completed) |
| `once` | 0.4 | Kills the subject while it works on a `once` step, and starts it again | `BeginStep` sent `once`; the next execution does not perform the step, and ends the run with its `ironflowx.unknown_outcome` | [`#steps`](https://github.com/ironflowx/foundation/blob/535161b47b0f0e47e49fd05421eafb919cb9f7c8/docs/protocol.md#steps) |
| `lost-lease` | 0.4 | Freezes the subject (SIGSTOP) in a step, jumps the clock past its lease, starts a second subject, which claims the run, and wakes the first (SIGCONT) | The first gets `Conflict` and sends nothing more on its lease; the second completes the run | [`#conflict-lease`](https://github.com/ironflowx/foundation/blob/535161b47b0f0e47e49fd05421eafb919cb9f7c8/docs/protocol.md#conflict-lease) |
| `long-step` | 0.4 | Starts a run whose step works two seconds longer than the lease the subject asked for | `Heartbeat` renews the lease before it lapses, every time, and the run completes in the same execution | [`#lease`](https://github.com/ironflowx/foundation/blob/535161b47b0f0e47e49fd05421eafb919cb9f7c8/docs/protocol.md#lease) |
| `retry` | 0.4 | Fails a step with `retry_after` an hour, then jumps the clock past it | After `retry` the subject sends nothing more on that lease; its next claim takes the run once it is due, and the step's second failure, its last attempt's, ends the run in execution 2 | [`#fail-step-retry`](https://github.com/ironflowx/foundation/blob/535161b47b0f0e47e49fd05421eafb919cb9f7c8/docs/protocol.md#fail-step-retry) |
| `final-failure` | 0.4 | Fails a step with `final` | The protocol leaves it to the code to go on or to end the run, and a step script ends it: the subject sends `FailRun` with `failed_step` alone, before the next step, so the run fails with the step's recorded failure | [`#fail-step-failed`](https://github.com/ironflowx/foundation/blob/535161b47b0f0e47e49fd05421eafb919cb9f7c8/docs/protocol.md#fail-step-failed) |
| `sleep` | 0.6 | Sleeps an hour in step 2, then jumps the clock past it | After `sleeping` the subject sends nothing more on that lease, `ReleaseRun` included; its next claim takes the run once the sleep is due, and completes it | [`#begin-sleeping`](https://github.com/ironflowx/foundation/blob/535161b47b0f0e47e49fd05421eafb919cb9f7c8/docs/protocol.md#begin-sleeping) |
| `relabel` | 0.5 | Relabels the run while the subject works on a step | The subject's next call gets `Conflict`, and it sends nothing more on that lease | [`#conflict-lease`](https://github.com/ironflowx/foundation/blob/535161b47b0f0e47e49fd05421eafb919cb9f7c8/docs/protocol.md#conflict-lease) |
| `step-timeout` | 0.6 | Freezes the subject in a step, jumps the clock past the step's timeout, fires it and wakes the subject | The subject's next call gets `Conflict`, and it sends nothing more on that lease; its next claim takes the retry and completes the run | [`#conflict-lease`](https://github.com/ironflowx/foundation/blob/535161b47b0f0e47e49fd05421eafb919cb9f7c8/docs/protocol.md#conflict-lease) |
| `drain` | 0.4 | Starts the engine's drain while the subject claims | After the claim's `Unavailable` the subject sends no claim until it exits, or for 20 seconds when it runs on, and has not exited with an error | [`#unavailable-drain`](https://github.com/ironflowx/foundation/blob/535161b47b0f0e47e49fd05421eafb919cb9f7c8/docs/protocol.md#unavailable-drain) |
| `lost-answer` | 0.4 | Loses the first answer to `CompleteStep` at the door: the engine recorded the output, and the subject gets a 502 | The subject's next call on the lease is the same `CompleteStep`, unchanged; the run completes in the same execution | [`#lost-answer`](https://github.com/ironflowx/foundation/blob/535161b47b0f0e47e49fd05421eafb919cb9f7c8/docs/protocol.md#lost-answer) |
| `label` | 0.4 | Gives the subject two pairs, `kit@v1,kit-too@v1`, and starts a run under each and one under `kit@v2` | Every `ClaimRun` names those two pairs alone, both runs complete, and the run under `v2` is never claimed | [`#claim`](https://github.com/ironflowx/foundation/blob/535161b47b0f0e47e49fd05421eafb919cb9f7c8/docs/protocol.md#claim) |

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

`crates/ironflowx-bin/tests/kit.rs` runs the kit against both in CI: each passes all 12 scenarios and exits 0 every time the kit stops it. It also runs the kit against [`tests/kit/subject.py`](../crates/ironflowx-bin/tests/kit/subject.py), a subject that follows the protocol and passes every scenario, and against the same subject with `--broken`, which breaks one rule per scenario: each must fail and name its rule.


# Executors

An executor is any program that holds a key with the `execute` scope, claims runs of a function and performs the function's code, asking the engine about each step. The engine holds the run's history, so an executor holds no state between calls: a killed or restarted executor asks again and gets each recorded outcome back instead of redoing the work. The protocol is eight calls of `ExecutionService`; no library or other channel is needed (RUN-17). Foundation's [execution rules](https://github.com/ironflowx/foundation/blob/main/docs/architecture.md#execution-rules) are the authority on every answer.

Two reference executors implement the loop below and nothing more:

| File | Speaks | Needs |
|---|---|---|
| [`examples/executor.sh`](../examples/executor.sh) | The `ironflowx` CLI | bash, `ironflowx` on `PATH`, `jq` |
| [`examples/executor.py`](../examples/executor.py) | Connect JSON over HTTP | Python 3's standard library |

[`behaviors/executors.feature`](behaviors/executors.feature) runs each of them against the binary. `ci/executors.sh` keeps both byte for byte the files that [#42](https://github.com/ironflowx/ironflow/issues/42) merged (OPR-9): a change to either is a change to the protocol's reference, made on purpose with the digests in `ci/executors.sha256`.

## Running one

```sh
ironflowx functions put --name order --code v1 --triggers order.placed --max-attempts 3
export IRONFLOWX_URL=http://127.0.0.1:9310
export IRONFLOWX_KEY=$(ironflowx keys create --scopes execute --key-file .ironflowx/admin.key | jq -r .key)
examples/executor.sh order@v1 order.sh       # or: examples/executor.py order@v1 order.py
```

Each takes `NAME@CODE FILE [LEASE_SECONDS]`. `FILE` holds the function's code: for bash, a `main` that receives the run's input as JSON in `$1`, calls `step [--once] NAME COMMAND...` for each step and prints the run's output; for Python, a `main(input, step)` that calls `step(name, fn, once=False)` and returns the output. A step whose code fails raises (Python) or returns 1 (bash) once its failure is final; code that lets it through fails the run with that step's error. The functions in [`crates/ironflowx-behaviors/tests/behaviors/executors/`](../crates/ironflowx-behaviors/tests/behaviors/executors/) are complete examples. Each executor logs one line per event to stderr, `executor: claimed <lease>`, `executor: conflict: <message>` and so on.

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
3. **Run the code from the top**, counting steps from 1. For each step, `BeginStep` with its position and name, and `once` for a step that must not run twice. The answer says what to do: `run` means do the work now; `completed` or `failed` is the recorded outcome, which the code takes as the step's result without doing the work; `ended` means the run is over.
4. **Record each step.** `CompleteStep` with the output, or `FailStep` with a message. The answer is the recorded outcome, which the code goes on with, or `retry`: the engine queued the run for a later attempt, and this turn is over.
5. **Finish.** When the code returns, `CompleteRun` with its output and the number of steps it reached. When it fails outside any step, `FailRun` with a message; when it lets a step's final failure through, `FailRun` with `failed_step`. Then claim again.

## The rules

| Rule | Why | Each reference executor |
|---|---|---|
| Hold no history: run the code from the top on every claim | The engine answers every recorded step; only a step without an outcome runs | Starts the code fresh for each claim |
| Number steps in the order the code reaches them, with stable names | A different name at a recorded position fails the run with `ironflowx.step_order` | Counts positions as `step` is called |
| Take a recorded outcome as the step's result | Replay returns the first outcome, byte for byte; work after it would run twice | Returns the output, or raises or returns 1 with the error |
| Heartbeat every `renew_after_seconds` | Without renewals the lease lapses and another claim takes the run | A background loop (bash) or thread (Python) |
| `Conflict` on any call naming the lease means stop working on the run | The execution was superseded, or is over; nothing it reports will count | Logs `conflict:` and claims again, with no further step |
| `retry` or `ended` ends the turn | The run waits for its due time, or has ended | Logs it and claims again |
| `Unavailable` means send the same call again | An execution call sent again repeats no work, after a lost reply too | Retries every second until the engine answers |
| An output the engine refuses is a final failure, not a retry | The same output would be refused again, and the step's work would repeat | `FailStep` with the refusal's message and `final` |
| A `once` step left open fails, not repeats | Its work may have happened; the engine answers `failed` with `ironflowx.unknown_outcome` | Passes `--once` or `once=True`; the failure reaches the code |
| SIGTERM gives the run back | `ReleaseRun` makes it due now and counts nothing against it, so another executor takes it at once | Stops the step, sends `ReleaseRun`, exits 0 |

A killed executor sends nothing: its run waits until the lease lapses, then the next claim takes it, counting one lost lease, and replays it. A step that was open when it died runs again, unless it is `once`. A frozen executor that wakes after another took its run gets `Conflict` from its next call and stops.

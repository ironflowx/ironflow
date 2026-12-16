# Behaviors

What a client of the binary observes. Invariants that no single example can show are in [`../invariants.md`](../invariants.md); the rules these scenarios sample are in [`../architecture.md`](../architecture.md).

## Files

| File | Scenarios | IDs |
|---|---|---|
| [`cli.feature`](cli.feature) | 14 | Calling CLI-001–002, CLI-013–014 · keys CLI-006–007 · errors CLI-003–004, CLI-015 · describe CLI-008–010 · seeds, version CLI-012, CLI-016 |
| [`executors.feature`](executors.feature) | 9 | Today's reference executors and release 0.5's, once each, in what the executor test kit does not check: an event's run to its end XTR-001 · the executor's process killed alone XTR-002 · the engine's crash XTR-003 · the failure a step's code reports XTR-005 · a stop XTR-007 · a refused output XTR-009 · a sleep on the machine's clock XTR-014 · a step's timeout and a relabel that end its child process XTR-015, XTR-016 |
| [`serve.feature`](serve.feature) | 26 | First start and the bootstrap key HOST-001–005, HOST-017–019, HOST-030 · health HOST-006 · starting, stopping, refusing HOST-009–013, HOST-016 · settings HOST-014–015 · the wire HOST-021–027, HOST-029 |
| [`events.feature`](../../vendor/foundation/docs/behaviors/events.feature), foundation's | 49 | Emit EVT-001–009 · gates EVT-010–017, EVT-038–039 · content type EVT-070–072 · lookup by key and by name EVT-073–077 · batch EVT-020–025 · idempotency EVT-030–037 · reading EVT-040–055 · read your writes EVT-060–062 |
| [`tenancy.feature`](../../vendor/foundation/docs/behaviors/tenancy.feature), foundation's | 40 | Bootstrap and open ACC-001–018 · authentication ACC-020–024 · scopes ACC-030–032 · creating and listing keys ACC-040–047 · revoking and expiry ACC-050–054 · who emitted ACC-060–061 |
| [`functions.feature`](../../vendor/foundation/docs/behaviors/functions.feature), foundation's | 19 | Definitions FUN-001–008 · triggers FUN-010–014 · starting a run FUN-020–025 |
| [`execution.feature`](../../vendor/foundation/docs/behaviors/execution.feature), foundation's | 51 | Claiming EXE-001–008 · steps and replay EXE-010–019 · failure and retries EXE-020–028 · leases and the fence EXE-030–039 · the end of a run EXE-040–047 · reading runs EXE-050–051 · restarts and clocks EXE-052–054 · engine events by name EXE-055 |
| [`journal.feature`](../../vendor/foundation/docs/behaviors/journal.feature), foundation's | 25 | What a journal holds JRN-001–009 · reading it JRN-010–017 · waiting for a run to change JRN-018–023 |
| [`fork.feature`](../../vendor/foundation/docs/behaviors/fork.feature), foundation's | 21 | Fork creation, replay, attribution and refusal FRK-001–021 |
| [`relabel.feature`](../../vendor/foundation/docs/behaviors/relabel.feature), foundation's | 14 | Relabel FRK-030–043 |
| [`explain.feature`](../../vendor/foundation/docs/behaviors/explain.feature), foundation's | 25 | Why a run waits, a failed run, every explanation XPL-001–021 |
| [`sleep.feature`](../../vendor/foundation/docs/behaviors/sleep.feature), foundation's | 12 | A run sleeps TMR-001–010 · a sleeping run explained XPL-022, XPL-026 |
| [`timeouts.feature`](../../vendor/foundation/docs/behaviors/timeouts.feature), foundation's | 23 | Step timeouts TMR-020–029 · run timeouts TMR-030–039 · timeouts explained XPL-023–025 |

IDs missing from these ranges are unassigned (CLI-005 too), except EVT-005, HOST-028 and CLI-011, which are retired, as are XTR-004, XTR-006, XTR-008 and XTR-010: the executor test kit checks what they did, a retry, a long step, a lost lease and a `once` step across a crash, of each reference executor ([`../executors.md`](../executors.md#the-executor-test-kit)).

## Foundation's feature files

The feature files marked foundation's are its spec of the engine: foundation runs them on the engine in process and through its door, and this repository runs them again against the binary. They are vendored in [`vendor/foundation/docs/behaviors/`](../../vendor/foundation/docs/behaviors/), at the commit the root `Cargo.toml` pins. The steps of `events.feature` and `tenancy.feature` are this repository's copies of foundation's. Those of the eight run files are foundation's own, vendored beside them in `vendor/foundation/crates/ironflowx-behaviors/tests/`, with the helper they call. `crates/ironflowx-behaviors/tests/behaviors/adapter.rs` gives them what foundation's adapter gives them, with the binary as the door. `ci/vendored.sh`, the `vendored` CI job, checks that each file under `vendor/foundation/` matches foundation's at that commit, byte for byte, so a pin bump that changes them fails until the copies are refreshed. The same holds for the foundation step files and test helpers the tests include (the run steps, the claim and ledger-log helpers they call, the key-leak search, the five bad-key refusals, the recording door).

Vendoring was chosen over reading the files out of Cargo's git checkout of foundation, whose path Cargo does not give a test, and which a `[patch]` to a local checkout replaces. A copy is plain to read and review, and the check keeps it honest. `ci/conformance.sh` runs against a foundation checkout with the feature files still at the pin, and with the test helpers copied from that checkout, so they build against its types.

## How they run

The steps call `Operations`, never a URL or a status code, but for `/health` and `/ready`, which are the interface. Those of `serve.feature` also start the binary, read its log and, where a scenario names a protocol, call with a client of that protocol generated from the proto, or, where it is about the JSON itself, read what that protocol sent; those of `cli.feature` start the binary and run commands of it, and read their stdout, stderr and exit code:

| Adapter | Drives | Runs |
|---|---|---|
| Proto client (`Client`) | The `ironflowx` binary, built once at the suite's start with `cargo build -p ironflowx-bin --locked` (Cargo gives a test a binary's path only within its own package), started by each scenario on a fresh data directory and `127.0.0.1:0` | Foundation's files, but for what is `@local` and, in the eight run files, the cases that need the scenario's clock (below); `serve.feature`, but for the calls that name a protocol |
| The CLI | The same binary, each command a process of its own with the scenario's variables, calling an engine the scenario serves | `cli.feature` |
| A reference executor | `examples/executor.sh`, `examples/executor.py`, then release 0.5's two in `ci/fixtures/executors-v0.5/`, each a process group of its own with the built binary first on `PATH` and an `execute` key, performing a function in `crates/ironflowx-behaviors/tests/behaviors/executors/`; the steps set up, start and read runs through `Client` | `executors.feature`, once with each executor |

Against the binary, "a fresh environment" and "a fresh engine directory" are a binary started on a fresh data directory; "the bootstrap key" is the key in `admin.key`; and "now", "in one hour" and "an hour ago" are the machine's clock, read once per scenario, so ACC-010's creation time is checked to lie between that and the answer. "A client" and "another client" call through the scenario's one `Client`. `Client` refuses EVT-016's two rows that are not UTF-8 itself, and HOST-025 sends such bytes raw.

**Foundation's run files.** `functions.feature`, `execution.feature`, `journal.feature`, `fork.feature`, `relabel.feature`, `explain.feature`, `sleep.feature` and `timeouts.feature` run through `Client` against the binary ([#46](https://github.com/ironflowx/ironflow/issues/46)). Foundation's door opens its engine on the scenario's `ManualClock`, so a step can move time ("N seconds pass", "the run is due", a deadline that passed) and check times against it. The binary keeps the machine's clock, which no test moves. So 68 cases, listed with their IDs in `adapter::CLOCK`, do not run here: FUN-014; EXE-002, 006, 015, 020, 021, 023, 025, 026, 028, 033, 044, 045 and EXE-036's released row; JRN-001, 003, 004, 012; FRK-001, 010, 014, 016, 031, 032, 039, 042, 043; XPL-002, 004, 006, 010, 017, 018, XPL-013's XPL-010 and XPL-018 rows, and XPL-021's retried-then-relabelled row; the cases of `sleep.feature` that run through foundation's door and move or read its clock, TMR-001, 002, 003, 005, 009, 010, XPL-022 and 026 ([foundation#355](https://github.com/ironflowx/foundation/issues/355)) and TMR-004 and 007 ([foundation#356](https://github.com/ironflowx/foundation/issues/356)), each of which failed against the binary, and TMR-006's `sleep_until 367 days ahead` row, 367 days after the scenario clock's start (2027-01-15), which the binary takes as within its 366 days once the machine's clock reaches one day after that start (2027-01-16); and the cases of `timeouts.feature` through foundation's door that move its clock or check a deadline against it: TMR-030 and 031 ([foundation#358](https://github.com/ironflowx/foundation/issues/358)), and TMR-020, 021, 022, 023, 027, 029, 034, XPL-023 and TMR-026's three rows with a deadline ([foundation#361](https://github.com/ironflowx/foundation/issues/361)), each of which failed against the binary, TMR-032, 035, 036, XPL-024 and XPL-025 ([foundation#359](https://github.com/ironflowx/foundation/issues/359)), each of which fires or reads a deadline against that clock, and TMR-024 and 025 ([foundation#362](https://github.com/ironflowx/foundation/issues/362)), each of which fires a step's last attempt against it; and JRN-021 ([foundation#384](https://github.com/ironflowx/foundation/issues/384)), for another reason: its waiting read is sent first, and the step's outcome only once the scenario's clock has signalled two admissions of that read, which the binary's engine, on the machine's clock in another process, never does. The list up to XPL-021 comes from a run: at the pin (and at e309e43 before it, for the cases it had), foundation's suite with its door opened on the machine's clock instead failed exactly these cases but XPL-017 and passed every other. XPL-017 passed there, but it asserts that a retry delay of about one second still holds, as XPL-004 does, which a pause on the machine's clock can outlast. Leaving them out is deliberate. Each but JRN-021 needs the engine's clock to be the scenario's `ManualClock`, and the binary is meant to run on the machine's clock, so it has no test clock and none is planned. Foundation's own suite proves each through its door, on the scenario's clock. TMR-038 ([foundation#363](https://github.com/ironflowx/foundation/issues/363)) does run here: it waits real seconds for the timer driver `serve` runs to fire a run timeout, and `Adapter::hosted` starts the binary for it as `served` does. The runner expects foundation's door count for each file, less that file's `CLOCK` cases: 45 of `functions.feature`, 56 of `execution.feature`, 21 of `journal.feature`, 19 of `fork.feature`, 9 of `relabel.feature`, 18 of `explain.feature`, 5 of `sleep.feature` (TMR-006's other rows) and 4 of `timeouts.feature` (TMR-038, TMR-039's two rows and TMR-026's row with no deadline), 177 cases. A binary that fails its stop or the key audit after it (TEN-3) fails the suite, even in a `@pending` case, whose failure foundation's runner otherwise takes for one not built; the audit also reads each refusal inside a heartbeat's answer.

**Release 0.5's executors** ([#83](https://github.com/ironflowx/ironflow/issues/83)). `ci/fixtures/executors-v0.5/` holds the two reference executors byte for byte as the tag `v0.5.0` has them, and each runs the scenarios tagged `@release-0.4` or `@release-0.5`: XTR-001, 002, 003, 005, 007 and 009, and not XTR-014 to XTR-016, which need 0.6. They show that an executor written for 0.5 still works ([TMR-9](../invariants.md)), but for its heartbeat and its `once` steps, which no scenario here asks of it. One run is left out, and the runner prints which and why: XTR-007 with the 0.5 `executor.sh` on macOS. There a stop can end that script with SIGHUP before it gives its run back, a fault [#69](https://github.com/ironflowx/ironflow/issues/69) and [#80](https://github.com/ironflowx/ironflow/issues/80) fixed in today's, and its copy must stay as tagged. It runs on Linux, and the 0.5 `executor.py` runs it on both. They are not kit subjects, so the kit does not run them. The 0.5 `executor.sh` also exits with nothing logged if its `ps` fails once before a call, which may be what [#75](https://github.com/ironflowx/ironflow/issues/75) saw, one run in hundreds.

**Pending.** Foundation's runner counts `@pending` cases apart, and fails if one passes. At foundation 0.5.0 none was: reading a journal by position, cursor and limit ([foundation#325](https://github.com/ironflowx/foundation/issues/325)), a fork's idempotency key ([foundation#329](https://github.com/ironflowx/foundation/issues/329)) and a failed run's reason and the fork it offers ([foundation#331](https://github.com/ironflowx/foundation/issues/331)) all run here, but XPL-010 and XPL-013's XPL-010 row, which need the scenario's clock. At the app pair's pin, `sleep.feature` has none (TMR-008 is `@local` and runs in foundation's suite); `timeouts.feature` has none either: TMR-038 is built ([foundation#363](https://github.com/ironflowx/foundation/issues/363)) and runs (TMR-028, 033 and 037 are `@local`, TMR-038 is `@door:http`). The fork counts and the scenario counts are written in place here, as in foundation's runner, so a pin bump that changes them updates them.

The runner is the `cucumber` crate, in an unpublished workspace crate (D20), `crates/ironflowx-behaviors`. It runs the files in place; they are not copied at run time. It fails unless the `.feature` files here and in `vendor/foundation/docs/behaviors/` are exactly those its `SCENARIOS` table names, each with that many scenario declarations (before outline expansion), so a new scenario updates its count and a new file is added there. Each file runs on its own World, a started binary each. The runner checks the number of passing cases, counting each outline example separately. Its step definitions are foundation's, the in-process branch included, so that the runner stays a copy of foundation's; here only the binary's half runs.

The behavior suites start `serve` at `--log-level trace`, including for remote calls. They capture stdout and stderr separately, each in a temporary file and not a pipe ([below](#a-hang-of-executorsfeature-on-macos)). Successful `keys create`, `recover-key --stdout` and `seed generate` each deliver a credential in the top-level JSON `key` field with its matching ID. The searches in [TEN-3](../invariants.md) cover the other output and the data directory before and after shutdown. Run the scenarios with `cargo test -p ironflowx-behaviors --locked --test behaviors`.

**A tagged run.** With `BEHAVIORS_TAG` set to a tag, as `@XTR-007`, the runner takes only the scenarios that carry it, checks that as many passed as the files have, and prints `behaviors: N tagged scenarios passed`. This is foundation's contract, and its `ci/stable.sh` is vendored in [`vendor/foundation/ci/`](../../vendor/foundation/ci/stable.sh) to repeat such a run. Here a tag on a `Feature:` line counts for each of that file's scenarios: `@XTR` runs all of `executors.feature`, with each executor that performs it.

## Key changes under concurrent suite load

For [issue #11](https://github.com/ironflowx/ironflow/issues/11), the local acceptance check runs two behavior suites concurrently in separate worktrees on the same machine. Both must pass.

To close the issue, trace a failed `create_key` or `revoke_key` call to the component that produced the failure and establish whether the key change took effect. Verify the fix under the same competing workload. If the current revision passes, reproduce on a known-affected revision and apply or revert the suspected change to verify its effect. Keep the issue open while the cause remains unexplained.

Where feasible, cover the identified failure condition directly in required CI. Use the concurrent run for local acceptance.

On app revision `d5bc75b`, four concurrent runs of `serve.feature` reproduced the revoked-seed failure. Cucumber polls scenario futures together, and synchronous steps such as waiting for a child process can delay the next poll of another scenario. In two failed runs the client began connecting, then went 10.33 s and 10.86 s before its next poll. In each case the host accepted the connection and its 10 s first-request-head timer expired before it saw a request. Delaying the next client poll by 11 s in the seed scenario alone reproduced the same error. Listing keys afterward returned only the seed key.

The serve, events and tenancy runners share a limit of eight concurrent binary scenarios. With that limit, all 47 serve scenarios passed in each of four concurrent runs.

Since then, the steps and the After hook of `serve.feature` block the thread that runs the scenarios only for short work, such as asking for the start of a process, signalling a process and reading a small file. Each wait for an engine to start or stop, for its answer to a plain HTTP request such as `/ready`, for a command to exit, for a socket probe, or for a copy of the data directory runs on a thread of its own, in one of three ways: `wait::apart` for most; `wait::within`, which has a bound, for HOST-011's fixture engine; and, for HOST-012, a watch of the engine's exit that starts at the signal, which `wait::joined` awaits. A client's calls to the engine are awaited on the scenarios' thread, which no step now holds for long. Each process of the feature but the copy of a data directory starts on the starter thread, and the step awaits the start ([#53](#a-hang-of-executorsfeature-on-macos)). The limit stays.

The steps of `executors.feature` too hold that thread only for short work. XTR-003's restart sends SIGKILL to the engine, and then asks between the polls of the others whether the engine has ended, with no reap, as XTR-002 does for its executor. The step checks that the engine ended by SIGKILL. Then the new engine starts on the starter thread, and the step awaits the start, as it does each executor's. The teardown reaps the killed engine on its own thread. Before, the restart reaped the engine on the scenarios' thread, and so held it until the system had ended the engine.

## A hang of `executors.feature` on macOS

For [issue #53](https://github.com/ironflowx/ironflow/issues/53): on macOS a run of `executors.feature` now and then stopped, for over an hour or for good, with every process idle.

**The cause.** The After hook stopped the scenario's engine on the thread that runs every scenario, and `Served` then joined the thread that read the engine's stderr pipe, which ended at end-of-file. On macOS, Rust's std makes a pipe with `pipe()` and only then sets close-on-exec on its two ends; on Linux one `pipe2` does both. A child that another thread starts in between inherits both ends. `executors.feature` had such threads: each scenario's engine started on a thread of its own while the scenario thread started executors. The reader then got end-of-file only when that child had exited too, and the child was another scenario's, which only the blocked thread would stop.

That thread also prints. The last line of a hung log was the last one printed, and named no scenario step that hung.

**What holds now.**

| | |
|---|---|
| A started binary's output | Its stdout and its stderr each go to a temporary file, which is close-on-exec from its open. `Served` reads the whole lines of stderr as the file grows, and waits on no other process |
| Teardown | The After hook of `executors.feature` sends SIGKILL to each executor's process group. Then, on a thread of its own, it reaps the executors and the engine that XTR-003 killed, and stops the engine. It waits 90 seconds at most for that thread. If the thread cannot start, the engines are killed and reaped on the scenarios' thread. A wait that runs out fails with the scenario and what it waited for, and kills what the teardown had not come to reap. Each probe of the engine's readiness is on a thread of its own, so a probe that waits for an answer holds no other scenario |
| Starts | The rule: no thread starts a child while another thread makes a pipe. One thread, `starter` (`start.rs`), starts every process of the runner but the `cp` of a TEN-3 copy, and `start::spawn` fails on any other thread. A step that awaits its start holds the scenarios' thread only to ask for it. A step that does not await, as each of `cli.feature` does, holds it for the start too, as it does for the command. std makes a pipe only in a start: for stdio that is piped, and, when it forks, to report a failed `exec`. Only the build's stdout and `cli.feature`'s stdin are piped. No start forks. Rust 1.100's std on macOS starts with `posix_spawn` unless a start has a `pre_exec`, a user, a group, a root, a new session, a `PATH` for a program that it looks up, or a directory for a program named by a relative path, or the system has no `posix_spawn_file_actions_addchdir_np` for a start with a directory. macOS has it from 10.15. The runner makes no other pipe, and the tokio runtime makes none on macOS. The `cp` gets this process's stdio and none of those, so its start makes no pipe. It is the one start off the starter thread, so a `cp` that starts while that thread makes a pipe holds the pipe's ends until it exits. In `cli.feature`, the one feature that makes a pipe, the copy runs on the scenarios' thread, which waits for each start. A socket is the same: std sets close-on-exec on it only after it makes it, so a child that starts meanwhile holds it until it exits. So HOST-009's listener is made on the starter thread. The runner's other sockets are its connections to an engine, made on other threads. A child that starts while one is made can hold it, and so keep that connection open, until the child exits |
| The socket probes | `GET /ready` and the JSON post connect, write and read with a bound of 30 seconds, and one that runs out says what it asked and of which address |
| Calls and commands | A scenario step's call to the engine has 30 seconds, in every feature: through the client (`client` in `binary.rs`) and through the Connect clients of `serve.feature`. A command that answers and exits has 60, and its output goes to files as an engine's does. Those are each command of `cli.feature`, `describe`, `seed generate`, `recover-key` and a `serve` that must refuse. One that outlasts its bound is killed and fails by its name. A call of `executors.feature` that fails says how long it took, the longest its task went without running, what a plain TCP connection to the engine then gives, whether the engine runs, and the end of the engine's log ([below](#a-call-of-executorsfeature-that-the-engine-did-not-answer)) |
| A run of the feature | Each run of `executors.feature`, one per executor, has 10 minutes, kept by a thread outside the runtime (`watchdog.rs`). When they run out it prints the run and the scenarios begun and not finished, kills the engines and executor groups they started, and exits 1. No scenario step reaps an executor, or the engine that XTR-003 kills: one that has exited or was killed is seen and left until the teardown, which takes each process off the watchdog's list before it reaps it. So nothing kills an ID that another process may have by then |
| An engine that is gone | A stop that finds its engine exited, before the stop or between two of its probes, fails with the exit status and the end of the engine's log, searched for keys first. In `executors.feature`, an engine that ends while its step waits for it to listen or to be ready, as one that finds its port taken does, fails the step at once, with its exit status and the last whole lines of its log, searched for keys first |
| CI | The `test` job has `timeout-minutes: 45` |

**The fixtures.** At its start the runner stops an engine whose stderr a `sleep` still holds: its shell started the `sleep` first, in the engine's process group, as a leaked pipe's holder would be. The stop must not wait for it. With a pipe, it did, and the fixtures' watchdog failed the run after 60 seconds. Other fixtures check the watchdog, a scenario's kill of what it started and has not reaped, the waits with a bound (`wait.rs`), the state an executor is seen in, and the report of an engine killed before its stop.

**Repeating it.** From the repository's root, on macOS:

```sh
BEHAVIORS_TAG=@XTR RUNS=200 P=4 vendor/foundation/ci/stable.sh ironflowx-behaviors behaviors
```

`stable.sh` builds the test binary once and runs it `RUNS` times, `P` at once, and stops at the first run that fails. It sets no bound of its own on a run, so a hang ends by the watchdog, as a failure. It kills only the test binaries when it stops, so the engines and executors of the runs it cut short stay behind, and need killing by hand.

**What the repeats showed.** On a Mac with Apple silicon, macOS 27 and Rust 1.100.0, 4 runs at once:

| Code | Runs | Result |
|---|---|---|
| Before the fix, with the watchdog and the tag filter | 5 passed, and the sixth hung | The watchdog ended it after 10 minutes and named four scenarios of the Bash run. A stack sample had the scenario thread in `finish`, `Served::stop` and `Served::finished`, joining the reader. `lsof` showed another scenario's engine holding both ends of the stderr pipe of an engine that had exited |
| After | 200, 50 of them as a job of launchd | All passed |
| After the second review's fixes, which changed the teardown | 100 | All passed |

One run failed between the two, and it was no hang: the Bash run of XTR-002 timed out ([below](#a-run-of-xtr-002-that-no-executor-claimed)).

**What has no bound of its own.** The build of the binary at the runner's start, which the job's 45 minutes cover. The copy of a data directory in each TEN-3 audit (`Audit::directory`, through foundation's vendored `leak::files`), in every feature that stops an engine. Each start on the starter thread, and so the wait of a step for its start, which also waits for each start asked before it.

## A run of XTR-002 that no executor claimed

For [issue #75](https://github.com/ironflowx/ironflow/issues/75): once, on 2026-12-09, after 62 passes on `2326f23`, the Bash run of XTR-002 timed out. The killed executor's run kept its first lease for 150 seconds, so the second executor never claimed it. The failure printed only the run, and the executors' logs went with the scenario's directory. Since then a wait on an executor that runs out prints each executor's state and log.

**The cause was not found.** It has not come back, in the runs below or in the 700 before them (300 of the feature and 400 of XTR-002 alone). What was looked at:

| Candidate | Finding |
|---|---|
| `ps` gave `executor.sh` an empty answer before a claim | It fits: the script took an empty answer for its own process being gone, and exited 1 with nothing logged. With a `ps` made to fail once, the script of `2326f23` does that. The real `ps` answered each of 490,000 asks under load, so nothing shows that it happened |
| A teardown's SIGKILL reached the executor by a process ID used again | Very unlikely: XTR-007 reaped its executor and its teardown signalled the ID after, but the IDs would have had to wrap round and land on that executor within one scenario |
| The claim hung, or the engine missed the run | Read in the code, not run: the CLI gives each call 30 seconds, and each claim reads the store afresh, so several claims in a row would have had to miss it |

**What holds now.** A claim no longer asks `ps` ([#64](https://github.com/ironflowx/ironflow/issues/64)), and no scenario step reaps an executor. In a turn, `executor.sh` asks `ps` again when it answers nothing for a process that still takes signals, and an executor that its turn's end stops logs the turn's status. `executor_sh_asks_again_when_ps_fails`, in `ironflowx-bin/tests/kit.rs`, runs the kit with a `ps` that fails the first time it is asked about each process.

**What the repeats showed**, on the same Mac:

| Commit | Runs | Result |
|---|---|---|
| `320fcec`, with the change to `executor.sh` | 400 of XTR-002, 32 at once | All passed |
| `320fcec` | 50 of the feature, 4 at once, as a job of launchd | Stopped at run 25: a `GetRun` in the Python run failed with `the engine did not answer: unavailable`, another failure ([below](#a-call-of-executorsfeature-that-the-engine-did-not-answer)) |
| `2e28dd2`, where a failed call says more | 125 of the feature, 4 at once, 50 of them as a job of launchd | All passed |
| `9e0915d`, with `executor.py`'s SIGTERM change ([#91](https://github.com/ironflowx/ironflow/pull/91)) | 75 of the feature, 4 at once | All passed |

These runs came before the binary's timer driver ([#81](https://github.com/ironflowx/ironflow/issues/81)) and before the feature ran with release 0.5's executors ([#83](https://github.com/ironflowx/ironflow/issues/83)). Release 0.5's `executor.sh` still takes an empty answer of `ps` for its own end, before a claim too, and its copy must stay as tagged. A failure like #75's at a later commit reopens it, and its output says which executor, and how it ended.

## A call of `executors.feature` that the engine did not answer

For [issue #89](https://github.com/ironflowx/ironflow/issues/89): twice on 2026-12-10, on one Mac with other work on it, XTR-002 failed at "the run completes" because one `GetRun` failed with `the engine did not answer: unavailable`. The teardown found the engine running both times. The client of foundation 0.7.0 gave that message for every connection it could not make, or lost before an answer began, and left out the system's error; from 0.7.1 it names the error, as `connection refused` or `address not available` ([foundation#420](https://github.com/ironflowx/foundation/issues/420)). What this section says of the output below was found with 0.7.0's client, and [#97](https://github.com/ironflowx/ironflow/issues/97) brings it up to date. A call that times out says `deadline_exceeded` instead.

| Sighting | When, in UTC-5 | Cause |
|---|---|---|
| The Python run, in run 25 of 50 of the feature, 4 at once, on `320fcec` | The run's log was last written at 16:16:53 | Likely no local port left. Another test on the Mac began to open connections as fast as it could at 16:16:48, and by 16:16:51 had failed with `Can't assign requested address` (errno 49). The failed call's own errno was not recorded, so this rests on the times and the message |
| The Bash run, in a `cargo test --workspace` on [#83](https://github.com/ironflowx/ironflow/issues/83)'s branch | Not recorded. About 16:18:35, estimated back from the run's end | **Not known.** By the estimate, the ports had been free again for over a minute |

**Local ports.** macOS has 16,384 for outgoing connections (49152 to 65535), all programs together, and keeps a closed connection's port for about 30 seconds. The runner made a client, and so a connection, for each call. XTR-002 asks for its run every 100 ms until the killed executor's 60-second lease lapses, which made about 600 of them.

**What holds now.** A failed call still fails its scenario, and its output has what a plain TCP connection to the engine gives right after it: `connected`, the system's error, or `no answer in 5s`. The runner's fixtures check that report at its start, on a port that listens, on one that is closed and, on macOS, on port 0, which fails as a shortage does. Each served engine has one client, which keeps its connection open between calls, and XTR-003's second engine has its own. The runner sends no call again. hyper, under the client, does so by itself if the kept connection had closed before the request was sent.

**The proof**, by hand on 2026-12-10, on a Mac with Apple silicon and macOS 27. It is not in CI, since it takes every local port of the machine. While XTR-002 waited for its run, a program opened and closed loopback connections until it got errno 49, after about 16,200 of them:

| Code | Result |
|---|---|
| The plain connection, and still a client for each call | The next `GetRun` failed with `the engine did not answer: unavailable`, and the output says `Can't assign requested address (os error 49)` |
| One client for each engine too | XTR-002 passed. The program held the shortage for 10 seconds more, in which 5,359 of its connections failed and 4 opened |

So a shortage gives the failure the sightings had, which does not show that it gave either of them.

**Reading the next one.** The output now says what both sightings left out, so a failure like them is a new issue, with that output:

| The output shows | Likely cause |
|---|---|
| errno 49 on the plain connection | No local port left: look for another program that opens many connections |
| The call's task went over 10 seconds without running | [#11](https://github.com/ironflowx/ironflow/issues/11)'s: the host closed a connection that sent no request in time |
| The engine has exited | The engine: read the end of its log |
| None of these | Not known |

The plain connection comes after the failure, so `connected` does not rule out a shortage that has just ended.

**What one client hides.** A fault in how the engine takes connections is not ruled out for the second sighting, and XTR-002 now opens about one connection where it opened 600. The executors still open one for each call, but they send a refused call again, so such a fault would no longer fail the scenario. Nor would #11's stall in most calls: the host sets no limit on a connection that waits for its next request. A suite that passes since this change therefore says little about the second sighting.

## Conventions

- Tags: a stable ID with its file's prefix in the table above (`@HOST-nnn`, `@CLI-nnn`, `@XTR-nnn` here; foundation's `@EVT-nnn`, `@ACC-nnn`, `@FUN-nnn`, `@EXE-nnn`, `@JRN-nnn`, `@FRK-nnn`, `@XPL-nnn`) and the release that added it, as `@release-0.1`; `@door:cli` on every scenario of `cli.feature`; `@XTR` on the `Feature:` line of `executors.feature`, for a tagged run of the whole file. IDs are never reused.
- A quoted table cell is a JSON string literal after Gherkin unescaping. A data cell is the JSON sent, byte for byte.
- A data or metadata cell that starts `built:` describes its input (`built: 128 nested arrays`, `built: a string holding the byte 0xFF`), and the step builds it: a feature file is UTF-8 and cannot hold an invalid byte itself. A description the step does not know fails the step; it is never sent as data.
- Lengths count UTF-8 bytes. Sizes are the bytes of the JSON as sent.
- `@local`: the scenario needs a fixture only foundation's in-process adapter has (the clock, a second incarnation, the data directory, what `open` returns), so it does not run here. In the run files, foundation's door has the clock too, so the cases that need it are listed in `adapter::CLOCK` instead.
- In `serve.feature`, "served" is `ironflowx serve` on the scenario's data directory, on `127.0.0.1:0` unless an address is named; "becomes ready" is `/ready` answering 200. "Over Connect", "over gRPC" and so on use a client for that protocol generated from the proto, not `Client`. A data cell is the JSON itself, unquoted, or `built:` and a description.
- In `executors.feature`, the function writes each step's name as a line of a file the scenario reads; "waits" is until the scenario lets it go, and a scenario that waits in "pay" has started the run. SIGTERM goes to the executor alone, so what it started must stop without it. "Within N seconds" counts from the `When` before it. A child that "has ended" or is not "left" is gone by its process ID, read from a file step "work" writes.
- In `cli.feature`, an envelope is the one line of stderr, with nothing on stdout; "exits with code N" is the process's status; single quotes in a command are the shell's, and `sh` runs it, in the scenario's directory; a key with scopes is one the CLI creates with the bootstrap key; a printed cell is the JSON itself, unquoted.

# Behaviors

What a client of the binary observes. Invariants that no single example can show are in [`../invariants.md`](../invariants.md); the rules these scenarios sample are in [`../architecture.md`](../architecture.md).

## Files

| File | Scenarios | IDs |
|---|---|---|
| [`cli.feature`](cli.feature) | 14 | Calling CLI-001–002, CLI-013–014 · keys CLI-006–007 · errors CLI-003–004, CLI-015 · describe CLI-008–010 · seeds, version CLI-012, CLI-016 |
| [`executors.feature`](executors.feature) | 10 | The reference executors, once each: a run to its end XTR-001 · crashes XTR-002–003, XTR-010 · retries XTR-004–005 · leases XTR-006–008 · a refused output XTR-009 |
| [`serve.feature`](serve.feature) | 26 | First start and the bootstrap key HOST-001–005, HOST-017–019, HOST-030 · health HOST-006 · starting, stopping, refusing HOST-009–013, HOST-016 · settings HOST-014–015 · the wire HOST-021–027, HOST-029 |
| [`events.feature`](../../vendor/foundation/docs/behaviors/events.feature), foundation's | 49 | Emit EVT-001–009 · gates EVT-010–017, EVT-038–039 · content type EVT-070–072 · lookup by key and by name EVT-073–077 · batch EVT-020–025 · idempotency EVT-030–037 · reading EVT-040–055 · read your writes EVT-060–062 |
| [`tenancy.feature`](../../vendor/foundation/docs/behaviors/tenancy.feature), foundation's | 40 | Bootstrap and open ACC-001–018 · authentication ACC-020–024 · scopes ACC-030–032 · creating and listing keys ACC-040–047 · revoking and expiry ACC-050–054 · who emitted ACC-060–061 |
| [`functions.feature`](../../vendor/foundation/docs/behaviors/functions.feature), foundation's | 19 | Definitions FUN-001–008 · triggers FUN-010–014 · starting a run FUN-020–025 |
| [`execution.feature`](../../vendor/foundation/docs/behaviors/execution.feature), foundation's | 51 | Claiming EXE-001–008 · steps and replay EXE-010–019 · failure and retries EXE-020–028 · leases and the fence EXE-030–039 · the end of a run EXE-040–047 · reading runs EXE-050–051 · restarts and clocks EXE-052–054 · engine events by name EXE-055 |
| [`journal.feature`](../../vendor/foundation/docs/behaviors/journal.feature), foundation's | 19 | What a journal holds JRN-001–009 · reading it JRN-010–017 |
| [`fork.feature`](../../vendor/foundation/docs/behaviors/fork.feature), foundation's | 21 | Fork creation, replay, attribution and refusal FRK-001–021 |
| [`relabel.feature`](../../vendor/foundation/docs/behaviors/relabel.feature), foundation's | 14 | Relabel FRK-030–043 |
| [`explain.feature`](../../vendor/foundation/docs/behaviors/explain.feature), foundation's | 24 | Why a run waits, a failed run, every explanation XPL-001–021 |

IDs missing from these ranges are unassigned (CLI-005 too), except EVT-005, HOST-028 and CLI-011, which are retired.

## Foundation's feature files

The feature files marked foundation's are its spec of the engine: foundation runs them on the engine in process and through its door, and this repository runs them again against the binary. They are vendored in [`vendor/foundation/docs/behaviors/`](../../vendor/foundation/docs/behaviors/), at the commit the root `Cargo.toml` pins. The steps of `events.feature` and `tenancy.feature` are this repository's copies of foundation's. Those of the six run files are foundation's own, vendored beside them in `vendor/foundation/crates/ironflowx-behaviors/tests/`, with the helper they call. `crates/ironflowx-behaviors/tests/behaviors/adapter.rs` gives them what foundation's adapter gives them, with the binary as the door. `ci/vendored.sh`, the `vendored` CI job, checks that each file under `vendor/foundation/` matches foundation's at that commit, byte for byte, so a pin bump that changes them fails until the copies are refreshed. The same holds for the foundation step files and test helpers the tests include (the run steps, the claim and ledger-log helpers they call, the key-leak search, the five bad-key refusals, the recording door).

Vendoring was chosen over reading the files out of Cargo's git checkout of foundation, whose path Cargo does not give a test, and which a `[patch]` to a local checkout replaces. A copy is plain to read and review, and the check keeps it honest. `ci/conformance.sh` runs against a foundation checkout with the feature files still at the pin, and with the test helpers copied from that checkout, so they build against its types.

## How they run

The steps call `Operations`, never a URL or a status code, but for `/health` and `/ready`, which are the interface. Those of `serve.feature` also start the binary, read its log and, where a scenario names a protocol, call with a client of that protocol generated from the proto, or, where it is about the JSON itself, read what that protocol sent; those of `cli.feature` start the binary and run commands of it, and read their stdout, stderr and exit code:

| Adapter | Drives | Runs |
|---|---|---|
| Proto client (`Client`) | The `ironflowx` binary, built once at the suite's start with `cargo build -p ironflowx-bin --locked` (Cargo gives a test a binary's path only within its own package), started by each scenario on a fresh data directory and `127.0.0.1:0` | Foundation's files, but for what is `@local` and, in the six run files, the cases that need the scenario's clock (below); `serve.feature`, but for the calls that name a protocol |
| The CLI | The same binary, each command a process of its own with the scenario's variables, calling an engine the scenario serves | `cli.feature` |
| A reference executor | `examples/executor.sh`, then `examples/executor.py`, each a process group of its own with the built binary first on `PATH` and an `execute` key, performing the function in `crates/ironflowx-behaviors/tests/behaviors/executors/`; the steps set up, start and read runs through `Client` | `executors.feature`, once with each executor |

Against the binary, "a fresh environment" and "a fresh engine directory" are a binary started on a fresh data directory; "the bootstrap key" is the key in `admin.key`; and "now", "in one hour" and "an hour ago" are the machine's clock, read once per scenario, so ACC-010's creation time is checked to lie between that and the answer. "A client" and "another client" call through the scenario's one `Client`. `Client` refuses EVT-016's two rows that are not UTF-8 itself, and HOST-025 sends such bytes raw.

**Foundation's run files.** `functions.feature`, `execution.feature`, `journal.feature`, `fork.feature`, `relabel.feature` and `explain.feature` run through `Client` against the binary ([#46](https://github.com/ironflowx/ironflow/issues/46)). Foundation's door opens its engine on the scenario's `ManualClock`, so a step can move time ("N seconds pass", "the run is due", a deadline that passed) and check times against it. The binary keeps the machine's clock, which no test moves. So 36 cases, listed with their IDs in `adapter::CLOCK`, do not run here: FUN-014; EXE-002, 006, 015, 020, 021, 023, 025, 026, 028, 033, 044, 045 and EXE-036's released row; JRN-001, 003, 004, 012; FRK-001, 010, 014, 016, 031, 032, 039, 042, 043; XPL-002, 004, 006, 010, 017, 018, XPL-013's XPL-010 and XPL-018 rows, and XPL-021's retried-then-relabelled row. The list comes from a run: at the pin (and at e309e43 before it, for the cases it had), foundation's suite with its door opened on the machine's clock instead failed exactly these cases but XPL-017 and passed every other. XPL-017 passed there, but it asserts that a retry delay of about one second still holds, as XPL-004 does, which a pause on the machine's clock can outlast. The runner expects foundation's door count for each file, less that file's `CLOCK` cases: 45 of `functions.feature`, 56 of `execution.feature`, 13 of `journal.feature`, 19 of `fork.feature`, 9 of `relabel.feature` and 18 of `explain.feature`, 160 cases. A binary that fails its stop or the key audit after it (TEN-3) fails the suite, even in a `@pending` case, whose failure foundation's runner otherwise takes for one not built; the audit also reads each refusal inside a heartbeat's answer.

**Pending.** Foundation's runner counts `@pending` cases apart, and fails if one passes. At the pin, foundation 0.5.0, none is: reading a journal by position, cursor and limit ([foundation#325](https://github.com/ironflowx/foundation/issues/325)), a fork's idempotency key ([foundation#329](https://github.com/ironflowx/foundation/issues/329)) and a failed run's reason and the fork it offers ([foundation#331](https://github.com/ironflowx/foundation/issues/331)) all run here, but XPL-010 and XPL-013's XPL-010 row, which need the scenario's clock. The fork counts and the scenario counts are written in place here, as in foundation's runner, so a pin bump that changes them updates them.

The runner is the `cucumber` crate, in an unpublished workspace crate (D20), `crates/ironflowx-behaviors`. It runs the files in place; they are not copied at run time. It fails unless the `.feature` files here and in `vendor/foundation/docs/behaviors/` are exactly those its `SCENARIOS` table names, each with that many scenario declarations (before outline expansion), so a new scenario updates its count and a new file is added there. Each file runs on its own World, a started binary each. The runner checks the number of passing cases, counting each outline example separately. Its step definitions are foundation's, the in-process branch included, so that the runner stays a copy of foundation's; here only the binary's half runs.

The behavior suites start `serve` at `--log-level trace`, including for remote calls. They capture stdout and stderr separately. Successful `keys create`, `recover-key --stdout` and `seed generate` each deliver a credential in the top-level JSON `key` field with its matching ID. The searches in [TEN-3](../invariants.md) cover the other output and the data directory before and after shutdown. Run the scenarios with `cargo test -p ironflowx-behaviors --locked --test behaviors`.

## Key changes under concurrent suite load

For [issue #11](https://github.com/ironflowx/ironflow/issues/11), the local acceptance check runs two behavior suites concurrently in separate worktrees on the same machine. Both must pass.

To close the issue, trace a failed `create_key` or `revoke_key` call to the component that produced the failure and establish whether the key change took effect. Verify the fix under the same competing workload. If the current revision passes, reproduce on a known-affected revision and apply or revert the suspected change to verify its effect. Keep the issue open while the cause remains unexplained.

Where feasible, cover the identified failure condition directly in required CI. Use the concurrent run for local acceptance.

On app revision `d5bc75b`, four concurrent runs of `serve.feature` reproduced the revoked-seed failure. Cucumber polls scenario futures together, and synchronous steps such as waiting for a child process can delay the next poll of another scenario. In two failed runs the client began connecting, then went 10.33 s and 10.86 s before its next poll. In each case the host accepted the connection and its 10 s first-request-head timer expired before it saw a request. Delaying the next client poll by 11 s in the seed scenario alone reproduced the same error. Listing keys afterward returned only the seed key.

The serve, events and tenancy runners share a limit of eight concurrent binary scenarios. With that limit, all 47 serve scenarios passed in each of four concurrent runs.

## Conventions

- Tags: a stable ID with its file's prefix in the table above (`@HOST-nnn`, `@CLI-nnn`, `@XTR-nnn` here; foundation's `@EVT-nnn`, `@ACC-nnn`, `@FUN-nnn`, `@EXE-nnn`, `@JRN-nnn`, `@FRK-nnn`, `@XPL-nnn`) and the release that added it, as `@release-0.1`; `@door:cli` on every scenario of `cli.feature`. IDs are never reused.
- A quoted table cell is a JSON string literal after Gherkin unescaping. A data cell is the JSON sent, byte for byte.
- A data or metadata cell that starts `built:` describes its input (`built: 128 nested arrays`, `built: a string holding the byte 0xFF`), and the step builds it: a feature file is UTF-8 and cannot hold an invalid byte itself. A description the step does not know fails the step; it is never sent as data.
- Lengths count UTF-8 bytes. Sizes are the bytes of the JSON as sent.
- `@local`: the scenario needs a fixture only foundation's in-process adapter has (the clock, a second incarnation, the data directory, what `open` returns), so it does not run here. In the run files, foundation's door has the clock too, so the cases that need it are listed in `adapter::CLOCK` instead.
- In `serve.feature`, "served" is `ironflowx serve` on the scenario's data directory, on `127.0.0.1:0` unless an address is named; "becomes ready" is `/ready` answering 200. "Over Connect", "over gRPC" and so on use a client for that protocol generated from the proto, not `Client`. A data cell is the JSON itself, unquoted, or `built:` and a description.
- In `executors.feature`, the function writes each step's name as a line of a file the scenario reads; "waits" is until the scenario lets it go, and a scenario that waits in "pay" has started the run. SIGSTOP and SIGCONT go to the executor's process group, the step it is running included; SIGKILL and SIGTERM go to the executor alone, so what it started must stop without it. XTR-006 also checks that the claim's lease is 10 seconds. "Claims again" and "reports a conflict" are the lines the executor logs.
- In `cli.feature`, an envelope is the one line of stderr, with nothing on stdout; "exits with code N" is the process's status; single quotes in a command are the shell's, and `sh` runs it, in the scenario's directory; a key with scopes is one the CLI creates with the bootstrap key; a printed cell is the JSON itself, unquoted.

# Ironflow X

[![CI](https://github.com/ironflowx/ironflow/actions/workflows/ci.yml/badge.svg?branch=main&event=push)](https://github.com/ironflowx/ironflow/actions/workflows/ci.yml?query=branch%3Amain)

The `ironflowx` binary: `ironflowx serve`, which opens an engine in a data directory and serves it over Connect, gRPC and gRPC-Web, and the CLI, in the same binary, which calls one. MIT-licensed, 0.x, with no stability promise.

The engine itself, with its ledger, credentials, control plane, wire, HTTP door and CLI generator, is a set of library crates in [ironflowx/foundation](https://github.com/ironflowx/foundation). Embed them from there; this repository is the app built on top of them, and it ships as release archives, not crates.

## Why

A durable event log and function runner in one binary, for agents first. Every write goes through one commit path and is acknowledged only after `fsync`; a function in any language runs step by step and survives a crash of either side, because the engine, not the executor, holds the history. Milestone goals and PRDs are GitHub issues: [0.4 Runs](https://github.com/ironflowx/foundation/issues/209) and [0.5 Operate](https://github.com/ironflowx/foundation/issues/323), released as 0.5.0, and [0.6 Timers](https://github.com/ironflowx/ironflow/issues/52) and [0.7 Contract](https://github.com/ironflowx/ironflow/issues/67), released as 0.7.1.

```mermaid
flowchart LR
    agent["Agent or script<br/>(ironflowx CLI)"]
    client["Any Connect / gRPC client"]
    exec["Executor<br/>(any language)"]
    orch["Orchestrator"]
    op["Operator"]

    subgraph host["ironflowx serve"]
        door["HTTP door<br/>Connect · gRPC · gRPC-Web"]
        engine["Engine<br/>keys · events · functions · runs"]
        door -->|"key checked"| engine
    end

    subgraph dir["data directory"]
        ledger[("ledger<br/>events and runs")]
        control[("control.db<br/>keys")]
        adminkey["admin.key"]
    end

    agent -->|"key"| door
    client -->|"key"| door
    exec -->|"execute key: claim, steps"| door
    orch -->|"/health, /ready"| host
    engine --> ledger
    engine --> control
    host -->|"first start"| adminkey
    op -->|"reads"| adminkey
```

A run, from trigger to result. The engine records each step, so a restarted executor asks again and gets the recorded outcome instead of redoing the work:

```mermaid
sequenceDiagram
    participant C as Client
    participant E as ironflowx serve
    participant X as Executor
    C->>E: functions put (event trigger, retry policy)
    C->>E: events emit (or runs start)
    Note over E: a matching event creates a run
    X->>E: executions claim
    E-->>X: run and lease
    loop each step
        X->>E: executions begin-step
        E-->>X: run it, or its recorded outcome
        X->>E: executions complete-step / fail-step
    end
    X->>E: executions complete (or fail)
    C->>E: runs get
    E-->>C: status and result
```

## What it does

- The first `serve` bootstraps the engine and writes the admin key to `admin.key`, or takes the key you supply as a seed.
- Create keys scoped `read`, `write`, `admin` or `execute`, read-only unless asked otherwise, with an optional expiry; list them, and revoke one.
- Emit an event, or a batch of up to 100, with data, metadata, a version and an idempotency key; each records the key that emitted it.
- Read an event by ID or by idempotency key, or list events newest first or by name, as soon as any emit returns.
- Register a function with event triggers and a retry policy (`functions put`); a matching event or `runs start` creates a run, and `runs get` and `runs list` show its status and result.
- Any program with an `execute` key runs it through the step protocol: `executions claim`, `begin-step`, `complete-step` or `fail-step`, then `complete` or `fail`, with `heartbeat` and `release` for its lease. Stopping the host ends waiting claims. Two reference executors show the whole loop: [`examples/executor.sh`](examples/executor.sh), bash over the CLI and `jq`, and [`examples/executor.py`](examples/executor.py), Python's standard library over Connect JSON, whose comments walk through it; [`docs/executors.md`](docs/executors.md) explains the loop and its rules. Both pass the executor test kit.
- A run can sleep: `executions begin-step --sleep-seconds` or `--sleep-until` puts it back in the queue with no lease until the time comes, up to 366 days ahead, and any executor goes on with it then. `runs explain` says why a run is where it is, a sleep and its end included.
- A run and a step can time out: `functions put --run-timeout-seconds` and `--step-timeout-seconds`, and `begin-step --timeout-seconds` for one step. The host fires each as it passes, with no request: a run fails, and a step is retried under the function's policy or, on its last attempt, fails. A timeout that passed while the host was down fires after the next start.
- `ironflowx kit -- <command>` checks an executor in any language against the protocol: it serves an engine of its own, crashes, freezes and restarts the executor, jumps the clock, loses an answer, and prints one JSON line per scenario that names the rule a failure broke ([`docs/executors.md`](docs/executors.md#the-executor-test-kit)).
- The CLI prints JSON and exit codes an agent branches on, and `describe` gives each operation's input and output schemas and a runnable example, offline.
- `ironflowx recover-key` recovers an admin key from the data directory when the last one is lost; `ironflowx seed generate` makes a seed.

## Run it

Choose the archive and its `.sha256` file for your platform from the [GitHub releases](https://github.com/ironflowx/ironflow/releases). The Linux archives use static musl for x86-64 and AArch64. The macOS archive is for Apple silicon. Run `shasum -a 256 -c <archive>.sha256` beside the archive, then extract it with `tar -xzf <archive>`. It holds the binary, `LICENSE` and `proto/`. Generate a client's types from `proto/`, the engine's `.proto` files and their descriptor set ([`docs/executors.md`](docs/executors.md#the-schema)). Releases up to 0.3.0 are in [foundation's releases](https://github.com/ironflowx/foundation/releases).

Start the host in one terminal.

```sh
./ironflowx serve
```

Once it is ready, use the bootstrap key in another terminal.

```sh
./ironflowx whoami --url http://127.0.0.1:9310 --key-file .ironflowx/admin.key
./ironflowx describe events emit
```

From a checkout, `cargo run --locked -p ironflowx-bin -- serve` does the same.

## Crates

| Crate | Contents |
| --- | --- |
| `ironflowx-bin` | the `ironflowx` binary and its host: `serve`, `recover-key`, `seed generate`, and the executor test kit, `kit` |
| `ironflowx-cli` | the CLI: the commands generated from foundation's proto, `describe` and `version` |
| `ironflowx-behaviors` | the behavior scenarios, run against the built binary |

All three are unpublished. The design is in [`docs/architecture.md`](docs/architecture.md), the decisions behind it in [`docs/decisions.md`](docs/decisions.md), and what the tests prove in [`docs/invariants.md`](docs/invariants.md).

## How it depends on foundation

Foundation comes from crates.io, at the version the root `Cargo.toml` names and `Cargo.lock` pins, and CI tests that pin; a release here depends on crates.io versions only. The binary carries foundation's release number until 1.0.0: `v0.7.1` is built on foundation 0.7.1, and the app skips 0.4.0 ([#35](https://github.com/ironflowx/ironflow/issues/35)), 0.6.0 ([#85](https://github.com/ironflowx/ironflow/issues/85)) and 0.7.0 ([#98](https://github.com/ironflowx/ironflow/issues/98)).

While an app pair waits for foundation to publish (foundation's D122), `Cargo.toml` pins a foundation commit instead, by `git` and `rev`, and `ci/vendored.sh` checks `vendor/foundation/` against that commit. A sibling checkout then stands in through `[patch."https://github.com/ironflowx/foundation"]` rather than `[patch.crates-io]`. The pin returns to crates.io when foundation publishes; no release is made from a commit pin.

A change that touches both repositories lands as two PRs: first foundation, then the pin bump here: once foundation publishes it, or, for an app pair, to foundation's merge commit as soon as it merges (D122), and to crates.io once it publishes. To bump the pin, replace the version in the root `Cargo.toml`, `ci/fixtures/engine-dep/Cargo.toml` and `ci/fixtures/engine-dep/renamed/Cargo.toml`, and run `cargo update -p ironflowx-core` (any one foundation crate; they move together) at the root and in `ci/fixtures/engine-dep/`. Refresh `vendor/foundation/` from foundation's `v<version>` tag, which `ci/vendored.sh` checks against. Until it publishes, a change can be built against a foundation checkout, below. Leave the links in `docs/` alone: they name the commit the docs were copied from. Two exceptions: the links to foundation's Errors section name the commit that last changed the error kinds, so move them when the kinds change; and the kit's `PROTOCOL` and the links in `docs/executors.md` name the tag of the release `Cargo.lock` holds, so they move when the pinned foundation version changes, and the kit's tests fail until they do.

### Working on foundation too

To build against a sibling checkout of foundation, create `.cargo/config.toml`, which `.gitignore` keeps out of commits:

```toml
[patch.crates-io]
ironflowx-authz = { path = "../foundation/crates/ironflowx-authz" }
ironflowx-cell = { path = "../foundation/crates/ironflowx-cell" }
ironflowx-codegen = { path = "../foundation/crates/ironflowx-codegen" }
ironflowx-core = { path = "../foundation/crates/ironflowx-core" }
ironflowx-doors = { path = "../foundation/crates/ironflowx-doors" }
ironflowx-events = { path = "../foundation/crates/ironflowx-events" }
ironflowx-execution = { path = "../foundation/crates/ironflowx-execution" }
ironflowx-operations = { path = "../foundation/crates/ironflowx-operations" }
ironflowx-proto = { path = "../foundation/crates/ironflowx-proto" }
ironflowx-store = { path = "../foundation/crates/ironflowx-store" }
```

Cargo takes a patch only at a version the lock allows: for a checkout at another version, run `cargo update -p <crate>` for each foundation crate, as `ci/conformance.sh` does, and `ci/patched.sh <path>` says whether every foundation crate now comes from the checkout. Cargo then rewrites `Cargo.lock` for the patched sources, so `--locked` refuses until you run one command without it; do not commit that `Cargo.lock`. The patch also reaches the fixture workspace `ci/purity.sh` runs Cargo in, so move the file aside before running that script, or `ci/fixtures/engine-dep/Cargo.lock` changes too.

`ci/conformance.sh <path-to-foundation>` runs this repository's lints and suite against a foundation checkout through the same `[patch]`, written for the run and removed after it. It builds the vendored test helpers (`vendor/foundation/**/*.rs`) from the checkout too, keeps the vendored feature files at the pin, and restores the helpers and `Cargo.lock` after. Foundation's CI runs it for each foundation PR that changes more than `docs/` and Markdown files.

## Checks

The CI jobs and how to run each locally are in [`ci/README.md`](ci/README.md). Before a PR: `cargo fmt --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`, `cargo test --workspace --locked`, `ci/serve-lifecycle.sh` and `ci/server-crash.sh`.

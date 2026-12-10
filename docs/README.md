# Docs

The binary and the CLI as they are now. Each PR that changes them updates these files. The engine and its library crates are documented in [foundation's docs](https://github.com/ironflowx/foundation/tree/main/docs).

| File | Read it for |
|---|---|
| [`architecture.md`](architecture.md) | The crates here, the call path in front of the engine, the host and the CLI |
| [`decisions.md`](decisions.md) | The decisions behind them, with their foundation numbers |
| [`executors.md`](executors.md) | The guide to writing an executor: the loop as pseudocode, the error handling it needs, common mistakes, the two reference executors in `examples/`, and the executor test kit, `ironflowx kit`, with its kit subject contract |
| [`invariants.md`](invariants.md) | Serving properties and their proofs, including the server crash test |
| [`behaviors/`](behaviors/README.md) | The executable scenarios and how they run against the binary |

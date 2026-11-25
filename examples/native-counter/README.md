# Run a typed Rust service

**Why this matters.** In a typical Rust application, if you want a long-lived
stateful service you wire together a Tokio task, an `mpsc` channel, and some
shutdown logic. That works for one service, but it does not give you crash
isolation (a panic can leave state shared with other tasks half-updated), stable
addressing (senders hold a channel rather than a name), or automatic restart on
failure. BEAM's process model solves all three with lightweight, isolated
processes that a supervisor can restart. This example shows that model running
in pure Rust, with no Erlang installation required.

## File Map

| File | Role | What it contains |
| --- | --- | --- |
| [`src/counter.rs`](src/counter.rs) | **DREAM / Domain Code** | Typed protocol messages (`Increment`, `Add`, `Get`) and the `Counter` `TypedGenServer` |
| [`src/main.rs`](src/main.rs) | **Host Entrypoint & Test** | Starting the embedded VM, spawning the counter, running calls/casts, and the unit test |
| [`Cargo.toml`](Cargo.toml) | **Build Scaffolding** | Minimal dependency manifest enabling only `dreamvm`'s `actors` profile |

This example runs a typed Rust service inside an embedded DREAM VM. It covers:

- defining a request and its reply type;
- implementing a typed gen server;
- starting DREAM inside the Rust application;
- spawning the service and receiving a VM-scoped process handle;
- making typed calls and sending a typed cast through that handle.

From the DREAM repository root, run:

```console
cargo run --manifest-path examples/native-counter/Cargo.toml
```

Expected output:

```text
count: 50
shutdown: Drained
```

The example is also an automated test:

```console
cargo test --manifest-path examples/native-counter/Cargo.toml
```

The manifest enables only `dreamvm`'s `actors` profile (pids, mailboxes, links,
monitors, supervision, and async/thread process homes). Use the default `full`
profile when the application also needs to run Erlang, Elixir, or Gleam
modules.

The program checks the result of `Vm::stop_blocking`; `Drained` means DREAM
completed graceful shutdown before its configured deadline.

Next, read the
[Rust interop guide](../../docs/guides/coming-from-rust.md) to choose
between typed services, async processes, scheduler fibers, and bounded OS
threads.

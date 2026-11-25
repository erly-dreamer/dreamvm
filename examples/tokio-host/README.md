# Embed DREAM in a Tokio application

**Why this matters.** If you already have a Rust application running on Tokio,
you do not need to give up your runtime to use DREAM. This example shows how
DREAM borrows your existing Tokio runtime instead of creating its own. Your
application keeps full control of the runtime lifecycle, and DREAM's processes
run as ordinary Tokio tasks alongside your other work.

## File Map

| File | Role | What it contains |
| --- | --- | --- |
| [`src/main.rs`](src/main.rs) | **DREAM / Domain Code & Host Entrypoint** | Typed multiplier service, `VmConfig::tokio_handle` runtime lending, and async test |
| [`Cargo.toml`](Cargo.toml) | **Build Scaffolding** | Manifest pairing `dreamvm` (`actors` profile) with an application-owned `tokio` runtime |

This example lends an application's Tokio runtime to a native-only DREAM VM.
It starts a typed service, awaits a call through its VM-scoped process handle,
and shuts DREAM down without blocking a Tokio worker.

Run it from the DREAM repository root:

```console
cargo run --manifest-path examples/tokio-host/Cargo.toml
```

Expected output:

```text
product: 42
shutdown: Drained
```

The same behavior is an automated test:

```console
cargo test --manifest-path examples/tokio-host/Cargo.toml
```

## Runtime ownership

`VmConfig::tokio_handle` lets DREAM schedule native async processes on a
runtime the application already owns. The application must keep that runtime
alive until every VM borrowing it has stopped. Stopping DREAM does not stop the
borrowed runtime.

VM startup, process spawning, calls, and graceful shutdown all have async
forms. They can be awaited directly from application tasks. Explicit
`*_blocking` twins are available for programs built around ordinary OS
threads.

The example selects only the `actors` feature, so it gives you the
full process model (pids, mailboxes, supervision) without needing Erlang or
Elixir. Use the default `dreamvm` features when the application also
runs Erlang, Elixir, or Gleam code.

## What to read next

- [Native counter](../native-counter/) for the simplest typed service example.
- [Native supervision](../native-supervision/) to add restart policies.
- [Process homes](../process-homes/) to see how async, thread, and fiber
  processes differ.

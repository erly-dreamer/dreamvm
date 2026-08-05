# Native counter

**Why this matters.** In a typical Rust application, if you want a long-lived
stateful service you wire together a Tokio task, an `mpsc` channel, and some
shutdown logic. That works for one service—but it doesn't give you crash
isolation (one panic takes down everything sharing its thread), stable
addressing (senders hold a channel, not a name), or automatic restart on
failure. BEAM's process model solves all three with lightweight, isolated
processes that a supervisor can restart. This example shows that model running
in pure Rust, with no Erlang installation required.

This example runs a typed Rust service inside an embedded DREAM VM. It covers:

- defining a request and its reply type;
- implementing a typed gen server;
- starting DREAM inside the Rust application;
- spawning the service and receiving a VM-scoped process handle;
- making typed calls and sending a typed cast through that handle.

It does not require an Erlang or Elixir installation. From the DREAM repository
root, run:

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

The manifest enables only `dreamvm-native`'s `native-processes` feature. That
keeps pids, mailboxes, links, monitors, supervision, and Rust process homes
without linking the BEAM bytecode engine, BIFs, ETS, ports, distribution, or
code loading. Enable the default `beam` feature when the application also needs
to run Erlang, Elixir, or Gleam modules.

The program checks the result of `Vm::stop`; `Drained` means DREAM completed
graceful shutdown before its configured deadline.

Next, read the
[Rust interop guide](../../docs/rust-interop/11-coming-from-rust.md) to choose
between typed services, async processes, scheduler fibers, and bounded OS
threads.

# Native counter

This example runs a typed Rust service inside an embedded DREAM VM. It shows
the smallest complete native process journey:

- define a request and its reply type;
- implement a typed gen server;
- start DREAM inside the Rust application;
- spawn the service and receive a VM-scoped process handle;
- make typed calls through that handle.

It does not require an Erlang or Elixir installation. From the DREAM repository
root, run:

```console
cargo run --manifest-path examples/native-counter/Cargo.toml
```

Expected output:

```text
count: 42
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

The program checks the result of `Dream::stop`; `Drained` means the scheduler
completed its bounded shutdown work.

Next, read the
[Rust interop guide](../../docs/rust-interop/11-coming-from-rust.md) to choose
between typed services, async processes, scheduler fibers, and bounded OS
threads.

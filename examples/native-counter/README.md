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
```

The example is also an automated test:

```console
cargo test --manifest-path examples/native-counter/Cargo.toml
```

Next, read the
[Rust interop guide](../../docs/rust-interop/11-coming-from-rust.md) to choose
between typed services, async processes, scheduler fibers, and bounded OS
threads.

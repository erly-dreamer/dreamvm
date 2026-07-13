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

This first example uses `dreamvm-native` with its default BEAM-capable feature
set. That keeps the dependency declaration simple and leaves room to add BEAM
modules without changing features. If the application will remain Rust-only,
the [native supervision example](../native-supervision/) shows the smaller
`native-processes` dependency and adds restart policy.

Next, read the
[Rust interop guide](../../docs/rust-interop/11-coming-from-rust.md) to choose
between typed services, async processes, scheduler fibers, and bounded OS
threads.

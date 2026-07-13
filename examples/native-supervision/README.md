# Native supervision

This example runs a supervised Rust worker in an embedded DREAM VM. The first
worker handles one request and exits with a failure reason. Its Rust-authored
supervisor starts a replacement, and the next call reaches that replacement
through the same registered name.

Run it from the DREAM repository root:

```console
cargo run --manifest-path examples/native-supervision/Cargo.toml
```

Expected output:

```text
first worker: 42 (generation 1)
after restart: 22 (generation 2)
shutdown: Drained
```

The behavior is also an automated test:

```console
cargo test --manifest-path examples/native-supervision/Cargo.toml
```

## Why use DREAM here?

Tokio runs the worker's async Rust code. A plain Tokio task is enough when the
application only needs to await that task or inspect its `JoinHandle`. DREAM is
useful here because the worker also needs process policy: a stable address,
typed mailbox protocol, failure reason, restart strategy, restart intensity,
and bounded shutdown. Those rules use the same process model when an Erlang,
Elixir, or Gleam process joins the application later.

The example has one direct dependency, `dreamvm-native`, and uses only its
public prelude. `DreamConfig::new()` installs an empty minimal runtime bundle
and no filesystem code path, so this program does not load OTP applications or
need an Erlang or Elixir installation.

That is a runtime-content boundary, not yet a native-only build. The current
dependency graph still links the interpreter, loader, code server,
distribution, and BIF crates. The planned compile-time split is described in
the [native-process capability design](../../docs/design/native-process-capability-boundary.md).
Use [Coming from Rust](../../docs/rust-interop/11-coming-from-rust.md) to choose
the next process API or add BEAM code deliberately.

# Embed DREAM in a Tokio application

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

`DreamConfig::tokio_handle` lets DREAM schedule native async processes on a
runtime the application already owns. The application must keep that runtime
alive until every VM borrowing it has stopped. Stopping DREAM does not stop the
borrowed runtime.

VM startup, process spawning, and graceful shutdown wait synchronously for the
DREAM scheduler. The example moves those operations to `spawn_blocking`.
Ordinary calls from async application code use `ProcessHandle::call` directly
with an explicit timeout.

The example selects only the `native-processes` feature. It needs no Erlang or
Elixir installation and does not link the BEAM bytecode engine. Use the default
`dreamvm-native` features when the application also loads Erlang, Elixir, or
Gleam code.

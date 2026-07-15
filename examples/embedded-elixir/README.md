# Boot Elixir from a Rust application

This example starts Elixir inside an embedded DREAM VM, registers a typed Rust
service, and defines an Elixir module with `Code.compile_string/1`. The Elixir
module calls the Rust service through `GenServer.call/2`. Compiling the module a
second time replaces its live code, so the next request observes the new rule
without restarting either the VM or the Rust service.

The example uses filesystem OTP and Elixir libraries because this is the fast
development and reload path. Set the two explicit roots to the installations
you want the application to use:

```console
DREAM_OTP_ROOT="$(mise where erlang)" \
DREAM_ELIXIR_ROOT="$(mise where elixir)" \
cargo run --manifest-path examples/embedded-elixir/Cargo.toml -- owned
```

Expected output:

```text
mode: owned
before reload: 43
after reload: 47
shutdown: Drained
```

`owned` lets DREAM create the Tokio runtime used by native async work. An async
host can lend its existing runtime instead:

```console
DREAM_OTP_ROOT="$(mise where erlang)" \
DREAM_ELIXIR_ROOT="$(mise where elixir)" \
cargo run --manifest-path examples/embedded-elixir/Cargo.toml -- lent
```

Both paths use the same `DreamConfig`, process protocol, Elixir source, and
shutdown contract. The integration test runs both modes and checks that the
Elixir reload still reaches the live Rust service:

```console
mise exec -- cargo test --frozen \
  --manifest-path examples/embedded-elixir/Cargo.toml
```

The package has one DREAM dependency: `dreamvm-native`. Tokio is present
because the lent mode creates the host runtime. For a distributable binary,
replace the filesystem library directories with `RuntimeBundle::elixir`, or
assemble the application with `dreamvm build`; the service and call code stay
the same.


# Boot Elixir from a Rust application

**Why this matters.** You can develop Elixir code interactively inside a Rust
application, hot-reload modules without restarting anything, and have Elixir
call into Rust services through standard `GenServer.call`. This is the
development workflow for mixed Rust/Elixir applications.

## File Map

| File | Role | What it contains |
| --- | --- | --- |
| [`src/main.rs`](src/main.rs) | **DREAM / Domain Code & Entrypoint** | Typed `PriceEngine` Rust service, inline Elixir pricing module, live reload loop, and `owned` / `lent` Tokio host modes |
| [`tests/runtime_modes.rs`](tests/runtime_modes.rs) | **Test Scaffolding** | Integration test running both `owned` and `lent` modes and verifying live reload |
| [`Cargo.toml`](Cargo.toml) | **Build Scaffolding** | Manifest pairing `dreamvm` (`full` profile) with `tokio` for the `lent` runtime mode |

This example starts Elixir inside an embedded DREAM VM, registers a typed Rust
service, and defines an Elixir module with `Code.compile_string/1`. The Elixir
module calls the Rust service through `GenServer.call/2`. Compiling the module
a second time replaces its live code, so the next request observes the new rule
without restarting either the VM or the Rust service.

The example uses filesystem OTP and Elixir libraries because this is the fast
development and reload path. Set the two explicit roots to the installations
you want the application to use:

```console
DREAMVM_OTP_ROOT="$(mise where erlang)" \
DREAMVM_ELIXIR_ROOT="$(mise where elixir)" \
cargo run --manifest-path examples/embedded-elixir/Cargo.toml -- owned
```

Expected output:

```text
mode: owned
sys inspection: true
before reload: 43
after reload: 47
shutdown: Drained
```

`owned` lets DREAM create the Tokio runtime used by native async work. An async
host can lend its existing runtime instead:

```console
DREAMVM_OTP_ROOT="$(mise where erlang)" \
DREAMVM_ELIXIR_ROOT="$(mise where elixir)" \
cargo run --manifest-path examples/embedded-elixir/Cargo.toml -- lent
```

Both paths use the same `VmConfig`, process protocol, Elixir source, and
shutdown contract. The integration test runs both modes and checks that the
Elixir reload still reaches the live Rust service:

```console
mise exec -- cargo test --frozen \
  --manifest-path examples/embedded-elixir/Cargo.toml
```

Errors identify the runtime mode and failed operation, including initial
compilation, service inspection, calls before or after reload, and reload
compilation. For example, `lent reload compile
(Elixir.Code.compile_string/1): eval timed out (runner cancelled)` identifies
which evaluation failed while preserving its original error as the source.

Calls into the VM take a deadline, sized for a release build on an idle
machine. `Code.compile_string/1` runs the Elixir compiler inside the VM, so an
unoptimized build makes it seconds of work rather than milliseconds; the example
already scales its deadlines for a debug build. If you are sharing a machine
with other heavy jobs, buy more headroom without editing anything:

```console
DREAMVM_TIMEOUT_SCALE=10 \
DREAMVM_OTP_ROOT="$(mise where erlang)" \
DREAMVM_ELIXIR_ROOT="$(mise where elixir)" \
cargo run --manifest-path examples/embedded-elixir/Cargo.toml -- owned
```

The package has one DREAM dependency: `dreamvm`. Tokio is present
because the lent mode creates the host runtime. For a distributable binary,
replace the filesystem library directories with `RuntimeBundle::elixir`, or
assemble the application with `dreamvm build`; the service and call code stay
the same.

## Inspect the live Rust service from Elixir

Both runtime modes run `EmbeddedElixir.Pricing.inspect_service/0` before the
pricing calls. This Elixir operator function pauses the registered Rust
`PriceEngine`, checks its actual status and resumes it through the normal OTP
system protocol. The example prints `sys inspection: true` only after that
workflow completes. Its isolated `Node::eval` is a client of the service and
does not enter the service's process scope.

The function uses this pattern:

```elixir
pid = Process.whereis(:price_engine)
try do
  :ok = :sys.suspend(pid, 2_000)
  {:status, ^pid, {:module, :dreamvm_native_service},
   [dictionary, :suspended, :undefined, [], :"$opaque"]} =
    :sys.get_status(pid, 2_000)

  dictionary
after
  :sys.resume(pid, 2_000)
end
```

The callback boundary completes before suspend replies. New pricing calls wait
in the original mailbox until resume. This example does not implement
`inspect_state`, so status reports `'$opaque'` for the Rust fields.
Add an inspector when the application needs a custom diagnostic value.
The descriptor identifies a native service, not an Erlang callback module.
A system-request timeout does not revoke an already queued command, so always
arrange to resume the same PID after inspection.

## What to read next

- [Native supervision](../native-supervision/) for Rust worker restart and
  registered-name routing
- [Use Elixir and Rust](../../docs/guides/elixir-with-rust.md) for Elixir
  supervision of compiled Rust service factories
- [Embedded rules](../embedded-rules/) for embedding Erlang instead

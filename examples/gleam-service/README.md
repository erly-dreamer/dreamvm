# Call a Rust service from Gleam

**Why this matters.** Gleam compiles to standard BEAM bytecode, so a Gleam
application running on DREAM can supervise and call a typed Rust service
through ordinary OTP APIs. Your Gleam code keeps its type safety and OTP
supervision tree while delegating stateful or compute-heavy workers to Rust
with clean `terminate` and `Drop` lifecycle handling.

## File Map

| File | Role | What it contains |
| --- | --- | --- |
| [`gleam/src/gleam_service.gleam`](gleam/src/gleam_service.gleam) | **Gleam Domain Code** | Gleam client starting the OTP application, calling the counter, and stopping cleanly |
| [`src/main.rs`](src/main.rs) | **DREAM / Rust Domain Code & Entrypoint** | Typed Rust `Counter` service registered via `register_service!`, plus VM startup |
| [`gleam/src/gleam_service_bridge.erl`](gleam/src/gleam_service_bridge.erl) | **Erlang FFI Bridge** | Small Gleam FFI module calling standard OTP `application` and `gen_server` APIs |
| [`beam/gleam_counter_sup.erl`](beam/gleam_counter_sup.erl) | **OTP Supervision** | Standard OTP supervisor spawning the Rust service via `dreamvm_native:spawn_link/3` |
| [`beam/gleam_counter_app.erl`](beam/gleam_counter_app.erl), [`beam/gleam_counter.app`](beam/gleam_counter.app) | **OTP App Scaffolding** | Standard OTP application callback and `.app` descriptor |
| [`build.rs`](build.rs), [`Cargo.toml`](Cargo.toml), [`gleam/gleam.toml`](gleam/gleam.toml) | **Build Scaffolding** | Compiles Gleam and Erlang sources at build time and bundles them with `dreamvm-build` |
| [`tests/otp_counterpart.rs`](tests/otp_counterpart.rs), [`tests/otp/gleam_counter_otp.erl`](tests/otp/gleam_counter_otp.erl) | **Test Scaffolding** | Runs the same Gleam client against a stock OTP counter to verify behavioral parity |

The Gleam client starts an ordinary OTP application. Its supervisor starts a
registered Rust counter through `dreamvm_native:spawn_link/3`. Repeated
`gen_server:call/2` requests return the same service PID and updated count.
The counter traps exits, so stopping the application runs its `terminate`
and drops the Rust state before the VM stops, as the supervisor's `shutdown`
ends a gen_server that traps exits. Without `trap_exit`, the shutdown would
end it without `terminate`, again as in OTP.

From the repository root, with the pinned Gleam and Erlang tools installed:

```console
export DREAMVM_OTP_ROOT="$(mise where erlang)"
cargo run --manifest-path examples/gleam-service/Cargo.toml
```

The observed result includes:

```text
same service: true
counts: 5, 12
application stopped: true
Rust state drops: 1
```

`build.rs` compiles the real Gleam client and OTP application callbacks, then
packages their BEAM files as embedded application bundles. The executable
still reads OTP libraries from `DREAMVM_OTP_ROOT`; it does not invoke a compiler
at runtime.

The Rust constructor borrows decoded initialization data and returns a normal
`ServiceSpec`:

```rust
fn counter(init: &Init) -> ServiceSpec {
    let count = init.initial;
    ServiceSpec::typed_async(move |context| Box::pin(async move {
        Counter { owner: context.self_pid().clone(), count }
    }))
}
dreamvm::register_service!("gleam_counter_factory", counter);
```

The type name matches the atom in
`dreamvm_native:spawn_link(gleam_counter_factory, {init, 0}, gleam_counter)`. The last argument
chooses the registered name. The child links to its actual supervisor, and
startup returns after initialization is ready. Gleam's small Erlang bridge
uses ordinary application and `gen_server` APIs; the Rust service owns its
state and serialized callbacks.

`cargo test` runs the same Gleam client against a stock OTP counter and the
Rust-backed executable. The OTP counter is a test counterpart, not part of
the embedded application bundle. The Rust-only termination and drop checks
prevent a BEAM fallback from satisfying the native result.

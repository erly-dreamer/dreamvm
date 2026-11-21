# Call a Rust service from Gleam

The Gleam client starts an ordinary OTP application. Its supervisor starts a
registered Rust counter through `dreamvm:spawn_native/3`. Repeated
`gen_server:call/2` requests return the same service PID and updated count.
The counter traps exits, so stopping the application runs its `terminate`
and drops the Rust state before the VM stops, as the supervisor's `shutdown`
ends a gen_server that traps exits. Without `trap_exit`, the shutdown would
end it without `terminate`, again as in OTP.

From the repository root, with the pinned Gleam and Erlang tools installed:

```console
export DREAM_OTP_ROOT="$(mise where erlang)"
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
still reads OTP libraries from `DREAM_OTP_ROOT`; it does not invoke a compiler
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
dreamvm_native::register_service!("gleam_counter_factory", counter);
```

The type name matches the atom in
`dreamvm:spawn_native(gleam_counter_factory, {init, 0}, gleam_counter)`. The last argument
chooses the registered name. The child links to its actual supervisor, and
startup returns after initialization is ready. Gleam's small Erlang bridge
uses ordinary application and `gen_server` APIs; the Rust service owns its
state and serialized callbacks.

`cargo test` runs the same Gleam client against a stock OTP counter and the
Rust-backed executable. The OTP counter is a test counterpart, not part of
the embedded application bundle. The Rust-only termination and drop checks
prevent a BEAM fallback from satisfying the native result.

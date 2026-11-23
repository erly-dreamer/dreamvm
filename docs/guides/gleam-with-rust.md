# Use Gleam and Rust with DREAM

DREAM runs Gleam's Erlang-target `.beam` output as BEAM code. Rust can embed
the VM and call loaded Gleam modules through the same dynamic or typed import
surface used for Erlang. A Gleam application can also start a compiled Rust
service under its ordinary OTP supervisor and call it with `gen_server`.

## Start and call a Rust service

[The Gleam service example](../../examples/gleam-service/) compiles a real
Gleam client, registers a typed Rust counter, and packages the application
callbacks with the Rust executable:

```console
export DREAM_OTP_ROOT="$(mise where erlang)"
cargo run --manifest-path examples/gleam-service/Cargo.toml
```

Register an initialization constructor with
`dreamvm_native::register_service!("gleam_counter_factory", counter)`. It borrows a
value decoded through the ordinary `Decode` contract and returns a
`ServiceSpec` containing the state factory. The example's OTP supervisor calls
`dreamvm:spawn_native(gleam_counter_factory, {init, 0}, gleam_counter)`: the first atom selects
the exact registered factory type, the tuple supplies initialization data,
and the last atom chooses the service name. Startup links the child to its
original supervisor and waits for readiness. Invalid initialization data
returns `{error, badarg}`; a constructor panic returns
`{error, {rust_panic, MessageBinary}}`.

Gleam uses a small Erlang bridge to call `gen_server:call/2`. Its requests and
replies match the Rust service's enum codecs. The example checks the original
service PID across state changes, then stops the OTP application and observes
Rust termination and state destruction while the VM and host handle remain
alive. The counter's `TypedGenServer::trap_exit` returns `true`: as with a
gen_server, a supervisor's `shutdown` runs `terminate` only in a service that
traps exits. Rust service state belongs to that service; the Gleam caller keeps its
own PID and process dictionary.

## Package Gleam code

A `dream.build.toml` manifest can run the pinned Gleam compiler and bundle its
Erlang shipment:

```toml
[runtime]
profile = "otp"

[[beam_projects]]
kind = "gleam"
project = "services/rules"
```

The project must target Erlang and have a committed `manifest.toml`. See
[Application assembly](assembly.md) for producer tools, lock behavior, and
runtime profiles. The generated executable runs the compiled BEAM code, but
does not include the Gleam compiler.

Gleam's `gleam_otp` actors use the same BEAM process and supervision
semantics. A locked shipment can include `gleam_otp` and `gleam_erlang`
alongside `gleam_stdlib`. A one-for-one supervisor restarts a killed counter
actor with fresh state. Subject calls and specific monitor receives leave
unrelated subject messages queued, and stopping the supervisor shuts down its
child. This supports that actor lifecycle without promising every API in
those packages.

For Rust calling BEAM code, follow [Calling BEAM from Rust](calling-beam-from-rust.md).
For live `.gleam` and Rust hot-reloading during local development, run
`dreamvm dev` in the Gleam project directory; see
[Interactive development and hot reload](dev-workflow-and-hot-reload.md).
Use real Gleam-generated `.beam` code and the pinned C BEAM as the
compatibility oracle. The runnable service example includes an ordinary OTP
counterpart using the same Gleam client and application lifecycle.

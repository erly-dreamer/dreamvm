# Use Gleam and Rust with DREAM

DREAM runs Gleam's Erlang-target `.beam` output as ordinary BEAM code. Rust can
embed the VM and call loaded Gleam modules through the same dynamic or typed
import surface used for Erlang. A Gleam application can also start a compiled
Rust service under its ordinary OTP supervisor and call it with `gen_server`.

For current Gleam stdlib and OTP package verification results on DREAM, see the
[Gleam conformance report](../reference/conformance/gleam.md).

## Start and call a Rust service

[The Gleam service example](../../examples/gleam-service/) compiles a real
Gleam client, registers a typed Rust counter, and packages the application
callbacks with the Rust executable:

```console
export DREAM_OTP_ROOT="$(mise where erlang)"
cargo run --manifest-path examples/gleam-service/Cargo.toml
```

Register an initialization constructor with
`dreamvm::register_service!("gleam_counter_factory", counter)`. It borrows a
value decoded through the ordinary `Decode` contract and returns a
`ServiceSpec` containing the state factory. The example's OTP supervisor calls
`dreamvm_native:spawn_link(gleam_counter_factory, {init, 0}, gleam_counter)`: the
first atom selects the exact registered factory type, the tuple supplies
initialization data, and the last atom chooses the service name. Startup links
the child to its original supervisor and waits for readiness. Invalid
initialization data returns `{error, badarg}`; a constructor panic returns
`{error, {rust_panic, MessageBinary}}`.

Gleam uses a small Erlang bridge to call `gen_server:call/2`. Its requests and
replies match the Rust service's enum codecs. The example checks the original
service PID across state changes, then stops the OTP application and observes
Rust termination and state destruction while the VM and host handle remain
alive. The counter's `TypedGenServer::trap_exit` returns `true`: as with a
`gen_server`, a supervisor's `shutdown` runs `terminate` only in a service that
traps exits. Rust service state belongs to that service; the Gleam caller keeps
its own PID and process dictionary.

## Package Gleam code with `dream.toml`

Add a unified `dream.toml` (or run `dreamvm init`) to run the pinned Gleam
compiler and bundle its Erlang shipment into one executable:

```toml
[project]
name = "rules"
runtime = "otp"
beam = { kind = "gleam", project = "services/rules" }
start_apps = ["rules"]

[build]
codegen = "jit"
snapshot = true
```

Build the standalone binary:

```console
dreamvm build --locked --output dist/rules
```

The Gleam project must target Erlang and have a committed `manifest.toml`. See
[Application assembly](assembly.md) and
[Unified `dream.toml` configuration reference](../reference/configuration.md) for
producer tools, lock behavior, and runtime profiles. The generated executable
runs the compiled BEAM code without embedding the Gleam compiler.

Gleam's `gleam_otp` actors use the same BEAM process and supervision semantics.
A locked shipment can include `gleam_otp` and `gleam_erlang` alongside
`gleam_stdlib`. A one-for-one supervisor restarts a killed counter actor with
fresh state, subject calls and specific monitor receives leave unrelated
subject messages queued, and stopping the supervisor shuts down its child.

## Develop and test against OTP

- **Call Gleam from Rust:** follow
  [Call BEAM code from Rust](calling-beam-from-rust.md) and
  [Typed imports](imports.md).
- **Live hot reload:** run `dreamvm dev` in the Gleam project directory to
  watch `.gleam` and Rust sources together; see
  [Interactive development and hot reload](dev-workflow-and-hot-reload.md).
- **Compatibility verification:** run real Gleam-generated `.beam` code on both
  DREAM and the pinned C BEAM; see [Test from BEAM](testing-from-beam.md) and
  the [Gleam conformance report](../reference/conformance/gleam.md). The
  [Gleam service example](../../examples/gleam-service/) includes an ordinary
  OTP counterpart exercising the same Gleam client and application lifecycle.

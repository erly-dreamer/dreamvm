# Rust interop acceptance

Rust interop is accepted when one hybrid application exercises the public Rust
SDK and ordinary BEAM protocols through failure, restart, and upgrade. The
Tokenboard application under `acceptance/phoenix_app/` is the shared test case.
It has a Phoenix LiveView front end and Rust services linked into DREAM.

## Run the current suite

Install the pinned Erlang and Elixir toolchains and build the Phoenix fixture
once:

```console
just acceptance-fixtures
```

Then build DREAM and run the acceptance suite:

```console
just acceptance
```

The suite starts operating-system processes and binds EPMD and application
ports, so it is separate from `just gate` and `just preflight`. Some acceptance
harnesses currently report a skip when an external prerequisite is missing.
Read the output: a skipped scenario is not release evidence.

To iterate on one Tokenboard seam, use its test binary name:

```console
just acceptance-test tokenboard_native_gen_server
```

## Behavior under test

The current Tokenboard tests cover these seams:

| Behavior | Executable owner |
| --- | --- |
| A ported NIF-shaped package runs through DREAM, including cancellable blocking work | [`tokenboard_seams.rs`](../../crates/dreamvm-acceptance/tests/tokenboard_seams.rs) |
| An Elixir supervisor starts and restarts a Rust gen server reached with `GenServer.call` | [`tokenboard_native_gen_server.rs`](../../crates/dreamvm-acceptance/tests/tokenboard_native_gen_server.rs) |
| In-scheduler Rust waits for an ordinary Elixir gen server reply and handles timeout | [`tokenboard_native_gen_call.rs`](../../crates/dreamvm-acceptance/tests/tokenboard_native_gen_call.rs) |
| A typed inline import calls live Elixir policy and rejects a suspending callee | [`tokenboard_imports.rs`](../../crates/dreamvm-acceptance/tests/tokenboard_imports.rs) |
| Rust-armed and gen-server receive timers fire through the runtime timer path | [`tokenboard_timers.rs`](../../crates/dreamvm-acceptance/tests/tokenboard_timers.rs) |
| The LiveView panel renders native runtime and resource information | [`tokenboard_observability.rs`](../../crates/dreamvm-acceptance/tests/tokenboard_observability.rs) |
| A supervised Rust fiber answers ordinary gen-server calls and resumes after yielding | [`tokenboard_fiber_tier.rs`](../../crates/dreamvm-acceptance/tests/tokenboard_fiber_tier.rs) |

These tests are behavior checks, not demonstrations of every planned API. The
current interop defects and missing mechanisms remain in
[known-issues.md](known-issues.md) until they move to a durable backlog owner or
are fixed.

## Release acceptance

The complete v0.8 release case must demonstrate:

- one three-node hybrid application using the public `dreamvm-native` facade;
- normal Erlang and Elixir calls to Rust services without a bridge-specific
  protocol;
- Rust calls into BEAM through typed imports and process messaging;
- cancellation, process crash, supervisor restart, and node loss without
  losing unrelated work;
- distributed application takeover where the application relies on a
  singleton;
- a rolling native-code upgrade with the mixed-version window visible to the
  operator;
- accurate observability for the native process and resource surfaces used by
  the application;
- differential tests for BEAM-compatible behavior and regression checks for
  the codec and interop boundary;
- a buildable porting guide and external example projects using only public
  dependencies.

The current suite covers the individual Tokenboard seams and broader cluster
behavior, but it does not yet prove the full three-node Tokenboard upgrade as
one uninterrupted scenario. Missing prerequisites must also become failures in
a strict release mode rather than skips. Those are release tasks, not claims
this page treats as complete.

## Outside this acceptance case

WASM guests, virtual actors, deterministic simulation, and development-time
native library reload are not part of the v0.8 interop acceptance case.

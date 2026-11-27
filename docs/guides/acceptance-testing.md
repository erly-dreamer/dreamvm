# Acceptance testing

Acceptance tests verify a complete assembled DREAM application as one or more
real OS processes, driving its public HTTP, WebSocket, CLI, and Erlang
distribution interfaces from outside the VM. Pair them with differential runs
against the pinned OTP release whenever BEAM compatibility matters.

## Verify your own application

1. **Assemble a locked executable.** Build your application from `dream.toml`
   with `dreamvm build --locked --output dist/my_app` so CI tests the exact
   artifact you plan to deploy. See [Application assembly](assembly.md).
2. **Launch real node processes.** Start one or more `./dist/my_app daemon`
   processes with isolated node names, ports, cookies, and temporary data
   directories, waiting for `GET /readyz` (`200 OK`) before sending traffic.
3. **Exercise public protocols end to end.** Drive HTTP endpoints, WebSockets,
   distributed Erlang RPC, rolling code reloads, and node-failure recovery
   (including `SIGKILL` of a peer) from an external client.
4. **Compare against pinned OTP.** For pure-BEAM workflows and shared-source
   Rustler NIFs, run the exact same `.beam` modules and external requests
   against the OTP release pinned in `mise.toml` and compare responses,
   exceptions, and side effects.

For faster in-process single-node and multi-node integration tests without
spawning separate OS processes, use `dreamvm-test` (`Vm`, `LiveVm`, `SimVm`,
and `TestCluster`) as shown in [Test from Rust](testing-from-rust.md) and
[Deterministic simulation](deterministic-simulation.md).

## Run DREAM's Phoenix and Rustler acceptance suites

DREAM ships runnable end-to-end acceptance harnesses that you can use as
reference templates or run locally after `mise install`:

```console
# Full-stack Phoenix LiveView, Channels, PubSub, Presence, TLS, HTTP/2, and cluster suite
just acceptance-fixtures
just acceptance-test phoenix_features
just acceptance

# Shared-source Rustler NIF oracle comparison (stock OTP vs. assembled DREAM binary)
cargo run -p dreamvm-cli -- build --manifest acceptance/rustler_oracle/dream.toml
cargo xtask check-rustler-oracle --dream-executable acceptance/rustler_oracle/dreamvm
```

`just acceptance` treats a missing prerequisite or reported skip as a failure.
The [Phoenix acceptance application](../../acceptance/phoenix_app/) and its
[guide](../../acceptance/README.md) show the full assembly layout and
multi-node harness setup, while the [Rustler NIF oracle](../../acceptance/rustler_oracle/) shows
shared-source Rustler differential verification.

## Related reading

- [Acceptance reference](../reference/rust-sdk/acceptance.md) for the exact
  test commands and harness boundaries.
- [Test from BEAM](testing-from-beam.md) for running ExUnit, EUnit, and Common
  Test on DREAM.
- [Test from Rust](testing-from-rust.md) for hermetic in-process `Vm`,
  `LiveVm`, and `TestCluster` tests.
- [Deterministic simulation](deterministic-simulation.md) for single-thread
  multi-node fault injection with `dreamvm test --sim`.

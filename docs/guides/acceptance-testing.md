# Acceptance testing

Acceptance tests build an application executable, start real DREAM nodes as OS
processes, and drive their public interfaces. The selected C1 suite uses a
BEAM-only Phoenix application, so it tests the executable and runtime rather
than a retired Rust service integration.

## Run the suite

Prepare the pinned Phoenix fixture, then run a focused check or the complete
strict suite:

```console
mise install
just acceptance-fixtures
just acceptance-test phoenix_features
just acceptance
```

`just acceptance` treats a missing prerequisite or reported skip as a failure.
The checked cases cover Phoenix endpoints, LiveView wire behavior, Channels,
PubSub, Presence, TLS, HTTP/2, code reload, distribution, and BEAM-only node
failure. Some tests compare DREAM with the same application on pinned C BEAM.
See the [acceptance reference](../reference/rust-sdk/acceptance.md) for the
current commands and test boundaries.

## Test your own application

1. Assemble the executable with `dreamvm build` from its manifest.
2. Start it as a separate OS process in test setup.
3. Drive it through HTTP, WebSockets, or distributed Erlang RPC.
4. Run the same BEAM input on pinned OTP when testing compatibility.

The [Phoenix acceptance application](../../acceptance/phoenix_app/) and its
[guide](../../acceptance/README.md) show the assembly layout and harness
setup. For faster in-process checks, see [Test from Rust](testing-from-rust.md).

Runtime-installed compiled Rust service factories support BEAM callers; see
[Use Erlang and Rust](erlang-with-rust.md). Generated native execution remains
unavailable. The stock Rustler source in
[`examples/ported-nif`](../../examples/ported-nif/) remains an OTP oracle; it
is not a current DREAM acceptance scenario.

# dreamvm-acceptance

`dreamvm-acceptance` is DREAM's whole-system test harness. It checks the
behavior a developer or operator sees after the crates have been assembled
into a running system.

Layer: test infrastructure, excluded from the runtime layer graph

## Scope

The crate covers:

- real DREAM nodes communicating over distribution sockets;
- release binaries started as child processes;
- private EPMD instances on ephemeral ports;
- temporary certificates for distribution and HTTPS;
- Phoenix, LiveView, PubSub, Presence, and application boot;
- node joins, departures, partitions, links, monitors, and distributed spawn;
- ports and mixed Rust/BEAM application behavior; and
- cold-start measurement and external load drivers.

The tests do not replace a VM or network component with a mock. In-process
cluster tests still use real `DreamNode` instances and real sockets. This keeps
the harness useful for failures that unit tests cannot expose.

Reusable support lives in `src/`. Process orchestration and assertions live in
`tests/` because they are not part of a shipped DREAM runtime.

## Running the suite

The full release-oriented suite is:

```console
just acceptance
```

That recipe builds the release binaries and BEAM fixtures before running the
tests. It also enables strict prerequisite handling. A missing tool, a skipped
scenario, or a reported pending assertion fails the command.

To run one acceptance binary:

```console
just acceptance-test http2
just acceptance-test cluster formation
```

An ordinary `cargo test --workspace` remains suitable for contributors who do
not have the external BEAM toolchain installed. Tests that need an unavailable
program may print `SKIP:` and return. This is only a convenience for the normal
workspace loop; it is not accepted by `just acceptance`.

Install the toolchain pinned by `mise.toml` and prepare the fixtures with:

```console
mise install
just acceptance-fixtures
```

## Test shapes

Some test binaries use `--cfg acceptance` because they spawn release DREAM
processes and need provisioned OTP and Elixir code. The `just acceptance`
recipe supplies the cfg and the expected binary paths.

Other tests run in the normal workspace suite. They create `DreamNode`
instances in-process but still use a private EPMD and real TLS distribution
sockets. These tests cover membership changes, partitions, remote monitors,
and distribution protocol behavior without paying the release-build cost on
every edit.

The `ClusterLab` process harness launches every configured node before waiting
for daemon boot completion. A bound distribution port permits peers to join,
but does not mean OTP kernel's registered `rex` process can answer RPC. Each
DREAM daemon sends its existing `READY=1` notification after application boot;
the harness requires that notification before returning the cluster to a test.
A launched daemon that exits or misses the shared boot deadline fails the test.
Real C BEAM peers keep their own startup path.

The main groups are:

- `cluster.rs`, `channels.rs`, and the Phoenix tests: spawned applications and
  client-visible behavior;
- `tls_mesh.rs`, `dynamic_member.rs`, and `partition_heal.rs`: local clusters
  using real node and distribution machinery;
- `dist_*` tests: protocol behavior against DREAM or erly peers;
- `ports.rs` and `system_cmd.rs`: external programs and Elixir command
  behavior;
- `rust_process.rs` and `native_*` tests: Rust processes interacting with BEAM
  code;
- `tokenboard_rollout.rs`: three assembled application nodes surviving node
  loss and replacing one process with an updated native component; and
- `perf.rs` plus `ws-load-client`: measurements used by the performance
  harnesses.

Read the test module documentation for the exact scenario and oracle. Tests
are expected to explain the user-visible behavior they prove.

## Ownership boundaries

This crate owns system assembly and observable behavior, not the implementation
of the runtime components it exercises. Unit and differential coverage belong
in the relevant runtime crate as well. A bug found here should normally gain a
smaller regression test near its implementation before the whole-system test
is made green.

Throughput comparisons and long-running load campaigns belong in the
performance harness under `docs/perf/` and `scripts/`. This crate provides the
clients and smoke-level measurements they need, but it should not turn normal
acceptance runs into benchmark campaigns.

The `ws-load-client` saturation mode is duration-bounded by default for the
ordinary throughput curve. Its optional `--roundtrips-per-client` limit runs an
exact positive completion count on every successful client. Counter campaigns
use that form so DREAM and OTP execute the same request work, and reject any
result with a client error or an incomplete aggregate count.

The crate is excluded from `cargo xtask check-layers` because its runtime
dependencies are test-only. Shipped DREAM artifacts do not link this harness.

# Cluster operations

This document maps DREAM's cluster-operation scenarios to the tests that cover
them. It is a maintainer runbook, not a record of the work that led here.

The current suite covers connection loss and recovery, explicit disconnect,
dynamic membership, single-node OTP release handling, and the DREAM 2PC state
machine. It does not yet prove a complete rolling deployment or application-
aware node drain across live daemon processes.

## Current coverage

| Scenario | What is covered | What is not covered |
|---|---|---|
| Partition and heal | Three real `DreamNode` instances use mutual TLS and a private EPMD. The test asserts `nodedown`, survivor connectivity, redial, `nodeup`, and restored membership. | The same heal cycle across three `dreamvm daemon` OS processes under an imposed network partition. |
| Explicit disconnect | Two daemon processes execute `erlang:disconnect_node/1`; the surviving linked process receives the OTP-compatible `noconnection` exit. | A daemon-level reconnect and `nodeup` assertion in the same test. |
| Dynamic add and remove | A fourth TLS node joins an existing in-process mesh; `monitor_nodes` and `pg` converge in both directions and clean up on leave. | Runtime mutation of a daemon's seed set and a four-process daemon test. |
| OTP release handling | Real OTP `release_handler.beam` runs a same-ERTS, single-node relup and changes live process state. The release lifecycle and unsupported ERTS-swap behavior have focused tests. | Node-by-node installation across a live cluster, `sync_nodes` barriers, and session survival during a rolling release. |
| DREAM atomic reload | The three-participant `ClusterReload` state machine proves unanimous commit and rollback on failed prepare against real `CodeServer` instances. | The live `DreamNode` driver that routes 2PC messages and applies actions on separate nodes. |
| Graceful shutdown | The daemon handles SIGTERM, bounds shutdown with `-shutdown_time`, and emits `STOPPING=1` when systemd notification is configured. | Admission control, application-specific draining, work migration, and a cluster test proving surviving sessions stay live. |

Some acceptance tests return early when EPMD, the pinned toolchain, loopback,
or the built `dreamvm` binary is unavailable. Read the test output: a printed
`SKIP` is not evidence that the scenario passed. `just preflight` checks the
toolchain, but environment-specific networking can still be unavailable.

## Running the focused tests

Partition and heal:

```bash
cargo test -p dreamvm-acceptance --test partition_heal -- --test-threads=1
```

Explicit daemon disconnect:

```bash
cargo test -p dreamvm-acceptance --test dist_disconnect_node_diff -- --test-threads=1
```

Dynamic membership and `pg` convergence:

```bash
cargo test -p dreamvm-acceptance --test dynamic_member -- --test-threads=1
```

Single-node `release_handler` relup:

```bash
cargo test -p dreamvm --test r3_install_release_probe -- --nocapture
```

DREAM 2PC commit and rollback:

```bash
cargo test -p dreamvm-code-server-cluster --test rolling_upgrade_2pc
```

The last command runs the two state-machine tests. The live-cluster test in
that target remains ignored and deliberately fails if forced; its driver does
not exist yet.

## Scenario contracts

### Partition and heal

A partition test passes only when the observer sees `nodedown`, unrelated peers
remain connected, and the healed connection produces `nodeup` and restored
membership. A TCP close by itself is insufficient. Monitor, link, and pending
distribution state must also be cleaned up with `noconnection` semantics.

The in-process mesh test exercises the real distribution transport. The live
daemon differential separately proves that `erlang:disconnect_node/1` reaches
the daemon loop and performs the same local teardown as an accidental
connection loss.

### Dynamic membership

A joining node dials a known seed. Existing nodes may learn it from the inbound
connection; DREAM does not currently provide a daemon API for changing the
configured seed list at runtime.

The test requires both directions of `pg` convergence. After the node leaves,
survivors must remove its members and deliver `nodedown`; merely removing its
EPMD registration is not enough.

### Release handling and atomic reload

These are two different facilities:

- OTP `release_handler` executes relup instructions on one node. DREAM runs the
  real OTP modules and supports same-ERTS upgrades. An ERTS-version change
  returns `{error, no_erts_upgrade_path}` because the Rust process cannot swap
  itself in place; an external service manager must restart the executable.
- `dreamvm-code-server-cluster` is a DREAM-specific all-nodes 2PC protocol for
  atomic module replacement. It does not execute relup scripts or replace
  `release_handler`.

A rolling deployment needs an explicit policy above either mechanism: node
ordering, readiness, rollback, connection draining, and what happens to work
owned by the node being replaced. The current tests do not supply that policy.

### Graceful drain

Shutdown and drain are not synonyms. DREAM currently performs bounded OTP
shutdown after SIGTERM and reports `STOPPING=1`, but it does not yet expose a
general drain state that rejects new work while allowing existing work to
finish.

A complete drain contract needs:

- an observable state transition from ready to draining;
- refusal or redirection of new distribution and application work;
- a deadline for existing processes, requests, and sessions;
- application hooks for moving or checkpointing long-running work;
- cluster membership and service discovery that stop routing to the node;
- a final clean shutdown when the deadline or completion condition is reached.

Transparent migration is especially important for ephemeral deployment nodes,
but it is not an honest property of the current runtime. Process state,
mailboxes, timers, monitors, links, and external resources all need defined
handoff semantics before DREAM can claim it.

## Remaining work

- Wire `ClusterReload` into live node processes. The maintained implementation
  breakdown is the `[Cluster-2PC]` item in `docs/process/backlog.md`.
- Add a three-daemon, same-ERTS rolling `release_handler` test with a real
  `sync_nodes` barrier and a live process executing `code_change`.
- Add a daemon-level partition/heal test that proves both `nodedown` teardown
  and subsequent `nodeup`, not merely process survival.
- Add runtime seed or membership control if daemon clusters need to accept
  operator-driven membership changes without restarting configuration.
- Design the application drain and migration contract before adding a CLI
  command. A command without those semantics would only be a polite SIGTERM.
- Exercise rolling replacement with long-running work and stable logical node
  identity so orchestration is not coupled to a pod IP or other ephemeral
  address.

## Maintained sources

- `crates/dreamvm-acceptance/tests/partition_heal.rs`
- `crates/dreamvm-acceptance/tests/dist_disconnect_node_diff.rs`
- `crates/dreamvm-acceptance/tests/dynamic_member.rs`
- `crates/dreamvm-code-server-cluster/tests/rolling_upgrade_2pc.rs`
- `crates/dreamvm/tests/r3_install_release_probe.rs`
- `docs/design/distribution/release-handling-and-dist-applications.md`
- `docs/design/distribution/cluster-atomic-load.md`
- `docs/process/backlog.md`

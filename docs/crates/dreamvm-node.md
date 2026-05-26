# dreamvm-node

Status: not started
Milestone: v0.3
Layer: 8 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

The per-DREAM-node coordinator: the top-level object that owns the node identity
(name, cookie, distribution address), holds the `dreamvm-distribution` channel
set, and routes incoming distribution signals to the correct `dreamvm-mailbox`
or `dreamvm-process`. Wraps `erly-node-tokio` for the node lifecycle (start,
stop, name registration). At v0.3 a `Node` is created once at VM startup, binds to
a local TCP port, registers with EPMD, and coordinates all outbound connections
initiated by `dreamvm-distribution`.

### Design background

OTP's node identity is managed by `erts/emulator/beam/erl_node_tables.c` and the
`net_kernel` process. DREAM does not run `net_kernel` as an Erlang process at v0.3;
instead `dreamvm-node` provides the equivalent functionality in Rust, using
`erly-node-tokio` for the low-level lifecycle. The routing responsibility --
"incoming SEND for registered name `foo` goes to PID X" -- lives here, bridging
the distribution layer to the process registry in `dreamvm-process`.

## Scope

- `Node` struct: node name (atom), cookie, TCP listen port, EPMD registration
  state.
- Node startup: bind TCP port, register with EPMD, begin accepting coordination
  signals from `dreamvm-distribution`.
- Incoming distribution signal routing:
  - SEND to Pid -> deposit into `dreamvm-mailbox` for that process.
  - REG_SEND to registered name -> resolve name via `dreamvm-process`, deposit.
  - MONITOR_P / DEMONITOR_P -> forward to `dreamvm-process` monitor machinery.
  - EXIT2 / LINK / UNLINK -> forward to `dreamvm-process` link/exit machinery.
- Node name query BIFs: `erlang:node/0`, `erlang:nodes/0-1`.
- `erlang:set_cookie/1-2`, `erlang:get_cookie/0-1`.

## Out of scope

### Out of domain

- **`net_kernel` Erlang process.** OTP's `net_kernel` is an Erlang-level process
  that manages the distribution. DREAM's `dreamvm-node` replaces it at the Rust
  level for v0.3; running the actual OTP `net_kernel` module is a v0.4+ concern
  once the code server and OTP boot sequence are robust enough to start it.
- **Cluster topology management.** Which nodes are connected, how the mesh forms,
  whether the cluster is fully connected. This is OTP-level logic in `net_kernel`
  and `global`; not a v0.3 concern.

### Deferred (with engineering reason)

- **Inbound connection acceptor.** Accepting connections from remote nodes (as
  opposed to initiating them) defers to v0.4; see `dreamvm-distribution` scope doc.
  Engineering reason: symmetric distribution requires the acceptor half of the
  handshake protocol, which is out of v0.3 scope.
- **`global` namespace and `pg` process groups.** Required for Phoenix.PubSub
  cross-node subscription; deferred to v0.4 when the full distribution acceptor
  is present.

## Definition of done

- [ ] `Node` creates, binds port, registers with EPMD.
- [ ] Incoming SEND and REG_SEND routed to process mailboxes correctly.
- [ ] MONITOR_P and EXIT2 forwarded to process machinery.
- [ ] `erlang:node/0`, `erlang:nodes/0-1` BIFs returning correct values.
- [ ] Cookie get/set BIFs working.
- [ ] Scope doc at `Status: ready` with release-readiness checklist clean.
- [ ] All workspace gates green.

## Performance budget

- **Signal routing**: O(1) per signal (process registry lookup + mailbox push);
  negligible vs. network latency.
- **Benchmarks**: routing throughput as part of the distribution integration test.

## Test strategy

- **Integration tests**: full round-trip with an OTP node -- DREAM node starts,
  registers with EPMD, receives a SEND from `erl`, delivers to a process.
- **Unit tests**: signal routing with mock distribution channel; registered-name
  resolution.
- **Differential oracle**: `erlang:node/0` return value shape; cookie semantics.

## Runtime stance

Async (tokio); built on `erly-node-tokio`. Layer-8 crate; depends on
`dreamvm-distribution` (layer 8, same-layer DAG) and `dreamvm-mailbox` (layer 5).
Per ADR 0002.

## Dependencies (v0.3)

- `dreamvm-term` (path dep) -- `Term`, `Pid`, `AtomIndex` for routing.
- `dreamvm-mailbox` (path dep) -- message delivery to process mailboxes.
- `dreamvm-process` (path dep) -- process registry; link/monitor/exit machinery.
- `dreamvm-distribution` (path dep, same-layer DAG) -- distribution channel set.
- `erly-node-tokio` (workspace dep) -- node lifecycle.

## Open questions

- Does `dreamvm-node` hold a direct reference to `dreamvm-sched`'s tokio runtime,
  or does `dreamvm-distribution` own the runtime and node shares it? Resolve at
  B-chunk start by examining `erly-node-tokio`'s API surface for how it expects
  the runtime to be provided.
- At v0.3, does DREAM expose a process registry (registered names -> Pid) as a
  separate crate, or does it live in `dreamvm-process`? Routing REG_SEND requires
  this; the answer affects the dep graph.

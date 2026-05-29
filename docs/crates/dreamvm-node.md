# dreamvm-node

Status: ready
Milestone: v0.3; post-v0.4 audit (forked registry removed, reverse dist exit hook,
  REG_SEND via shared ProcessTable)
Layer: 9 (see `crates/xtask/src/main.rs::layer_map`; moved from 8 -- post-mortem #7 restructure)

## What this crate is

The per-DREAM-node coordinator: the top-level object that owns the node
identity (name, cookie) and the per-peer `DistClient` pool. Routes incoming
distribution signals to the correct `dreamvm-process::Process` signal queue and
incoming distribution messages to the correct mailbox. Wraps
`dreamvm-distribution::DistClient` for the per-peer transport layer and
`erly-node-tokio::Node` (peer-connection lifecycle) as an encapsulated
implementation detail.

### Design background

OTP's node identity is managed by `erts/emulator/beam/erl_node_tables.c` and
the `net_kernel` process. DREAM does not run `net_kernel` as an Erlang process
at v0.3; instead `dreamvm-node` provides the equivalent functionality in Rust.

The registered-name table lives in `dreamvm-process::ProcessTable`, shared with
the `erlang:register/2` / `whereis/1` / `unregister/1` / `registered/0` BIF
surface. Inbound REG_SEND is resolved against that table directly by
`dreamvm_distribution::router::route_message` (the `DistMessage::RegSend` arm
calls `ProcessTable::whereis_name`). A second name table in `dreamvm-node`
would fork the authoritative one and the wire path would never consult it, so
`DreamNode` carries no name table of its own.

The routing responsibility -- "incoming SEND for pid X goes to that process's
mailbox" -- delegates entirely to `dreamvm_distribution::router::route_message`
via `DistClient::poll_all`. `DreamNode` adds the coordinator layer on top: the
`push_signal` primitive for synthesised signals (node-down fan-out, deferred to
v0.4), and the local-process-exit hook (`exit_local_process`) that drives the
reverse `DOP_EXIT` / `DOP_MONITOR_P_EXIT` to remote peers that linked to or
monitored the dying process. Layer-8 distribution has no exit visibility, so
that hook belongs here, where the exit lifecycle (`ProcessTable`) and the
`DistClient` pool meet.

## Scope

### Shipped at v0.3 (C2)

- `DreamNode` struct: node name, cookie, per-peer `DistClient` pool
  (`HashMap<String, DistClient>`, one entry at v0.3).
- `DreamNode::start(local_name, cookie, atom_table)` -- construct the
  coordinator (no network I/O at construction time).
- `DreamNode::with_epmd(local_name, cookie, atom_table, epmd_addr)` -- as
  above, with a custom EPMD address (test helper).
- `DreamNode::connect(peer_node, proc_table)` -- connect to a peer (delegates
  to `DistClient::connect`).
- `DreamNode::disconnect(peer_node)` -- close the connection to a peer.
- `DreamNode::send(to, msg, from)` -- outbound SEND to a remote PID via the
  pool. Returns `NoConnection` for an unreachable peer; the `!` BIF adapter
  absorbs that and returns the message (OTP fire-and-forget), while RPC-style
  callers can observe it.
- `DreamNode::poll_all(proc_table)` -- drive the receive loop on all peer
  connections; routes incoming messages and signals.
- `DreamNode::push_signal(to, signal, proc_table)` -- push a typed signal onto
  a local PID's `SignalQueue` and record a wakeup in `pending_wakeups`.
- `DreamNode::exit_local_process(pid, reason, proc_table)` -- run the local exit
  sequence (`ProcessTable::exit_process`) then drive the reverse `DOP_EXIT` /
  `DOP_MONITOR_P_EXIT` to every peer that linked to or monitored the process,
  dropping the per-connection link/monitor entries.
- `NodeCoordError` error type (in `error` module).

Registered names (`register/2`, `whereis/1`, `unregister/1`, `registered/0`)
are NOT a `dreamvm-node` surface: they live on `dreamvm-process::ProcessTable`,
shared with the BIF surface, and REG_SEND resolves against that table in the
distribution router. See "Design background".

## Out of scope

### Out of domain

- **`net_kernel` Erlang process.** OTP's `net_kernel` is an Erlang-level
  process that manages the distribution. DREAM's `dreamvm-node` replaces it at
  the Rust level for v0.3; running the actual OTP `net_kernel` module is a
  v0.4+ concern once the code server and OTP boot sequence are robust enough to
  start it.
- **Cluster topology management.** Which nodes are connected, how the mesh
  forms, whether the cluster is fully connected. This is OTP-level logic in
  `net_kernel` and `global`; not a v0.3 concern.

### Deferred (with engineering reason)

- **Multi-peer connection pool.** Engineering reason: v0.3 single-peer
  satisfies the v0.3 acceptance ("DREAM connects to a C BEAM node"). Multi-peer
  fan-out unlocks v0.5 Phoenix LiveView clustered acceptance. The pool map API
  (`HashMap<String, DistClient>`) is shaped for easy extension.
- **Visible-node mode (EPMD-server registration + inbound acceptor).** Engineering
  reason: v0.3 client-only. Inbound connection handling requires the acceptor
  half of the dist handshake, which is available: `erly-erldist-tokio` ships
  `DistListener`/`bind`/`accept_handshake` and `erly-node-tokio` ships
  EPMD-registered inbound accept. Scheduled for v0.5 with the multi-peer work
  (chunks C1/C2/C3).
- **Node-down signal fan-out (peer disconnect).** Engineering reason: when a
  remote peer disconnects, DREAM should deliver exit signals to all local
  processes that are linked to remote processes on that peer, and DOWN signals
  to all local monitoring processes. Note: the reverse direction (local process
  exit -> notify remote peers) is implemented in `exit_local_process` (marked
  done in the DoD above). The peer-disconnect direction requires the inbound
  acceptor work (visible-node mode) to introduce symmetric node lifecycle;
  scheduled for v0.5 chunk C4 (peer-disconnect fan-out / nodedown), built on
  the C1/C2/C3 acceptor + multi-peer work.
- **Cross-node monitor `{alias, demonitor}` semantics.** Engineering reason:
  needs the alias table from F1's deferred `monitor/3 alias` work; lands
  together at v0.4.
- **`erlang:node/0`, `erlang:nodes/0-1` BIFs.** Engineering reason: these
  require the BIF surface to be wired to `DreamNode`; deferred to B-chunk when
  the full BIF rewrite connects the coordinator to the interpreter.
- **`erlang:set_cookie/1-2`, `erlang:get_cookie/0-1` BIFs.** Same reason.

## Differential oracle (ADR 0008)

Distribution coordination has no separate xtask-generated oracle file (oracle
count = 0 static TOML entries). The OTP distribution protocol is the oracle
by construction: conformance is tested via actual round-trips against a pinned
OTP node (the `live_node` integration test in `tests/`). This matches the
policy established in `dreamvm-distribution` and is documented in the
crate-level `lib.rs` doc. No oracle gap: the live-node round-trip test is the
correct and sufficient coverage instrument for a transport-level crate whose
observable protocol consists of non-reproducible nonces and port assignments.

## Definition of done

- [x] `DreamNode::start` constructs the coordinator (no live peers at start).
- [x] `DreamNode::connect` delegates to `DistClient` (EPMD lookup + handshake).
- [x] `DreamNode::poll_all` drives the receive loop and routes incoming events.
- [x] REG_SEND resolves against `ProcessTable`'s name table in the dist router.
- [x] `DreamNode::push_signal` pushes typed signals and populates wakeups.
- [x] `DreamNode::send` encodes and sends outbound messages.
- [x] `DreamNode::exit_local_process` drives the reverse `DOP_EXIT` /
      `DOP_MONITOR_P_EXIT` on local process exit.
- [x] Scope doc at `Status: ready` with release-readiness checklist clean.
- [x] All workspace gates green (fmt, clippy, build, test, check-layers).

## Performance budget

- **Signal routing**: O(1) per signal (name table lookup + mailbox push);
  negligible vs. network latency.
- **Benchmarks**: routing throughput as part of the distribution integration
  test (v0.4).

## Test strategy

- **Unit tests (in lib)**: `DreamNode::start` validity, signal push (live pid
  returns true + wakeup, dead pid returns false), signal drainability (Exit,
  Down), `exit_local_process` (process removed; local link receives the exit
  signal), `send` to an unconnected peer returns `NoConnection`, `disconnect`
  of an unknown peer is a no-op, connection state queries, `poll_all` with no
  peers.
- **Integration test**: `tests/live_node.rs` (gated behind `TEST_ERL_SNAME`
  env-var; self-skips headless). Exercises the coordinator wiring against a
  real OTP peer: connect through the pool, register a local `echo` name in the
  shared `ProcessTable`, drive `poll_all`, and confirm an inbound REG_SEND
  resolves and delivers. The distribution-crate `live_node` covers the
  handshake half; this covers the coordinator + name-resolution half.
- **Differential oracle**: N/A at v0.3 (protocol conformance tested via
  round-trip; documented in `lib.rs`).

## Runtime stance

Async (tokio); built on `dreamvm-distribution` which wraps `erly-erldist-tokio`.
Layer-9 crate (post-mortem #7 restructure; moved from 8); depends on
`dreamvm-distribution` (layer 8, downward), `dreamvm-process` (layer 6),
`dreamvm-mailbox` (layer 5). Per ADR 0002.

## Dependencies (v0.3)

- `dreamvm-term` (path dep) -- `Term`, `Pid`, `AtomIndex` for routing.
- `dreamvm-mailbox` (path dep) -- message delivery to process mailboxes.
- `dreamvm-process` (path dep) -- process registry; signal queue push.
- `dreamvm-distribution` (path dep, same-layer DAG) -- per-peer dist client.
- `dreamvm-atom-table` (path dep) -- shared atom table.
- `dreamvm-error` (path dep) -- workspace error utilities.
- `erly-node-tokio` (workspace dep) -- peer-connection lifecycle types.
- `erly-symbols` (workspace dep) -- `NodeName`, `Atom`, `Pid`, `Ref`.
- `tokio` (workspace dep) -- async runtime.
- `thiserror` (workspace dep) -- `NodeCoordError` derive.

## Open questions

Resolved at C2:
- **tokio runtime ownership**: `DreamNode` does not own a tokio runtime; it
  delegates to `DistClient::poll_all` which is async. The caller must provide
  the runtime context. This matches the pattern established in
  `dreamvm-distribution` (no internal runtime; the scheduler provides the
  runtime at v0.3).
- **Process registry for REG_SEND**: lives in `dreamvm-process::ProcessTable`,
  shared with the `erlang:register/2` BIF surface. The distribution router
  resolves inbound REG_SEND against it directly. An earlier C2 iteration kept a
  separate `RegisteredNames` table in `dreamvm-node`; once the distribution
  crate wired REG_SEND to `ProcessTable::whereis_name` that node-local table
  became a disconnected fork that the wire path never consulted, so it was
  removed (pre-1.0 dead-variant deletion; never fork the authoritative table).

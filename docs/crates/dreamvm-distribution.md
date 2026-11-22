# dreamvm-distribution

Layer: 8

## Purpose

`dreamvm-distribution` is DREAM's Erlang distribution wire and TLS verification
layer. It translates directly between OTP distribution byte streams and
[`dreamvm-core-heap`](dreamvm-core-heap.md) /
[`dreamvm-core-actor`](dreamvm-core-actor.md) (`PidSlotDirectory`,
`SignalEnvelope`, and `DetachedTerm`) without allocating intermediate
`erly_etf::Term` AST nodes.

The crate stops at per-peer wire framing, protocol state, and TLS certificate
verification. Listener accept loops, EPMD lifecycle, simultaneous-connect
arbitration, reconnect policy, and multi-peer coordination live in
[`dreamvm-node`](dreamvm-node.md).

## Responsibilities

### Zero-AST Wire Engine (`core_dist`)

`CoreDistPeer` owns the post-handshake protocol state for one peer connection:

- **Atom caches and fragmentation**: maintains `OutAtomCache` and `InAtomCache`
  (`DIST_HEADER`, tag `68`) and `FragmentFramer` / `FragmentReassembler`
  (`DIST_FRAG_HEADER` tag `69` and `DIST_FRAG_CONT` tag `70` at OTP's 64 KiB
  `DIST_FRAGMENT_SIZE` boundary), pre-sizing reassembly buffers from clamped
  fragment counts while enforcing per-peer in-flight fragment byte ceilings
  (`DEFAULT_MAX_PEER_FRAG_BYTES`).
- **Control opcodes**: encodes and decodes OTP 28/29 distribution control
  messages (`DOP_LINK`, `DOP_SEND`, `DOP_EXIT`, `DOP_REG_SEND`,
  `DOP_GROUP_LEADER`, `DOP_EXIT2`, `DOP_MONITOR_P`, `DOP_DEMONITOR_P`,
  `DOP_MONITOR_P_EXIT`, `DOP_SEND_SENDER`, `DOP_PAYLOAD_EXIT*`,
  `DOP_PAYLOAD_MONITOR_P_EXIT`, `DOP_SPAWN_REQUEST*`, `DOP_SPAWN_REPLY*`,
  `DOP_ALIAS_SEND*`, `DOP_UNLINK_ID`, `DOP_UNLINK_ID_ACK`, and
  `DOP_ALTACT_SIG_SEND`, including sequential-trace `_TT` variants).
- **Direct mailbox and signal delivery**: `feed_wire_bytes` (and the split
  `extract_wire_frames` + `dispatch_wire_frame` seam used by link-fault
  injection) decodes inbound frames directly into `DetachedEtfSlab` /
  `DetachedTerm` and routes `SignalEnvelope`s straight into `PidSlotDirectory`.
- **Connection-bound relationship tracking**: tracks outbound and inbound
  distributed links, monitors (pid and registered-name targets; see the
  historical
  [reference-index run](../perf/runs/inbound-monitor-reference-index-2026-10-19.md)),
  and modern `UNLINK_ID` acknowledgements so peer disconnect or local process
  exit synthesizes exact `noconnection` and `noproc` signals. A local process
  keeps each link to a remote pid as a `RemoteLink` (node slot and packed id),
  which `SignalEnvelope::RemoteLinked`, `RemoteUnlinked` and `RemoteExit` add,
  remove and act through; the exit carries the remote pid the
  `{'EXIT', Pid, Reason}` message names.
- **Connection-bound identities**: as `dist.c` (`erts_net_message`) does, a
  control message's source must be a pid of the peer's node name, from any of
  its incarnations; another node's source is `PeerSourceMismatch` and ends the
  connection. A target of this node's name with another creation names no live
  process: `DOP_LINK` and `DOP_MONITOR_P` answer `noproc`, and sends, alias sends
  and exit signals to it are dropped, with the connection kept.
- **Ordered outbound queue**: `FairPeerTxQueue` writes heartbeat ticks and
  unlink acknowledgements first and every other frame in the order it was
  queued, a fragmented message's frames together, so each sender's signals reach
  the peer in send order as OTP's FIFO dist queue delivers them.

### TLS Configuration and CN/SAN Pinning

- `DistTlsConfig` and `PeerVerifyMode` load certificate chains, private keys,
  and CA trust anchors from PEM files for mutual-TLS (`MutualAuth`) or one-way
  (`ServerAuth`) `-proto_dist inet_tls` connections.
- `cn_san_verifier::verify_node_name_pin` enforces X.509 node-name pinning:
  leaf certificates must match the expected `NodeName` host via DNS or IP SAN,
  or match the host or full `name@host` in Subject CN. Wildcard DNS names are
  intentionally not expanded.
- `DistError` surfaces typed cookie, transport, TLS configuration, EPMD, and
  connection-bound peer-source mismatch errors.

## Layering and Verification

`dreamvm-distribution` (Layer 8) depends downward on `dreamvm-core-word`,
`dreamvm-core-heap`, `dreamvm-core-actor`, the `erly-erldist*` and
`erly-epmd-tokio` protocol crates, `rustls`, and `x509-parser`.

- `tests/core_dist_e2e.rs` verifies `CoreDistPeer` fragmentation, atom-cache
  synchronization, links, monitors, `UNLINK_ID`, distributed spawn, and payload
  fidelity against the `mise.toml`-pinned OTP `erl` runtime.
- `tests/dist_fragmentation_wire_format.rs` pins OTP's `DIST_FRAG_HEADER` /
  `DIST_FRAG_CONT` wire framing invariants, and unit tests in
  `src/cn_san_verifier.rs` verify CN/SAN certificate pinning rules.

Remaining cross-cutting distribution backlog items live in
[`docs/process/backlog.md`](../process/backlog.md), and measured throughput
summaries live in [`docs/perf/status.md`](../perf/status.md).

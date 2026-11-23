# dreamvm-distribution

Layer: 8

## Purpose

`dreamvm-distribution` is DREAM's Erlang distribution wire, streaming ETF framing,
cluster topology policy, and TLS verification layer (`#![forbid(unsafe_code)]`). It
translates directly between OTP distribution byte streams and
[`dreamvm-core-heap`](dreamvm-core-heap.md) /
[`dreamvm-core-actor`](dreamvm-core-actor.md) (`PidSlotDirectory`,
`SignalEnvelope`, and `DetachedTerm`) without allocating intermediate
`erly_etf::Term` AST nodes.

The crate stops at per-peer wire framing, protocol state, sans-I/O `hub_tier`
envelope codecs, and TLS certificate verification. Listener accept loops, EPMD
lifecycle, simultaneous-connect arbitration, reconnect policy, and multi-peer
coordination live in [`dreamvm-node`](dreamvm-node.md).

## Responsibilities

### Zero-AST Wire Engine (`core_dist` & `stream_decode`)

`CoreDistPeer` owns the post-handshake protocol state for one peer connection:

- **Single-pass `OutAtomCache` and zero-copy `TurnRead` outbound encoders**:
  encodes outbound control tuples and arbitrary `TurnRead` / `DetachedTerm`
  payloads (`DOP_SEND*`, `DOP_REG_SEND*`, `DOP_ALIAS_SEND*`, `DOP_PAYLOAD_EXIT*`,
  `DOP_SPAWN_REQUEST*`) directly in place via `OutAtomCache` (`2048` slots,
  `HASH_MOD = 2039`) and `FragmentFramer` (`DIST_HEADER` tag `68`,
  `DIST_FRAG_HEADER` tag `69`, and `DIST_FRAG_CONT` tag `70` at OTP's 64 KiB
  `DIST_FRAGMENT_SIZE` boundary) without intermediate payload slab copies.
- **3-lane fair outbound scheduler (`FairPeerTxQueue` / `PeerTxQueue`)**:
  - **Lane 0 (`lane0_urgent`)**: `0x00000000` heartbeat ticks and `DOP_UNLINK_ID_ACK`.
  - **Lane 1 (`lane1_small`)**: `<= 64 KiB` control/RPC frames plus the initial
    `'E'` (`DIST_FRAG_HEADER`) frame of newly admitted multi-fragment streams,
    written in exact `OutAtomCache` commit order so small sends from unrelated
    senders interleave ahead of `'F'` continuation fragments (`<= 64 KiB` max
    head-of-line delay).
  - **Lane 2 (`lane2_streams`)**: `> 64 KiB` `'F'` (`DIST_FRAG_CONT`) streams
    scheduled round-robin (`1 × 64 KiB` fragment per quantum) while holding any
    follow-up frames from the same `SenderKey` in FIFO order so a sender's later
    message never passes its own earlier fragmented message.
- **Chunk-resumable `EtfStreamDecoder` & `StreamFragTable` inbound**:
  `feed_wire_bytes` decodes `'D'` and multi-fragment `'E'`/`'F'` frames
  incrementally per wire slice directly into `SPACE_DETACHED` `DetachedEtfSlab`
  without `FragmentReassembler` `Vec<u8>` double-buffering:
  - updates `InAtomCache` immediately upon `'E'` arrival (`attab: [u32; 255]`
    `O(1)` `ATOM_CACHE_REF` lookup);
  - streams `> 64 B` `BINARY_EXT` / `BIT_BINARY_EXT` slices once into an
    `OriginAlloc<Binary>`-tracked `TrackedBinVec` -> `Arc<TrackedBinBox>`;
  - runs an early-drop pre-filter right after control-tuple decode, switching to
    zero-allocation `discard_only` validation when `DOP_REG_SEND` targets an
    unregistered local name, `DOP_ALIAS_SEND` names no local alias, or a signal
    targets a stale local node incarnation;
  - retains `extract_wire_frames` + `dispatch_wire_frame` over
    `FragmentReassembler` for frame-level link-fault injection.
- **Control opcodes and relationship tracking**: encodes and decodes OTP 28/29
  distribution control messages (`DOP_LINK`, `DOP_SEND`, `DOP_EXIT`,
  `DOP_REG_SEND`, `DOP_GROUP_LEADER`, `DOP_EXIT2`, `DOP_MONITOR_P`,
  `DOP_DEMONITOR_P`, `DOP_MONITOR_P_EXIT`, `DOP_SEND_SENDER`,
  `DOP_PAYLOAD_EXIT*`, `DOP_PAYLOAD_MONITOR_P_EXIT`, `DOP_SPAWN_REQUEST*`,
  `DOP_SPAWN_REPLY*`, `DOP_ALIAS_SEND*`, `DOP_UNLINK_ID`, `DOP_UNLINK_ID_ACK`,
  and `DOP_ALTACT_SIG_SEND`, including `_TT` sequential-trace variants), routing
  `SignalEnvelope`s straight into `PidSlotDirectory`, enforcing `dist.c`
  connection-bound source identities (`PeerSourceMismatch`), and synthesizing
  `noconnection` / `noproc` signals on teardown.

### Cluster Topology Policy (`topology`)

- `TopologyPolicy` (`FullMesh` permanent default | `HubTier { role: HubRole, core_nodes, worker_fanout_k }`)
  and `HubRole` (`Core` | `Worker`) define cluster connection policy, deterministic
  `select_worker_core_uplinks` Worker-to-Core assignment, deterministic
  `select_hub_relay` `(sender_key, dst_node)` relay selection, and sans-I/O
  `[131, 'H', ...]` membership and `[131, 'R', ...]` 2-hop routed envelope framing.

### TLS Pinning and Multi-Stream QUIC (`tls_config`, `cn_san_verifier`, `quic_bridge`)

- **Composable Cargo features**: `default = ["distribution", "dist-tls"]`,
  `distribution` (plaintext zero-AST framing), `dist-tls` (`erly-erldist-tls-tokio`),
  and `dist-quic` (`erly-erldist-quic`).
- **TLS configuration and CN/SAN pinning (`dist-tls`)**: re-exports `DistTlsConfig`,
  `PeerVerifyMode`, `ConfigError`, and `cn_san_verifier::verify_node_name_pin`
  directly from `erly-erldist-tls-tokio`. Leaf certificates must match the expected
  `NodeName` host via DNS or IP SAN, or match the host or full `name@host` in
  Subject CN when no DNS/IP SAN is present; wildcard DNS names are intentionally
  rejected.
- **Multi-stream QUIC bridge (`dist-quic`, `quic_bridge::QuicWireBridge`)**: bridges
  `CoreDistPeer`'s link, monitor, `UNLINK_ID`, `spawn_request`, `seq_trace`, and
  `hub_tier` state machines onto `erly-erldist-quic::QuicDistConnection` (`Stream
  Class 0` control/ticks, `Stream Class 1` `64` persistent unidirectional causal
  actor lanes with isolated per-lane `AtomCache` state, and `Stream Class 2`
  `>= 256 KiB` ephemeral bulk streams bound by `BulkTransferToken`).
- `DistError` surfaces typed cookie, transport, TLS/QUIC configuration, EPMD, and
  connection-bound peer-source mismatch errors.

## Layering and Verification

`dreamvm-distribution` (Layer 8) depends downward on `dreamvm-core-word`,
`dreamvm-core-heap`, `dreamvm-core-actor`, and the `erly-erldist*` and
`erly-epmd-tokio` protocol crates.

- `tests/core_dist_e2e.rs` verifies `CoreDistPeer` 3-lane fair scheduling,
  `EtfStreamDecoder` chunk-split streaming and early-drop `DOP_REG_SEND`
  pre-filtering, atom-cache synchronization, links, monitors, `UNLINK_ID`,
  distributed spawn, and payload fidelity against the `mise.toml`-pinned OTP
  `erl` runtime.
- `tests/dist_fragmentation_wire_format.rs` pins OTP's `DIST_FRAG_HEADER` /
  `DIST_FRAG_CONT` wire framing invariants, and X.509 CN/SAN pinning and live
  multi-stream QUIC integration are verified across `erly-erldist-tls-tokio`,
  `erly-erldist-quic`, and `dreamvm-node`.

Remaining cross-cutting distribution backlog items live in
[`docs/process/backlog.md`](../process/backlog.md), and measured throughput
summaries live in [`docs/perf/status.md`](../perf/status.md).

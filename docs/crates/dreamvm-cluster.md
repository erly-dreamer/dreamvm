# dreamvm-cluster

Layer: 8

## Purpose

`dreamvm-cluster` owns DREAM's Erlang distribution wire engine, distributed node
coordination, EPMD service leasing, optional `hub_tier` Core + Edge routing, TLS
CN/SAN pinning, multi-stream QUIC transport, distributed virtual-actor ("grain")
hash-ring arbitration and live teleportation, and optional two-phase-commit (2PC)
cross-node `.beam` hot code reload (`#![forbid(unsafe_code)]`).

`dreamvm-cluster` sits strictly below [`dreamvm-host-runtime`](dreamvm-host-runtime.md)
(Layer 9) so pure-Rust distributed actor builds (`dreamvm` with `features =
["actors", "cluster"]` or `["actors", "cluster", "grains"]`) depend on zero
`.beam` loader, bytecode interpreter, or Cranelift JIT crates, and plaintext TCP
clustering compiles without C toolchain dependencies.

## Feature Matrix

- `distribution` (base plaintext TCP clustering): `CoreDistPeer`, `CoreDreamNode`,
  `CoreDistributionRuntime`, `NodeVmHooks`, `EpmdLease`, `LocalCluster`, and
  `TopologyPolicy` over `dreamvm-core-{word,heap,actor}`, `erly-symbols`,
  `erly-epmd`, and `erly-dist` (`tokio`).
- `tls` (default on; aliased as `dist-tls`): enables `erly-dist/tls`, `rustls`,
  and `tokio-rustls` for PEM mutual/server-auth TLS and default-on X.509 CN/SAN
  node-name pinning (`DistTlsConfig`, `NodeTlsConfig`, `cn_san_verifier`).
- `quic` (aliased as `dist-quic`): enables `tls` and `erly-dist/quic` for
  multi-stream QUIC distribution (`QuicWireBridge`, `NodeQuicConfig`, `64`
  causal actor lanes plus ephemeral bulk streams).
- `grains` (default on): enables `erly-etf` and exposes `grain_dist`
  (`ConsistentHashRing`, `ClusterGrainCoordinator`, `GrainProbeReq` /
  `GrainProbeResp`, `QuorumLease` heartbeat protocol, `Availability` partition
  branch reconciliation, `GrainCacheHint`, and `<= 64 KiB`
  `TeleportReassembler` live handoff framing) with zero `.beam` dependencies.
- `beam-reload`: enables `dreamvm-core-code` and `erly-etf` for sans-I/O 2PC
  cross-node `.beam` code reload (`CoreClusterReload` / `ClusterReload` and ETF
  v131 wire codecs). Activated automatically by `dreamvm-host-runtime` when both
  `cluster` and `beam-core` are enabled.

## Responsibilities

### Zero-AST Wire Engine (`core_dist` & `stream_decode`)

- `CoreDistPeer` encodes outbound control tuples and `TurnRead` / `DetachedTerm`
  payloads in place via `OutAtomCache` (`2048` slots) and `FragmentFramer`
  (`DIST_HEADER`, `DIST_FRAG_HEADER`, `DIST_FRAG_CONT` at 64 KiB boundaries),
  scheduled across `FairPeerTxQueue`'s three priority lanes.
- `EtfStreamDecoder` and `StreamFragTable` decode inbound frames incrementally
  into `SPACE_DETACHED` `DetachedEtfSlab`, running early-drop pre-filtering on
  stale incarnations and unknown registered names or aliases, and routing
  `SignalEnvelope`s straight into `PidSlotDirectory`.

### Node Coordinator, EPMD, and VM Hooks (`core_node`, `epmd`, `vm_hooks`, `cluster`)

- `CoreDreamNode` and `CoreDistributionRuntime` drive OTP 29 distribution
  handshakes, simultaneous-connect arbitration, `net_ticktime` keepalive/timeout
  sweeps, `monitor_nodes` notifications, and `TopologyPolicy` (`FullMesh`
  default or `HubTier` 2-hop relay overlay).
- `EpmdLease` manages embedded or external EPMD registration and teardown.
- `NodeVmHooks` implements `CoreSubsystemHooks` for distributed VMs (`dreamvm`
  SDK `NamedVm` / `VmCluster` in `dreamvm-host-runtime` and `dreamvm-runner`).
- `LocalCluster` and `LinkFaultController` provide in-process multi-node test
  clusters with partition/heal and frame-level fault injection.

### Distributed Grain Arbitration & Live Handoffs (`grain_dist`, `feature = "grains"`)

- `ConsistentHashRing` places `128` virtual nodes per `(NodeName, creation)`
  incarnation so a crashed node rejoining under the same `NodeName` with a new
  `creation` strictly advances `ring_view_epoch` and invalidates stale directory
  entries while separating ring **authority** (Arbiter) from **residence**
  (`GrainDirectory`).
- `ClusterGrainCoordinator` drives 1-RTT Arbiter failover residence probes
  (`GrainProbeReq` / `GrainProbeResp`), majority-quorum `Consistency` `lease_ttl`
  read/write fencing (`MinorityPartition` / `LeaseExpired`), `Availability`
  minority `BranchId` persistence and post-heal `merge` reconciliation,
  `{grain_passivated, ...}` vs `{grain_moved, ...}` directory hints, and
  `<= 64 KiB` chunked state teleportation with `ForwardingBuffer` to
  `HandoffFlushed` causal FIFO ordering.

### Cross-Node 2PC Code Reload (`codec` & `core_cluster_reload`, `feature = "beam-reload"`)

- `CoreClusterReload` coordinates cluster-wide `code:load_file`-style swaps and
  reverse-2PC rollbacks across [`dreamvm-core-code`](dreamvm-core-code.md)'s
  two-generation `CodeServer`, validating candidate `.beam` bytes during prepare
  before staging.

## Layering and Out of Domain

`dreamvm-cluster` (Layer 8) depends downward on `dreamvm-core-word`,
`dreamvm-core-heap`, `dreamvm-core-actor`, `erly-symbols`, `erly-epmd`,
`erly-dist`, and optionally `erly-etf` (`grains`, `beam-reload`) and
`dreamvm-core-code` (`beam-reload`). Embedded `Vm` / `NamedVm` / `VmCluster`
wrappers that own a `dreamvm-host-runtime::Vm` live upward in
[`dreamvm-host-runtime`](dreamvm-host-runtime.md).

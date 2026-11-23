# dreamvm-node

Layer: 9

## Purpose

`dreamvm-node` coordinates Erlang distribution for DREAM runtimes. It owns a
distributed node's identity, TCP or TLS listener, EPMD service ownership and
registration, peer connection pool, simultaneous-connect arbitration,
`net_ticktime` keepalive/timeout enforcement, `monitor_nodes` subscriptions,
optional `hub_tier` Core + Edge cluster routing, the subsystem hooks a
distributed VM installs, and in-process test clusters.

Application code normally accesses distribution through `dreamvm-native`.
`dreamvm-node` is the Layer-9 runtime coordinator composed by `dreamvm-cli` and
`dreamvm-test`.

## Responsibilities and Public Surface

### Node Coordinator (`core_node`)

`CoreDreamNode` and `CoreDistributionRuntime` (`#![forbid(unsafe_code)]`) layer
over [`dreamvm-core-word`](dreamvm-core-word.md),
[`dreamvm-core-heap`](dreamvm-core-heap.md),
[`dreamvm-core-actor`](dreamvm-core-actor.md) (`PidSlotDirectory`,
`SignalEnvelope`, and `DetachedTerm`), and
[`dreamvm-distribution`](dreamvm-distribution.md) (`CoreDistPeer`,
`TopologyPolicy`):

- **Identity and EPMD**: manages the local `NodeName`, incarnation `creation`
  (adopting EPMD's assigned creation on registration, or static creation `>= 4`
  in `with_erl_dist_port` fixed-port bypass mode), default and per-peer cookies,
  and visible vs hidden node flags (`core_default_dflags`). Activating a listener,
  adopting a bound distribution port, dialing as an outbound-only node, or
  receiving a `DFLAG_NAME_ME` dynamic name updates `NodeIdentityTable::set_local`
  immediately so cross-node `(serial, number, node)` PID comparisons see the
  live local node name before peer traffic runs. A node made with
  `with_dynamic_name` is hidden, starts as `undefined@Host` with creation 0, and
  adopts the name and creation its first peer assigns (`DFLAG_NAME_ME`), telling
  a `set_name_assigned_listener` callback before the connection carries traffic.
- **Handshakes, TLS CN/SAN pinning, and multi-stream QUIC**: drives `erly-erldist`'s
  5-step OTP 29 distribution handshake (`Framing::Packet2` on TCP, `Framing::Packet4`
  on mutual or server-auth TLS via `NodeTlsConfig` / `CoreTlsConfig` behind feature
  `dist-tls`, and multi-stream QUIC over `erly-erldist-quic` via `NodeQuicConfig` /
  `CoreQuicConfig` behind feature `dist-quic`). `NodeTlsConfig` delegates PEM
  loading and default-on X.509 CN/SAN node-name pinning (`with_node_name_pin`) to
  `erly-erldist-tls-tokio` on both initiator dials and post-handshake mutual-TLS
  acceptors. `NodeQuicConfig` runs `64` persistent unidirectional causal actor lanes
  plus `>= 256 KiB` Stream Class 2 ephemeral bulk transfers while exposing live
  connection counters through `CoreDreamNode::peer_quic_stats`. Simultaneous-connect
  arbitration converges concurrent dials onto one shared connection.
- **Zero-AST routing and backpressure**: normalizes `'p'` pass-through and
  `DIST_HEADER` / `DIST_FRAG_*` frames directly into `CoreDistPeer`, encodes
  outbound `DetachedTerm` payloads and signals (`DOP_SEND*`, `DOP_REG_SEND*`,
  `DOP_ALIAS_SEND*`, `DOP_PAYLOAD_EXIT*`, `DOP_SPAWN_REQUEST*`) via zero-copy
  `TurnRead` views without intermediate slab copies, flushes length-prefixed wire
  frames in vectored `writev` batches from `CoreDistPeer`'s 3-lane fair scheduler,
  delivers inbound `SignalEnvelope`s straight into `PidSlotDirectory`, enforces
  per-peer `max_tx_queue_bytes` backpressure, and fans out
  `net_kernel:monitor_nodes/1,2` and `erlang:monitor_node/2,3` notifications.
- **`TopologyPolicy` (`FullMesh` default vs `HubTier` Core + Edge overlay)**:
  `TopologyPolicy::FullMesh` is the permanent default and preserves 100% stock
  OTP `29.1.2` full-mesh connectivity. Opting into `TopologyPolicy::HubTier`
  (`HubRole::Core` full-mesh arbiters + `HubRole::Worker` edge spokes maintaining
  persistent sockets only to up to `worker_fanout_k` `Core` nodes) bounds cluster
  sockets to `O(N)`:
  - `Worker -> Core -> Worker` traffic (sends, registered sends, links,
    `UNLINK_ID`, monitors, exits, alias sends, and `spawn_request`) routes over
    `[131, 'R', ...]` envelopes hashed deterministically by `(sender_pid, dst_node)`
    to preserve strict per-`(sender_pid, dst)` causal FIFO while transit `Core`
    nodes forward frames with zero payload ETF decoding;
  - `Core` arbiters synchronize live cluster membership over loop-free
    `[131, 'H', ...]` snapshots so Worker disconnects tear down routed
    relationships with `noconnection` and update `CoreDreamNode::cluster_members`;
  - `erlang:nodes/0` continues to report direct connected socket peers, while
    `CoreDreamNode::cluster_members`, `NamedVm::cluster_members`, and BEAM
    `dreamvm_cluster:members/0` report the full live cluster membership.
- **Sequential tracing**: remote sends, spawn requests and replies, and link
  exits carry the sender's `seq_trace` token as the `DOP_*_TT` operations, and
  the node traces the spawn and link-exit events ERTS emits outside a process
  (`dist.c`, `erl_create_process`).
- **Ordered teardown**: `CoreDistributionRuntime` owns the background inbound
  accept loop and optional `EpmdLease`, splitting `begin_shutdown` and
  `finish_shutdown` so listeners close before peers and EPMD release.
  `CoreDistributionRuntime::outbound_only` runs a node that only dials out.

### VM Distribution Hooks (`vm_hooks`)

`NodeVmHooks` is the upper-layer `CoreSubsystemHooks` set a distributed VM
installs once: the `erlang` distribution BIFs, remote send/link/monitor/exit
and spawn routing, `nodes/1,2` and `monitor_nodes` bookkeeping,
`net_kernel:start/1,2` and `net_kernel:stop/0`, and the VM's `pg` service. It
runs on any VM that supplies `NodeVmParts` (pid directory, atom table, node
table, and a `NodeVmIdentity` for the name and creation it runs under), so the
`dreamvm` CLI and an embedded host-runtime VM share one implementation:

- **Boot node**: a `BootNode::Prepared` node is bound and registered by kernel's
  `net_kernel` through the `epmd_module`, exactly as an on-demand node below. A
  boot without `net_sup` hands it to the bare `net_kernel`
  (`dist_take_boot_node`), which starts the registrar itself, as `net_sup` would,
  and runs the same sequence; that node resolves its peers natively, because a
  VM without kernel has no `inet_db` for `net_kernel`'s setup processes. A
  `BootNode::Bound` node (an embedded `NamedVm`) is bound and registered
  natively (`CoreDreamNode::listen`) and starts accepting when `net_kernel`
  starts or on `ensure_boot_accepting`. That is the one native EPMD registrar
  left: an embedded VM runs no OTP distribution code at all, so no BEAM
  registrar process exists to own the registration.
- **On-demand node**: a `NodeBringup` qualifies `net_kernel:start` names and
  prepares a `PreparedNode` on Tokio from the host's cookie, EPMD, and TLS
  configuration. `net_kernel` then runs OTP's `inet_tcp_dist` listen sequence:
  the `epmd_module` picks the port, `dist_listen` binds it, the `epmd_module`
  registers the name, and `dist_publish` names the node with that creation and
  starts accepting. Such a node also dials through the `epmd_module`: a
  `CorePeerResolver` asks `net_kernel`, whose linked helper process calls
  `address_please/3` once (and `port_please/2` when only an address comes back)
  so a node can run without EPMD. A stop, or a failed registration, releases it and restores
  the replaced identity. With `dist_listen` false the node only dials out, and
  one named `undefined` takes its name from its first peer, as `erl -remsh`
  without `-sname` needs.
- **The `net_kernel` surrogate boundary**: OTP's own `net_kernel:start_link/1`
  starts the server, and the VM redirects exactly its `gen_server` callbacks
  (`init/1`, `handle_call/3`, `handle_cast/2`, `handle_info/2`, `terminate/2`,
  `code_change/3`) to `dreamvm_net_kernel` (the redirect is installed by
  `dreamvm::CoreVm::preload_boot_support_modules`). They are redirected because
  the handshake and every connection belong to `CoreDreamNode`, not to a
  `net_kernel` connection table: `init/1` hands the listener it binds and
  registers to the native node, the calls OTP code makes (`is_auth`, `connect`,
  `ticktime`, `get_state`, ...) are answered from native state, handshake cookie
  requests are answered through `auth`, and dial address requests through the
  `epmd_module`. Every other `net_kernel` export,
  `erl_distribution`, `net_sup` and its `epmd_module` registrar child stay OTP
  code.
- **Non-blocking signals**: a remote send, link, monitor, exit, spawn or
  `net_kernel:connect_node/1` to a node that is not connected queues, in order,
  behind one auto-connect (or `Core` uplink bring-up in `hub_tier` mode); no
  scheduler waits on the dial.

### EPMD Ownership (`epmd`)

`EpmdLease`, `EpmdStrategy` (`Auto`, `Embedded`, `Private`, and `External`), and
`EpmdOwnership` manage EPMD discovery daemons without process-global state.
`Auto` probes a configured socket with an EPMD protocol request before deciding
whether to borrow an external daemon or host an embedded `erly-epmd-host-tokio`
instance. `Embedded` always hosts one, binding every interface of the configured
address's family at its port, matching OTP's `epmd` without `-address`.
`Private` also always hosts one, but listens on exactly the configured address
and nowhere else, and never probes or borrows a daemon that answers there:
`127.0.0.1` with port `0` gives a daemon only this host can reach on an
OS-assigned port no other daemon uses (the equivalent of OTP's
`epmd -address 127.0.0.1 -port P`). `External` leaves the service to the
application or operator.

A named node registers with its EPMD at boot, and what it registered with is
readable from the running VM through `VmNodeExt::named_node_epmd`, which returns
`Option<(SocketAddr, EpmdOwnership)>` (`None` for a VM without a named node).
Under `Embedded` or `Private` the VM owns the daemon, so its port is free once
stop returns or the `NamedVm` is dropped; under `Auto` the ownership field
reports whether the VM hosted or borrowed the daemon.

### In-Process Clusters and Fault Injection (`cluster`, `link_fault`)

`LocalCluster`, `LocalClusterConfig`, and `LocalClusterNodeConfig` compose an
in-process full-mesh (or `LocalClusterConfig::hub_tier` tiered Core + Worker)
cluster of independent `CoreDreamNode` runtimes sharing one `EpmdLease` and
Tokio runtime:

- **Member lifecycle**: `kill` / `kill_blocking` gracefully stops one member so
  surviving peers observe `nodedown` and EPMD releases the name; `restart` /
  `restart_blocking` boots a fresh incarnation under the same `NodeName` and
  reconverges the topology.
- **Network partitions**: `sever`, `partition`, and `heal` disconnect and
  reconnect directed links between running members while leaving bridged third
  parties intact.
- **Frame-level message faults**: `LinkFaultController` and `LinkFaultMode`
  (`drop_messages`, `duplicate_messages`, `reorder_messages`, and
  `clear_link_fault`) fault inbound application send frames after atom-cache
  reassembly while passing control frames (links, monitors, exits, spawns)
  through in order.

### Embedded Named VMs (`embedded`)

`NamedVm` runs a `dreamvm-host-runtime` `Vm` as a distributed node. It boots
the VM under its node name (preloading `dreamvm_cluster:members/0`), builds a
`CoreDreamNode` over the VM's `CoreVm::distribution_parts` (directory, tables,
identity cell, and the code-server fun and system-logger resolvers), listens and
registers with EPMD, adopts the assigned creation, installs `NodeVmHooks` once,
and starts accepting. `NamedVm::stop` runs the hooks' `finish_shutdown` before
the VM drains. `VmCluster` starts several named VMs over one private embedded
EPMD (in either full-mesh default or `VmClusterConfig::hub_tier` mode) and
returns once topology and membership converge. `dreamvm-native` re-exports these
from its `distribution` module.

## Layering and Verification

`dreamvm-node` (Layer 9) exposes composable Cargo features (`default =
["distribution", "dist-tls"]`, `distribution`, `dist-tls`, `dist-quic`) and depends
downward on `dreamvm-host-runtime` (for `embedded`), `dreamvm-distribution`
(Layer 8), `dreamvm-core-actor` (Layer 7), `dreamvm-core-heap` (Layer 5),
`dreamvm-core-word` (Layer 4), `erly-erldist*`, `erly-epmd-tokio`,
`erly-epmd-host-tokio`, `erly-symbols`, and `tokio` (plus optional `rustls` and
`tokio-rustls` under `dist-tls`).

Integration and unit suites verify:

- `tests/core_node_live_otp29.rs`: live 2-node TCP round trips, bidirectional
  echo and remote monitor `DOWN` against the `mise.toml`-pinned OTP `erl` node,
  simultaneous connect + `monitor_nodes` + backpressure, and mutual TLS +
  four-tick silence timeout;
- `tests/tls_pinning_and_quic_cluster.rs`: `NamedVm` mutual-TLS X.509 CN/SAN
  node-name pinning (rejecting CA-valid certificates with mismatched SANs on both
  initiator and post-handshake acceptor paths) and live 2-node multi-stream QUIC
  clustering across multiple causal actor lanes, `384 KiB` bidirectional ephemeral
  bulk streams, and remote monitor `DOWN` delivery;
- `tests/hub_tier_cluster.rs` and `tests/embedded_vm_cluster.rs`: two-VM full
  mesh and multi-node `hub_tier` (`Core` + `Worker`) clusters verifying `O(N)`
  edge socket bounds, `dreamvm_cluster:members/0` vs `erlang:nodes/0`, 2-hop
  `Worker -> Core -> Worker` causal FIFO and fragmented binary relays, and
  `noconnection` monitor teardown on Worker failure;
- `tests/epmd_visible_node.rs`, `tests/owned_epmd_cluster.rs`,
  `tests/named_embed.rs`, `tests/idle_peer.rs`, and
  `tests/erl_dist_port_bypass.rs`: EPMD registration, `EpmdStrategy::Private`
  exact-address binding and port release on stop or drop, `VmNodeExt` reporting,
  connected idle-peer eval/CPU/throughput isolation, creation adoption,
  deregistration, shared embedded EPMD, and fixed-port EPMD bypass;
- `tests/local_cluster_embed.rs` and `src/link_fault.rs`: 3-node full-mesh
  startup, member kill/restart, partition/heal, and live TCP drop/duplicate/reorder
  fault injection.

//! Erlang distribution wire engine, distributed node coordination, EPMD
//! ownership, TLS certificate pinning, multi-stream QUIC transport, and
//! optional two-phase-commit (2PC) `.beam` code reload for DREAM.
//!
//! `dreamvm-cluster` sits strictly below `dreamvm-host-runtime` so pure-Rust
//! distributed actor applications (`dreamvm` with `features = ["actors", "cluster"]`)
//! compile zero `.beam` loader, bytecode interpreter, or Cranelift JIT crates,
//! and plaintext TCP clustering requires zero C toolchain dependencies.
//!
//! # Example
//!
//! Constructing a node coordinator performs no network I/O. Listening,
//! connecting, and shutting down are explicit asynchronous operations:
//!
//! ```
//! use std::sync::Arc;
//! use dreamvm_cluster::{CoreDreamNode, DistNodeError};
//! use dreamvm_core_actor::PidSlotDirectory;
//! use dreamvm_core_word::{AtomTable, NodeIdentityTable};
//! use erly_symbols::NodeName;
//!
//! let atoms = Arc::new(AtomTable::with_bootstrap());
//! let nodes = Arc::new(NodeIdentityTable::new());
//! let dir = PidSlotDirectory::new(
//!     2,
//!     atoms.intern("kill"),
//!     atoms.intern("killed"),
//!     atoms.intern("noproc"),
//! );
//! let name = NodeName::parse("example@127.0.0.1").expect("valid node name");
//! let node = CoreDreamNode::start(name, "secret", atoms, nodes, dir)?;
//! assert_eq!(node.local_name().as_str(), "example@127.0.0.1");
//! assert_eq!(node.connection_count(), 0);
//! # Ok::<(), DistNodeError>(())
//! ```
//!
//! # Main entry points
//!
//! - [`CoreDistPeer`], [`CoreDistEvent`], and [`CoreDistErr`]: zero-AST
//!   distribution wire framing, atom-cache updates, 64 KiB fragmentation,
//!   3-lane fair outbound scheduling, and direct `PidSlotDirectory` signal
//!   delivery.
//! - [`CoreDreamNode`], [`CoreDistributionRuntime`], and [`NodeVmHooks`]:
//!   distributed node coordinator, TCP/TLS/QUIC handshakes, `net_ticktime`
//!   keepalives, `monitor_nodes` notifications, and `CoreSubsystemHooks` wiring.
//! - [`EpmdLease`], [`EpmdStrategy`], and [`EpmdOwnership`]: explicit ownership
//!   of an embedded or external EPMD daemon.
//! - [`LocalCluster`] and [`LocalClusterConfig`]: hermetic in-process full-mesh
//!   clusters with member kill/restart, network partition/heal, and message
//!   fault injection.
//! - `DistTlsConfig`, `NodeTlsConfig`, and `cn_san_verifier::verify_node_name_pin`
//!   (with feature `tls`, enabled by default): PEM certificate loading, mutual
//!   and server-auth TLS, and X.509 CN/SAN node-name pinning.
//! - `quic_bridge`, `NodeQuicConfig`, and `QuicTransportTuning` (with feature
//!   `quic`): multi-stream QUIC distribution (default `64` causal actor lanes,
//!   tunable through `QuicTransportTuning`, plus ephemeral bulk streams).
//! - `CoreClusterReload` / `ClusterReload` (with feature `beam-reload`):
//!   sans-I/O two-phase-commit state machine and ETF v131 wire codec for
//!   coordinated cross-node `.beam` hot reloads.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod cluster;
#[cfg(feature = "beam-reload")]
#[allow(missing_docs)]
pub mod codec;
#[cfg(feature = "beam-reload")]
pub mod core_cluster_reload;
pub mod core_dist;
pub mod core_node;
pub mod epmd;
pub mod error;
/// Distributed virtual-actor arbiter hash ring, quorum leases, and live teleportation framing.
#[cfg(feature = "grains")]
pub mod grain_dist;
pub mod link_fault;
#[cfg(feature = "quic")]
pub mod quic_bridge;
pub mod stream_decode;
pub mod topology;
pub mod vm_hooks;

/// X.509 CN and SAN DNS/IP node-name pinning re-exported from `erly_dist::tokio::tls`.
#[cfg(feature = "tls")]
pub use erly_dist::tokio::tls::cn_san_verifier;

/// PEM-file TLS configuration and verification modes re-exported from `erly_dist::tokio::tls`.
#[cfg(feature = "tls")]
pub mod tls_config {
    pub use erly_dist::tokio::tls::{ConfigError, DistTlsConfig, PeerVerifyMode};
}

pub use cluster::{
    LocalCluster, LocalClusterConfig, LocalClusterMemberError, LocalClusterNodeConfig,
    LocalClusterStartError,
};
#[cfg(feature = "beam-reload")]
pub use codec::*;
#[cfg(feature = "beam-reload")]
pub use core_cluster_reload::*;
pub use core_dist::*;
pub use core_node::*;
pub use epmd::{EpmdLease, EpmdOwnership, EpmdStartError, EpmdStrategy};
pub use error::DistError;
pub use link_fault::{LinkFaultController, LinkFaultMode};
pub use stream_decode::{
    EtfStreamDecoder, PreFilterDecision, StreamCompletedFrame, StreamFragTable, StreamTermStep,
};
#[cfg(feature = "tls")]
pub use tls_config::{ConfigError, DistTlsConfig, PeerVerifyMode};
pub use topology::{
    DEFAULT_WORKER_FANOUT_K, DIST_HUB_META_TAG, DIST_HUB_ROUTE_TAG, HubMembershipSnapshot, HubRole,
    HubRoutedEnvelope, MAX_HUB_ROUTE_TTL, TopologyPolicy, decode_hub_membership_body,
    decode_hub_routed_body, decrement_hub_routed_body_ttl, encode_hub_membership_body,
    encode_hub_routed_body, select_hub_relay, select_worker_core_uplinks,
};
pub use vm_hooks::{
    BootNode, BoundNode, NodeBringup, NodeStartError, NodeStartOptions, NodeVmHooks,
    NodeVmIdentity, NodeVmParts, PreparedNode, StartedNode,
};

/// Primary alias for [`CoreClusterReload`] (available with `feature = "beam-reload"`).
#[cfg(feature = "beam-reload")]
pub type ClusterReload = CoreClusterReload;
/// Primary alias for [`CoreClusterReloadAction`] (available with `feature = "beam-reload"`).
#[cfg(feature = "beam-reload")]
pub type ClusterReloadAction = CoreClusterReloadAction;
/// Primary alias for [`CoreClusterReloadConfig`] (available with `feature = "beam-reload"`).
#[cfg(feature = "beam-reload")]
pub type ClusterReloadConfig = CoreClusterReloadConfig;
/// Primary alias for [`CoreClusterReloadError`] (available with `feature = "beam-reload"`).
#[cfg(feature = "beam-reload")]
pub type ClusterReloadError = CoreClusterReloadError;
/// Primary alias for [`CoreCodeChangeDirection`] (available with `feature = "beam-reload"`).
#[cfg(feature = "beam-reload")]
pub type CodeChangeDirection = CoreCodeChangeDirection;
/// Primary alias for [`CoreReloadRole`] (available with `feature = "beam-reload"`).
#[cfg(feature = "beam-reload")]
pub type Role = CoreReloadRole;
/// Primary alias for [`CoreSlotStatus`] (available with `feature = "beam-reload"`).
#[cfg(feature = "beam-reload")]
pub type SlotStatus = CoreSlotStatus;
/// Primary alias for [`CoreUpdateId`] (available with `feature = "beam-reload"`).
#[cfg(feature = "beam-reload")]
pub type UpdateId = CoreUpdateId;

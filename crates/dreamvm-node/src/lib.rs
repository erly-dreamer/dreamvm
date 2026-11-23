//! Runtime coordination for Erlang distribution.
//!
//! [`CoreDreamNode`] owns a distributed node's identity, TCP/TLS listener, EPMD
//! registration, peer connection pool, simultaneous-connect arbitration,
//! `net_ticktime` keepalive/timeout enforcement, `monitor_nodes` notifications,
//! and zero-AST signal delivery into `dreamvm-core-actor`'s `PidSlotDirectory`.
//!
//! # Example
//!
//! Constructing a coordinator performs no network I/O. Listening, connecting,
//! and shutting down are explicit asynchronous operations:
//!
//! ```
//! use std::sync::Arc;
//! use dreamvm_core_actor::PidSlotDirectory;
//! use dreamvm_core_word::{AtomTable, NodeIdentityTable};
//! use dreamvm_node::{CoreDreamNode, CoreNodeError};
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
//! # Ok::<(), CoreNodeError>(())
//! ```
//!
//! A runtime that wants to host EPMD can own that service explicitly via
//! [`EpmdLease`]. Port zero binds a private instance on an OS-assigned port:
//!
//! ```no_run
//! use std::net::{Ipv4Addr, SocketAddr};
//! use dreamvm_node::{EpmdLease, EpmdStrategy};
//!
//! # async fn example() -> Result<(), Box<dyn std::error::Error>> {
//! let epmd = EpmdLease::start(
//!     EpmdStrategy::Embedded,
//!     SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
//! ).await?;
//! epmd.shutdown().await;
//! # Ok(())
//! # }
//! ```
//!
//! # Main entry points
//!
//! - [`CoreDreamNode`] and [`CoreDistributionRuntime`]: distributed node
//!   coordinator, inbound listener task, and two-phase shutdown.
//! - `NodeTlsConfig` (`CoreTlsConfig`) and `CoreTlsVerifyMode` (with feature
//!   `dist-tls`, enabled by default): mutual-TLS and server-auth TLS
//!   configuration with default-on X.509 CN/SAN node-name pinning.
//! - `NodeQuicConfig` (`CoreQuicConfig`) and `QuicTransportTuning` (with feature
//!   `dist-quic`): multi-stream QUIC distribution (`64` causal actor lanes plus
//!   ephemeral bulk streams).
//! - [`EpmdLease`], [`EpmdStrategy`], and [`EpmdOwnership`]: explicit ownership
//!   of an embedded or external EPMD daemon.
//! - [`LocalCluster`] and [`LocalClusterConfig`]: hermetic in-process full-mesh
//!   clusters with member kill/restart, network partition/heal, and message
//!   fault injection.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod cluster;
pub mod core_node;
pub mod embedded;
pub mod epmd;
pub mod link_fault;
pub mod vm_hooks;

pub use cluster::{
    LocalCluster, LocalClusterConfig, LocalClusterMemberError, LocalClusterNodeConfig,
    LocalClusterStartError,
};
pub use core_node::*;
pub use dreamvm_distribution::topology::{DEFAULT_WORKER_FANOUT_K, HubRole, TopologyPolicy};
pub use embedded::VmNodeExt;
pub use epmd::{EpmdLease, EpmdOwnership, EpmdStartError, EpmdStrategy};
pub use link_fault::{LinkFaultController, LinkFaultMode};
pub use vm_hooks::{
    BootNode, BoundNode, NodeBringup, NodeStartError, NodeStartOptions, NodeVmHooks,
    NodeVmIdentity, NodeVmParts, PreparedNode, StartedNode,
};

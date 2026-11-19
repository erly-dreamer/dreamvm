//! Runtime coordination for Erlang distribution.
//!
//! [`DreamNode`] owns one distributed node's identity, listener, peer
//! connections, and routing lifecycle. It connects the distribution transport
//! to DREAM's process table: incoming messages enter local mailboxes, incoming
//! signals enter local signal queues, and local exits are propagated to remote
//! links and monitors.
//!
//! Most application authors do not use this crate directly. The application
//! API called `Node` is provided by `dreamvm-native` and is obtained from
//! `Vm::node()`. `dreamvm-node` is for runtime integrations that also own the
//! scheduler drive loop, process table, and distribution inbox. The stock
//! `dreamvm` executable is currently that integration.
//!
//! # Example
//!
//! Constructing a coordinator performs no network I/O. Listening, connecting,
//! accepting, and polling are explicit asynchronous operations.
//!
//! ```
//! use std::sync::Arc;
//!
//! use dreamvm_atom_table::AtomTable;
//! use dreamvm_node::DreamNode;
//! use erly_symbols::NodeName;
//!
//! let atoms = Arc::new(AtomTable::default());
//! let name = NodeName::parse("example@localhost").expect("valid node name");
//! let node = DreamNode::start(name, "secret", atoms)?;
//! assert_eq!(node.local_name().as_str(), "example@localhost");
//! assert_eq!(node.connection_count(), 0);
//! # Ok::<(), dreamvm_node::NodeCoordError>(())
//! ```
//!
//! A runtime that wants to host EPMD can own that service explicitly. Port zero
//! creates a private instance on an OS-assigned port:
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
//! // Pass epmd.address() to each DreamNode which shares this service.
//! epmd.shutdown().await;
//! # Ok(())
//! # }
//! ```
//!
//! # Runtime contract
//!
//! A runtime integration is responsible for:
//!
//! - composing the configured node and EPMD lease in a
//!   [`DistributionRuntime`], which owns inbound listener tasks and ordered
//!   network teardown;
//! - calling [`DreamNode::drive_scheduler_once`] between scheduler batches to
//!   route outbound work, service peer traffic and ticks, and publish inbound
//!   work to the scheduler. The step keeps a full quiet-peer wait only while
//!   the scheduler is idle, and otherwise bounds it at the poll boundary by
//!   runnable work, pollable traps, and the nearest timer;
//! - draining the scheduler between [`DistributionRuntime::begin_shutdown`]
//!   and [`DistributionRuntime::finish_shutdown`].
//!
//! [`DreamNode`] supports EPMD discovery, a fixed-port EPMD bypass, custom
//! `epmd_module` callbacks, TLS distribution, visible and hidden peers, and
//! reconnect backoff. It uses Tokio for network operations. OTP compatibility
//! is covered by live round trips against the repository's pinned OTP version.

mod cluster;
pub mod core_node;
mod driver;
mod embed;
mod epmd;
mod epmd_dispatch;
mod error;
mod link_fault;
mod listener;
mod node;
mod runtime;

mod selected_publication;
mod vm_cookies;
mod worker_bridge;

pub use cluster::{
    LocalCluster, LocalClusterConfig, LocalClusterMemberError, LocalClusterStartError,
};
pub use core_node::{
    CoreDistributionRuntime, CoreDreamNode, CoreMonitorNodesOpts, CoreNodeDownCause, CoreNodeError,
    CoreNodeTypeOpt, CoreNodesKind, CorePeerDirection, CorePeerHandle, CoreTlsConfig,
    CoreTlsVerifyMode,
};
pub use embed::{BeamBootErrorNodeExt, NamedNodeBootError, NamedNodeConfig, VmConfigNodeExt};
pub use epmd::{EpmdLease, EpmdOwnership, EpmdStartError, EpmdStrategy};
pub use error::NodeCoordError;
pub use listener::{InboundListenerEvent, InboundListenerTask};
pub use node::{
    DreamNode, InboundAcceptor, InboundAcceptorReattachError, PeerDirection, SeedDialOutcome,
};
pub use runtime::{
    DistributionRuntime, DistributionWorkerDrainError, DistributionWorkerRuntimeBindError,
};
pub use vm_cookies::VmCookieResolver;
#[doc(hidden)]
pub use worker_bridge::{
    DistributionWorkerBridge, DistributionWorkerEndpoint, DistributionWorkerEndpointDrive,
    DistributionWorkerEndpointError, DistributionWorkerGeneration, DistributionWorkerTransition,
    DistributionWorkerTransitionError, DistributionWorkerTransitionOutcome,
};

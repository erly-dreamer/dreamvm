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
//! `Dream::node()`. `dreamvm-node` is for runtime integrations that also own the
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
//!
//! let atoms = Arc::new(AtomTable::default());
//! let node = DreamNode::start("example@localhost", "secret", atoms)?;
//! assert_eq!(node.local_name().as_str(), "example@localhost");
//! assert_eq!(node.connection_count(), 0);
//! # Ok::<(), dreamvm_node::NodeCoordError>(())
//! ```
//!
//! # Runtime contract
//!
//! A runtime integration is responsible for:
//!
//! - calling [`DreamNode::listen`] and driving inbound accepts when the node
//!   should be discoverable;
//! - calling [`DreamNode::poll_all`] often enough to service peer traffic and
//!   distribution ticks;
//! - draining the distribution inbox through the scheduler; and
//! - coordinating process exit, peer disconnect, and shutdown.
//!
//! [`DreamNode`] supports EPMD discovery, a fixed-port EPMD bypass, custom
//! `epmd_module` callbacks, TLS distribution, visible and hidden peers, and
//! reconnect backoff. It uses Tokio for network operations. OTP compatibility
//! is covered by live round trips against the repository's pinned OTP version.

mod epmd_dispatch;
mod error;
mod node;

pub use error::NodeCoordError;
pub use node::{DreamNode, InboundAcceptor, PeerDirection, SeedDialOutcome};

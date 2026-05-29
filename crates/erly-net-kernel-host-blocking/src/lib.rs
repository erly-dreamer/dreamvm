//! `net_kernel` query host for `erly-node-blocking`.
//!
//! [`NetKernelHost`] processes [`NodeEvent::NetKernelQuery`](erly_node_blocking::NodeEvent::NetKernelQuery) events from the
//! consumer's drive loop and surfaces them as typed [`NetKernelEvent`] values.
//! The node (configured with [`NetKernelStrategy::Participate`](erly_node_blocking::NetKernelStrategy::Participate)) handles the
//! actual wire replies; this crate provides the consumer with a typed view of
//! each query for observability, logging, or custom post-processing.
//!
//! # Drive loop
//!
//! ```ignore
//! use erly_net_kernel_host_blocking::NetKernelHost;
//! use erly_node_blocking::{NetKernelStrategy, NodeConfig};
//!
//! let config = NodeConfig {
//!     net_kernel_strategy: NetKernelStrategy::Participate,
//!     ..NodeConfig::default()
//! };
//! let mut node = Node::start_no_epmd(config)?;
//! let host = NetKernelHost::new();
//!
//! loop {
//!     let events = node.poll(timeout);
//!     for nk_event in host.handle_node_events(&events) {
//!         match nk_event {
//!             NetKernelEvent::Nodes { from } => { /* logged */ }
//!             NetKernelEvent::GetStatus { from } => { /* logged */ }
//!             NetKernelEvent::Other { from, .. } => {}
//!         }
//!     }
//! }
//! ```
//!
//! Layer 8 per `crates/xtask/src/main.rs::layer_map`. Depends on
//! `erly-node-blocking` (layer 7). See
//! `docs/crates/erly-net-kernel-host-blocking.md` for full scope.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod error;
mod host;

pub use error::NetKernelHostError;
pub use host::{NetKernelEvent, NetKernelHost};

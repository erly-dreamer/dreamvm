//! Blocking-runtime bridge for `erly-global-host-core`.
//!
//! `erly-global-host-blocking` is a thin convenience layer that re-exports
//! [`erly_global_host_core::GlobalHost`] and [`GlobalHostError`] for consumers
//! pairing the host with `erly-node-blocking`. All registry logic lives in
//! `erly-global-host-core` (substrate-generic, sans-io); this crate exists so
//! a consumer that already depends on `erly-node-blocking` can pull the host
//! family from one crate name.
//!
//! ## Usage sketch
//!
//! ```ignore
//! use erly_global_host_blocking::{GlobalHost, GlobalHostError};
//! use erly_node_blocking::{Node, NodeConfig};
//! use erly_etf::Term;
//!
//! let mut node = Node::start_no_epmd(config)?;
//! let mut global = GlobalHost::new();
//!
//! // Register a live local pid; the host queries the node for liveness.
//! let pid = node.local_pid();
//! let _mb = node.subscribe(pid.clone())?;
//! let name = Term::Atom(erly_symbols::Atom::from_utf8(b"my_service")?);
//! global.register_name(name.clone(), pid, &node)?;
//!
//! // Look up / send by name; routing uses the node's is_local_pid.
//! if let Some(_found) = global.whereis_name(&node, &name) {
//!     global.send(&mut node, &name, Term::Atom(erly_symbols::Atom::from_utf8(b"ping")?))?;
//! }
//! ```
//!
//! See `docs/crates/erly-global-host-blocking.md` for full scope. The crate
//! ships no concrete-Node wrapper logic: every method on [`GlobalHost`]
//! already accepts `&S: NodeSubstrate` (or `&mut S`), and the blocking
//! `erly_node_blocking::Node` implements that trait directly (ADR 0034), so
//! no bridge helpers are needed.
//!
//! Layer 8 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG
//! (ADR 0009): depends on `erly-global-host-core` (8) and
//! `erly-node-blocking` (7).

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub use erly_global_host_core::GlobalHost;
pub use erly_global_host_core::GlobalHostError as CoreError;

/// `GlobalHostError` specialised to the blocking node's substrate error,
/// mirroring the tokio sibling's concrete alias so consumers can pattern-
/// match without naming the substrate error type explicitly.
pub type GlobalHostError = CoreError<erly_node_blocking::NodeError>;

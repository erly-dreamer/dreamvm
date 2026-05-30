//! Local `global` name registry, generic over the
//! [`NodeSubstrate`](erly_node_substrate::NodeSubstrate) seam (ADR 0034).
//!
//! [`GlobalHost`] maintains a local name registry in the style of OTP's
//! `global` module. It supports `register_name`, `unregister_name`,
//! `whereis_name`, and `send` on the local node. The host is a pure registry
//! that queries the substrate only for pid liveness and local/remote routing,
//! so the same logic serves `erly-node-blocking`, `erly-node-tokio`, and a
//! bring-your-own cooperative scheduler (e.g. DREAM).
//!
//! # Local-only limitation
//!
//! The full OTP `global` protocol maintains a cluster-wide registry via a
//! distributed lock-set protocol (`new_nodes`, `lock_set`, `async_del_name`,
//! name-collision resolution). This crate implements the local-node surface
//! only: it does not participate in the cluster-wide protocol, and remote
//! registrations are not visible.
//!
//! See `docs/crates/erly-global-host-blocking.md` Out-of-scope for the
//! engineering reasons and deferred trigger.
//!
//! # Node config: GlobalStrategy
//!
//! On the concrete blocking `Node` (`erly-node-blocking`), the `global`
//! protocol handshake messages that peers send (`global:sync`) are answered by
//! the node's configured `GlobalStrategy`, not by this host (the local registry
//! is not cluster-visible). The node should be configured with
//! `GlobalStrategy::HonestStub` (the default) so peer `global:sync` requests are
//! replied to with "no names", which is truthful for a local-only registry.
//! Alternatively, configure `GlobalStrategy::Refuse` to decline cluster
//! participation entirely.
//!
//! # Drive loop
//!
//! ```ignore
//! use erly_global_host_blocking::GlobalHost;
//!
//! let mut node = Node::start_no_epmd(config)?;
//! let mut global = GlobalHost::new();
//!
//! // Register a local pid. Names are arbitrary terms; wrap an atom in
//! // Term::Atom.
//! let name = Term::Atom(atom("my_service"));
//! let pid = node.local_pid();
//! node.subscribe(pid.clone());
//! global.register_name(name, pid, &node)?;
//!
//! // Look up / send by name; the host queries the node for pid liveness.
//! if let Some(found) = global.whereis_name(&node, &name) {
//!     global.send(&mut node, &name, Term::Atom(atom("ping")))?;
//!     let _ = found;
//! }
//! ```
//!
//! Layer 8 per `crates/xtask/src/main.rs::layer_map`. Generic over
//! `erly-node-substrate` (layer 6); depends on `erly-node-blocking` (layer 7)
//! only in tests. See `docs/crates/erly-global-host-blocking.md` for full scope.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod error;
mod host;

pub use error::GlobalHostError;
pub use host::GlobalHost;

//! Local `global` name registry hosted by `erly-node-blocking`.
//!
//! [`GlobalHost`] maintains a local name registry in the style of OTP's
//! `global` module. It supports `register_name`, `unregister_name`,
//! `whereis_name`, and `send` on the local node.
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
//! [`GlobalHost`] also handles the `global` protocol handshake messages that
//! arrive via `NodeEvent::GlobalProtocol`. The node should be configured with
//! [`GlobalStrategy::HonestStub`](erly_node_blocking::GlobalStrategy::HonestStub) (the default) so that peer `global:sync`
//! requests are replied to with "no names", which is truthful for a local-only
//! registry. Alternatively, configure [`GlobalStrategy::Refuse`](erly_node_blocking::GlobalStrategy::Refuse) to decline
//! cluster participation entirely.
//!
//! Do NOT configure [`GlobalStrategy::Custom`](erly_node_blocking::GlobalStrategy::Custom) alongside `GlobalHost` unless
//! you understand the interaction: `GlobalHost::handle_node_events` will
//! shadow any `GlobalProtocol` events already handled by a `Custom` strategy.
//!
//! # Drive loop
//!
//! ```ignore
//! use erly_global_host_blocking::GlobalHost;
//!
//! let mut node = Node::start_no_epmd(config)?;
//! let mut global = GlobalHost::with_node(&mut node)?;
//!
//! // Register a local pid. Names are arbitrary terms; wrap an atom in
//! // Term::Atom.
//! let name = Term::Atom(atom("my_service"));
//! let pid = node.local_pid();
//! node.subscribe(pid.clone());
//! global.register_name(name, pid, &node)?;
//!
//! loop {
//!     let events = node.poll(timeout);
//!     global.handle_node_events(&events, &mut node)?;
//! }
//! ```
//!
//! Layer 8 per `crates/xtask/src/main.rs::layer_map`. Depends on
//! `erly-node-blocking` (layer 7). See
//! `docs/crates/erly-global-host-blocking.md` for full scope.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod error;
mod host;

pub use error::GlobalHostError;
pub use host::GlobalHost;

//! Tokio-runtime bridge for `erly-global-host-core`.
//!
//! `erly-global-host-tokio` is a thin convenience layer that wraps
//! [`erly_global_host_core::GlobalHost`] with async methods taking
//! `&erly_node_tokio::Node`. The bridge acquires a
//! [`NodeSubstrateGuard`](erly_node_tokio::NodeSubstrateGuard) via
//! `Node::substrate().await` and dispatches into the substrate-generic core;
//! all registry logic lives in `erly-global-host-core`.
//!
//! ## Usage sketch
//!
//! ```ignore
//! use erly_global_host_tokio::GlobalHost;
//! use erly_node_tokio::{Node, NodeConfig};
//! use erly_etf::Term;
//! use erly_symbols::Atom;
//!
//! let node = Node::new(NodeConfig::default())?;
//! let mut global = GlobalHost::new();
//!
//! let (pid, _mb) = node.spawn_local(opts).await;
//! let name = Term::Atom(Atom::from_utf8(b"my_service")?);
//! global.register_name(&node, name.clone(), pid).await?;
//!
//! if let Some(_found) = global.whereis_name(&node, &name).await {
//!     global.send(&node, &name, Term::Atom(Atom::from_utf8(b"ping")?)).await?;
//! }
//! ```
//!
//! See `docs/crates/erly-global-host-tokio.md` for full scope.
//!
//! Layer 8 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG
//! (ADR 0009): depends on `erly-global-host-core` (8) and
//! `erly-node-tokio` (7).

#![forbid(unsafe_code)]
#![warn(missing_docs)]

use erly_etf::Term;
use erly_node_tokio::{Node, NodeError};
use erly_symbols::Pid;

pub use erly_global_host_core::GlobalHostError as CoreError;

/// `GlobalHostError` specialised to the tokio node's substrate error.
pub type GlobalHostError = CoreError<NodeError>;

/// A local `global` name registry hosted by a tokio [`Node`].
///
/// This is a thin async wrapper over [`erly_global_host_core::GlobalHost`].
/// Each method that touches the substrate (`register_name`, `whereis_name`,
/// `send`) acquires a [`NodeSubstrateGuard`](erly_node_tokio::NodeSubstrateGuard)
/// via `Node::substrate().await`, dispatches into the substrate-generic core,
/// and returns. The guard is held for the duration of the synchronous core
/// call only.
///
/// `unregister_name`, `registered_names`, and `registered_count` are pure
/// registry operations and do not take the node lock.
///
/// The OTP-faithful surface matches the blocking sibling: names are arbitrary
/// `Term` (atoms, tuples, integers, ...); `register_name` overwrites a stale
/// entry whose local pid is dead (OTP `where/1` semantics); `unregister_name`
/// is idempotent; `send` returns `NotRegistered` for an absent name or a dead
/// local pid; `new_allowing_multi_name` opts into the OTP
/// `global_multi_name_action = allow` escape hatch.
///
/// # OTP reference
///
/// See [`erly_global_host_core::GlobalHost`].
#[derive(Debug, Default)]
pub struct GlobalHost {
    core: erly_global_host_core::GlobalHost,
}

impl GlobalHost {
    /// Create a new `GlobalHost` with OTP-default duplicate-name behavior.
    ///
    /// See [`erly_global_host_core::GlobalHost::new`].
    pub fn new() -> Self {
        Self {
            core: erly_global_host_core::GlobalHost::new(),
        }
    }

    /// Create a new `GlobalHost` permitting one pid to hold multiple names.
    ///
    /// See [`erly_global_host_core::GlobalHost::new_allowing_multi_name`].
    pub fn new_allowing_multi_name() -> Self {
        Self {
            core: erly_global_host_core::GlobalHost::new_allowing_multi_name(),
        }
    }

    /// Register `name` -> `pid` in the local registry.
    ///
    /// See [`erly_global_host_core::GlobalHost::register_name`] for semantics
    /// (liveness-aware overwrite of stale entries, `PidAlreadyRegistered`,
    /// idempotent semantics).
    pub async fn register_name(
        &mut self,
        node: &Node,
        name: Term,
        pid: Pid,
    ) -> Result<(), GlobalHostError> {
        let guard = node.substrate().await;
        self.core.register_name(name, pid, &guard)
    }

    /// Remove the registration for `name`.
    ///
    /// Idempotent (a no-op for unknown names), matching OTP
    /// `global:unregister_name/1`. Takes no node lock: it is a pure registry
    /// mutation. See [`erly_global_host_core::GlobalHost::unregister_name`].
    pub fn unregister_name(&mut self, name: &Term) {
        self.core.unregister_name(name);
    }

    /// Look up the pid registered under `name`, applying a liveness check for
    /// local pids.
    ///
    /// See [`erly_global_host_core::GlobalHost::whereis_name`].
    pub async fn whereis_name(&self, node: &Node, name: &Term) -> Option<Pid> {
        let guard = node.substrate().await;
        self.core.whereis_name(&guard, name)
    }

    /// Send `message` to the pid registered under `name`.
    ///
    /// See [`erly_global_host_core::GlobalHost::send`].
    pub async fn send(
        &self,
        node: &Node,
        name: &Term,
        message: Term,
    ) -> Result<(), GlobalHostError> {
        let mut guard = node.substrate().await;
        self.core.send(&mut guard, name, message)
    }

    /// Return the number of locally-registered names.
    ///
    /// See [`erly_global_host_core::GlobalHost::registered_count`].
    pub fn registered_count(&self) -> usize {
        self.core.registered_count()
    }

    /// Return all locally-registered names.
    ///
    /// See [`erly_global_host_core::GlobalHost::registered_names`].
    pub fn registered_names(&self) -> Vec<Term> {
        self.core.registered_names()
    }
}

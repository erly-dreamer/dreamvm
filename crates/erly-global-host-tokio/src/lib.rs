//! Use the erly `global` name registry host with a tokio-driven
//! [`erly_node_tokio::Node`].
//!
//! [`GlobalHost`] is a thin async wrapper over
//! [`erly_global_host_core::GlobalHost`]. Each method that touches the
//! substrate (`register_name`, `whereis_name`, `send`) acquires a
//! [`NodeSubstrateGuard`](erly_node_tokio::NodeSubstrateGuard) via
//! `Node::substrate().await`, dispatches into the substrate-generic core, and
//! returns; the guard is held only for the synchronous core call. All registry
//! logic lives in `erly-global-host-core`.
//!
//! ## Quick start
//!
//! The host needs a live local pid to register. `Node::spawn_local` allocates
//! one with a subscribed mailbox so the liveness check passes.
//!
//! ```no_run
//! use erly_etf::Term;
//! use erly_global_host_tokio::GlobalHost;
//! use erly_node_tokio::{MailboxOptions, Node, NodeConfig};
//! use erly_symbols::Atom;
//!
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! let node = Node::new(NodeConfig::default())?;
//! let mut global = GlobalHost::new();
//!
//! // Spawn a live local pid so the liveness check passes.
//! let (pid, _mb) = node.spawn_local(MailboxOptions::default()).await;
//!
//! let name = Term::Atom(Atom::known("my_service"));
//! global.register_name(&node, name.clone(), pid.clone()).await?;
//!
//! // Resolve the name back to a pid (None once the holder is no longer alive).
//! assert_eq!(global.whereis_name(&node, &name).await, Some(pid.clone()));
//!
//! // Send by name; routing uses the node's local-pid check. The recipient pid
//! // comes back, as it does from OTP `global:send/2`.
//! let recipient = global.send(&node, &name, Term::Atom(Atom::known("ping"))).await?;
//! assert_eq!(recipient, pid);
//! # Ok(())
//! # }
//! ```
//!
//! ## Background
//!
//! OTP's `global` module keeps a name-to-pid registry so processes can address
//! each other by name (`logger`, `sup`, ...) rather than by raw pid.
//! `erly-global-host-core` implements the local-node slice of that registry,
//! generic over a `NodeSubstrate`; this crate pairs it with the tokio node.
//! See the core crate for the registry semantics and the local-node-only
//! limitation.
//!
//! ## Main entry points
//!
//! - [`GlobalHost`] - the registry handle. Construct with [`GlobalHost::new`]
//!   (OTP default: one pid holds at most one name) or
//!   [`GlobalHost::new_allowing_multi_name`] (OTP
//!   `global_multi_name_action = allow`).
//! - [`GlobalHostError`] - typed errors from `register_name` and `send`,
//!   specialised to `erly_node_tokio::NodeError` here.
//!
//! ## Related crates
//!
//! - `erly-global-host-core` - the substrate-generic host; all registry logic
//!   lives here.
//! - `erly-global-host-blocking` - the blocking sibling over
//!   `erly-node-blocking`.
//! - `erly-global` - the client-side codec for querying a *remote* BEAM node's
//!   `global` module.
//! - `erly-node-tokio` - the tokio node whose substrate this bridge pairs with.
//!
//! ## Runtime stance and limitations
//!
//! Tokio. Each substrate-touching method awaits the node's substrate guard,
//! runs a synchronous core call, and returns; the guard is dropped at the end
//! of the call. The public async surface is cancellation-safe: dropping a
//! future leaves the host state consistent, because the core call is
//! synchronous and either runs to completion or not at all.
//!
//! This crate is a thin bridge. The registry surface and limitations are
//! exactly those of `erly-global-host-core`: `whereis_name` resolves only
//! names registered on this host and `send` delivers only to locally-
//! registered pids. Names held by dead local pids are filtered on the read
//! path and overwritten on a subsequent `register_name`, but
//! `registered_names` still includes a stale entry until then.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

use erly_etf::Term;
use erly_node_tokio::{Node, NodeError};
use erly_symbols::Pid;

pub use erly_global_host_core::GlobalHostError as CoreError;

/// `GlobalHostError` specialised to the tokio node's substrate error.
///
/// Callers pattern-matching the registry variants (`AlreadyRegistered`,
/// `NotRegistered`, `PidAlreadyRegistered`) do not need to name
/// `erly_node_tokio::NodeError` directly; it appears only as the source of the
/// `Substrate` variant.
pub type GlobalHostError = CoreError<NodeError>;

/// A local `global` name registry hosted by a tokio [`Node`].
///
/// This is a thin async wrapper over [`erly_global_host_core::GlobalHost`].
/// Each method that touches the substrate (`register_name`, `whereis_name`,
/// `send`) acquires a [`NodeSubstrateGuard`](erly_node_tokio::NodeSubstrateGuard)
/// via `Node::substrate().await`, dispatches into the substrate-generic core,
/// and returns. The guard is held only for the synchronous core call.
///
/// `unregister_name`, `registered_names`, and `registered_count` are pure
/// registry operations and take no node lock.
///
/// The surface matches the blocking sibling: names are arbitrary [`Term`]
/// values (atoms, tuples, integers, ...); `register_name` overwrites a stale
/// entry whose local pid is dead (OTP `where/1` semantics); `unregister_name`
/// is idempotent; `send` returns `NotRegistered` for an absent name or a dead
/// local pid; `new_allowing_multi_name` opts into the OTP
/// `global_multi_name_action = allow` escape hatch.
///
/// See [`erly_global_host_core::GlobalHost`] for the full registry semantics.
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
    /// See [`erly_global_host_core::GlobalHost::register_name`] for the full
    /// semantics (liveness-aware overwrite of stale entries,
    /// `AlreadyRegistered`, `PidAlreadyRegistered`).
    ///
    /// # Errors
    ///
    /// Returns [`GlobalHostError`], delegated from the core: `AlreadyRegistered`
    /// if the name is held by a live pid, `PidAlreadyRegistered` if the pid
    /// already holds a different name and this host rejects multi-name
    /// registrations, or `Substrate` if the liveness query fails.
    pub async fn register_name(
        &mut self,
        node: &Node,
        name: Term,
        pid: Pid,
    ) -> Result<(), GlobalHostError> {
        let sub = node.substrate().await;
        self.core.register_name(name, pid, &sub)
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
        let sub = node.substrate().await;
        self.core.whereis_name(&sub, name)
    }

    /// Send `message` to the pid registered under `name`, returning that pid.
    ///
    /// The returned pid is the recipient, matching OTP `global:send/2`.
    /// See [`erly_global_host_core::GlobalHost::send`].
    ///
    /// # Errors
    ///
    /// Returns [`GlobalHostError`], delegated from the core: `NotRegistered` if
    /// the name is absent or its registered local pid is dead, or `Substrate`
    /// if message delivery fails.
    pub async fn send(
        &self,
        node: &Node,
        name: &Term,
        message: Term,
    ) -> Result<Pid, GlobalHostError> {
        let mut sub = node.substrate().await;
        self.core.send(&mut sub, name, message)
    }

    /// Return the number of locally-registered names.
    ///
    /// Counts raw entries, including any whose local pid has since died but has
    /// not yet been overwritten or unregistered. See
    /// [`erly_global_host_core::GlobalHost::registered_count`].
    pub fn registered_count(&self) -> usize {
        self.core.registered_count()
    }

    /// Return all locally-registered names.
    ///
    /// Returns raw entries, including any whose local pid has since died.
    /// Filter through [`whereis_name`](Self::whereis_name) for a liveness-
    /// checked view. See
    /// [`erly_global_host_core::GlobalHost::registered_names`].
    pub fn registered_names(&self) -> Vec<Term> {
        self.core.registered_names()
    }
}

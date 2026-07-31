//! Use the erly `global` name registry host with a tokio-driven
//! [`erly_node_tokio::Node`].
//!
//! [`GlobalHost`] is a thin async wrapper over
//! [`erly_global_host_core::GlobalHost`]. Each method that touches the
//! substrate (`register_name`, `unregister_name`, `whereis_name`, `send`)
//! acquires a [`NodeSubstrateGuard`](erly_node_tokio::NodeSubstrateGuard) via
//! `Node::substrate().await`, dispatches into the substrate-generic core, and
//! returns; the guard is held only for the synchronous core call. All registry
//! logic lives in `erly-global-host-core`.
//!
//! ## Quick start
//!
//! The host allocates its own pid and mailbox from the node; a registered
//! process needs a live local pid of its own (`Node::spawn_local` allocates
//! one with a subscribed mailbox so the liveness check passes). Drain the
//! host's mailbox from the drive loop so a registered process's exit frees
//! its name.
//!
//! ```no_run
//! use erly_etf::Term;
//! use erly_global_host_tokio::GlobalHost;
//! use erly_node_tokio::{MailboxOptions, Node, NodeConfig};
//! use erly_symbols::Atom;
//!
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! let node = Node::new(NodeConfig::default())?;
//! let mut global = GlobalHost::with_node(&node).await?;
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
//!
//! // Drive loop: a registered process's exit arrives on the host's mailbox
//! // as a monitor down; feeding it to the host deletes the registration.
//! loop {
//!     match global.mailbox().recv().await {
//!         Ok(event) => global.handle_mailbox_event(event),
//!         Err(_closed) => break,
//!     }
//! }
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
//! - [`GlobalHost`] - the registry handle. Construct with
//!   [`GlobalHost::with_node`] (the node spawns the host's pid and mailbox)
//!   or [`GlobalHost::with_pid`] (bind to a pid and mailbox the caller
//!   already owns, so the registry's `DOWN`s land in a mailbox the drive
//!   loop already selects on). Each has an `..._allowing_multi_name`
//!   counterpart for OTP `global_multi_name_action = allow`; the plain form
//!   is OTP's default of one name per pid.
//! - [`GlobalHost::handle_mailbox_event`] - feeds one drained
//!   [`MailboxEvent`] into the host, so a
//!   registered process's exit deletes its registration.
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
//! registered pids. A registered local process's exit deletes its
//! registration only as promptly as the caller pumps
//! [`GlobalHost::handle_mailbox_event`]; until then -- and permanently for a
//! pid that was already dead when registered -- the entry is filtered on the
//! read path and overwritten on a subsequent `register_name`, while
//! `registered_names` still reports it.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

use erly_node_substrate::SubstrateEvent;

// Re-exported at the root: each appears in this crate's public
// `register_name` / `handle_mailbox_event` / `mailbox` surface, so a
// consumer must be able to name it without depending on `erly-etf`,
// `erly-node-tokio` or `erly-symbols` directly.
pub use erly_etf::Term;
pub use erly_node_tokio::{AsyncMailbox, MailboxEvent, Node, NodeError};
pub use erly_symbols::Pid;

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
/// Each method that touches the substrate (`register_name`,
/// `unregister_name`, `whereis_name`, `send`) acquires a
/// [`NodeSubstrateGuard`](erly_node_tokio::NodeSubstrateGuard)
/// via `Node::substrate().await`, dispatches into the substrate-generic core,
/// and returns. The guard is held only for the synchronous core call.
///
/// `handle_mailbox_event`, `registered_names`, and `registered_count` are pure
/// registry operations and take no node lock.
///
/// The surface matches the blocking sibling: names are arbitrary [`Term`]
/// values (atoms, tuples, integers, ...); `register_name` monitors a local pid
/// and overwrites a stale entry whose local pid is dead (OTP `where/1`
/// semantics); `unregister_name` is idempotent; `send` returns
/// `NotRegistered` for an absent name or a dead local pid;
/// `with_node_allowing_multi_name` opts into the OTP
/// `global_multi_name_action = allow` escape hatch.
///
/// See [`erly_global_host_core::GlobalHost`] for the full registry semantics.
pub struct GlobalHost {
    core: erly_global_host_core::GlobalHost<AsyncMailbox>,
}

impl GlobalHost {
    /// Create a new `GlobalHost` with OTP-default duplicate-name behavior.
    ///
    /// Spawns the host's own local pid and mailbox on `node`, so the monitors
    /// taken by [`register_name`](Self::register_name) have somewhere to
    /// deliver their `DOWN`. See
    /// [`erly_global_host_core::GlobalHost::with_substrate`].
    ///
    /// # Errors
    ///
    /// Returns `Substrate` if spawning the host's own pid fails.
    pub async fn with_node(node: &Node) -> Result<Self, GlobalHostError> {
        let mut sub = node.substrate().await;
        Ok(Self {
            core: erly_global_host_core::GlobalHost::with_substrate(&mut sub)?,
        })
    }

    /// Create a new `GlobalHost` permitting one pid to hold multiple names.
    ///
    /// See
    /// [`erly_global_host_core::GlobalHost::with_substrate_allowing_multi_name`].
    ///
    /// # Errors
    ///
    /// Returns `Substrate` if spawning the host's own pid fails.
    pub async fn with_node_allowing_multi_name(node: &Node) -> Result<Self, GlobalHostError> {
        let mut sub = node.substrate().await;
        Ok(Self {
            core: erly_global_host_core::GlobalHost::with_substrate_allowing_multi_name(&mut sub)?,
        })
    }

    /// Create a `GlobalHost` around a **pre-minted** self pid + mailbox.
    ///
    /// The counterpart of [`with_node`](Self::with_node) for a caller that
    /// already owns the process the registry should run as -- a pid from an
    /// earlier `Node::spawn_local` whose mailbox the caller's drive loop
    /// already selects on, so the registry's `DOWN`s land in that one mailbox
    /// rather than a second one.
    ///
    /// `self_pid` is the `from` of every monitor the host takes, so it must be
    /// the pid whose mailbox actually receives those `DOWN`s, and `mailbox`
    /// must be that pid's mailbox. See
    /// [`erly_global_host_core::GlobalHost::with_pid`].
    ///
    /// Takes no `Node` and is not `async`: nothing is allocated from the
    /// substrate, so there is no guard to acquire and no `Substrate` error to
    /// surface.
    pub fn with_pid(self_pid: Pid, mailbox: AsyncMailbox) -> Self {
        Self {
            core: erly_global_host_core::GlobalHost::with_pid(self_pid, mailbox),
        }
    }

    /// Create a `GlobalHost` around a pre-minted self pid + mailbox that
    /// permits one pid to hold multiple names.
    ///
    /// [`with_pid`](Self::with_pid) with the OTP
    /// `global_multi_name_action = allow` escape hatch. See
    /// [`erly_global_host_core::GlobalHost::with_pid_allowing_multi_name`].
    pub fn with_pid_allowing_multi_name(self_pid: Pid, mailbox: AsyncMailbox) -> Self {
        Self {
            core: erly_global_host_core::GlobalHost::with_pid_allowing_multi_name(
                self_pid, mailbox,
            ),
        }
    }

    /// The host's own local pid -- the `from` of every monitor it takes.
    pub fn self_pid(&self) -> &Pid {
        self.core.self_pid()
    }

    /// The host's own async mailbox, where its monitor downs are delivered.
    ///
    /// Drain it in the drive loop and feed each event to
    /// [`handle_mailbox_event`](Self::handle_mailbox_event).
    pub fn mailbox(&mut self) -> &mut AsyncMailbox {
        self.core.mailbox()
    }

    /// Feed one drained [`MailboxEvent`] into the host.
    ///
    /// The host's mailbox carries the monitor downs for the local pids it
    /// registered. Lifting the concrete event to a [`SubstrateEvent`] and
    /// dispatching it to the core is what turns a registered process's exit
    /// into a deleted registration -- OTP's `del_name/2`
    /// (`global.erl:1652-1656`).
    ///
    /// Takes no `Node` and is not `async`: deleting a registration in
    /// response to a fired monitor touches no substrate operation, so there
    /// is no guard to acquire. Nothing is returned, and nothing can fail;
    /// events the host has no use for are ignored.
    ///
    /// Peer connect/disconnect is not relevant to this host. The local-node
    /// registry holds no cross-node state, so there is no `handle_node_event`
    /// sibling here -- unlike the `pg` host, whose overlay tracks peers.
    pub fn handle_mailbox_event(&mut self, event: MailboxEvent) {
        self.core.handle_event(SubstrateEvent::from(event));
    }

    /// Register `name` -> `pid` in the local registry, monitoring a local pid.
    ///
    /// See [`erly_global_host_core::GlobalHost::register_name`] for the full
    /// semantics (liveness-aware overwrite of stale entries, the monitor taken
    /// on a local pid, `AlreadyRegistered`, `PidAlreadyRegistered`).
    ///
    /// # Errors
    ///
    /// Returns [`GlobalHostError`], delegated from the core: `AlreadyRegistered`
    /// if the name is held by a live pid, `PidAlreadyRegistered` if the pid
    /// already holds a different name and this host rejects multi-name
    /// registrations, or `Substrate` if the monitor call fails.
    pub async fn register_name(
        &mut self,
        node: &Node,
        name: Term,
        pid: Pid,
    ) -> Result<(), GlobalHostError> {
        let mut sub = node.substrate().await;
        self.core.register_name(&mut sub, name, pid)
    }

    /// Remove the registration for `name`, releasing its monitor.
    ///
    /// Idempotent (a no-op for unknown names), matching OTP
    /// `global:unregister_name/1`. Takes the node lock only to drop the
    /// monitor taken at registration. See
    /// [`erly_global_host_core::GlobalHost::unregister_name`].
    pub async fn unregister_name(&mut self, node: &Node, name: &Term) {
        let mut sub = node.substrate().await;
        self.core.unregister_name(&mut sub, name);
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
    /// Counts raw entries, including any whose local pid has since died but
    /// whose monitor down has not yet been pumped through
    /// [`handle_mailbox_event`](Self::handle_mailbox_event). See
    /// [`erly_global_host_core::GlobalHost::registered_count`].
    pub fn registered_count(&self) -> usize {
        self.core.registered_count()
    }

    /// Return all locally-registered names.
    ///
    /// Returns raw entries, on the same terms as
    /// [`registered_count`](Self::registered_count). Filter through
    /// [`whereis_name`](Self::whereis_name) for a liveness-checked view. See
    /// [`erly_global_host_core::GlobalHost::registered_names`].
    pub fn registered_names(&self) -> Vec<Term> {
        self.core.registered_names()
    }
}

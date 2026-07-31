//! Use the erly `global` name registry host with a blocking
//! `erly-node-blocking` node.
//!
//! This crate pins [`GlobalHost`] from `erly-global-host-core` to the
//! blocking node's mailbox type, specialises [`GlobalHostError`] to the
//! blocking node's substrate error, and supplies the one driver helper the
//! host's drive loop needs. The blocking `Node` implements the
//! `NodeSubstrate` trait directly, so every registry method takes `&node`
//! (or `&mut node`) with no wrapper in between.
//!
//! ## Quick start
//!
//! The host allocates its own pid and mailbox from the node; a registered
//! process needs a live local pid of its own (`Node::local_pid` allocates
//! one and `Node::subscribe` gives it a mailbox so the liveness check
//! passes). Drain the host's mailbox from the poll loop so a registered
//! process's exit frees its name.
//!
//! ```ignore
//! use std::time::Duration;
//! use erly_etf::Term;
//! use erly_global_host_blocking::{GlobalHost, handle_mailbox_event};
//! use erly_node_blocking::Node;
//! use erly_symbols::Atom;
//!
//! let mut node = Node::start_no_epmd(config)?;
//! let mut global = GlobalHost::with_substrate(&mut node)?;
//!
//! let pid = node.local_pid();
//! let _mb = node.subscribe(pid.clone())?;
//!
//! let name = Term::Atom(Atom::known("my_service"));
//! global.register_name(&mut node, name.clone(), pid.clone())?;
//!
//! // Resolve the name back to a pid (None once the holder is no longer alive).
//! assert_eq!(global.whereis_name(&node, &name), Some(pid.clone()));
//!
//! // Send by name; routing uses the node's creation-aware local-pid check. The
//! // recipient pid comes back, as it does from OTP `global:send/2`.
//! let recipient = global.send(&mut node, &name, Term::Atom(Atom::known("ping")))?;
//! assert_eq!(recipient, pid);
//!
//! loop {
//!     node.poll(Duration::from_millis(100));
//!     // A registered process's exit arrives here as a monitor down; feeding
//!     // it to the host deletes the registration.
//!     while let Ok(Some(ev)) = global.mailbox().try_recv() {
//!         handle_mailbox_event(&mut global, ev);
//!     }
//! }
//! ```
//!
//! ## Background
//!
//! OTP's `global` module keeps a name-to-pid registry so processes can
//! address each other by name (`logger`, `sup`, ...) rather than by raw pid.
//! `erly-global-host-core` implements the local-node slice of that registry,
//! generic over a `NodeSubstrate`; this crate pairs it with the blocking
//! node. See the core crate for the registry semantics, the OTP references,
//! and the local-node-only limitation.
//!
//! ## Main entry points
//!
//! - [`GlobalHost`] - the registry handle bound to the blocking `Node`'s
//!   mailbox type. Construct with `GlobalHost::with_substrate` (the node
//!   spawns the host's pid and mailbox) or `GlobalHost::with_pid` (bind to a
//!   pid and mailbox the caller already owns, e.g. from `Node::local_pid` +
//!   `Node::subscribe`, so the registry's monitor downs land in a mailbox the
//!   poll loop already drains). Each has an `..._allowing_multi_name`
//!   counterpart for OTP `global_multi_name_action = allow`; the plain form
//!   is OTP's default of one name per pid.
//! - [`handle_mailbox_event`] - feeds one drained
//!   [`MailboxEvent`] into the host, so a
//!   registered process's exit deletes its registration.
//! - [`GlobalHostError`] - typed errors from `register_name` and `send`,
//!   specialised to `erly_node_blocking::NodeError` here.
//!
//! ## Related crates
//!
//! - `erly-global-host-core` - the substrate-generic host; all registry
//!   logic lives here.
//! - `erly-global-host-tokio` - async sibling over `erly-node-tokio`.
//! - `erly-global` - the client-side codec for querying a *remote* BEAM
//!   node's `global` module.
//! - `erly-node-blocking` - the blocking node whose `NodeSubstrate` impl
//!   this crate pairs with.
//!
//! ## Runtime stance and limitations
//!
//! Blocking. Pairs with `erly-node-blocking`; the registry surface is
//! exactly `erly-global-host-core`'s, so the limitations are too:
//! `whereis_name` resolves only names registered on this host and `send`
//! delivers only to locally-registered pids. A registered local process's
//! exit deletes its registration only as promptly as the caller pumps
//! [`handle_mailbox_event`]; until then -- and permanently for a pid that
//! was already dead when registered -- the entry is filtered on the read
//! path and overwritten on a subsequent `register_name`, while
//! `registered_names` still reports it.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

// Re-exported at the root: both appear in this crate's public
// `handle_mailbox_event` signature, so a consumer must be able to name
// them without depending on `erly-node-blocking` directly.
pub use erly_node_blocking::{Mailbox, MailboxEvent};
use erly_node_substrate::SubstrateEvent;

pub use erly_global_host_core::GlobalHostError as CoreError;

/// A local `global` name registry bound to the blocking `Node`'s mailbox
/// type.
///
/// Concrete type alias over
/// `erly_global_host_core::GlobalHost<erly_node_blocking::Mailbox>`. Callers
/// use this alias rather than the generic form; the mailbox type parameter
/// is hidden at the bridge tier.
pub type GlobalHost = erly_global_host_core::GlobalHost<erly_node_blocking::Mailbox>;

/// The substrate-generic [`CoreError`] specialised to the blocking node's
/// substrate error.
///
/// Callers pattern-matching the registry variants (`AlreadyRegistered`,
/// `NotRegistered`, `PidAlreadyRegistered`) do not need to name
/// `erly_node_blocking::NodeError` directly; it appears only as the source
/// of the `Substrate` variant.
pub type GlobalHostError = CoreError<erly_node_blocking::NodeError>;

/// Feed one drained [`MailboxEvent`] into the host.
///
/// The host's mailbox carries the monitor downs for the local pids it
/// registered. Lifting the concrete event to a
/// [`SubstrateEvent`] (via the `From<MailboxEvent>` impl in
/// `erly-node-blocking`) and dispatching it to `GlobalHost::handle_event`
/// is what turns a registered process's exit into a deleted registration --
/// OTP's `del_name/2` (`global.erl:1652-1656`).
///
/// Takes no `Node`: deleting a registration in response to a fired monitor
/// touches no substrate operation. Nothing is returned, and nothing can
/// fail; events the host has no use for are ignored.
///
/// Peer connect/disconnect is not relevant to this host. The local-node
/// registry holds no cross-node state, so there is no `handle_node_event`
/// sibling here -- unlike the `pg` host, whose overlay tracks peers.
pub fn handle_mailbox_event(host: &mut GlobalHost, event: MailboxEvent) {
    host.handle_event(SubstrateEvent::from(event));
}

// The workspace vocabulary this crate's own public surface hands back,
// re-exported so a caller does not need a second dependency to name
// something it was given.
pub use erly_node_blocking::NodeError;

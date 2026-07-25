//! Use the erly `global` name registry host with a blocking
//! `erly-node-blocking` node.
//!
//! This crate re-exports [`GlobalHost`] and a blocking-specialised
//! [`GlobalHostError`] from `erly-global-host-core`. The blocking `Node`
//! implements the `NodeSubstrate` trait directly, so every `GlobalHost`
//! method takes `&node` (or `&mut node`) with no wrapper in between. The
//! crate exists as the discoverable name a caller pairing the registry
//! with `erly-node-blocking` reaches for.
//!
//! ## Quick start
//!
//! The host needs a live local pid to register. `Node::local_pid` allocates
//! one and `Node::subscribe` gives it a mailbox so the liveness check passes.
//!
//! ```ignore
//! use erly_etf::Term;
//! use erly_global_host_blocking::GlobalHost;
//! use erly_node_blocking::Node;
//! use erly_symbols::Atom;
//!
//! let mut node = Node::start_no_epmd(config)?;
//!
//! let pid = node.local_pid();
//! let _mb = node.subscribe(pid.clone())?;
//!
//! let mut global = GlobalHost::new();
//! let name = Term::Atom(Atom::known("my_service"));
//! global.register_name(name.clone(), pid.clone(), &node)?;
//!
//! // Resolve the name back to a pid (None once the holder is no longer alive).
//! assert_eq!(global.whereis_name(&node, &name), Some(pid.clone()));
//!
//! // Send by name; routing uses the node's creation-aware local-pid check. The
//! // recipient pid comes back, as it does from OTP `global:send/2`.
//! let recipient = global.send(&mut node, &name, Term::Atom(Atom::known("ping")))?;
//! assert_eq!(recipient, pid);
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
//! - [`GlobalHost`] - the registry handle. Construct with [`GlobalHost::new`]
//!   (OTP default: one pid holds at most one name) or
//!   [`GlobalHost::new_allowing_multi_name`] (OTP
//!   `global_multi_name_action = allow`).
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
//! Blocking. Pairs with `erly-node-blocking`; there is no wrapper, so the
//! surface and limitations are exactly those of `erly-global-host-core`:
//! `whereis_name` resolves only names registered on this host and `send`
//! delivers only to locally-registered pids. Names held by dead local pids
//! are filtered on the read path and overwritten on a subsequent
//! `register_name`, but `registered_names` still includes a stale entry
//! until then.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub use erly_global_host_core::GlobalHost;
pub use erly_global_host_core::GlobalHostError as CoreError;

/// The substrate-generic [`CoreError`] specialised to the blocking node's
/// substrate error.
///
/// Callers pattern-matching the registry variants (`AlreadyRegistered`,
/// `NotRegistered`, `PidAlreadyRegistered`) do not need to name
/// `erly_node_blocking::NodeError` directly; it appears only as the source
/// of the `Substrate` variant.
pub type GlobalHostError = CoreError<erly_node_blocking::NodeError>;

//! Local pg scope participant, generic over the
//! [`NodeSubstrate`](erly_node_substrate::NodeSubstrate) seam (ADR 0034).
//!
//! A [`PgHost`] tracks process-group memberships on the local node,
//! monitors member pids via the substrate's `monitor` op, and automatically
//! removes a pid from all its groups when the pid exits (matching OTP's
//! monitor-based departure detection in `pg.erl`). The same host logic serves
//! `erly-node-blocking`, `erly-node-tokio`, and a bring-your-own cooperative
//! scheduler (e.g. DREAM).
//!
//! # Scope
//!
//! OTP pg scopes are named by an atom (default: the atom `pg`). Each scope
//! has its own independent membership table. A `PgHost` manages one scope.
//!
//! # Supported operations
//!
//! - [`PgHost::join`] / [`PgHost::join_many`] -- add pids to a group.
//! - [`PgHost::leave`] / [`PgHost::leave_many`] -- remove pids from a group.
//! - [`PgHost::get_members`] -- all members of a group (local view only).
//! - [`PgHost::get_local_members`] -- local members of a group.
//! - [`PgHost::which_groups`] -- list of non-empty groups in this scope.
//! - [`PgHost::handle_mailbox_event`] -- consumer-driven monitor dispatch.
//!
//! # Local-only limitation
//!
//! The full OTP pg protocol broadcasts join/leave/sync/discover messages to
//! remote pg scope servers (CRDT-style, eventually consistent). This crate
//! implements the local-node surface only: it does not communicate with
//! remote pg scope processes, and remote memberships are not tracked.
//! `get_members` returns the same list as `get_local_members`.
//!
//! Peer-broadcast is deferred; see `docs/crates/erly-pg-host-blocking.md`
//! Out-of-scope for the engineering reasons and trigger. The local-only
//! surface is sufficient for single-node testing and for Rust processes
//! that query a remote OTP pg scope via `erly-pg-blocking`.
//!
//! # Drive loop
//!
//! ```ignore
//! use erly_pg_host_blocking::PgHost;
//! use erly_symbols::Atom;
//!
//! fn scope_atom() -> Atom { Atom::from_utf8(b"my_scope").unwrap() }
//! fn group_atom() -> Atom { Atom::from_utf8(b"workers").unwrap() }
//!
//! let mut node = Node::start(config)?;
//! let mut pg = PgHost::with_substrate(&mut node, scope_atom())?;
//!
//! // Join a local pid.
//! let (local_pid, _mb) = node.spawn_local_named(group_atom(), opts)?;
//! pg.join(&mut node, group_atom(), local_pid)?;
//!
//! // Drive loop: react to monitor-down events.
//! loop {
//!     let _events = node.poll(std::time::Duration::from_millis(10));
//!     while let Ok(Some(event)) = pg.mailbox().try_recv() {
//!         pg.handle_mailbox_event(event)?;
//!     }
//! }
//! ```
//!
//! # OTP version compatibility
//!
//! Requires OTP 23+ (the pg module shipped in OTP 23 as the replacement for
//! `pg2`). Peer-OTP range is pinned in `docs/crates/erly-pg-host-blocking.md`.
//!
//! Layer 8 per `crates/xtask/src/main.rs::layer_map`. Generic over
//! `erly-node-substrate` (layer 6); depends on `erly-node-blocking` (layer 7)
//! only for the concrete blocking `handle_mailbox_event` convenience. See
//! `docs/crates/erly-pg-host-blocking.md` for full scope.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod error;
mod host;
mod protocol;

pub use error::PgHostError;
pub use host::PgHost;

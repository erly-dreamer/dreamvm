//! Local pg scope participant hosted by `erly-node-tokio`.
//!
//! A [`PgHost`] tracks process-group memberships on the local node,
//! monitors member pids via `Node::monitor`, and automatically removes a
//! pid from all its groups when the pid exits.
//!
//! # Mode A only
//!
//! `erly-node-tokio` at v0.1 ships Mode A (initiator-only with local
//! mailboxes). `PgHost` composes against the Mode A surface. Mode B/C
//! extensions and the peer-broadcast path are both deferred.
//!
//! # Local-only limitation
//!
//! The full OTP pg protocol broadcasts join/leave/sync/discover messages to
//! remote pg scope servers. This crate implements the local-node surface
//! only. `get_members` returns the same list as `get_local_members`.
//!
//! See `docs/crates/erly-pg-host-tokio.md` Out-of-scope for the
//! engineering reasons and deferred trigger.
//!
//! # Group keys
//!
//! OTP defines `group() :: term()` (`pg.erl:168`): atoms, tuples,
//! integers, pids -- any term may be a group key. Pass any
//! `erly_etf::Term` value as the group argument.
//!
//! # Drive loop
//!
//! ```ignore
//! use erly_etf::Term;
//! use erly_pg_host_tokio::PgHost;
//! use erly_symbols::Atom;
//!
//! #[tokio::main]
//! async fn main() {
//!     let node = Node::new(config).unwrap();
//!     let scope = Atom::from_utf8(b"my_scope").unwrap();
//!     let group = Term::Atom(Atom::from_utf8(b"workers").unwrap());
//!
//!     let mut pg = PgHost::with_node(&node, scope).await;
//!
//!     let (member_pid, _mb) = node.spawn_local(opts).await;
//!     pg.join(&node, group.clone(), member_pid).await.unwrap();
//!
//!     // Drive loop:
//!     loop {
//!         let event = pg.mailbox().recv().await.expect("mailbox alive");
//!         pg.handle_mailbox_event(event, &node).await.unwrap();
//!     }
//! }
//! ```
//!
//! Layer 8 per `crates/xtask/src/main.rs::layer_map`. Depends on
//! `erly-node-tokio` (layer 7). See `docs/crates/erly-pg-host-tokio.md`
//! for full scope.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod error;
mod host;
mod protocol;

pub use error::PgHostError;
pub use host::PgHost;

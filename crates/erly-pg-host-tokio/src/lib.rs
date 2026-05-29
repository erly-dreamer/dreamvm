//! Local pg scope participant hosted by `erly-node-tokio`.
//!
//! A [`PgHost`] tracks process-group memberships on the local node,
//! monitors member pids via `Node::monitor`, and automatically removes a
//! pid from all its groups when the pid exits.
//!
//! # Cross-node peer broadcast
//!
//! `PgHost` implements the full OTP `pg` scope protocol: the
//! discover / local_data / update exchange between scope processes on
//! different nodes. A scope broadcasts `discover` on connect, replies to a
//! peer's `discover` with its full local snapshot (`local_data`), broadcasts
//! join/leave deltas (`update`) to peered scopes, maintains a per-node remote
//! membership view, syncs on peer-connect, and removes a departed peer's
//! members on disconnect. Both the OTP-29 `data_publisher` wire form
//! (version 1) and the OTP 23-28 legacy `sync` / `join` / `leave` form
//! (version 0) are supported, negotiated per peer.
//!
//! A host stays single-node until [`PgHost::enable_peer_broadcast`] is
//! called; before that, `get_members` returns the same list as
//! `get_local_members`. After it, `get_members` returns the merged overlay
//! view (local plus every connected peer's contribution).
//!
//! See `docs/crates/erly-pg-host-tokio.md` for the protocol design and the
//! OTP source citations.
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
//!     // Register under the scope name and probe connected peers.
//!     pg.enable_peer_broadcast(&node).await.unwrap();
//!
//!     let (member_pid, _mb) = node.spawn_local(opts).await;
//!     pg.join(&node, group.clone(), member_pid).await.unwrap();
//!
//!     // Drive loop. handle_mailbox_event routes inbound protocol messages
//!     // (discover / local_data / update) and member / peer-node monitor
//!     // downs. Feed NodeEvent::PeerConnected into handle_peer_connected to
//!     // discover peers that join after startup.
//!     loop {
//!         for ev in node.take_pending_events().await {
//!             if let NodeEvent::PeerConnected { node: peer, .. } = ev {
//!                 pg.handle_peer_connected(&node, &peer).await.unwrap();
//!             }
//!         }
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
pub use protocol::{GroupDelta, PeerMessage, PeerVersion, decode_peer_message};

//! Live client for the OTP `pg` process-groups module.
//!
//! Pairs with the sans-io codec in `rizer-pg` per ADR 0017: the codec owns
//! the wire shapes and decoders; this crate owns the connection-driving
//! client. A tool builder calls [`PgLive::connect`] and gets typed values
//! back without hand-assembling RPC envelopes or per-reply term decoding.
//!
//! See `docs/crates/rizer-pg-live.md` for full scope, behavioural
//! guarantees, performance budget, test strategy, and design notes.
//!
//! Layer 5 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG
//! over `rizer-erldist-blocking` (also layer 5) per ADR 0009.
//!
//! ## Quick start
//!
//! ```no_run
//! use rizer_pg_live::{PgLive, ConnectOptions, DFlags, HandshakeIdentity, HandshakeRole};
//! use rizer_symbols::{Atom, NodeName};
//!
//! let local = HandshakeIdentity::new(
//!     NodeName::parse("rizer@127.0.0.1").unwrap(),
//!     1,
//!     HandshakeRole::Initiator,
//!     DFlags::default(),
//! );
//! let peer = NodeName::parse("target@127.0.0.1").unwrap();
//! let mut live = PgLive::connect(&local, &peer, "cookie", &ConnectOptions::default()).unwrap();
//!
//! let scope = rizer_pg_live::default_scope();
//! let groups = live.which_groups(scope.clone()).unwrap();
//! for g in &groups {
//!     eprintln!("group: {g:?}");
//! }
//!
//! live.close();
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod client;
mod error;

pub use client::PgLive;
pub use error::PgLiveError;
pub use rizer_erldist_blocking::Adapter;

// Re-export the sans-io sibling's public surface so live-client consumers
// do not need a second dep just to name `PgError`, `RpcEnvelope`, or
// `default_scope`. Per ADR 0017's API-stability commitment.
pub use rizer_pg::{
    PgError, RpcEnvelope, TermDescription, default_scope, encode_get_local_members_call,
    encode_get_members_call, encode_which_groups_call, parse_get_local_members_reply,
    parse_get_members_reply, parse_which_groups_reply,
};

// Re-export upstream dist / connection types consumers compose with.
pub use rizer_erldist::{DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
pub use rizer_erldist_blocking::ConnectOptions;

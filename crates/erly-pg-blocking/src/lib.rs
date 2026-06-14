//! Blocking client for the OTP `pg` process-groups module.
//!
//! Pairs with the sans-io codec in `erly-pg` per ADR 0017: the codec owns
//! the wire shapes and decoders; this crate owns the connection-driving
//! client. A tool builder calls [`PgClient::connect`] and gets typed values
//! back without hand-assembling RPC envelopes or per-reply term decoding.
//!
//! See `docs/crates/erly-pg-blocking.md` for full scope, behavioural
//! guarantees, performance budget, test strategy, and design notes.
//!
//! Layer 5 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG
//! over `erly-erldist-blocking` (also layer 5) per ADR 0009.
//!
//! ## Quick start
//!
//! ```no_run
//! use erly_pg_blocking::{PgClient, ConnectOptions, DFlags, HandshakeIdentity, HandshakeRole};
//! use erly_symbols::{Atom, NodeName};
//!
//! let local = HandshakeIdentity::new(
//!     NodeName::parse("erly@127.0.0.1").unwrap(),
//!     1,
//!     HandshakeRole::Initiator,
//!     DFlags::default(),
//! );
//! let peer = NodeName::parse("target@127.0.0.1").unwrap();
//! let mut client = PgClient::connect(&local, &peer, "cookie", &ConnectOptions::default()).unwrap();
//!
//! let scope = erly_pg_blocking::default_scope();
//! let groups = client.which_groups(scope.clone()).unwrap();
//! for g in &groups {
//!     eprintln!("group: {g:?}");
//! }
//!
//! client.close();
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod client;
mod error;

pub use client::PgClient;
pub use erly_erldist_blocking::Adapter;
pub use error::PgClientError;

// Re-export the sans-io sibling's public surface so blocking-client consumers
// do not need a second dep just to name `PgError`, `RpcEnvelope`, or
// `default_scope`. Per ADR 0017's API-stability commitment.
pub use erly_pg::{
    PgError, RpcEnvelope, TermDescription, default_scope, encode_get_local_members_call,
    encode_get_members_call, encode_which_groups_call, parse_get_local_members_reply,
    parse_get_members_reply, parse_which_groups_reply,
};

// Re-export upstream dist / connection types consumers compose with.
pub use erly_erldist::{DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
pub use erly_erldist_blocking::ConnectOptions;
pub use erly_symbols::Pid;

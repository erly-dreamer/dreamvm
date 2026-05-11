//! Live client for the OTP `persistent_term` query surface.
//!
//! Pairs with the sans-io codec in `rizer-persistent-term` per ADR 0017: the
//! codec owns the wire shapes and decoders; this crate owns the
//! connection-driving client. A tool builder calls
//! [`PersistentTermLive::connect`] and gets typed values back without
//! hand-assembling RPC envelopes or per-reply term decoding.
//!
//! See `docs/crates/rizer-persistent-term-live.md` for full scope,
//! behavioural guarantees, performance budget, test strategy, and design
//! notes.
//!
//! Layer 5 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG
//! over `rizer-erldist-blocking` (also layer 5) per ADR 0009.
//!
//! ## Quick start
//!
//! ```no_run
//! use rizer_persistent_term_live::{PersistentTermLive, ConnectOptions, DFlags, HandshakeIdentity, HandshakeRole};
//! use rizer_etf::Term;
//! use rizer_symbols::{Atom, NodeName};
//!
//! let local = HandshakeIdentity::new(
//!     NodeName::parse("rizer@127.0.0.1").unwrap(),
//!     1,
//!     HandshakeRole::Initiator,
//!     DFlags::default(),
//! );
//! let peer = NodeName::parse("target@127.0.0.1").unwrap();
//! let mut live = PersistentTermLive::connect(&local, &peer, "cookie", &ConnectOptions::default()).unwrap();
//!
//! let all = live.get_all().unwrap();
//! eprintln!("{} persistent terms", all.len());
//!
//! let info = live.info().unwrap();
//! eprintln!("count={} memory={}", info.count, info.memory);
//!
//! let key = Term::Atom(Atom::from_utf8(b"my_key").unwrap());
//! let default = Term::Atom(Atom::from_utf8(b"not_found").unwrap());
//! let val = live.get_with_default(key, default).unwrap();
//! eprintln!("value: {val:?}");
//!
//! live.close();
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod client;
mod error;

pub use client::PersistentTermLive;
pub use error::PersistentTermLiveError;
pub use rizer_erldist_blocking::Adapter;

// Re-export the sans-io sibling's public surface so live-client consumers
// do not need a second dep just to name the codec types. Per ADR 0017's
// API-stability commitment.
pub use rizer_persistent_term::{
    PersistentTermError, PersistentTermInfo, RpcEnvelope, TermDescription, encode_get_all_call,
    encode_get_call, encode_get_default_call, encode_info_call, parse_get_all_reply,
    parse_get_default_reply, parse_get_reply, parse_info_reply,
};

// Re-export upstream dist / connection types consumers compose with.
pub use rizer_erldist::{DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
pub use rizer_erldist_blocking::ConnectOptions;

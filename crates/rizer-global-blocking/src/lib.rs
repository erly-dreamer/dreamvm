//! Live client for the OTP `global` name-registration module.
//!
//! Pairs with the sans-io codec in `rizer-global` per ADR 0017: the codec
//! owns the wire shapes and decoders; this crate owns the
//! connection-driving client. A tool builder calls
//! [`GlobalClient::connect`] and gets typed values back without hand-assembling
//! RPC envelopes or per-reply term decoding.
//!
//! See `docs/crates/rizer-global-blocking.md` for full scope, behavioural
//! guarantees, performance budget, test strategy, and design notes.
//!
//! Layer 5 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG
//! over `rizer-erldist-blocking` (also layer 5) per ADR 0009.
//!
//! ## Quick start
//!
//! ```no_run
//! use rizer_global_blocking::{GlobalClient, ConnectOptions, DFlags, HandshakeIdentity, HandshakeRole};
//! use rizer_symbols::{Atom, NodeName};
//! use rizer_etf::Term;
//!
//! let local = HandshakeIdentity::new(
//!     NodeName::parse("rizer@127.0.0.1").unwrap(),
//!     1,
//!     HandshakeRole::Initiator,
//!     DFlags::default(),
//! );
//! let peer = NodeName::parse("target@127.0.0.1").unwrap();
//! let mut live = GlobalClient::connect(&local, &peer, "cookie", &ConnectOptions::default()).unwrap();
//!
//! let names = live.registered_names().unwrap();
//! for n in &names {
//!     eprintln!("name: {n:?}");
//! }
//!
//! let name = Term::Atom(Atom::from_utf8(b"my_server").unwrap());
//! let pid = live.whereis_name(name).unwrap();
//! eprintln!("whereis: {pid:?}");
//!
//! live.close();
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod client;
mod error;

pub use client::GlobalClient;
pub use error::GlobalClientError;
pub use rizer_erldist_blocking::Adapter;

// Re-export the sans-io sibling's public surface so live-client consumers
// do not need a second dep just to name `GlobalError`, `RpcEnvelope`, or
// the encode/decode functions. Per ADR 0017's API-stability commitment.
pub use rizer_global::{
    GlobalError, RpcEnvelope, encode_registered_names_call, encode_whereis_name_call,
    parse_registered_names_reply, parse_whereis_name_reply,
};

// Re-export upstream dist / connection types consumers compose with.
pub use rizer_erldist::{DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
pub use rizer_erldist_blocking::ConnectOptions;

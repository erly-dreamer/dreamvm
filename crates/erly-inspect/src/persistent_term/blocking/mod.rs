//! Blocking client for OTP `persistent_term` queries.
//!
//! Connects to a BEAM node over the Erlang distribution protocol and
//! calls `persistent_term` BIFs with typed results. Owns the dist
//! connection; each method is a synchronous round-trip.
//!
//! ## Quick start
//!
//! ```no_run
//! use erly_inspect::persistent_term::blocking::{
//!     ConnectOptions, DFlags, HandshakeIdentity, HandshakeRole,
//!     PersistentTermClient,
//! };
//! use erly_etf::Term;
//! use erly_symbols::{Atom, NodeName};
//!
//! let local = HandshakeIdentity::new(
//!     NodeName::parse("erly@127.0.0.1").unwrap(),
//!     1,
//!     HandshakeRole::Initiator,
//!     DFlags::default(),
//! );
//! let peer = NodeName::parse("target@127.0.0.1").unwrap();
//!
//! let mut client = PersistentTermClient::connect(
//!     &local, &peer, "cookie", &ConnectOptions::default(),
//! ).unwrap();
//!
//! let info = client.info().unwrap();
//! eprintln!("count={} memory={}", info.count, info.memory);
//!
//! let all = client.get_all().unwrap();
//! eprintln!("{} persistent terms", all.len());
//!
//! let key = Term::Atom(Atom::known("my_key"));
//! let default = Term::Atom(Atom::known("not_found"));
//! let val = client.get_with_default(key, default).unwrap();
//! eprintln!("value: {val:?}");
//!
//! client.close();
//! ```
//!
//! ## Background
//!
//! This crate is the blocking sibling in the persistent_term family.
//! The sans-io codec ([`crate::persistent_term`]) owns the wire shapes
//! and reply parsers; this crate owns the connection lifecycle and the
//! request/reply round-trip. You call
//! [`PersistentTermClient::connect`], invoke methods, and get typed
//! values back without hand-assembling RPC envelopes.
//!
//! If you are coming from the BEAM side: this is the Rust equivalent of
//! calling `rpc:call(Node, persistent_term, get, [])` from an Erlang
//! shell, except the reply is typed (`Vec<(Term, Term)>` rather than a
//! raw list, [`PersistentTermInfo`] rather than a map).
//!
//! If you need async rather than blocking, use
//! `erly-persistent-term-tokio`. If you need full protocol control
//! (custom transport, pooling, etc.), use the [`crate::persistent_term`]
//! codec directly.
//!
//! ## Main entry points
//!
//! - [`PersistentTermClient`] - the client handle. Construct via
//!   [`PersistentTermClient::connect`] (standalone) or
//!   [`PersistentTermClient::with_adapter`] (pre-existing transport).
//! - **Query methods**: `get_all`, `get`, `get_with_default`, `info`.
//! - `close` - shuts down the connection.
//! - `set_rpc_timeout` / `rpc_timeout` - per-client timeout control.
//!
//! The codec's typed shapes ([`PersistentTermInfo`],
//! [`PersistentTermError`]) are re-exported so you do not need a separate
//! `erly-persistent-term` dependency to name what this client hands back.
//!
//! ## Related crates
//!
//! - `erly-persistent-term` - the sans-io codec. Use directly if you
//!   drive your own transport.
//! - `erly-persistent-term-tokio` - async tokio sibling with the same
//!   API shape.
//!
//! ## Runtime stance
//!
//! Blocking. The client owns a TCP connection thread. Each method call
//! blocks until the reply arrives or the configured timeout expires.
//! [`PersistentTermClient`] is not `Clone`; share it via `Arc<Mutex<>>`
//! if multiple callers need access.
mod client;
mod error;

pub use crate::deps::erly_erldist_blocking::Adapter;
pub use client::PersistentTermClient;
pub use error::PersistentTermClientError;

// Re-export the sans-io sibling's typed shapes so blocking-client callers
// do not need a second dep just to name the codec types. Per ADR 0017's
// API-stability commitment. The codec's `encode_*` / `parse_*` functions
// are not forwarded: driving the codec by hand means taking the
// `erly-persistent-term` dependency deliberately.
pub use crate::persistent_term::{PersistentTermError, PersistentTermInfo};

// Re-export upstream dist / connection types callers compose with.
pub use crate::deps::erly_erldist::{DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
pub use crate::deps::erly_erldist_blocking::{ConnectOptions, DistBlockingError, DistConnection};

// Re-export the workspace types this crate's own public surface hands
// back, so a caller does not need a second dependency to name
// something it was given.
pub use crate::deps::erly_rpc::{Rpc, ZeroCreation};
pub use erly_etf::Term;
pub use erly_symbols::NodeName;

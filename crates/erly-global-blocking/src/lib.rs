//! Blocking client for OTP `global` name-registry queries.
//!
//! Connects to a BEAM node over the Erlang distribution protocol and
//! calls the `global` query and cluster-control BIFs with typed results. Owns the dist
//! connection; each method is a synchronous round-trip.
//!
//! ## Quick start
//!
//! ```no_run
//! use erly_global_blocking::{
//!     ConnectOptions, DFlags, GlobalClient, HandshakeIdentity, HandshakeRole,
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
//! let mut client = GlobalClient::connect(
//!     &local, &peer, "cookie", &ConnectOptions::default(),
//! ).unwrap();
//!
//! let names = client.registered_names().unwrap();
//! for name in &names {
//!     eprintln!("name: {name:?}");
//! }
//!
//! let name = Term::Atom(Atom::known("my_server"));
//! let pid = client.whereis_name(name).unwrap();
//! eprintln!("whereis: {pid:?}");
//!
//! client.close();
//! ```
//!
//! ## Background
//!
//! This crate is the blocking sibling in the `global` family. The
//! sans-io codec ([`erly_global`]) owns the wire shapes and reply
//! parsers; this crate owns the connection lifecycle and the
//! request/reply round-trip. You call [`GlobalClient::connect`], invoke
//! methods, and get typed values back without hand-assembling RPC
//! envelopes.
//!
//! If you are coming from the BEAM side: this is the Rust equivalent of
//! calling `rpc:call(Node, global, registered_names, [])` from an
//! Erlang shell, except the reply is typed (`Vec<Term>` and
//! `Option<Pid>` rather than raw terms).
//!
//! If you need async rather than blocking, use `erly-global-tokio`. If
//! you need full protocol control (custom transport, pooling, etc.),
//! use the [`erly_global`] codec directly.
//!
//! ## Main entry points
//!
//! - [`GlobalClient`] - the client handle. Construct via
//!   [`GlobalClient::connect`] (standalone) or
//!   [`GlobalClient::with_adapter`] (pre-existing transport).
//! - **Query methods**: `registered_names`, `whereis_name`, `info`.
//! - **Mutation methods**: `register_name`, `unregister_name`,
//!   `re_register_name`, `set_lock` / `set_lock_nodes` /
//!   `set_lock_retries`, `del_lock` / `del_lock_nodes`, `sync` /
//!   `sync_nodes`, `disconnect`.
//! - `close` - shuts down the connection.
//! - `set_rpc_timeout` / `rpc_timeout` - per-client timeout control.
//!
//! The codec surface ([`erly_global::RpcEnvelope`],
//! [`erly_global::GlobalError`], and the `encode_*` / `parse_*`
//! functions) is re-exported so you do not need a separate
//! `erly-global` dependency for the common cases.
//!
//! ## Related crates
//!
//! - `erly-global` - the sans-io codec. Use directly if you drive your
//!   own transport.
//! - `erly-global-tokio` - async tokio sibling with the same API shape.
//!
//! ## Runtime stance
//!
//! Blocking. The client owns a TCP connection thread. Each method call
//! blocks until the reply arrives or the configured timeout expires.
//! [`GlobalClient`] is not `Clone`; share it via `Arc<Mutex<>>` if
//! multiple callers need access.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod client;
mod error;

pub use client::GlobalClient;
pub use erly_erldist_blocking::Adapter;
pub use error::GlobalClientError;

// Re-export the sans-io sibling's public surface so live-client callers
// do not need a second dep just to name `GlobalError`, `RpcEnvelope`,
// `LockId`, `LockRetries`, or the encode/decode functions. Per ADR 0017's
// API-stability
// commitment.
pub use erly_global::{
    GlobalError, LockId, LockRetries, RpcEnvelope, encode_del_lock_call,
    encode_del_lock_nodes_call, encode_disconnect_call, encode_info_call,
    encode_re_register_name_call, encode_register_name_call, encode_registered_names_call,
    encode_set_lock_call, encode_set_lock_nodes_call, encode_set_lock_retries_call,
    encode_sync_call, encode_sync_nodes_call, encode_unregister_name_call,
    encode_whereis_name_call, parse_del_lock_reply, parse_disconnect_reply, parse_info_reply,
    parse_re_register_name_reply, parse_register_name_reply, parse_registered_names_reply,
    parse_set_lock_reply, parse_sync_reply, parse_unregister_name_reply, parse_whereis_name_reply,
};

// Re-export upstream dist / connection types callers compose with.
pub use erly_erldist::{DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
pub use erly_erldist_blocking::{ConnectOptions, DistBlockingError, DistConnection};

// Re-export the workspace types this crate's own public surface hands
// back, so a caller does not need a second dependency to name
// something it was given.
pub use erly_etf::Term;
pub use erly_rpc::{Rpc, ZeroCreation};
pub use erly_symbols::{NodeName, Pid};

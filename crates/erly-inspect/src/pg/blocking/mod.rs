//! Blocking client for the OTP `pg` process-groups module.
//!
//! Connects to a BEAM node over the Erlang distribution protocol and
//! calls `pg` module operations with typed results. Owns the dist
//! connection; each
//! method is a synchronous round-trip.
//!
//! ## Quick start
//!
//! ```no_run
//! use erly_inspect::pg::blocking::{
//!     ConnectOptions, DFlags, HandshakeIdentity, HandshakeRole, PgClient, default_scope,
//! };
//! use erly_symbols::NodeName;
//!
//! let local = HandshakeIdentity::new(
//!     NodeName::parse("erly@127.0.0.1").unwrap(),
//!     1,
//!     HandshakeRole::Initiator,
//!     DFlags::default(),
//! );
//! let peer = NodeName::parse("target@127.0.0.1").unwrap();
//!
//! let mut client = PgClient::connect(
//!     &local, &peer, "cookie", &ConnectOptions::default(),
//! ).unwrap();
//!
//! let scope = default_scope();
//! let groups = client.which_groups(scope).unwrap();
//! for g in &groups {
//!     eprintln!("group: {g:?}");
//! }
//!
//! client.close();
//! ```
//!
//! ## Background
//!
//! `pg` is OTP's dynamic process-groups module (the successor to the
//! older `pg2`), shipped in `lib/kernel/src/pg.erl`. A *scope* is a
//! named registry instance identified by an atom; each scope owns its
//! own ETS table and holds zero or more *groups*, each identified by an
//! arbitrary term. Processes join a group on the local node, and `pg`
//! replicates the membership across the cluster so any node can list
//! all pids in a group (`get_members`) or only the local-node members
//! (`get_local_members`).
//!
//! This crate is the blocking sibling in the `pg` family. The sans-io
//! codec ([`crate::pg`]) owns the wire shapes and reply parsers; this
//! crate owns the connection lifecycle and the request/reply round
//! trip. You call [`PgClient::connect`], invoke methods, and get typed
//! values back without hand-assembling RPC envelopes.
//!
//! If you are coming from the BEAM side: this is the Rust equivalent of
//! calling `rpc:call(Node, pg, which_groups, [Scope])` from an Erlang
//! shell, except the reply is typed (`Vec<Term>` or `Vec<Pid>` rather
//! than a raw list).
//!
//! If you need async rather than blocking, use `erly_inspect::pg::tokio`
//! (feature `tokio`). If you
//! need full protocol control (custom transport, pooling, etc.), use
//! the [`crate::pg`] codec directly.
//!
//! ## Main entry points
//!
//! - [`PgClient`] - the client handle. Construct via
//!   [`PgClient::connect`] (standalone) or [`PgClient::with_adapter`]
//!   (pre-existing transport).
//! - **Query methods**: `which_groups`, `get_members`,
//!   `get_local_members`.
//! - `close` - shuts down the connection.
//! - `set_rpc_timeout` / `rpc_timeout` - per-client timeout control.
//!
//! The codec's typed shapes ([`PgError`], [`LeaveOutcome`]) are
//! re-exported so you do not need to import from the [`crate::pg`] codec
//! module to name what this client hands back. The codec's helpers
//! ([`crate::pg::default_scope`] and the `encode_*` / `parse_*` functions)
//! are not: reaching for those means using the [`crate::pg`] codec module.
//!
//! ## Related modules
//!
//! - [`crate::pg`] - the sans-io codec. Use directly if you drive your own
//!   transport.
//! - `erly_inspect::pg::tokio` (feature `tokio`) - async tokio sibling
//!   with the same API shape.
//!
//! ## Runtime stance
//!
//! Blocking. The client drives its dist connection synchronously on the
//! calling thread; each method call blocks until the reply arrives or the
//! configured timeout expires. [`PgClient`] is not `Clone`; share it via
//! `Arc<Mutex<>>` if multiple callers need access.
mod client;
mod error;

pub use crate::deps::erly_erldist_blocking::Adapter;
pub use client::PgClient;
pub use error::PgClientError;

// Re-export the sans-io sibling's typed shapes and `default_scope()` helper
// so blocking-client callers do not need a second dep to name `PgError`,
// `LeaveOutcome`, or the default scope atom.
pub use crate::pg::{LeaveOutcome, PgError, TermDescription, default_scope};

// Re-export upstream dist / connection types callers compose with.
pub use crate::deps::erly_erldist::{DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
pub use crate::deps::erly_erldist_blocking::{ConnectOptions, DistBlockingError, DistConnection};

// Re-export the workspace types this crate's own public surface hands
// back, so a caller does not need a second dependency to name
// something it was given.
pub use crate::deps::erly_rpc::{Rpc, ZeroCreation};
pub use erly_etf::Term;
pub use erly_symbols::Pid;
pub use erly_symbols::{Atom, NodeName};

//! Async tokio client for OTP `pg` process-groups queries.
//!
//! The async counterpart of `erly_inspect::pg::blocking`. Wraps the same
//! sans-io codec ([`crate::pg`]) and exposes the same typed API,
//! but each method is `async fn` driven over a tokio dist adapter.
//!
//! ## Quick start
//!
//! ```no_run
//! use erly_inspect::pg::tokio::{
//!     ConnectOptions, DFlags, HandshakeIdentity, HandshakeRole, PgClient, default_scope,
//! };
//! use erly_symbols::NodeName;
//!
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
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
//! ).await?;
//!
//! let scope = default_scope();
//! let groups = client.which_groups(scope.clone()).await?;
//! for g in &groups {
//!     let members = client.get_local_members(scope.clone(), g.clone()).await?;
//!     eprintln!("group {g:?}: {} local member(s)", members.len());
//! }
//!
//! client.close().await;
//! # Ok(())
//! # }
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
//! This crate mirrors `erly_inspect::pg::blocking` method-for-method. The
//! difference is runtime: the blocking client drives the dist connection
//! synchronously on the calling thread; this client drives the same codec
//! over a tokio task
//! and awaits each call. Use this when your application is already
//! tokio-based and you want non-blocking `pg` introspection.
//!
//! If you are coming from the BEAM side: this is like calling
//! `rpc:call(Node, pg, which_groups, [Scope])` from inside a GenServer,
//! where the caller's process is free to handle other messages while
//! the RPC is in flight.
//!
//! ## Main entry points
//!
//! - [`PgClient`] - the async client handle. Construct via
//!   [`PgClient::connect`] (standalone) or [`PgClient::with_adapter`]
//!   (pre-existing transport).
//! - **Query methods** (all `async`): `which_groups`, `get_members`,
//!   `get_local_members`.
//! - `close` - async shutdown.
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
//! - `erly_inspect::pg::blocking` - blocking sibling with the same API shape.
//! - [`crate::pg`] - the sans-io codec shared by both clients.
//!
//! ## Runtime stance
//!
//! Tokio. The client drives a per-peer background task. All public
//! async methods are cancellation-safe: dropping the future leaves the
//! client state consistent, though a cancellation mid-call may leave
//! the peer-side `pg` scope with an in-flight request that will
//! eventually time out.
pub mod client;
pub mod error;

pub use client::PgClient;
pub use error::PgClientError;

// Re-export `ShutdownResult` and `ClosedReason` so callers of `close()` /
// `NodeDown { reason, .. }` can name the types without adding `erly-dist`
// as a direct dep.
pub use crate::deps::erly_rpc_tokio::{ClosedReason, ShutdownResult};

// Re-export `SpawnNotNegotiated` so callers pattern-matching
// `PgClientError::SpawnNotNegotiated` can name the type without
// adding `erly-dist` as a direct dep.
pub use crate::deps::erly_rpc::SpawnNotNegotiated;

// Re-export the sans-io sibling's typed shapes and `default_scope()` helper
// so tokio-client callers do not need a second dep to name `PgError`,
// `LeaveOutcome`, or the default scope atom.
pub use crate::pg::{LeaveOutcome, PgError, TermDescription, default_scope};

// Re-export dist / connection types callers compose with, matching the
// blocking sibling's pattern.
pub use crate::deps::erly_erldist::{
    AsyncAdapter, DFlags, HandshakeIdentity, HandshakeRole, PeerInfo,
};
pub use crate::deps::erly_erldist_tokio::{ConnectOptions, DistTokioError};

// Re-export the workspace types this crate's own public surface hands
// back, so a caller does not need a second dependency to name
// something it was given.
pub use crate::deps::erly_rpc::{Rpc, ZeroCreation};
pub use erly_etf::Term;
pub use erly_symbols::Pid;
pub use erly_symbols::{Atom, NodeName};

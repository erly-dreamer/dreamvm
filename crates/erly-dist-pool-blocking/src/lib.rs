//! Maintain a pool of `erly-erldist` connections, keyed by `NodeName`,
//! with reconnect and fleet-wide fan-out.
//!
//! Each peer runs on its own OS thread that drives the adapter's `poll`
//! loop, so callers never call `recv` on a socket directly. They
//! register peers, observe lifecycle via [`Pool::poll_events`], and run
//! closures on a peer's adapter with [`Pool::with_peer`] or across every
//! `Up` peer at once with [`Pool::fan_out`].
//!
//! ## Quick start
//!
//! ```no_run
//! use std::time::Duration;
//!
//! use erly_dist_pool_blocking::{
//!     ConnectError, LocalCaller, Pool, PoolConfig, ReconnectPolicy,
//! };
//! use erly_erldist::{DFlags, HandshakeIdentity, HandshakeRole};
//! use erly_erldist_blocking::{ConnectOptions, connect};
//! use erly_symbols::NodeName;
//!
//! let local_node = NodeName::parse("erly@127.0.0.1").unwrap();
//! let local_identity = HandshakeIdentity::new(
//!     local_node.clone(),
//!     1,
//!     HandshakeRole::Initiator,
//!     DFlags::default(),
//! );
//! let local_caller = LocalCaller::try_from_raw(local_node, 1).unwrap();
//!
//! let config = PoolConfig {
//!     reconnect: ReconnectPolicy::FixedDelay {
//!         delay: Duration::from_secs(1),
//!         max_attempts: None,
//!     },
//!     ..PoolConfig::default()
//! };
//!
//! let mut pool = Pool::with_connector(config, local_caller, move |peer| {
//!     connect(&local_identity, peer, "cookie", &ConnectOptions::default())
//!         .map_err(ConnectError::new)
//! });
//!
//! let target = NodeName::parse("target@127.0.0.1").unwrap();
//! pool.add_peer(target.clone());
//!
//! // `with_peer` runs a closure on the peer's adapter and `Rpc`; it only
//! // succeeds once the worker has reported the peer `Up`.
//! let reply: u32 = pool.with_peer(&target, |_adapter, _rpc| 42).unwrap();
//! assert_eq!(reply, 42);
//!
//! pool.shutdown();
//! ```
//!
//! ## Background
//!
//! A BEAM distribution link is a long-lived TCP connection between two
//! nodes, supervised by `net_ticktime`. A *dist pool* owns a set of these
//! links: it tracks per-peer state, reconnects on drop according to a
//! [`ReconnectPolicy`], and emits [`PoolEvent`]s the caller can drain.
//! OTP's `net_kernel:connect/1` plays the same role inside the VM; this
//! crate is the Rust-side equivalent for callers that drive their own
//! adapters.
//!
//! If you are coming from the BEAM side: this is the Rust equivalent of a
//! `pg` or `net_kernel`-managed connection set, except each peer lives on
//! a dedicated OS thread and you address peers by `NodeName` rather than
//! by registered process.
//!
//! The pool is generic over [`Adapter`]. The connector closure you supply
//! decides the concrete transport (plaintext TCP via
//! `erly-erldist-blocking`, TLS via `erly-erldist-tls-blocking`, or a
//! custom adapter you bring).
//!
//! ## Main entry points
//!
//! - [`Pool`] - the pool handle. Construct via [`Pool::with_connector`];
//!   optionally attach a health check via [`Pool::with_liveness_probe`].
//! - [`Pool::add_peer`] / [`Pool::add_peer_with_policy`] /
//!   [`Pool::remove_peer`] - register and tear down a peer by node name.
//! - [`Pool::with_peer`] - run a closure on one peer's adapter and `Rpc`.
//! - [`Pool::fan_out`] - run a closure on every `Up` peer in parallel and
//!   collect the results.
//! - [`Pool::poll_events`] - drain lifecycle events (`PeerUp`, `PeerDown`,
//!   reconnect transitions, queue overflow).
//! - [`Pool::peers`] / [`Pool::healthy_count`] - snapshot current state.
//! - [`Pool::shutdown`] - explicit teardown; also runs on `Drop`.
//!
//! The shared configuration, event, snapshot, and fan-out types live in
//! [`erly_dist_pool_types`] and are re-exported here, so most callers do
//! not name that crate directly.
//!
//! ## Related crates
//!
//! - `erly-dist-pool-tokio` - async sibling that drives each peer in its
//!   own tokio task with the same public surface.
//! - `erly-dist-pool-types` - shared config, event, snapshot, and result
//!   types.
//! - `erly-erldist` - the `Adapter` trait and distribution protocol types.
//! - `erly-erldist-blocking` - the plaintext TCP adapter most connectors
//!   use; `erly-erldist-tls-blocking` for TLS.
//!
//! ## Runtime stance
//!
//! Blocking. One OS thread per peer; no async runtime. The pool is
//! generic over any `Adapter + Send + 'static`, so a custom adapter is
//! welcome as long as its `poll` blocks rather than `await`s. Each peer's
//! thread runs its own `poll` and dispatch loop independently, so the
//! failure or slow-down of one peer cannot stall another.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod pool;

pub mod error;
pub mod types;

pub use erly_erldist::Adapter;
pub use erly_rpc::LocalCaller;
// Peers are addressed by `NodeName` throughout the pool API, so a
// consumer must be able to spell it without depending on erly-symbols.
pub use erly_symbols::NodeName;
pub use error::{ConnectError, PoolError};
pub use pool::Pool;
pub use types::{
    FanOutError, FanOutResult, PeerDownReason, PeerFailure, PeerSnapshot, PeerState, PoolConfig,
    PoolEvent, ReconnectPolicy, ShutdownResult, SkipReason,
};

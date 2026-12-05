//! Maintain a pool of distribution connections, keyed by `NodeName`,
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
//! use std::time::{Duration, Instant};
//!
//! use erly_dist::pool::blocking::{
//!     ConnectError, LocalCaller, Pool, PoolConfig, PoolEvent, ReconnectPolicy,
//! };
//! use erly_dist::pool::blocking::NodeName;
//! use erly_dist::{DFlags, HandshakeIdentity, HandshakeRole};
//! use erly_dist::blocking::{ConnectOptions, connect};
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
//! // Wait, bounded, for the peer's worker to report `Up`; every pool method
//! // refreshes its snapshot from the drained events first.
//! let deadline = Instant::now() + Duration::from_secs(5);
//! let up = loop {
//!     assert!(Instant::now() < deadline, "peer did not come up in time");
//!     if pool.poll_events(Duration::from_millis(100)).iter().any(
//!         |event| matches!(event, PoolEvent::PeerUp { node, .. } if *node == target),
//!     ) {
//!         break true;
//!     }
//! };
//! assert!(up);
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
//! [`crate::blocking::DistConnection`], TLS via
//! `crate::blocking::tls::TlsDistConnection`, or a custom adapter you
//! bring).
//!
//! ## Main entry points
//!
//! - [`Pool`] - the pool handle. Construct via [`Pool::with_connector`];
//!   optionally attach a health check via [`Pool::with_liveness_probe`].
//! - [`Pool::add_peer`] / [`Pool::add_peer_with_policy`] /
//!   [`Pool::remove_peer`] - register and tear down a peer by node name.
//! - [`Pool::with_peer`] - run a closure on one peer's adapter and `Rpc`.
//! - [`Pool::fan_out`] - run a closure in parallel on every `Up` peer and
//!   collect the results. With [`PoolConfig::fan_out_wait_connecting`],
//!   peers already `Connecting` when the call snapshots the pool are also
//!   dispatched if they reach `Up` within the per-peer budget.
//! - [`Pool::poll_events`] - drain lifecycle events (`PeerUp`, `PeerDown`,
//!   reconnect transitions, queue overflow).
//! - [`Pool::peers`] / [`Pool::healthy_count`] - snapshot current state.
//! - [`Pool::shutdown`] - explicit teardown; also runs on `Drop`. Each worker
//!   gets a bounded grace period, and the returned [`ShutdownResult`] lists
//!   peers as joined, panicked, or abandoned (detached after the deadline).
//!   `Drop` discards that result, so call `shutdown` to inspect it.
//!
//! The shared configuration, event, snapshot, and fan-out types live in
//! [`crate::pool`] and are re-exported here, so most callers do
//! not name that module directly.
//!
//! ## Related modules
//!
//! - `crate::pool::tokio` (`features = ["pool", "tokio"]`) - the async
//!   sibling, built on the same shared pool types.
//! - [`crate::pool`] - shared config, event, snapshot, and result types.
//! - [`crate`] - the `Adapter` trait and distribution protocol types.
//! - [`crate::blocking`] - the plaintext TCP adapter most connectors use;
//!   `crate::blocking::tls` (also needs `feature = "tls"`) for TLS.
//!
//! ## Runtime stance
//!
//! Blocking. One OS thread per peer; no async runtime. The pool is
//! generic over any `Adapter + Send + 'static`, so a custom adapter is
//! welcome as long as its `poll` blocks rather than `await`s. Each peer's
//! thread runs its own `poll` and dispatch loop independently, so the
//! failure or slow-down of one peer cannot stall another.

mod pool;

pub mod error;
pub mod types;

pub use crate::Adapter;
pub use crate::rpc::LocalCaller;
// Peers are addressed by `NodeName` throughout the pool API, so a
// consumer must be able to spell it without depending on erly-symbols.
pub use erly_symbols::NodeName;
pub use error::{ConnectError, PoolError};
pub use pool::Pool;
pub use types::{
    FanOutError, FanOutResult, PeerDownReason, PeerFailure, PeerSnapshot, PeerState, PoolConfig,
    PoolEvent, ReconnectPolicy, ShutdownResult, SkipReason,
};

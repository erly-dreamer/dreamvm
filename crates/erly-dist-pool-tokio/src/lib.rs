//! Async connection pool for BEAM distribution adapters, keyed by
//! [`NodeName`](erly_symbols::NodeName).
//!
//! Hold many peer connections open at once and let the pool own each peer's
//! lifecycle: background connect, reconnect on drop according to a
//! [`ReconnectPolicy`], and lifecycle [`PoolEvent`]s the caller drains. Run
//! a closure on one named peer with [`Pool::with_peer`], or fan an operation
//! out across every healthy peer in parallel with [`Pool::fan_out`].
//!
//! ## Quick start
//!
//! The pool is generic over your own [`AsyncAdapter`]: the connector closure
//! passed to [`Pool::with_connector`] decides the concrete transport. For
//! plaintext TCP, build the adapter with `erly-erldist-tokio`'s `connect`. The
//! closure must return an already-live adapter (handshake complete); the pool
//! begins driving it immediately.
//!
//! ```ignore
//! // `ignore`: the connector requires a concrete `AsyncAdapter` the reader
//! // supplies (here, `erly-erldist-tokio`'s `DistConnection`).
//! use std::time::Duration;
//!
//! use erly_dist_pool_tokio::{
//!     ConnectError, LocalCaller, Pool, PoolConfig, PoolLayout, ReconnectPolicy,
//! };
//! use erly_erldist::{DFlags, HandshakeIdentity, HandshakeRole};
//! use erly_erldist_tokio::{ConnectOptions, connect};
//! use erly_symbols::NodeName;
//!
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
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
//! let pool = Pool::with_connector(
//!     config, local_caller, PoolLayout::default(), move |peer| {
//!         let local = local_identity.clone();
//!         let peer = peer.clone();
//!         Box::pin(async move {
//!             connect(&local, &peer, "cookie", &ConnectOptions::default())
//!                 .await
//!                 .map_err(ConnectError::new)
//!         })
//!     },
//! );
//!
//! let target = NodeName::parse("target@127.0.0.1").unwrap();
//! pool.add_peer(target.clone()).await;
//!
//! // `with_peer` runs a closure on the peer's adapter and `Rpc`; it
//! // resolves once the peer has reached `Up`.
//! let reply: u32 = pool
//!     .with_peer(&target, |_adapter, _rpc| Box::pin(async move { 42 }))
//!     .await?;
//! assert_eq!(reply, 42);
//!
//! // `fan_out` runs the closure on every `Up` peer in parallel.
//! let results = pool
//!     .fan_out(
//!         |_adapter, _rpc| Box::pin(async move { 1u32 }),
//!         Duration::from_secs(5),
//!     )
//!     .await;
//!
//! pool.shutdown().await;
//! # Ok(())
//! # }
//! ```
//!
//! ## Background
//!
//! A BEAM distribution link is a long-lived TCP connection between two nodes,
//! supervised by `net_ticktime`. A *dist pool* owns a set of these links: it
//! tracks per-peer state, reconnects on drop according to a [`ReconnectPolicy`],
//! and emits [`PoolEvent`]s the caller can drain. OTP's `net_kernel:connect/1`
//! plays the same role inside the VM; this crate is the Rust-side equivalent
//! for callers that drive their own async adapters.
//!
//! If you are coming from the BEAM side: this is the Rust equivalent of a `pg`
//! or `net_kernel`-managed connection set, except each peer runs in its own
//! tokio task and you address peers by `NodeName` rather than by registered
//! process.
//!
//! The pool is generic over [`AsyncAdapter`]. The connector closure you supply
//! decides the concrete transport (plaintext TCP via `erly-erldist-tokio`, TLS
//! via `erly-erldist-tls-tokio`, or a custom adapter you bring).
//!
//! ## Main entry points
//!
//! - [`Pool`] - the pool handle. Construct via [`Pool::with_connector`]; cheap
//!   to clone, clones share one peer set.
//! - [`Pool::with_liveness_probe`] - validate each fresh adapter before the
//!   pool publishes it as `Up`.
//! - [`PoolLayout`] - per-task (`TaskPerPeer`, default) or coordinator-shared
//!   (`Multiplexed`) hosting; both expose the same API.
//! - [`Pool::add_peer`] / [`Pool::remove_peer`] - register and tear down a peer
//!   by node name.
//! - [`Pool::with_peer`] - run a closure on one peer's adapter and `Rpc`.
//! - [`Pool::fan_out`] - run a closure on every `Up` peer in parallel and
//!   collect the results.
//! - [`Pool::poll_events`] / [`Pool::subscribe_events`] - drain lifecycle
//!   events (`PeerUp`, `PeerDown`, reconnect transitions, queue overflow).
//! - [`Pool::peers`] / [`Pool::healthy_count`] - snapshot current state.
//! - [`Pool::shutdown`] - graceful drain of all peers and background tasks.
//!
//! The shared configuration, event, snapshot, and fan-out types live in
//! `erly-dist-pool-types` and are re-exported here, so most callers do not
//! name that crate directly.
//!
//! ## Related crates
//!
//! - `erly-dist-pool-blocking` - thread-per-peer sibling with the same public
//!   surface, for callers that prefer blocking I/O.
//! - `erly-dist-pool-types` - shared config, event, snapshot, and result types.
//! - `erly-erldist` - the `AsyncAdapter` trait and distribution protocol types.
//! - `erly-erldist-tokio` - the plaintext TCP adapter most connectors use;
//!   `erly-erldist-tls-tokio` for TLS.
//!
//! ## Runtime stance
//!
//! Tokio. One task per peer by default (`TaskPerPeer`); the `Multiplexed`
//! layout drives a group of peers from one coordinator task to cut per-peer
//! overhead at very high peer counts. Either way the failure or slow-down of
//! one peer cannot stall another: per-peer panics are caught and surfaced as
//! [`PeerDownReason::Panicked`] events. There is no built-in transport; the
//! connector closure supplies the adapter, so the pool works with plaintext
//! TCP, TLS, or any custom adapter you implement.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod actor;
mod coordinator;
mod layout;
mod pool;

pub use layout::PoolLayout;
pub use pool::{EventStream, Pool};

// Re-export shared pool types so callers need only this crate.
pub use erly_dist_pool_types::{
    ConnectError, FanOutError, FanOutResult, PeerDownReason, PeerFailure, PeerSnapshot, PeerState,
    PoolConfig, PoolError, PoolEvent, ReconnectPolicy, ShutdownResult, SkipReason,
};

// Re-export the async adapter trait and LocalCaller for convenience.
pub use erly_erldist::AsyncAdapter;
pub use erly_rpc::LocalCaller;
// Peers are addressed by `NodeName` throughout the pool API, so a
// consumer must be able to spell it without depending on erly-symbols.
pub use erly_symbols::NodeName;

//! Shared types for the erly dist-pool tier: configuration, lifecycle
//! events, peer snapshots, and fan-out results used by both the
//! blocking and tokio pool clients.
//!
//! The blocking and tokio pool modules both depend on
//! this crate so the two are siblings rather than one re-exporting the
//! other's types. Each runtime pool re-exports everything here from its
//! own prelude, so most callers name this crate only when they want
//! to share types across both runtimes.
//!
//! ## Quick start
//!
//! ```
//! use std::time::Duration;
//!
//! use erly_dist::pool::{PoolConfig, ReconnectPolicy};
//!
//! let config = PoolConfig {
//!     reconnect: ReconnectPolicy::FixedDelay {
//!         delay: Duration::from_secs(2),
//!         max_attempts: None,
//!     },
//!     ..PoolConfig::default()
//! };
//!
//! assert_eq!(config.max_pending_events, 1024);
//! ```
//!
//! ## Background
//!
//! A BEAM distribution link is a long-lived TCP connection between two
//! nodes, supervised by `net_ticktime`. A *dist pool* owns a set of
//! these links: it tracks per-peer state, reconnects on drop according
//! to a policy, and emits lifecycle events the caller can drain. The
//! blocking and tokio pools expose the same public surface; collecting
//! the shared types here keeps that surface in one place so a change
//! lands in both pools at once.
//!
//! ## Main types
//!
//! - [`PoolConfig`] - construction parameters for a pool.
//! - [`ReconnectPolicy`] - reconnect schedule after a peer drops.
//! - [`PoolEvent`] - lifecycle event (peer up / down, reconnect
//!   attempts, queue overflow).
//! - [`PeerDownReason`], [`PeerFailure`], [`PeerState`], [`PeerSnapshot`] - per-peer
//!   observability.
//! - [`FanOutResult`], [`FanOutError`], [`SkipReason`] - the return
//!   shape of `Pool::fan_out`.
//! - [`PoolError`], [`ConnectError`] - errors from pool methods and
//!   connector closures.
//! - [`ShutdownResult`] - per-peer outcome of a pool shutdown.
//!
//! ## Related crates
//!
//! - `crate::pool::blocking` - thread-per-peer pool that drives a
//!   dist connection on each peer's OS thread (requires `feature = "blocking"`).
//! - `crate::pool::tokio` - tokio sibling that drives each peer in
//!   its own task (requires `feature = "tokio"`).
//! - `erly-symbols` - provides `NodeName`, carried by several types
//!   here.
//!
//! ## Runtime stance
//!
//! Pure data. No I/O, no threads, no async runtime. Every type is
//! `Send + Sync + 'static` where its fields allow; events and
//! snapshots are `Clone`.

pub mod error;
pub mod types;

#[cfg(feature = "blocking")]
#[allow(clippy::missing_errors_doc, clippy::missing_panics_doc)]
pub mod blocking;
#[cfg(feature = "tokio")]
#[allow(clippy::missing_errors_doc, clippy::missing_panics_doc)]
pub mod tokio;

// `NodeName` keys every peer-addressed type below, so a consumer must
// be able to spell it without depending on erly-symbols.
pub use erly_symbols::NodeName;
pub use error::{ConnectError, PoolError};
pub use types::{
    FanOutError, FanOutResult, PeerDownReason, PeerFailure, PeerSnapshot, PeerState, PoolConfig,
    PoolEvent, ReconnectPolicy, ShutdownResult, SkipReason,
};

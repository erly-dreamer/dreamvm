//! Fleet-wide cluster query layer with per-target failure isolation.
//!
//! Composes [`erly_dist_pool_blocking::Pool`] (multi-connection management)
//! with [`erly_cluster::Session`] (per-node typed introspection verbs) to fan
//! a typed verb across every peer the pool currently reports as `Up`. Each
//! peer's outcome lands in its own bucket, so a slow or failing peer does not
//! poison the survey: it is recorded in [`FleetResult::failures`] while the
//! rest of the peers continue.
//!
//! ## Quick start
//!
//! ```no_run
//! use std::time::Duration;
//! use erly_cluster_fanout::FleetSession;
//!
//! # fn example<A: erly_erldist::Adapter + Send + 'static>(
//! #     pool: &mut erly_dist_pool_blocking::Pool<A>,
//! # ) {
//! let mut fleet = FleetSession::new(pool);
//!
//! let result = fleet.process_count(Duration::from_secs(5));
//!
//! for (node, count) in &result.successes {
//!     println!("{node}: {count} processes");
//! }
//! for (node, err) in &result.failures {
//!     eprintln!("{node} failed: {err}");
//! }
//! # }
//! ```
//!
//! ## Background
//!
//! This crate is the Rust expression of OTP's `rpc:multicall/4` and
//! `gen_server:abcast/3` shape: run one per-node operation against every
//! peer in a cluster and collect the outcomes. Where `multicall` bakes in the
//! MFA call and returns `{ResL, BadNodes}`, [`FleetSession::fan_out`] takes a
//! closure over an [`erly_cluster::Session`] and returns the three-bucket
//! [`FleetResult<R>`]: successes, failures, and peers that were skipped
//! because they were not connected when the survey started.
//!
//! A [`FleetSession`] borrows a mutable [`erly_dist_pool_blocking::Pool`] and
//! dispatches each peer's closure to that peer's dedicated worker thread, so
//! total wall time is bounded by the slowest peer rather than the sum.
//!
//! ## Main entry points
//!
//! - [`FleetSession`] - the session handle. Construct it over a borrowed
//!   [`erly_dist_pool_blocking::Pool`].
//! - [`FleetSession::fan_out`] - the core primitive: run a closure against
//!   every `Up` peer with per-target failure isolation.
//! - Typed fleet-wide verbs built on `fan_out`: `process_count`,
//!   `nodes_view`, `nodes_connected_view`, `registered_locally`,
//!   `whereis_locally`, `applications`, `system_info`, `memory`,
//!   `ets_tables`.
//! - Aggregation helpers: `whereis_anywhere`, `cluster_topology`,
//!   [`health_fingerprints`](FleetSession::health_fingerprints) and
//!   [`partition_view`](FleetSession::partition_view).
//! - [`FleetResult<T>`] - the three-bucket outcome (`successes`, `failures`,
//!   `skipped`).
//! - [`FleetError`] - per-peer failure cause, preserving the typed source so
//!   callers can tell retryable failures (`Timeout`, `NodeDown`) from fatal
//!   ones (`BadRpc`, `BadReply`) without string-matching.
//! - [`PartitionView`] / [`HealthFingerprint`] - cluster-shape diagnostics.
//!
//! ## Related crates
//!
//! - `erly-cluster` - the per-node typed introspection codec this crate
//!   drives against every peer.
//! - `erly-dist-pool-blocking` - the multi-connection pool this crate
//!   borrows. Owns connection lifecycle, reconnect policy, and the per-peer
//!   worker threads.
//!
//! ## Runtime stance and limitations
//!
//! Blocking, generic over [`erly_erldist::Adapter`]. Each verb is a
//! synchronous survey that returns once every `Up` peer has answered or timed
//! out. There is no async runtime, no logging, and no caching: outcomes are
//! typed values the caller folds into their own event loop.
//!
//! [`FleetSession`] borrows the pool mutably and is `!Sync`; a consumer that
//! wants concurrent surveys wraps the pool in `Mutex<Pool<A>>` and rebuilds a
//! [`FleetSession`] per access. The surface is read-only; fleet-wide mutation
//! is out of scope.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod error;
mod fingerprint;
mod partition;
mod result;
mod session;

pub use error::FleetError;
pub use fingerprint::HealthFingerprint;
pub use partition::PartitionView;
pub use result::FleetResult;
pub use session::FleetSession;

// Re-exports of types that appear in the public surface, so consumers
// pattern-matching `FleetResult::skipped` / `PartitionView` / `FleetError`
// can name them without adding a direct dependency on the originating crate.
pub use erly_dist_pool_blocking::SkipReason;
pub use erly_erldist::NodeDownReason;

// Re-exports from erly-cluster (types in the public surface).
pub use erly_cluster::app::ApplicationEntry;
pub use erly_cluster::ets::EtsTableId;
pub use erly_cluster::process::{RegisteredEntry, WhereisTarget};
pub use erly_cluster::system::{
    MemorySnapshot, StatisticsKey, StatisticsValue, SystemInfoKey, SystemInfoValue,
};

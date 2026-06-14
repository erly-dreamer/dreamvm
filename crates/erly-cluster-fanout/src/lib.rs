//! Fleet-wide cluster query layer.
//!
//! Composes [`erly_dist_pool_blocking::Pool`] (multi-connection management) with
//! [`erly_cluster::Session`] (per-node typed introspection verbs) to
//! produce fleet-level queries: fan a typed verb across every peer in `Up` state
//! with per-target failure isolation.
//!
//! The load-bearing property: a misbehaving peer does not poison the survey.
//! Its result lands in [`FleetResult::failures`] while the rest of the peers
//! continue.
//!
//! # Example
//!
//! ```no_run
//! use std::time::Duration;
//! use erly_cluster_fanout::FleetSession;
//!
//! # fn example<A: erly_erldist::Adapter + Send + 'static>(pool: &mut erly_dist_pool_blocking::Pool<A>) {
//! let mut fleet = FleetSession::new(pool);
//! let result = fleet.process_count(Duration::from_secs(5));
//! for (node, count) in &result.successes {
//!     println!("{node}: {count} processes");
//! }
//! # }
//! ```
//!
//! Layer 7 per `crates/xtask/src/main.rs::layer_map`. Blocking, sans-io,
//! thread-per-peer parallel execution (ADR 0030).
//!
//! See `docs/crates/erly-cluster-fanout.md` for full scope, design notes,
//! and open questions.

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

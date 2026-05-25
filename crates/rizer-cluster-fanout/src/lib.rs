//! Fleet-wide cluster query layer.
//!
//! Composes [`rizer_dist_pool_blocking::Pool`] (multi-connection management) with
//! [`rizer_cluster::Session`] (per-node typed introspection verbs) to
//! produce fleet-level queries: fan a typed verb across every healthy peer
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
//! use rizer_rpc::LocalCaller;
//! use rizer_cluster_fanout::FleetSession;
//!
//! # fn example<A: rizer_erldist::Adapter>(pool: &mut rizer_dist_pool_blocking::Pool<A>, local: LocalCaller) {
//! let mut fleet = FleetSession::new(pool, local);
//! let result = fleet.process_count(Duration::from_secs(5));
//! for (node, count) in &result.successes {
//!     println!("{node}: {count} processes");
//! }
//! # }
//! ```
//!
//! Layer 7 per `crates/xtask/src/main.rs::layer_map`. Blocking, sans-io,
//! sequential at v0.1.
//!
//! See `docs/crates/rizer-cluster-fanout.md` for full scope, design notes,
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

// Re-exports from rizer-cluster (types in the public surface).
pub use rizer_cluster::app::ApplicationEntry;
pub use rizer_cluster::ets::EtsTableId;
pub use rizer_cluster::process::{RegisteredEntry, WhereisTarget};
pub use rizer_cluster::system::{
    MemorySnapshot, StatisticsKey, StatisticsValue, SystemInfoKey, SystemInfoValue,
};

//! Durable, location-transparent virtual actors ("grains").
//!
//! Grains are identity-addressed (`{GrainType, GrainId}`) virtual actors that activate on first
//! message arrival, fence storage mutations with monotonic [`GrainEpoch`](crate::grain::GrainEpoch)s,
//! deduplicate retries by [`RequestId`](crate::grain::RequestId), replay deterministic external
//! effects via [`DurabilityMode::Journal`](crate::grain::DurabilityMode::Journal), and passivate
//! cleanly when idle.
//!
//! When the `tokio` feature is enabled (on in `actors`, `cluster`, and default `full` profiles),
//! [`GrainSpec`](crate::grain::GrainSpec) and [`GrainCtx`](crate::grain::GrainCtx) provide async
//! handlers whose state is borrowed exclusively via synchronous `ctx.state(|s| ...)` and
//! `ctx.update(|s| ...)` closures so `&State` and `&mut State` never cross `.await` points,
//! keeping `ReentrancyPolicy::CallChain` (`A -> B -> A`) and `ReentrancyPolicy::Interleave` sound
//! in `#![forbid(unsafe_code)]` Rust.
//!
//! On Tokio-free embedded builds (`--no-default-features --features beam-core,grains`),
//! [`SyncGrainSpec`](crate::grain::SyncGrainSpec), [`SyncGrainCtx`](crate::grain::SyncGrainCtx),
//! and [`SyncGrainRef`](crate::grain::SyncGrainRef) remain available with zero `tokio`
//! dependencies.
//!
//! Stability: experimental; may change before 1.0.

pub use dreamvm_host_runtime::grain_host::{
    ActivationMode, ActivationSemaphore, ArbiterShard, BranchId, BranchMeta, BranchRecord, ChainId,
    DEFAULT_DEDUP_CAPACITY, DEFAULT_DRAIN_WINDOW, DEFAULT_LEASE_TTL,
    DEFAULT_MAX_CONCURRENT_ACTIVATIONS, DedupAdmission, DedupEntry, DedupKey, DueReminder,
    DurabilityMode, FaultAction, FaultOp, ForwarderReply, ForwardingBuffer, FsWalConfig,
    FsWalGrainStore, GrainCodec, GrainDirectory, GrainEpoch, GrainError, GrainHost, GrainHostInfo,
    GrainId, GrainKey, GrainOptions, GrainResidence, GrainStorageAdapter, HandoffTargetBuffer,
    HotGrainSnapshot, InFlightDedup, InMemoryGrainStore, JournalFilter, JournalRecord,
    JournalReplayCursor, JournalTurnKind, LoadedGrainRecord, MemFaultInjector, MergeFn,
    PartitionPolicy, PassivationOutcome, QuorumLease, ReconcileRefusal, ReentrancyGate,
    ReentrancyPolicy, ReminderDelivery, ReminderId, ReminderRecord, ReminderSchedule,
    ReminderScheduler, RequestDedupRing, RequestId, SnapshotPayloadKind, SnapshotRecord,
    StaleEpoch, StatelessWorkerPool, StorageError, StoreId, SyncGrainCtx, SyncGrainRef,
    SyncGrainSpec, build_snapshot_record, decode_grain_bytes, encode_grain_bytes,
    filter_should_journal, wake_with_schema_upcast,
};
#[cfg(feature = "tokio")]
pub use dreamvm_host_runtime::grain_host::{GrainCall, GrainCtx, GrainRef, GrainSpec};

#[cfg(all(feature = "cluster", feature = "tokio"))]
pub use dreamvm_cluster::grain_dist::{
    ClusterGrainCoordinator, ClusterGrainResidence, ConsistentHashRing, GrainCacheHint, RingMember,
    TurnExecutionMode,
};
#[cfg(all(feature = "cluster", feature = "tokio"))]
pub use dreamvm_host_runtime::grain_host::cluster_node_slot;

/// Enable distributed grain routing, consistent-hash arbitration, residence caching, and live
/// handoffs on a [`NamedVm`](crate::distribution::NamedVm) (`features = ["grains", "cluster"]`).
/// Calling it again, or from several tasks at once, returns the same coordinator.
///
/// Every node that can host a durable grain type must register it with one shared store:
/// each activation reads the store of the node it starts on, so with a store per node a
/// grain that later activates on another node reads that node's older state. Lease
/// heartbeats compare each durable type's [`StoreId`], and a node
/// that finds a peer storing the type elsewhere refuses to activate or move its grains with
/// [`GrainError::StoreMismatch`] until that peer reports the same store.
///
/// # Errors
///
/// Returns [`GrainError`] if spawning the cluster grain endpoint fails; grains then stay
/// unclustered, as before the call.
#[cfg(all(feature = "cluster", feature = "tokio"))]
pub async fn enable_cluster_grains(
    vm: &crate::distribution::NamedVm,
    configured_voters: impl IntoIterator<Item = erly_symbols::NodeName>,
) -> Result<std::sync::Arc<ClusterGrainCoordinator>, GrainError> {
    vm.node()
        .enable_grain_cluster(std::sync::Arc::clone(vm.core_node()), configured_voters)
        .await
}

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
//! Custom storage backends and fault-injection hooks live under [`storage`](crate::grain::storage).
//!
//! Stability: experimental; may change before 1.0.

pub use dreamvm_host_runtime::grain_host::{
    ActivationMode, DurabilityMode, FsWalConfig, FsWalGrainStore, GrainCodec, GrainEpoch,
    GrainError, GrainHost, GrainHostInfo, GrainId, GrainInitContext, GrainKey, GrainOptions,
    HotGrainSnapshot, InMemoryGrainStore, IntoGrainStore, JournalFilter, MergeFn, PartitionPolicy,
    PassivationOutcome, ReconcileRefusal, ReentrancyPolicy, ReminderDelivery, ReminderId,
    ReminderSchedule, RequestId, ScopedSyncGrainRef, StorageError, SweepOutcome, SyncGrainCtx,
    SyncGrainRef, SyncGrainSpec,
};
#[cfg(feature = "tokio")]
pub use dreamvm_host_runtime::grain_host::{
    GrainCall, GrainCtx, GrainRef, GrainSpec, ScopedGrainRef,
};

/// Grain state wrapper that serializes `T` as JSON via serde.
///
/// An alias for [`crate::codec::Json<T>`] with grain-friendly naming: a
/// `GrainSpec` whose `State = JsonState<MyState>` stores and restores its
/// state as JSON text.
#[cfg(feature = "serde")]
pub type JsonState<T> = crate::codec::Json<T>;

#[cfg(all(feature = "cluster", feature = "tokio"))]
pub use dreamvm_cluster::grain_dist::{ClusterGrainCoordinator, ClusterGrainResidence};

/// Custom storage adapter SPI, wire records, codec helpers, and deterministic fault injection.
///
/// Stability: experimental; may change before 1.0.
pub mod storage {
    pub use dreamvm_host_runtime::grain_host::{
        BranchId, BranchMeta, BranchRecord, CancelReceipt, ChainId, DedupEntry, DedupKey,
        FaultAction, FaultOp, GrainStorageAdapter, JournalRecord, JournalTurnKind, ListKeysPage,
        LoadedGrainRecord, MemFaultInjector, ReminderRecord, RewriteLoadOutcome,
        SnapshotPayloadKind, SnapshotRecord, StaleEpoch, StoreId, decode_grain_bytes,
        encode_grain_bytes,
    };
}

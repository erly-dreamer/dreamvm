#![forbid(unsafe_code)]

//! Host-runtime execution, directory routing, deterministic journal replay, and borrow-safe
//! Rust SDK bindings for durable virtual actors ("grains").
//!
//! Compiles cleanly with zero `tokio` dependencies when `dreamvm-host-runtime` is built with
//! `--no-default-features --features beam-core,grains` (exposing synchronous
//! [`crate::grain_host::SyncGrainSpec`], [`crate::grain_host::SyncGrainCtx`],
//! [`crate::grain_host::SyncGrainRef`], and [`crate::grain_host::GrainHost`]), and unlocks async
//! [`crate::grain_host::GrainSpec`], [`crate::grain_host::GrainCtx`], and
//! [`crate::grain_host::GrainRef`] with full `None | CallChain | Interleave` reentrancy when
//! `feature = "tokio"` is enabled.

#[cfg(feature = "tokio")]
mod async_turn;
mod grain_pid;
#[cfg(all(feature = "cluster", feature = "tokio"))]
mod handoff;
pub(crate) mod kernel;
#[cfg(all(test, feature = "tokio"))]
mod lifecycle_tests;
#[cfg(feature = "tokio")]
pub(crate) mod mailbox;
pub(crate) mod slot_table;
pub(crate) mod storage_exec;
pub(crate) mod turn;
mod turn_gate;

use core::fmt;
use core::marker::PhantomData;
#[cfg(feature = "tokio")]
use core::sync::atomic::AtomicU32;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::collections::HashMap;
#[cfg(all(feature = "cluster", feature = "tokio"))]
use std::collections::HashSet;
#[cfg(feature = "tokio")]
use std::collections::VecDeque;
#[cfg(feature = "tokio")]
use std::future::Future;
#[cfg(feature = "tokio")]
use std::pin::Pin;
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard, PoisonError, RwLock, Weak};
use std::time::{Duration, Instant};

pub use crate::sdk::NoMessage;
#[cfg(all(feature = "cluster", feature = "tokio"))]
use dreamvm_cluster::grain_dist::{
    ClusterGrainCoordinator, ClusterGrainResidence, FailoverResolveOutcome, GrainCacheHint,
    GrainProbeResp, GrainWireMessage, HandoffFrame, HandoffId, LeaseHeartbeatAck, RingMember,
    TurnExecutionMode,
};
use dreamvm_core_actor::grain::EffectStep;
#[cfg(all(feature = "cluster", feature = "tokio"))]
use dreamvm_core_actor::grain::MIN_LEASE_TTL;
#[cfg(feature = "tokio")]
use dreamvm_core_actor::grain::RehydratedGrain;
pub use dreamvm_core_actor::grain::{
    ActivationMode, ActivationSemaphore, ArbiterShard, BranchId, BranchMeta, BranchRecord,
    CancelReceipt, ChainId, DEFAULT_DEDUP_CAPACITY, DEFAULT_DRAIN_WINDOW, DEFAULT_LEASE_TTL,
    DEFAULT_MAX_CONCURRENT_ACTIVATIONS, DEFAULT_MAX_JOURNAL_ENTRIES_BEFORE_SNAPSHOT,
    DEFAULT_MAX_QUEUED_REQUESTS, DedupAdmission, DedupEntry, DedupKey, DueReminder, DurabilityMode,
    FaultAction, FaultOp, ForwarderReply, ForwardingBuffer, FsWalConfig, FsWalGrainStore,
    GrainDirectory, GrainEpoch, GrainError, GrainKey, GrainOptions, GrainResidence,
    GrainStorageAdapter, HandoffTargetBuffer, InFlightDedup, InMemoryGrainStore, IntoGrainStore,
    JournalFilter, JournalRecord, JournalReplayCursor, JournalTurnKind, ListKeysPage,
    LoadedGrainRecord, MemFaultInjector, PartitionPolicy, QuorumLease, ReconcileRefusal,
    ReentrancyGate, ReentrancyPolicy, ReminderId, ReminderLeaseToken, ReminderRecord,
    ReminderSchedule, ReminderScheduler, RequestDedupRing, RequestId, RewriteLoadOutcome,
    SnapshotPayloadKind, SnapshotRecord, StaleEpoch, StorageError, StoreId, build_snapshot_record,
    checked_effect_ordinal, filter_should_journal, reminder_occurrence_id, wake_with_schema_upcast,
};
use dreamvm_core_actor::grain::{OwnedActivationPermit, PublishedClusterView, StatelessWorkerPool};
use dreamvm_core_actor::instant_after;
use dreamvm_core_bif::VmExtensions;
use dreamvm_core_word::{AtomTable, RawWord};
use dreamvm_nif::Bytes;
use dreamvm_nif::OwnedTerm;
use dreamvm_nif::core_codec::{BeamDecode, BeamEncode};
use erly_symbols::Atom;
#[cfg(feature = "tokio")]
use erly_symbols::NodeName;
#[cfg(feature = "tokio")]
use futures_util::stream::{FuturesUnordered, StreamExt};

#[cfg(feature = "tokio")]
use self::async_turn::AsyncActivation;
#[cfg(feature = "tokio")]
pub use self::async_turn::{GrainCtx, ScopedGrainRef};
use self::grain_pid::OwnedGrainPid;
use self::kernel::{
    LocalPayload, LocalReply, reminder_already_committed, reminder_dedup_key,
    should_auto_compact_journal,
};
#[cfg(feature = "tokio")]
use self::mailbox::{
    Eviction, EvictionCause, GrainMailbox, MailQueue, MailSlot, QueuedMail, grain_mailbox,
};
use self::slot_table::SlotActivationClaim;
use self::slot_table::{
    CachePadded, GrainSlotTable, PurgeProbe, ResidentHandle, SlotProbe, SlotWaiter,
};
use self::storage_exec::StorageExecutor;
use self::turn::{
    EffectScope, OwnedLiveEffectGuard, ReminderIds, TurnRecord, append_is_ambiguous, borrow_state,
    is_too_large, snapshot_with_receipt,
};
pub(crate) use self::turn::{lock, read_lock, write_lock};
use self::turn_gate::TurnGate;
use crate::CoreNode;
use crate::core_host::homes::CoreNodeInner;

/// Strongly-typed reconciliation callback required when
/// [`PartitionPolicy::Availability`] is configured on a [`GrainSpec`] or [`SyncGrainSpec`].
pub type MergeFn<S> = fn(&mut S, S, &BranchMeta) -> Result<(), GrainError>;

/// One reconciled branch: its folded state as grain bytes and the stored record it was
/// folded from.
type BranchState = (Vec<u8>, BranchRecord);

/// A merged main copy's snapshot to commit with the merge: its writer epoch, the record, and
/// the journal turn it covers. `None` for a grain without durable state.
type MergedSnapshot = Option<(u64, SnapshotRecord, u64)>;

/// Folds the `branches` still in `store` into the live main `state` with `merge` and
/// commits the result, the branch deletions and their seals in one storage operation, so a
/// branch is merged at most once and a write it missed is never deleted. The main copy's
/// activation runs this as one step. Returns the number of branches merged, encoded as
/// grain bytes.
///
/// # Errors
///
/// Returns `Storage(BranchChanged)` without changing `state` if a branch was rewritten
/// after it was folded; reconciliation then starts over.
fn merge_branches_into<S: GrainCodec>(
    host: &GrainHost,
    store: &dyn GrainStorageAdapter,
    key: &GrainKey,
    merge: Option<MergeFn<S>>,
    state: &Mutex<S>,
    branches: Vec<BranchState>,
    snapshot_of: impl FnOnce(&S) -> Result<MergedSnapshot, GrainError>,
) -> Result<Vec<u8>, GrainError> {
    let merge = merge.ok_or(GrainError::MissingMergeHandler)?;
    let stored: HashMap<BranchId, BranchRecord> = store
        .list_branches(key)?
        .into_iter()
        .map(|b| (b.branch_id, b))
        .collect();
    let mut state = state.lock().unwrap_or_else(PoisonError::into_inner);
    let mut merged: S = decode_grain_bytes(&encode_grain_bytes(&*state)?)?;
    let mut consumed = Vec::new();
    for (bytes, record) in branches {
        match stored.get(&record.branch_id) {
            // Already merged by an earlier reconciliation.
            None => {}
            Some(current) if *current != record => {
                return Err(GrainError::Storage(StorageError::BranchChanged));
            }
            Some(_) => {
                merge(&mut merged, decode_grain_bytes(&bytes)?, &record.meta)?;
                consumed.push(record);
            }
        }
    }
    if !consumed.is_empty() {
        let snapshot = snapshot_of(&merged)?;
        let (epoch, snapshot) = match &snapshot {
            Some((epoch, snap, prune_through)) => (*epoch, Some((snap, *prune_through))),
            None => (0, None),
        };
        store.merge_branches(key, epoch, snapshot, &consumed)?;
        *state = merged;
        for branch in &consumed {
            host.clear_local_branch(key, branch.branch_id);
        }
    }
    encode_grain_bytes(&(consumed.len() as u64))
}

/// How many times reconciliation starts over when a branch changes while it is merging.
const RECONCILE_ATTEMPTS: usize = 3;

/// The snapshot a durable main copy at `epoch` saves with a merge, covering every turn its
/// journal holds.
fn merged_snapshot<S: GrainCodec>(
    options: GrainOptions,
    epoch: GrainEpoch,
    cursor: &Mutex<JournalReplayCursor>,
    dedup_ring: &Mutex<RequestDedupRing>,
    merged: &S,
) -> Result<MergedSnapshot, GrainError> {
    if options.durability == DurabilityMode::None {
        return Ok(None);
    }
    let last_seq = cursor
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .last_turn_seq();
    let snap = build_snapshot_record(
        epoch,
        last_seq,
        options.schema,
        SnapshotPayloadKind::PortableEtf,
        encode_grain_bytes(merged)?,
        &dedup_ring.lock().unwrap_or_else(PoisonError::into_inner),
    );
    Ok(Some((epoch.as_u64(), snap, last_seq)))
}

/// Whether an activation of a grain with `options` is its main copy and folds the stored
/// branches in as it starts, as an Erlang or Elixir grain's main copy does. Without the
/// majority there is nothing to merge into: the activation is a branch.
fn merges_on_activation(host: &GrainHost, options: GrainOptions) -> bool {
    options.partition == PartitionPolicy::Availability
        && matches!(options.activation, ActivationMode::Single { .. })
        && host.quorum.has_quorum()
}

std::thread_local! {
    /// Keys of the `Availability` grains whose turn is running on this thread, innermost
    /// last. Reconciling one of them from inside its own turn would wait on itself.
    static TURN_KEYS: core::cell::RefCell<Vec<Arc<GrainKey>>> =
        const { core::cell::RefCell::new(Vec::new()) };
}

/// Marks `key`'s turn as running on this thread until dropped.
struct TurnKeyScope;

impl TurnKeyScope {
    fn enter(key: &Arc<GrainKey>) -> Self {
        TURN_KEYS.with(|keys| keys.borrow_mut().push(Arc::clone(key)));
        Self
    }
}

impl Drop for TurnKeyScope {
    fn drop(&mut self) {
        TURN_KEYS.with(|keys| {
            keys.borrow_mut().pop();
        });
    }
}

/// Refuses a reconciliation started from inside a turn of the grain it would merge into.
fn refuse_reconcile_from_own_turn(key: &GrainKey) -> Result<(), GrainError> {
    if TURN_KEYS.with(|keys| keys.borrow().iter().any(|k| **k == *key)) {
        return Err(GrainError::ReconcileRefused(ReconcileRefusal::OwnTurn));
    }
    Ok(())
}

/// The key an activation marks its turns with, for `Availability` grains only.
fn turn_key(key: &GrainKey, options: GrainOptions) -> Option<Arc<GrainKey>> {
    (options.partition == PartitionPolicy::Availability).then(|| Arc::new(key.clone()))
}

/// A minority-branch activation holds only what its node saw while cut off, so moving it
/// would publish that partial state as the grain's main copy.
#[cfg(all(feature = "cluster", feature = "tokio"))]
fn branch_handoff_refused() -> GrainError {
    GrainError::HandoffFailed(
        "a minority-branch activation is not a main copy and cannot move".into(),
    )
}

/// The mode a turn runs in. A branch activation runs every turn it accepted on its own
/// branch, even one that starts after its node is back in the majority, so an accepted call
/// or cast is never dropped or run twice. Routing stops sending it new work once the node
/// heals.
pub(crate) fn activation_turn_mode(mode: LocalTurnMode, branch: Option<BranchId>) -> LocalTurnMode {
    branch.map_or(mode, LocalTurnMode::MinorityBranch)
}

// ============================================================================
// Portable ETF v131 Value Codec (`GrainCodec`) & Ergonomic `GrainId` GAT
// ============================================================================

/// Encode any [`BeamEncode`] Rust value into canonical ETF v131 bytes (`131` prefix).
///
/// # Errors
///
/// Returns [`GrainError::CorruptSnapshot`] if `value` cannot be encoded as a valid BEAM term.
pub fn encode_grain_bytes<T: BeamEncode>(value: &T) -> Result<Vec<u8>, GrainError> {
    let owned = OwnedTerm::encode(value)
        .map_err(|e| GrainError::CorruptSnapshot(format!("grain term encode failed: {e}")))?;
    // Fast path for immediate integers, atoms, and empty lists (nil): emit canonical ETF v131
    // bytes directly without building an intermediate `erly_etf::Term` tree.
    if let Some(n) = owned.as_portable_small() {
        if let Ok(b) = u8::try_from(n) {
            return Ok(vec![131, 97, b]);
        }
        if let Ok(i) = i32::try_from(n) {
            let mut out = Vec::with_capacity(6);
            out.push(131);
            out.push(98);
            out.extend_from_slice(&i.to_be_bytes());
            return Ok(out);
        }
    } else if let Some(atom) = owned.as_portable_atom() {
        let bytes = atom.as_str().as_bytes();
        if bytes.len() <= u8::MAX as usize {
            let mut out = Vec::with_capacity(3 + bytes.len());
            out.push(131);
            out.push(119);
            out.push(bytes.len() as u8);
            out.extend_from_slice(bytes);
            return Ok(out);
        }
    } else if owned.slab().root == RawWord::nil() {
        return Ok(vec![131, 106]);
    }
    let term: erly_etf::Term = owned
        .decode::<erly_etf::Term>()
        .map_err(|e| GrainError::CorruptSnapshot(format!("grain ETF conversion failed: {e}")))?;
    Ok(erly_etf::encode_with_prefix(&term))
}

/// Decode canonical ETF v131 bytes (`131` prefix) into an owned Rust value `T`.
///
/// # Errors
///
/// Returns [`GrainError::CorruptSnapshot`] if `bytes` is malformed ETF or does not match `T`.
pub fn decode_grain_bytes<T>(bytes: &[u8]) -> Result<T, GrainError>
where
    T: for<'de> BeamDecode<'de>,
{
    // Fast path for canonical small integers without building an intermediate `erly_etf::Term`.
    match bytes {
        [131, 97, b] => {
            return OwnedTerm::from_i64(i64::from(*b))
                .decode::<T>()
                .map_err(|e| {
                    GrainError::CorruptSnapshot(format!("grain typed decode failed: {e}"))
                });
        }
        [131, 98, b0, b1, b2, b3] => {
            let v = i32::from_be_bytes([*b0, *b1, *b2, *b3]);
            return OwnedTerm::from_i64(i64::from(v))
                .decode::<T>()
                .map_err(|e| {
                    GrainError::CorruptSnapshot(format!("grain typed decode failed: {e}"))
                });
        }
        _ => {}
    }
    let term = erly_etf::decode_with_prefix(bytes)
        .map_err(|e| GrainError::CorruptSnapshot(format!("grain ETF decode failed: {e}")))?;
    let owned = OwnedTerm::encode(&term)
        .map_err(|e| GrainError::CorruptSnapshot(format!("grain slab import failed: {e}")))?;
    owned
        .decode::<T>()
        .map_err(|e| GrainError::CorruptSnapshot(format!("grain typed decode failed: {e}")))
}

/// First byte of a recorded failed effect. A recorded value is ETF, which always starts with
/// `131`, so the two cannot be confused.
const FAILED_EFFECT_TAG: u8 = 0;

/// Journal bytes for an effect's outcome: the value's ETF bytes, or the error behind
/// [`FAILED_EFFECT_TAG`], so replay returns the same `Result` without running the effect.
fn effect_record(outcome: Result<Vec<u8>, GrainError>) -> Vec<u8> {
    match outcome {
        Ok(bytes) => bytes,
        Err(err) => {
            let mut out = vec![FAILED_EFFECT_TAG];
            effect_error::encode(&err, &mut out);
            out
        }
    }
}

/// Whether `err` says this activation no longer owns the grain's main copy, so it must stop.
pub(crate) const fn is_fence_error(err: &GrainError) -> bool {
    matches!(
        err,
        GrainError::StaleEpoch(_) | GrainError::MinorityPartition | GrainError::LeaseExpired
    )
}

pub(crate) fn eviction_outcome(
    epoch: GrainEpoch,
    reason: &GrainError,
) -> slot_table::PassivationResult {
    Ok(if is_fence_error(reason) {
        PassivationOutcome::Fenced(reason.clone())
    } else {
        PassivationOutcome::Evicted { epoch }
    })
}

/// The outcome held by an [`effect_record`].
fn effect_outcome(record: &[u8]) -> Result<&[u8], GrainError> {
    match record.split_first() {
        Some((&FAILED_EFFECT_TAG, error)) => {
            Err(effect_error::decode(error).unwrap_or_else(|| {
                GrainError::CorruptSnapshot("unreadable recorded effect error".into())
            }))
        }
        _ => Ok(record),
    }
}

fn decode_restored_state<T: for<'de> BeamDecode<'de>>(
    bytes: &[u8],
    schema_version: u32,
) -> Result<T, GrainError> {
    decode_grain_bytes(bytes).map_err(|error| {
        let detail = match error {
            GrainError::CorruptSnapshot(detail) => detail,
            other => other.to_string(),
        };
        GrainError::StateDecode {
            schema_version,
            detail,
        }
    })
}

fn unregistered(grain_type: &Atom) -> GrainError {
    GrainError::UnregisteredGrainType {
        grain_type: grain_type.clone(),
    }
}

/// The byte form of a [`GrainError`], for a recorded effect's error and an error a cluster
/// peer relays: a variant tag followed by its fields, integers little-endian and text
/// length-prefixed.
mod effect_error {
    use dreamvm_core_actor::grain::{
        GrainError, ReconcileRefusal, ReminderId, StaleEpoch, StorageError,
    };
    use erly_symbols::{Atom, NodeName};

    pub(super) fn encode(err: &GrainError, out: &mut Vec<u8>) {
        match err {
            GrainError::StaleEpoch(s) => {
                out.push(0);
                stale(s, out);
            }
            GrainError::Storage(se) => {
                out.push(1);
                storage(se, out);
            }
            GrainError::MinorityPartition => out.push(2),
            GrainError::LeaseExpired => out.push(3),
            GrainError::ReentrantStateConflict {
                start_rev,
                current_rev,
            } => {
                out.push(4);
                ints(&[*start_rev, *current_rev], out);
            }
            GrainError::NewerSchema { stored, code } => {
                out.push(5);
                ints(&[u64::from(*stored), u64::from(*code)], out);
            }
            GrainError::MissingUpcast {
                from_schema,
                target_schema,
            } => {
                out.push(6);
                ints(&[u64::from(*from_schema), u64::from(*target_schema)], out);
            }
            GrainError::MissingJournalUpcast {
                from_schema,
                target_schema,
            } => {
                out.push(7);
                ints(&[u64::from(*from_schema), u64::from(*target_schema)], out);
            }
            GrainError::MissingMergeHandler => out.push(8),
            GrainError::CorruptSnapshot(msg) => {
                out.push(9);
                text(msg, out);
            }
            GrainError::ActivationQueueFull => out.push(10),
            GrainError::GrainNotFound => out.push(11),
            GrainError::ReminderNotFound(id) => {
                out.push(12);
                out.extend_from_slice(&id.as_u128().to_le_bytes());
            }
            GrainError::HandoffFailed(msg) => {
                out.push(13);
                text(msg, out);
            }
            GrainError::InvalidKey(msg) => {
                out.push(14);
                text(msg, out);
            }
            GrainError::ReconcileRefused(why) => {
                out.push(15);
                out.push(match why {
                    ReconcileRefusal::OwnTurn => 0,
                    ReconcileRefusal::MainCopyNotLocal => 1,
                });
            }
            GrainError::ReplayDiverged { turn_seq } => {
                out.push(16);
                ints(&[*turn_seq], out);
            }
            GrainError::StoreMismatch { grain_type, node } => {
                out.push(17);
                text(grain_type.as_str(), out);
                text(node.as_str(), out);
            }
            GrainError::CallTimedOut => out.push(18),
            GrainError::NestedInEffect => out.push(19),
            GrainError::PassivationRefused => out.push(20),
            GrainError::UnregisteredGrainType { grain_type } => {
                out.push(21);
                text(grain_type.as_str(), out);
            }
            GrainError::RegistrationKindMismatch {
                grain_type,
                registered,
                requested,
            } => {
                out.push(22);
                text(grain_type.as_str(), out);
                text(registered, out);
                text(requested, out);
            }
            GrainError::StateDecode {
                schema_version,
                detail,
            } => {
                out.push(23);
                ints(&[u64::from(*schema_version)], out);
                text(detail, out);
            }
        }
    }

    fn storage(err: &StorageError, out: &mut Vec<u8>) {
        match err {
            StorageError::StaleEpoch(s) => {
                out.push(0);
                stale(s, out);
            }
            StorageError::NonMonotonicJournal {
                last_seq,
                last_step,
                attempted_seq,
                attempted_step,
            } => {
                out.push(1);
                let steps = [u64::from(*last_step), u64::from(*attempted_step)];
                ints(&[*last_seq, steps[0], *attempted_seq, steps[1]], out);
            }
            StorageError::CorruptData(msg) => {
                out.push(2);
                text(msg, out);
            }
            StorageError::Io(msg) => {
                out.push(3);
                text(msg, out);
            }
            StorageError::NotFound => out.push(4),
            StorageError::InjectedFault(msg) => {
                out.push(5);
                text(msg, out);
            }
            StorageError::BranchChanged => out.push(6),
            StorageError::BranchSealed => out.push(7),
            StorageError::RecordTooLarge { len, max } => {
                out.push(8);
                ints(&[*len, *max], out);
            }
        }
    }

    fn stale(s: &StaleEpoch, out: &mut Vec<u8>) {
        ints(&[s.attempted_epoch, s.current_epoch], out);
    }

    fn ints(values: &[u64], out: &mut Vec<u8>) {
        for v in values {
            out.extend_from_slice(&v.to_le_bytes());
        }
    }

    fn text(s: &str, out: &mut Vec<u8>) {
        ints(&[s.len() as u64], out);
        out.extend_from_slice(s.as_bytes());
    }

    pub(super) fn decode(bytes: &[u8]) -> Option<GrainError> {
        let mut r = Reader(bytes);
        let err = match r.byte()? {
            0 => GrainError::StaleEpoch(r.stale()?),
            1 => GrainError::Storage(r.storage()?),
            2 => GrainError::MinorityPartition,
            3 => GrainError::LeaseExpired,
            4 => GrainError::ReentrantStateConflict {
                start_rev: r.u64()?,
                current_rev: r.u64()?,
            },
            5 => GrainError::NewerSchema {
                stored: r.u32()?,
                code: r.u32()?,
            },
            6 => GrainError::MissingUpcast {
                from_schema: r.u32()?,
                target_schema: r.u32()?,
            },
            7 => GrainError::MissingJournalUpcast {
                from_schema: r.u32()?,
                target_schema: r.u32()?,
            },
            8 => GrainError::MissingMergeHandler,
            9 => GrainError::CorruptSnapshot(r.text()?),
            10 => GrainError::ActivationQueueFull,
            11 => GrainError::GrainNotFound,
            12 => GrainError::ReminderNotFound(ReminderId(u128::from_le_bytes(
                r.take(16)?.try_into().ok()?,
            ))),
            13 => GrainError::HandoffFailed(r.text()?),
            14 => GrainError::InvalidKey(r.text()?),
            15 => GrainError::ReconcileRefused(match r.byte()? {
                0 => ReconcileRefusal::OwnTurn,
                1 => ReconcileRefusal::MainCopyNotLocal,
                _ => return None,
            }),
            16 => GrainError::ReplayDiverged { turn_seq: r.u64()? },
            17 => GrainError::StoreMismatch {
                grain_type: Atom::from_utf8(r.text()?.as_bytes()).ok()?,
                node: NodeName::parse(&r.text()?).ok()?,
            },
            18 => GrainError::CallTimedOut,
            19 => GrainError::NestedInEffect,
            20 => GrainError::PassivationRefused,
            21 => GrainError::UnregisteredGrainType {
                grain_type: Atom::from_utf8(r.text()?.as_bytes()).ok()?,
            },
            22 => GrainError::RegistrationKindMismatch {
                grain_type: Atom::from_utf8(r.text()?.as_bytes()).ok()?,
                registered: r.text()?,
                requested: r.text()?,
            },
            23 => GrainError::StateDecode {
                schema_version: r.u32()?,
                detail: r.text()?,
            },
            _ => return None,
        };
        r.0.is_empty().then_some(err)
    }

    struct Reader<'a>(&'a [u8]);

    impl Reader<'_> {
        fn take(&mut self, n: usize) -> Option<&[u8]> {
            let (head, rest) = self.0.split_at_checked(n)?;
            self.0 = rest;
            Some(head)
        }

        fn byte(&mut self) -> Option<u8> {
            self.take(1).map(|b| b[0])
        }

        fn u64(&mut self) -> Option<u64> {
            Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
        }

        fn u32(&mut self) -> Option<u32> {
            u32::try_from(self.u64()?).ok()
        }

        fn text(&mut self) -> Option<String> {
            let len = usize::try_from(self.u64()?).ok()?;
            String::from_utf8(self.take(len)?.to_vec()).ok()
        }

        fn stale(&mut self) -> Option<StaleEpoch> {
            Some(StaleEpoch {
                attempted_epoch: self.u64()?,
                current_epoch: self.u64()?,
            })
        }

        fn storage(&mut self) -> Option<StorageError> {
            Some(match self.byte()? {
                0 => StorageError::StaleEpoch(self.stale()?),
                1 => StorageError::NonMonotonicJournal {
                    last_seq: self.u64()?,
                    last_step: self.u32()?,
                    attempted_seq: self.u64()?,
                    attempted_step: self.u32()?,
                },
                2 => StorageError::CorruptData(self.text()?),
                3 => StorageError::Io(self.text()?),
                4 => StorageError::NotFound,
                5 => StorageError::InjectedFault(self.text()?),
                6 => StorageError::BranchChanged,
                7 => StorageError::BranchSealed,
                8 => StorageError::RecordTooLarge {
                    len: self.u64()?,
                    max: self.u64()?,
                },
                _ => return None,
            })
        }
    }
}

/// Trait bound automatically satisfied by every `Send + 'static` Rust type implementing
/// [`BeamEncode`] and [`BeamDecode`].
pub trait GrainCodec: BeamEncode + for<'de> BeamDecode<'de> + Send + 'static {}

impl<T> GrainCodec for T where T: BeamEncode + for<'de> BeamDecode<'de> + Send + 'static {}

/// Context available during grain initialization, providing access to per-registration
/// configuration and VM extensions.
pub struct GrainInitContext<'a> {
    config: &'a Option<Arc<dyn std::any::Any + Send + Sync>>,
    extensions: &'a Arc<VmExtensions>,
}

impl GrainInitContext<'_> {
    /// Retrieve per-registration typed configuration.
    #[must_use]
    pub fn config<C: Send + Sync + 'static>(&self) -> Option<&C> {
        self.config.as_ref().and_then(|c| c.downcast_ref::<C>())
    }

    /// Retrieve a VM-scoped typed extension.
    #[must_use]
    pub fn extension<T: std::any::Any + Send + Sync>(&self) -> Option<Arc<T>> {
        self.extensions.get::<T>()
    }
}

/// Outcome observed by a passivation or sweep barrier.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PassivationOutcome {
    /// The activation passivated cleanly at this epoch.
    Passivated {
        /// The fencing epoch at which passivation occurred.
        epoch: GrainEpoch,
    },
    /// The grain was already cold (no active resident).
    AlreadyCold,
    /// The activation was fenced (zombie kill, lease expiry, minority partition).
    Fenced(GrainError),
    /// The activation migrated to another node.
    Migrated {
        /// The fencing epoch at which migration occurred.
        epoch: GrainEpoch,
        /// The node the activation migrated to, if known.
        destination: Option<erly_symbols::NodeName>,
    },
    /// The activation was evicted without passivation.
    Evicted {
        /// The fencing epoch at which eviction occurred.
        epoch: GrainEpoch,
    },
    /// The grain host shut down.
    Shutdown,
}

/// Summary of an idle grain sweep.
#[derive(Clone, Debug, Default)]
pub struct SweepOutcome {
    /// Number of grains that passivated successfully.
    pub passivated: usize,
    /// Number of grains that were already cold.
    pub already_cold: usize,
    /// Grains that failed to passivate.
    pub failed: Vec<(GrainKey, GrainError)>,
    /// Grains whose passivation timed out.
    pub timed_out: usize,
}

type BlockingPassivation = Arc<(Mutex<Option<slot_table::PassivationResult>>, Condvar)>;

/// Unregisters an attached waiter if its caller times out or is cancelled.
struct PassivationWaiterGuard {
    slots: Arc<slot_table::GrainSlotTable>,
    key: GrainKey,
    waiter_id: u64,
}

impl PassivationWaiterGuard {
    fn new(slots: &Arc<slot_table::GrainSlotTable>, key: &GrainKey, waiter_id: u64) -> Self {
        Self {
            slots: Arc::clone(slots),
            key: key.clone(),
            waiter_id,
        }
    }
}

impl Drop for PassivationWaiterGuard {
    fn drop(&mut self) {
        self.slots
            .unregister_passivation_waiter(&self.key, self.waiter_id);
    }
}

/// Strongly-typed grain instance key with borrowed lookup ergonomics (`&str` for `String`,
/// `&[u8]` for `Vec<u8>`, `&u64` for `u64`, etc.) via a single generic parameter.
pub trait GrainId: Clone + Send + Sync + 'static {
    /// Borrowed lookup view accepted by `node.grain::<G>(id)` and `ctx.grain::<G>(id).call(req)`.
    type Ref<'a>: ?Sized + Sync
    where
        Self: 'a;

    /// Convert a borrowed lookup reference into an owned key.
    fn from_lookup(lookup: &Self::Ref<'_>) -> Self;

    /// Borrow self as `Self::Ref<'_>`.
    fn as_lookup(&self) -> &Self::Ref<'_>;

    /// Encode this key into canonical [`GrainKey`] identifier bytes.
    fn encode_grain_id(&self) -> Vec<u8>;

    /// Decode [`GrainKey`] identifier bytes back into `Self`.
    ///
    /// # Errors
    ///
    /// Returns [`GrainError::InvalidKey`] if `bytes` is not a valid encoding of `Self`.
    fn decode_grain_id(bytes: &[u8]) -> Result<Self, GrainError>;
}

impl GrainId for String {
    type Ref<'a> = str;

    fn from_lookup(lookup: &str) -> Self {
        lookup.to_owned()
    }

    fn as_lookup(&self) -> &str {
        self.as_str()
    }

    fn encode_grain_id(&self) -> Vec<u8> {
        self.as_bytes().to_vec()
    }

    fn decode_grain_id(bytes: &[u8]) -> Result<Self, GrainError> {
        std::str::from_utf8(bytes)
            .map(str::to_owned)
            .map_err(|e| GrainError::InvalidKey(format!("invalid UTF-8 String grain key: {e}")))
    }
}

impl GrainId for Vec<u8> {
    type Ref<'a> = [u8];

    fn from_lookup(lookup: &[u8]) -> Self {
        lookup.to_vec()
    }

    fn as_lookup(&self) -> &[u8] {
        self.as_slice()
    }

    fn encode_grain_id(&self) -> Vec<u8> {
        self.clone()
    }

    fn decode_grain_id(bytes: &[u8]) -> Result<Self, GrainError> {
        Ok(bytes.to_vec())
    }
}

macro_rules! impl_int_grain_id {
    ($($ty:ty),* $(,)?) => {
        $(
            impl GrainId for $ty {
                type Ref<'a> = $ty;

                fn from_lookup(lookup: &$ty) -> Self {
                    *lookup
                }

                fn as_lookup(&self) -> &$ty {
                    self
                }

                fn encode_grain_id(&self) -> Vec<u8> {
                    self.to_be_bytes().to_vec()
                }

                fn decode_grain_id(bytes: &[u8]) -> Result<Self, GrainError> {
                    let arr: [u8; core::mem::size_of::<$ty>()] = bytes.try_into().map_err(|_| {
                        GrainError::InvalidKey(format!(
                            "expected {}-byte integer grain key, got {} bytes",
                            core::mem::size_of::<$ty>(),
                            bytes.len()
                        ))
                    })?;
                    Ok(<$ty>::from_be_bytes(arr))
                }
            }
        )*
    };
}

impl_int_grain_id!(u32, i32, u64, i64, u128, i128);

// ============================================================================
// Shared Runtime Metadata, Reminders, & Reply Primitives
// ============================================================================

/// Delivery payload passed to `on_reminder` when a durable reminder fires.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReminderDelivery {
    /// Unique durable reminder identifier.
    pub reminder_id: ReminderId,
    /// Human-readable reminder name.
    pub name: String,
    /// Configured reminder schedule.
    pub schedule: ReminderSchedule,
    /// Application payload bytes registered with the reminder.
    pub payload: Vec<u8>,
    /// Scheduled firing timestamp in epoch milliseconds.
    pub due_epoch_ms: u64,
    /// The rest of the scheduler lease this delivery holds; see [`Self::dispatch`]. A
    /// delivery replayed from the journal has none and is never acknowledged.
    scheduled_epoch: GrainEpoch,
    dispatch_gen: u64,
}

/// A reminder and the dispatch of it that a turn acknowledges.
pub(crate) type ReminderDispatch = (ReminderId, ReminderLeaseToken);

const REMINDER_JOURNAL_MAGIC: &[u8] = b"GRM1";

impl ReminderDelivery {
    /// The reminder and the dispatch of it to acknowledge once this delivery's turn commits.
    pub(crate) const fn dispatch(&self) -> ReminderDispatch {
        let lease = ReminderLeaseToken {
            scheduled_epoch: self.scheduled_epoch,
            due_epoch_ms: self.due_epoch_ms,
            dispatch_gen: self.dispatch_gen,
        };
        (self.reminder_id, lease)
    }

    fn encode_journal_payload(&self) -> Result<Vec<u8>, GrainError> {
        let interval = match self.schedule {
            ReminderSchedule::OneShot { .. } => None,
            ReminderSchedule::Repeating { interval_ms, .. } => Some(interval_ms),
        };
        let mut bytes = REMINDER_JOURNAL_MAGIC.to_vec();
        bytes.extend(encode_grain_bytes(&(
            &self.name,
            self.due_epoch_ms,
            self.schedule.next_due_epoch_ms(),
            interval,
            Bytes::from(self.payload.clone()),
        ))?);
        Ok(bytes)
    }

    fn decode_journal_payload(
        request_id: Option<RequestId>,
        bytes: &[u8],
    ) -> Result<Self, GrainError> {
        let reminder_id = request_id
            .map(|id| ReminderId(id.as_u128()))
            .ok_or_else(|| GrainError::CorruptSnapshot("journaled reminder has no ID".into()))?;
        let envelope = bytes.strip_prefix(REMINDER_JOURNAL_MAGIC).ok_or_else(|| {
            GrainError::CorruptSnapshot("journaled reminder is missing its delivery fields".into())
        })?;
        let (name, due_epoch_ms, schedule_due, interval, payload) =
            decode_grain_bytes::<(String, u64, u64, Option<u64>, Bytes)>(envelope)?;
        let schedule = match interval {
            Some(interval_ms) => ReminderSchedule::Repeating {
                next_due_epoch_ms: schedule_due,
                interval_ms,
            },
            None => ReminderSchedule::OneShot {
                due_epoch_ms: schedule_due,
            },
        };
        Ok(Self {
            reminder_id,
            name,
            schedule,
            payload: payload.to_vec(),
            due_epoch_ms,
            scheduled_epoch: GrainEpoch::ZERO,
            dispatch_gen: 0,
        })
    }
}

fn upcast_rust_journal_entry(
    upcast: impl Fn(u32, &[u8]) -> Result<Vec<u8>, GrainError>,
    schema: u32,
    bytes: &[u8],
) -> Result<Vec<u8>, GrainError> {
    let Some(envelope) = bytes.strip_prefix(REMINDER_JOURNAL_MAGIC) else {
        return upcast(schema, bytes);
    };
    let (name, due, schedule_due, interval, payload) =
        decode_grain_bytes::<(String, u64, u64, Option<u64>, Bytes)>(envelope)?;
    let payload = Bytes::from(upcast(schema, &payload)?);
    let mut upcasted = REMINDER_JOURNAL_MAGIC.to_vec();
    upcasted.extend(encode_grain_bytes(&(
        name,
        due,
        schedule_due,
        interval,
        payload,
    ))?);
    Ok(upcasted)
}

/// Live observability snapshot for a node's [`GrainHost`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GrainHostInfo {
    /// Number of registered grain types on this node.
    pub registered_types: usize,
    /// Number of currently active single-activation grain instances in RAM.
    pub active_grains: usize,
    /// Active passivation/handoff forwarding stubs still within their drain window, plus,
    /// on a clustered host, this node's cached records of grains that moved to another
    /// node. A record whose grain has a newer residence may stay counted until a lookup
    /// finds it out of date and removes it.
    pub forwarder_stubs: usize,
    /// Single-activation grains started on this node since VM boot, including grains
    /// moved here. One whose record fails to load from its store is not counted. An async
    /// Rust or BEAM activation counts once its record has loaded, so one that then fails
    /// replay, `on_activate` or its BEAM boot still counts; a synchronous Rust activation
    /// counts once it has finished those. Stateless worker launches are not counted.
    pub total_activations: u64,
    /// Total clean passivations since VM boot.
    pub total_passivations: u64,
    /// Total zombie kills triggered by a lost main copy: `StaleEpoch`,
    /// `MinorityPartition` quorum refusal, or an expired `Consistency` lease.
    pub stale_epoch_kills: u64,
    /// Total active durable reminders tracked on the local timer wheel.
    pub active_reminders: usize,
    /// Current in-flight wake count inside `ActivationSemaphore`.
    pub activations_in_flight: u32,
    /// Total wakes restored via `DREAM_GRAIN_SNAP_V1` `[RawWord]` fast-lane slice.
    pub fast_lane_restores: u64,
    /// Total wakes restored via portable ETF v131 fallback.
    pub etf_fallback_restores: u64,
}

/// Point-in-time live grain summary used by `dreamvm_grain:info/0,1` and `dreamvm top --grains`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HotGrainSnapshot {
    /// Grain key (`{GrainType, GrainId}`).
    pub key: GrainKey,
    /// Implementation runtime (`"beam"`, `"rust_async"`, or `"rust_sync"`).
    pub kind: &'static str,
    /// Backing BEAM actor pid word when hosted as a BEAM process (`None` for
    /// pure-Rust grains), for `dreamvm_grain:info/0`'s `pid` field.
    pub(crate) pid: Option<RawWord>,
    /// Active monotonic fencing epoch.
    pub epoch: u64,
    /// Pending mailbox/envelope depth (BEAM grains only; `0` for Rust grains).
    pub mailbox_len: u64,
    /// Completed turns on this incarnation.
    pub turns: u64,
    /// Microseconds the grain's process has spent executing (BEAM grains only; `0` for
    /// Rust grains).
    pub execution_us: u64,
    /// Reductions consumed, or `None` when they are not measured, as now for every grain.
    pub reductions: Option<u64>,
    /// Approximate process heap footprint in bytes (BEAM grains sample total
    /// heap words; `0` for Rust grains and for an actor whose slot cannot be
    /// sampled). Off-heap allocations are not included.
    pub memory_bytes: u64,
}

#[inline]
pub(crate) fn current_epoch_ms() -> u64 {
    let ns = dreamvm_core_heap::clock::system_time_ns().max(0) as u64;
    ns / 1_000_000
}

#[inline]
pub(crate) fn current_monotonic_ms() -> u64 {
    let ns = dreamvm_core_heap::clock::monotonic_time_ns().max(0) as u64;
    ns / 1_000_000
}

pub(crate) fn mint_128_token(seed_a: u64, seed_b: u64, seq: u64) -> u128 {
    let mut h1 = seed_a ^ 0x9e37_79b9_7f4a_7c15_u64.wrapping_mul(seq.wrapping_add(1));
    h1 = (h1 ^ (h1 >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h1 ^= h1 >> 31;
    let mut h2 = seed_b ^ 0x94d0_49bb_1331_11eb_u64.wrapping_mul(seq.wrapping_add(0x517c_c1b7));
    h2 = (h2 ^ (h2 >> 27)).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    h2 ^= h2 >> 31;
    ((u128::from(h1) << 64) | u128::from(h2)).max(1)
}

type SyncReplySlot = Arc<(Mutex<Option<Result<Vec<u8>, GrainError>>>, Condvar)>;

/// A key's worker pool, if its type is stateless.
type KeyPool<W> = Option<Arc<StatelessWorkerPool<W>>>;

/// A key and the number of the registration its workers started from.
type PoolKey = (GrainKey, u64);

/// The local workers of each key of the stateless grain types in one lane. Each registration
/// of a type, told apart by its number, has pools of its own.
pub(crate) struct WorkerPools<W> {
    pools: Mutex<HashMap<PoolKey, Arc<StatelessWorkerPool<W>>>>,
}

impl<W> Default for WorkerPools<W> {
    fn default() -> Self {
        Self {
            pools: Mutex::new(HashMap::new()),
        }
    }
}

impl<W: Clone> WorkerPools<W> {
    /// `key`'s pool for `registration`, created with room for `max_local_workers`.
    pub(crate) fn pool(
        &self,
        key: &GrainKey,
        registration: u64,
        max_local_workers: u32,
    ) -> Arc<StatelessWorkerPool<W>> {
        Arc::clone(
            lock(&self.pools)
                .entry((key.clone(), registration))
                .or_insert_with(|| Arc::new(StatelessWorkerPool::new(max_local_workers))),
        )
    }

    /// Drop the workers of `key` under `registration` that `retired` picks.
    #[cfg(feature = "beam-core")]
    pub(crate) fn discard(
        &self,
        key: &GrainKey,
        registration: u64,
        retired: impl FnMut(&W) -> bool,
    ) {
        let pool = lock(&self.pools).get(&(key.clone(), registration)).cloned();
        if let Some(pool) = pool {
            drop(pool.remove_workers(retired));
        }
    }

    /// Close every pool and return the workers to stop.
    pub(crate) fn close_all(&self) -> Vec<W> {
        self.close(|_, _| true)
    }

    /// Close the pools of `grain_type` from registrations before `current`, or all without
    /// one, and return their workers to stop.
    pub(crate) fn close_superseded(&self, grain_type: &Atom, current: Option<u64>) -> Vec<W> {
        self.close(|key, registration| {
            key.grain_type == *grain_type && current.is_none_or(|current| registration < current)
        })
    }

    fn close(&self, selected: impl Fn(&GrainKey, u64) -> bool) -> Vec<W> {
        let closed: Vec<_> = lock(&self.pools)
            .extract_if(|(key, registration), _| selected(key, *registration))
            .map(|(_, pool)| pool)
            .collect();
        closed.iter().flat_map(|pool| pool.close()).collect()
    }
}

/// Where a grain reply goes: the one destination a [`ReplyResponder`] was built for.
enum ReplyRoute {
    Sync(SyncReplySlot),
    #[cfg(feature = "tokio")]
    Async(tokio::sync::oneshot::Sender<Result<Vec<u8>, GrainError>>),
    Callback {
        deliver: Box<dyn FnOnce(Result<Vec<u8>, GrainError>) + Send>,
        /// Set once the caller stops waiting; `None` for a caller that never does.
        #[cfg_attr(not(any(feature = "beam-core", feature = "tokio")), allow(dead_code))]
        cancelled: Option<Arc<AtomicBool>>,
    },
}

impl ReplyRoute {
    fn deliver(self, res: Result<Vec<u8>, GrainError>) {
        match self {
            Self::Sync(pair) => {
                let (lock, cvar) = &*pair;
                *lock.lock().unwrap_or_else(PoisonError::into_inner) = Some(res);
                cvar.notify_all();
            }
            #[cfg(feature = "tokio")]
            Self::Async(tx) => {
                let _ = tx.send(res);
            }
            Self::Callback { deliver, .. } => deliver(res),
        }
    }
}

/// The activation that last took a routed call, and its node if that is not this one. The
/// activation notes itself when it takes the call, and may have stopped since.
#[cfg(feature = "tokio")]
type RanIn = Arc<Mutex<RanWhere>>;

#[cfg(feature = "tokio")]
type RanWhere = Option<(Option<NodeName>, GrainResidence)>;

/// The route of an unanswered reply. Settling takes it out, so a reply is delivered once,
/// and the delivery runs after the slot lock is released.
struct ReplyResponderInner {
    deadline: Option<Instant>,
    route: Mutex<Option<ReplyRoute>>,
    /// Where a caller that asked for it learns which activation ran its call.
    #[cfg(feature = "tokio")]
    ran_in: Option<RanIn>,
}

impl Drop for ReplyResponderInner {
    fn drop(&mut self) {
        if let Some(route) = self
            .route
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            // Dropped unanswered: the activation holding it stopped, so the caller resolves
            // the grain again. This is not a fence of the caller's own activation.
            route.deliver(Err(GrainError::GrainNotFound));
        }
    }
}

#[derive(Clone)]
pub(crate) struct ReplyResponder {
    inner: Arc<ReplyResponderInner>,
}

impl fmt::Debug for ReplyResponder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReplyResponder").finish()
    }
}

impl ReplyResponder {
    fn with_route(route: Option<ReplyRoute>, deadline: Option<Instant>) -> Self {
        Self {
            inner: Arc::new(ReplyResponderInner {
                deadline,
                route: Mutex::new(route),
                #[cfg(feature = "tokio")]
                ran_in: None,
            }),
        }
    }

    fn deadline(&self) -> Option<Instant> {
        self.inner.deadline
    }

    pub(crate) fn new_sync() -> (Self, SyncReplySlot) {
        Self::new_sync_by(None)
    }

    fn new_sync_by(deadline: Option<Instant>) -> (Self, SyncReplySlot) {
        let pair = Arc::new((Mutex::new(None), Condvar::new()));
        (
            Self::with_route(Some(ReplyRoute::Sync(Arc::clone(&pair))), deadline),
            pair,
        )
    }

    pub(crate) fn from_callback(
        cb: impl FnOnce(Result<Vec<u8>, GrainError>) + Send + 'static,
    ) -> Self {
        Self::with_route(
            Some(ReplyRoute::Callback {
                deliver: Box::new(cb),
                cancelled: None,
            }),
            None,
        )
    }

    #[cfg(feature = "beam-core")]
    pub(crate) fn from_cancellable_callback(
        cb: impl FnOnce(Result<Vec<u8>, GrainError>) + Send + 'static,
        cancelled: Arc<AtomicBool>,
    ) -> Self {
        Self::with_route(
            Some(ReplyRoute::Callback {
                deliver: Box::new(cb),
                cancelled: Some(cancelled),
            }),
            None,
        )
    }

    /// A responder whose reply nobody awaits; resolving it discards the result.
    #[cfg(feature = "beam-core")]
    pub(crate) fn detached() -> Self {
        Self::with_route(None, None)
    }

    #[cfg(feature = "tokio")]
    pub(crate) fn new_async() -> (
        Self,
        tokio::sync::oneshot::Receiver<Result<Vec<u8>, GrainError>>,
    ) {
        let (tx, rx) = tokio::sync::oneshot::channel();
        (Self::with_route(Some(ReplyRoute::Async(tx)), None), rx)
    }

    /// [`Self::new_async`] for a call that may move on before it runs: also returns where
    /// to find the activation that ran it, once the reply is there.
    #[cfg(feature = "tokio")]
    fn new_routed(
        deadline: Option<Instant>,
    ) -> (
        Self,
        tokio::sync::oneshot::Receiver<Result<Vec<u8>, GrainError>>,
        RanIn,
    ) {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let ran_in = RanIn::default();
        let inner = Arc::new(ReplyResponderInner {
            deadline,
            route: Mutex::new(Some(ReplyRoute::Async(tx))),
            ran_in: Some(Arc::clone(&ran_in)),
        });
        (Self { inner }, rx, ran_in)
    }

    /// Note the activation that takes this call: on `node`, or here without one. `None` for
    /// one that is not a main copy.
    #[cfg(feature = "tokio")]
    pub(crate) fn note_ran_in(
        &self,
        node: Option<NodeName>,
        residence: impl FnOnce() -> Option<GrainResidence>,
    ) {
        if let Some(ran_in) = &self.inner.ran_in {
            *lock(ran_in) = residence().map(|residence| (node, residence));
        }
    }

    /// Whether the caller stopped waiting, so nobody would read the reply.
    #[cfg(any(feature = "beam-core", feature = "tokio"))]
    pub(crate) fn is_cancelled(&self) -> bool {
        match &*self
            .inner
            .route
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
        {
            // The waiting caller holds the slot's other reference.
            Some(ReplyRoute::Sync(slot)) => Arc::strong_count(slot) == 1,
            #[cfg(feature = "tokio")]
            Some(ReplyRoute::Async(tx)) => tx.is_closed(),
            Some(ReplyRoute::Callback { cancelled, .. }) => cancelled
                .as_ref()
                .is_some_and(|cancelled| cancelled.load(Ordering::Acquire)),
            None => true,
        }
    }

    pub(crate) fn resolve(&self, res: Result<Vec<u8>, GrainError>) {
        let route = self
            .inner
            .route
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(route) = route {
            route.deliver(res);
        }
    }
}

/// The key cluster nodes compare for a store: a shared store's own ID, or a process-local
/// one qualified by a random number this process draws once, so the same store held by
/// several nodes in one process matches while stores of different processes do not.
#[cfg(all(feature = "cluster", feature = "tokio"))]
fn cluster_store_key(id: StoreId) -> u128 {
    static PROCESS: LazyLock<u64> = LazyLock::new(|| {
        use std::hash::{BuildHasher, Hasher};
        // `RandomState` carries fresh random keys from the standard library.
        let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
        hasher.write_u8(0);
        hasher.finish() | 1
    });
    match id {
        StoreId::Shared(id) => id,
        StoreId::ProcessLocal(n) => (u128::from(*PROCESS) << 64) | u128::from(n),
    }
}

/// Settle the snapshot `written` after a committed turn. The turn is durable once its journal
/// commit is stored, and the snapshot only compacts the journal, so a failed one leaves the
/// turn's reply standing: `retry` is set again and the next commit writes the snapshot. A
/// fence still fails, so the fenced activation stops.
pub(crate) fn defer_failed_snapshot(
    key: &GrainKey,
    written: Result<(), GrainError>,
    retry: &AtomicBool,
) -> Result<(), GrainError> {
    match written {
        Err(err) if !matches!(err, GrainError::StaleEpoch(_)) => {
            retry.store(true, Ordering::Release);
            #[cfg(feature = "logging")]
            tracing::warn!(
                grain_type = key.grain_type.as_str(),
                error = %err,
                "grain snapshot failed after a committed turn; the next commit retries it"
            );
            #[cfg(not(feature = "logging"))]
            let _ = (key, err);
            Ok(())
        }
        written => written,
    }
}

/// Waits up to `timeout` for a call's reply; an empty slot at the deadline is
/// [`GrainError::CallTimedOut`]. Waits for other operations report their own deadline
/// through [`op_timed_out`].
fn wait_sync_reply(slot: &SyncReplySlot, timeout: Duration) -> Result<Vec<u8>, GrainError> {
    wait_sync_reply_for(slot, Some(timeout))
}

/// [`wait_sync_reply`], waiting for as long as it takes when `timeout` is `None` or ends
/// past what the clock can express.
pub(crate) fn wait_sync_reply_for(
    slot: &SyncReplySlot,
    timeout: Option<Duration>,
) -> Result<Vec<u8>, GrainError> {
    let deadline = timeout.and_then(|timeout| Instant::now().checked_add(timeout));
    let (lock, cvar) = &**slot;
    let mut guard = lock.lock().unwrap_or_else(PoisonError::into_inner);
    while guard.is_none() {
        let Some(deadline) = deadline else {
            guard = cvar.wait(guard).unwrap_or_else(PoisonError::into_inner);
            continue;
        };
        let now = Instant::now();
        if now >= deadline {
            return Err(GrainError::CallTimedOut);
        }
        let rem = deadline.saturating_duration_since(now);
        let (next_guard, _) = cvar
            .wait_timeout(guard, rem)
            .unwrap_or_else(PoisonError::into_inner);
        guard = next_guard;
    }
    guard.take().unwrap_or(Err(GrainError::GrainNotFound))
}

/// The error for an operation other than a call whose wait in [`wait_sync_reply`] ran out.
fn op_timed_out(op: &str) -> impl FnOnce(GrainError) -> GrainError + '_ {
    move |err| match err {
        GrainError::CallTimedOut => GrainError::HandoffFailed(format!("grain {op} timed out")),
        other => other,
    }
}

/// [`wait_sync_reply`] from a thread that may be a Tokio worker: on a multithread runtime
/// the worker hands its other tasks to the rest of the pool while it blocks.
fn wait_sync_reply_blocking(
    slot: &SyncReplySlot,
    timeout: Duration,
) -> Result<Vec<u8>, GrainError> {
    #[cfg(feature = "tokio")]
    if tokio::runtime::Handle::try_current()
        .ok()
        .is_some_and(|h| h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread)
    {
        return tokio::task::block_in_place(|| wait_sync_reply(slot, timeout));
    }
    wait_sync_reply(slot, timeout)
}

/// A frozen activation's state and mailbox, and the channel that thaws it: sending it a
/// mailbox resumes the activation on that mailbox, and dropping it lets the activation exit.
#[cfg(all(feature = "cluster", feature = "tokio"))]
type HandoffFreezeResult = (
    FrozenGrainPayload,
    MailQueue,
    tokio::sync::oneshot::Sender<MailQueue>,
);

#[cfg(feature = "tokio")]
type LocalReplySender = tokio::sync::oneshot::Sender<Result<LocalReply, GrainError>>;

#[cfg(feature = "tokio")]
#[derive(Clone)]
pub(crate) struct LocalReplyResponder {
    deadline: Option<Instant>,
    inner: Arc<Mutex<Option<LocalReplySender>>>,
}

#[cfg(feature = "tokio")]
impl fmt::Debug for LocalReplyResponder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("LocalReplyResponder(..)")
    }
}

#[cfg(feature = "tokio")]
impl LocalReplyResponder {
    fn new(
        deadline: Option<Instant>,
    ) -> (
        Self,
        tokio::sync::oneshot::Receiver<Result<LocalReply, GrainError>>,
    ) {
        let (tx, rx) = tokio::sync::oneshot::channel();
        (
            Self {
                deadline,
                inner: Arc::new(Mutex::new(Some(tx))),
            },
            rx,
        )
    }

    pub(crate) fn resolve(&self, result: Result<LocalReply, GrainError>) {
        if let Some(tx) = self
            .inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            let _ = tx.send(result);
        }
    }
}

#[derive(Debug)]
pub(crate) enum GrainEnvelope {
    Call {
        chain_id: ChainId,
        request_id: Option<RequestId>,
        payload: Vec<u8>,
        reply: ReplyResponder,
    },
    #[cfg(feature = "tokio")]
    LocalCall {
        chain_id: ChainId,
        payload: LocalPayload,
        reply: LocalReplyResponder,
    },
    Cast {
        chain_id: Option<ChainId>,
        payload: Vec<u8>,
    },
    Reminder {
        delivery: ReminderDelivery,
        ack_tx: Option<ReplyResponder>,
    },
    PassivateIfIdle {
        force: bool,
        now_mono_ms: u64,
        expected_epoch: Option<GrainEpoch>,
        done: Option<ReplyResponder>,
    },
    EvictWithoutPassivate {
        // A synchronous grain has no waiting requests to answer with it.
        #[cfg_attr(not(any(feature = "beam-core", feature = "tokio")), allow(dead_code))]
        reason: GrainError,
        done: Option<ReplyResponder>,
    },
    /// Fold reconciled branch states into the live main copy and persist it. With
    /// `activate` unset, only a running main copy merges: a request whose activation stops
    /// or hands its grain on goes back to routing instead of starting a new activation.
    MergeBranches {
        branches: Vec<BranchState>,
        done: ReplyResponder,
        // Only forwarding reads it, which needs BEAM grains or cluster routing.
        #[cfg_attr(not(any(feature = "beam-core", feature = "cluster")), allow(dead_code))]
        activate: bool,
    },
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    FreezeForHandoff {
        reply: tokio::sync::oneshot::Sender<Result<HandoffFreezeResult, GrainError>>,
    },
}

impl GrainEnvelope {
    /// Whether this mail may start an activation, rather than being meant for a running one.
    #[cfg(feature = "tokio")]
    const fn starts_activation(&self) -> bool {
        !matches!(
            self,
            Self::MergeBranches {
                activate: false,
                ..
            }
        )
    }

    /// Whether this is a request for the grain's own code, which counts toward
    /// [`GrainOptions::max_queued_requests`], rather than control of its activation.
    pub(crate) const fn is_request(&self) -> bool {
        match self {
            Self::Call { .. } | Self::Cast { .. } | Self::Reminder { .. } => true,
            #[cfg(feature = "tokio")]
            Self::LocalCall { .. } => true,
            Self::PassivateIfIdle { .. }
            | Self::EvictWithoutPassivate { .. }
            | Self::MergeBranches { .. } => false,
            #[cfg(all(feature = "cluster", feature = "tokio"))]
            Self::FreezeForHandoff { .. } => false,
        }
    }

    /// The causal chain a request belongs to.
    #[cfg(feature = "tokio")]
    const fn chain_id(&self) -> Option<ChainId> {
        match self {
            Self::Call { chain_id, .. } | Self::LocalCall { chain_id, .. } => Some(*chain_id),
            Self::Cast { chain_id, .. } => *chain_id,
            _ => None,
        }
    }
}

#[cfg(all(feature = "cluster", feature = "tokio"))]
pub(crate) struct FrozenGrainPayload {
    from_epoch: GrainEpoch,
    schema: u32,
    state_bytes: Vec<u8>,
    dedup_entries: Vec<DedupEntry>,
    last_turn_seq: u64,
    /// The store the activation runs on, whatever its type is registered with since.
    store: Arc<dyn GrainStorageAdapter>,
}

#[cfg(all(feature = "cluster", feature = "tokio"))]
impl fmt::Debug for FrozenGrainPayload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FrozenGrainPayload")
            .field("from_epoch", &self.from_epoch)
            .finish_non_exhaustive()
    }
}

// ============================================================================
// Synchronous `SyncGrainSpec` Surface (Available on ALL `grains` Profiles, 0 Tokio!)
// ============================================================================

/// Synchronous virtual actor specification usable across all `grains` profiles, including
/// Tokio-free `beam-core + grains` builds.
pub trait SyncGrainSpec: Send + Sync + 'static {
    /// Unique atom-compatible grain type identifier (`<= 255` UTF-8 bytes).
    const GRAIN_TYPE: &'static str;

    /// Default static grain options (overridable dynamically via [`Self::options`]).
    const OPTIONS: GrainOptions = GrainOptions::single();

    /// Strongly-typed grain key (`String`, `u64`, `Vec<u8>`, etc.).
    type Key: GrainId;
    /// Durable or volatile grain state.
    type State: GrainCodec;
    /// Inbound request message type.
    type Call: GrainCodec;
    /// Outbound reply message type.
    type Reply: GrainCodec;
    /// Fire-and-forget cast message type (`NoMessage` when unused).
    type Cast: GrainCodec;

    /// Effective [`GrainOptions`] for this grain type.
    #[must_use]
    fn options() -> GrainOptions {
        Self::OPTIONS
    }

    /// Construct the initial state for a brand-new grain activation with no prior snapshot.
    fn initial_state(key: &Self::Key) -> Self::State;

    /// Construct the initial state with access to per-registration configuration and VM
    /// extensions. Defaults to [`Self::initial_state`].
    fn initial_state_with(key: &Self::Key, _init: &GrainInitContext<'_>) -> Self::State {
        Self::initial_state(key)
    }

    /// Handle a synchronous request turn.
    ///
    /// # Errors
    ///
    /// Propagates any [`GrainError`] (such as `StaleEpoch`) back to the caller.
    fn handle_call(req: Self::Call, ctx: &SyncGrainCtx<Self>) -> Result<Self::Reply, GrainError>;

    /// Handle a fire-and-forget cast turn.
    ///
    /// # Errors
    ///
    /// Propagates any [`GrainError`] (such as `StaleEpoch`).
    fn handle_cast(_msg: Self::Cast, _ctx: &SyncGrainCtx<Self>) -> Result<(), GrainError> {
        Ok(())
    }

    /// Optional lifecycle hook invoked once state (and any journal replay) is ready on wake.
    ///
    /// # Errors
    ///
    /// Returning `Err` aborts activation and fails the triggering call.
    fn on_activate(_ctx: &SyncGrainCtx<Self>, _restored: bool) -> Result<(), GrainError> {
        Ok(())
    }

    /// Optional lifecycle hook invoked immediately prior to clean idle passivation.
    ///
    /// Never called when a zombie incarnation is killed by [`StaleEpoch`] or lease expiry.
    ///
    /// # Errors
    ///
    /// An error, like a failed passivation snapshot, cancels the passivation: the grain
    /// keeps running with its unsaved state, and a blocking passivation request returns
    /// the error. An activation whose own write was fenced stops instead.
    fn on_passivate(_ctx: &SyncGrainCtx<Self>) -> Result<(), GrainError> {
        Ok(())
    }

    /// Optional callback invoked when a durable [`ReminderId`] fires.
    ///
    /// # Errors
    ///
    /// Returning `Err` leaves the reminder unacknowledged for retry.
    fn on_reminder(
        _reminder: ReminderDelivery,
        _ctx: &SyncGrainCtx<Self>,
    ) -> Result<(), GrainError> {
        Ok(())
    }

    /// Single-step snapshot schema migration from `from_schema` to `from_schema + 1`.
    ///
    /// # Errors
    ///
    /// Defaults to [`GrainError::MissingUpcast`].
    fn upcast(from_schema: u32, _raw_bytes: &[u8]) -> Result<Vec<u8>, GrainError> {
        Err(GrainError::MissingUpcast {
            from_schema,
            target_schema: Self::options().schema,
        })
    }

    /// Single-step journal payload migration from `from_schema` to `from_schema + 1`.
    ///
    /// # Errors
    ///
    /// Defaults to [`GrainError::MissingJournalUpcast`].
    fn upcast_entry(from_schema: u32, _entry_bytes: &[u8]) -> Result<Vec<u8>, GrainError> {
        Err(GrainError::MissingJournalUpcast {
            from_schema,
            target_schema: Self::options().schema,
        })
    }

    /// Optional branch-merge callback required when
    /// `Self::options().partition == PartitionPolicy::Availability`.
    ///
    /// The main copy folds each stored branch into its state with it when it activates,
    /// after a heal, and when [`GrainHost::reconcile_sync_branches`] or
    /// [`GrainHost::reconcile_branches`] merges into a running main copy.
    ///
    /// Leaving this as `None` when `PartitionPolicy::Availability` is configured causes
    /// `register_sync_grain` to reject registration with [`GrainError::MissingMergeHandler`].
    const MERGE: Option<MergeFn<Self::State>> = None;

    /// Effective branch-merge callback (`Self::MERGE` by default).
    #[must_use]
    fn merge_fn() -> Option<MergeFn<Self::State>> {
        Self::MERGE
    }
}

/// Lazy per-turn undo snapshot for rolling back in-memory `G::State` on handler errors.
/// Captured on the first `ctx.update(...)` of a turn (zero codec overhead on read-only turns)
/// and cleared when `ctx.persist()` durably writes state mid-turn.
#[derive(Default)]
struct TurnUndoState {
    undo_bytes: Option<Vec<u8>>,
    undo_rev: u64,
    own_writes: u64,
}

impl TurnUndoState {
    /// Keep the state `stored`, captured at revision `rev` after `own_writes` of the turn's
    /// writes: a failure undoes only the writes made since.
    #[cfg(feature = "tokio")]
    fn keep_stored(&mut self, stored: &[u8], rev: u64, own_writes: u64) {
        if own_writes == 0 || self.own_writes < own_writes {
            return;
        }
        self.own_writes -= own_writes;
        self.undo_rev = rev;
        self.undo_bytes = (self.own_writes > 0).then(|| stored.to_vec());
    }
}

/// Borrow-safe execution context passed to [`SyncGrainSpec`] callbacks.
pub struct SyncGrainCtx<G: SyncGrainSpec + ?Sized> {
    host: Arc<GrainHost>,
    key: GrainKey,
    typed_key: G::Key,
    epoch: GrainEpoch,
    chain_id: Mutex<ChainId>,
    deadline: Mutex<Option<Instant>>,
    options: GrainOptions,
    store: Arc<dyn GrainStorageAdapter>,
    config: Option<Arc<dyn std::any::Any + Send + Sync>>,
    state: Arc<Mutex<G::State>>,
    turn_undo: Mutex<TurnUndoState>,
    cursor: Arc<Mutex<JournalReplayCursor>>,
    dedup_ring: Arc<Mutex<RequestDedupRing>>,
    turn_mode: Mutex<LocalTurnMode>,
    branch_effects: Mutex<Vec<Vec<u8>>>,
    reminder_ids: Mutex<ReminderIds>,
    /// Set by `persist` in a journaled turn: the turn's commit writes a snapshot.
    snapshot_on_commit: AtomicBool,
    /// Set when the snapshot a committed turn asked for failed: the next commit writes it.
    snapshot_retry: AtomicBool,
    deactivate_requested: AtomicBool,
    /// The first fence one of this activation's own main-copy writes or admissions hit: the
    /// turn does not commit, and the activation retires after it. An error a handler returns
    /// from elsewhere, such as another grain, does not set it.
    fenced: Mutex<Option<GrainError>>,
}

impl<G: SyncGrainSpec + ?Sized> SyncGrainCtx<G> {
    /// Canonical untyped [`GrainKey`] (`{GrainType, GrainId}`).
    #[must_use]
    pub const fn key(&self) -> &GrainKey {
        &self.key
    }

    /// Decoded typed key (`G::Key`).
    #[must_use]
    pub const fn id(&self) -> &G::Key {
        &self.typed_key
    }

    /// Monotonic incarnation [`GrainEpoch`] fencing this activation.
    #[must_use]
    pub const fn epoch(&self) -> GrainEpoch {
        self.epoch
    }

    /// Active causal [`ChainId`].
    #[must_use]
    pub fn chain_id(&self) -> ChainId {
        *self.chain_id.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Borrow a synchronous grain target for this turn.
    #[must_use]
    pub fn grain<'a, Target: SyncGrainSpec>(
        &'a self,
        id: &'a <Target::Key as GrainId>::Ref<'a>,
    ) -> ScopedSyncGrainRef<'a, Target> {
        ScopedSyncGrainRef { turn: self, id }
    }

    /// Returns `true` while replaying recorded journal steps during crash recovery.
    #[must_use]
    pub fn is_replaying(&self) -> bool {
        if *self
            .turn_mode
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            != LocalTurnMode::Primary
        {
            return false;
        }
        self.cursor
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_replaying()
    }

    /// Borrow `&G::State` inside a synchronous closure.
    ///
    /// # Panics
    ///
    /// Panics when called from inside a `state` or `update` closure of the same grain.
    pub fn state<R>(&self, f: impl FnOnce(&G::State) -> R) -> R {
        let (guard, _borrow) = borrow_state(&self.state);
        f(&*guard)
    }

    /// Mutably borrow `&mut G::State` inside a synchronous closure.
    ///
    /// # Panics
    ///
    /// Panics when called from inside a `state` or `update` closure of the same grain.
    pub fn update<R>(&self, f: impl FnOnce(&mut G::State) -> R) -> R {
        let (mut guard, _borrow) = borrow_state(&self.state);
        {
            let mut undo = self
                .turn_undo
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if undo.own_writes == 0 {
                undo.undo_bytes = encode_grain_bytes(&*guard).ok();
            }
            undo.own_writes = undo.own_writes.saturating_add(1);
        }
        f(&mut *guard)
    }

    fn reset_turn_undo(&self) {
        let mut undo = self
            .turn_undo
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        undo.undo_bytes = None;
        undo.undo_rev = 0;
        undo.own_writes = 0;
    }

    fn undo_failed_turn(&self) {
        let undo_bytes = {
            let mut undo = self
                .turn_undo
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let taken = (undo.own_writes > 0)
                .then(|| undo.undo_bytes.take())
                .flatten();
            undo.own_writes = 0;
            taken
        };
        if let Some(bytes) = undo_bytes
            && let Ok(restored) = decode_grain_bytes::<G::State>(&bytes)
        {
            *self.state.lock().unwrap_or_else(PoisonError::into_inner) = restored;
        }
    }

    /// Look up a VM-scoped typed capability registered on this VM's [`GrainHost`] via
    /// [`GrainHost::insert_extension`] or [`crate::Node::insert_grain_extension`].
    #[must_use]
    pub fn extension<T: Send + Sync + 'static>(&self) -> Option<Arc<T>> {
        self.host.extension::<T>()
    }

    /// Retrieve per-registration typed configuration set via
    /// [`GrainHost::register_sync_grain_with`].
    #[must_use]
    pub fn config<C: Send + Sync + 'static>(&self) -> Option<&C> {
        self.config.as_ref().and_then(|c| c.downcast_ref::<C>())
    }

    /// Read current epoch milliseconds, journaled as an `EffectCompletion` in `Journal` mode
    /// so crash replay observes the exact original timestamp.
    ///
    /// # Errors
    ///
    /// Returns [`GrainError`] on `StaleEpoch` or journal I/O failure.
    pub fn now_ms(&self) -> Result<u64, GrainError> {
        self.effect(|| Ok(current_epoch_ms()))
    }

    /// Execute external side-effect `op_fn` once when live and record its outcome, value or
    /// error, in `EffectCompletion`; during crash replay, returns the recorded outcome
    /// without re-running `op_fn`. In `DurabilityMode::Journal` a live effect first checks
    /// that this activation still owns the grain. `op_fn` still runs before its outcome is
    /// journaled, so its work can happen even when the journal write then fails.
    ///
    /// No lock is held while `op_fn` runs. An effect it starts on this context is part of
    /// this one and is not recorded separately. In `DurabilityMode::Journal`,
    /// [`Self::persist`], [`Self::schedule_reminder`] and [`Self::cancel_reminder`] fail there
    /// with [`GrainError::NestedInEffect`].
    ///
    /// # Errors
    ///
    /// Returns the error of `op_fn`, live or replayed, or of fenced journal storage.
    pub fn effect<T, F>(&self, op_fn: F) -> Result<T, GrainError>
    where
        T: GrainCodec,
        F: FnOnce() -> Result<T, GrainError>,
    {
        let scope = EffectScope::of(self);
        if EffectScope::is_running(scope) {
            return op_fn();
        }
        let run = || {
            let _running = EffectScope::enter(scope);
            op_fn().and_then(|val| encode_grain_bytes(&val))
        };
        let recorded = if matches!(*lock(&self.turn_mode), LocalTurnMode::MinorityBranch(_)) {
            let record = effect_record(run());
            if self.options.durability == DurabilityMode::Journal {
                lock(&self.branch_effects).push(record.clone());
            }
            record
        } else {
            self.main_copy_effect(|_| run())
                .inspect_err(|e| self.note_local_error(e))?
        };
        decode_grain_bytes(effect_outcome(&recorded)?)
    }

    /// Run or replay one effect of a main-copy turn and return its record. `run` gets the
    /// live effect, and may write its result itself.
    fn main_copy_effect(
        &self,
        run: impl FnOnce(Option<&mut OwnedLiveEffectGuard>) -> Result<Vec<u8>, GrainError>,
    ) -> Result<Vec<u8>, GrainError> {
        let step = lock(&self.cursor).begin_effect_step(self.options.durability)?;
        let effect = match step {
            EffectStep::Replayed(record) => return Ok(record),
            EffectStep::Nested => return Ok(effect_record(run(None))),
            EffectStep::Live(effect) => effect,
        };
        let mut live = OwnedLiveEffectGuard::new(Arc::clone(&self.cursor), effect, None);
        if live.journaled() {
            // An empty append checks the fence before the effect runs.
            self.store
                .append_journal(&self.key, self.epoch.as_u64(), &[])?;
        }
        let record = effect_record(run(Some(&mut live)));
        live.write(self.store.as_ref(), &self.key, self.epoch, &record)?;
        live.finish()?;
        Ok(record)
    }

    /// Note an error from one of this activation's own main-copy writes: a fence error
    /// retires the activation after the turn. A branch turn never writes the main copy.
    fn note_local_error(&self, err: &GrainError) {
        let branch_turn = matches!(
            *self
                .turn_mode
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
            LocalTurnMode::MinorityBranch(_)
        );
        if !branch_turn && is_fence_error(err) {
            lock(&self.fenced).get_or_insert_with(|| err.clone());
        }
    }

    fn state_bytes(&self) -> Result<Vec<u8>, GrainError> {
        let (state, _borrow) = borrow_state(&self.state);
        encode_grain_bytes(&*state)
    }

    /// Save the current state mid-turn, as the grain's durability mode allows:
    ///
    /// - [`DurabilityMode::None`]: does nothing.
    /// - [`DurabilityMode::Snapshot`]: writes a fenced snapshot now.
    /// - [`DurabilityMode::Journal`]: records the step as an effect and writes a snapshot,
    ///   compacting the journal, when the turn commits.
    ///
    /// In a branch turn (while the grain's node is cut off) it writes the state to the
    /// branch instead.
    ///
    /// # Errors
    ///
    /// Returns [`GrainError`] on `StaleEpoch` or storage failure, and
    /// [`GrainError::NestedInEffect`] inside an effect in [`DurabilityMode::Journal`].
    pub fn persist(&self) -> Result<(), GrainError> {
        self.refuse_in_effect()?;
        let mode = *self
            .turn_mode
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let LocalTurnMode::MinorityBranch(branch_id) = mode {
            let state_bytes = self.state_bytes()?;
            let dedup_entries = self
                .dedup_ring
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .snapshot_entries();
            self.host.persist_minority_branch_snapshot(
                self.store.as_ref(),
                &self.key,
                branch_id,
                self.options.schema,
                state_bytes,
                dedup_entries,
                current_epoch_ms(),
            )?;
            self.reset_turn_undo();
            return self.effect(|| Ok(()));
        }

        match self.options.durability {
            DurabilityMode::None => Ok(()),
            DurabilityMode::Snapshot => {
                let state_bytes = self.state_bytes()?;
                let last_seq = self
                    .cursor
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .last_turn_seq();
                let dedup = self
                    .dedup_ring
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                let snap = build_snapshot_record(
                    self.epoch,
                    last_seq,
                    self.options.schema,
                    SnapshotPayloadKind::PortableEtf,
                    state_bytes,
                    &dedup,
                );
                drop(dedup);
                self.store
                    .put_snapshot(&self.key, self.epoch.as_u64(), &snap, last_seq)
                    .map_err(GrainError::from)
                    .inspect(|()| self.reset_turn_undo())
                    .inspect_err(|e| self.note_local_error(e))
            }
            DurabilityMode::Journal => {
                self.effect(|| Ok(()))?;
                self.snapshot_on_commit.store(true, Ordering::Release);
                Ok(())
            }
        }
    }

    /// Schedule a durable [`ReminderId`] persisted in fenced storage.
    ///
    /// A turn that runs again, resumed after a crash or retried with its [`RequestId`],
    /// replaces the reminder it scheduled before instead of adding another.
    ///
    /// # Errors
    ///
    /// Returns [`GrainError`] on `StaleEpoch` or storage failure,
    /// [`GrainError::MinorityPartition`] in a branch turn, as reminders belong to the main
    /// copy, and [`GrainError::NestedInEffect`] inside an effect in
    /// [`DurabilityMode::Journal`].
    pub fn schedule_reminder(
        &self,
        name: impl Into<String>,
        schedule: ReminderSchedule,
        payload: Vec<u8>,
    ) -> Result<ReminderId, GrainError> {
        self.refuse_in_effect()?;
        self.refuse_branch_reminder_write()?;
        let name = name.into();
        let live = !self.is_replaying();
        let id = lock(&self.reminder_ids).next(&self.host, &self.key);
        let raw_id = self
            .effect(|| {
                self.host.register_reminder(
                    self.store.as_ref(),
                    self.key.clone(),
                    self.options,
                    self.epoch,
                    ReminderRecord {
                        reminder_id: id,
                        name,
                        schedule,
                        payload,
                    },
                )?;
                Ok(id.as_u128())
            })
            .inspect_err(|e| {
                if live {
                    self.note_local_error(e);
                }
            })?;
        Ok(ReminderId(raw_id))
    }

    /// Cancel a scheduled durable [`ReminderId`]. Returns whether there was one.
    ///
    /// A journaled turn resumed after a crash gets the result its first run got. Any other
    /// turn that is retried runs from the start, and gets `false` for a reminder its first
    /// run cancelled.
    ///
    /// # Errors
    ///
    /// Fails as [`Self::schedule_reminder`] does.
    pub fn cancel_reminder(&self, id: ReminderId) -> Result<bool, GrainError> {
        self.refuse_in_effect()?;
        self.refuse_branch_reminder_write()?;
        let live = !self.is_replaying();
        let cancel = |effect: Option<&mut OwnedLiveEffectGuard>| {
            let store = self.store.as_ref();
            self.host
                .cancel_reminder_effect(store, &self.key, self.options, self.epoch, id, effect)
        };
        let cancelled = if EffectScope::is_running(EffectScope::of(self)) {
            cancel(None)
        } else {
            self.main_copy_effect(|effect| encode_grain_bytes(&cancel(effect)?))
                .and_then(|record| decode_grain_bytes(effect_outcome(&record)?))
        };
        if !live && cancelled == Ok(true) {
            self.host
                .forget_cancelled_reminder(&self.key, self.epoch, id);
        }
        cancelled.inspect_err(|e| {
            if live {
                self.note_local_error(e);
            }
        })
    }

    /// Request cooperative passivation once the current turn ends, whether it commits or fails,
    /// and no further messages are queued.
    pub fn deactivate_on_idle(&self) {
        self.deactivate_requested.store(true, Ordering::Release);
    }

    fn refuse_in_effect(&self) -> Result<(), GrainError> {
        EffectScope::refuse_nested(self.options, EffectScope::of(self))
    }

    fn refuse_branch_reminder_write(&self) -> Result<(), GrainError> {
        match *self
            .turn_mode
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
        {
            LocalTurnMode::MinorityBranch(_) => Err(GrainError::MinorityPartition),
            LocalTurnMode::Primary => Ok(()),
        }
    }
}

/// A typed reference borrowed from a synchronous grain turn.
pub struct ScopedSyncGrainRef<'a, Target: SyncGrainSpec> {
    turn: &'a dyn SyncGrainOutbound,
    id: &'a <Target::Key as GrainId>::Ref<'a>,
}

impl<Target: SyncGrainSpec> ScopedSyncGrainRef<'_, Target> {
    fn key(&self) -> Result<GrainKey, GrainError> {
        let id = Target::Key::from_lookup(self.id);
        GrainKey::from_type_str(Target::GRAIN_TYPE, id.encode_grain_id())
            .map_err(|error| GrainError::InvalidKey(error.to_string()))
    }

    /// Call the target using the time left in this turn's deadline.
    ///
    /// # Errors
    ///
    /// Returns a routing, timeout, handler, or journal error.
    pub fn call(&self, req: Target::Call) -> Result<Target::Reply, GrainError> {
        self.call_inner(req, None, None)
    }

    /// Call the target with a tighter timeout.
    ///
    /// # Errors
    ///
    /// Same as [`Self::call`].
    pub fn call_with_timeout(
        &self,
        req: Target::Call,
        timeout: Duration,
    ) -> Result<Target::Reply, GrainError> {
        self.call_inner(req, None, Some(timeout))
    }

    /// Call the target with a stable request ID to deduplicate retries.
    ///
    /// # Errors
    ///
    /// Same as [`Self::call`].
    pub fn call_with_id(
        &self,
        id: RequestId,
        req: Target::Call,
    ) -> Result<Target::Reply, GrainError> {
        self.call_inner(req, Some(id), None)
    }

    fn call_inner(
        &self,
        req: Target::Call,
        id: Option<RequestId>,
        timeout: Option<Duration>,
    ) -> Result<Target::Reply, GrainError> {
        let payload = self
            .key()
            .and_then(|key| Ok((key, encode_grain_bytes(&req)?)));
        let reply = self.turn.send(payload, Some((id, timeout)))?;
        decode_grain_bytes(reply.as_ref())
    }

    /// Submit a cast and record the submission outcome in a journaled turn.
    ///
    /// # Errors
    ///
    /// Returns a codec, delivery, or journal error.
    pub fn cast(&self, msg: Target::Cast) -> Result<(), GrainError> {
        let payload = self
            .key()
            .and_then(|key| Ok((key, encode_grain_bytes(&msg)?)));
        self.turn.send(payload, None).map(drop)
    }
}

type ScopedSyncCall = (Option<RequestId>, Option<Duration>);

trait SyncGrainOutbound {
    fn send(
        &self,
        payload: Result<(GrainKey, Vec<u8>), GrainError>,
        call: Option<ScopedSyncCall>,
    ) -> Result<Bytes, GrainError>;
}

impl<G: SyncGrainSpec + ?Sized> SyncGrainOutbound for SyncGrainCtx<G> {
    fn send(
        &self,
        payload: Result<(GrainKey, Vec<u8>), GrainError>,
        call: Option<ScopedSyncCall>,
    ) -> Result<Bytes, GrainError> {
        self.effect(|| {
            let (key, payload) = payload?;
            let chain_id = Some(self.chain_id());
            let deadline = *lock(&self.deadline);
            if let Some((id, timeout)) = call {
                let deadline = tightest_deadline(deadline, timeout)
                    .unwrap_or_else(|| instant_after(Duration::from_secs(30)));
                let id = id.unwrap_or_else(|| {
                    RequestId(mint_128_token(
                        self.key.stable_hash() ^ self.epoch.as_u64(),
                        key.stable_hash(),
                        self.host.bump_seq(),
                    ))
                });
                self.host
                    .dispatch_sync_call_by(&key, chain_id, Some(id), payload, deadline)
                    .map(Bytes::from)
            } else {
                if key == self.key {
                    return Err(GrainError::CallTimedOut);
                }
                self.host.deliver_sync_by(
                    &key,
                    GrainEnvelope::Cast { chain_id, payload },
                    deadline.or_else(|| Some(instant_after(Duration::from_secs(30)))),
                )?;
                Ok(Bytes::default())
            }
        })
    }
}

/// Typed handle to a synchronous [`SyncGrainSpec`] instance (`0` `tokio` required).
pub struct SyncGrainRef<G: SyncGrainSpec + ?Sized> {
    host: Arc<GrainHost>,
    key: GrainKey,
    _marker: PhantomData<fn() -> G>,
}

impl<G: SyncGrainSpec + ?Sized> Clone for SyncGrainRef<G> {
    fn clone(&self) -> Self {
        Self {
            host: Arc::clone(&self.host),
            key: self.key.clone(),
            _marker: PhantomData,
        }
    }
}

impl<G: SyncGrainSpec + ?Sized> fmt::Debug for SyncGrainRef<G> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SyncGrainRef")
            .field("key", &self.key)
            .finish()
    }
}

impl<G: SyncGrainSpec> SyncGrainRef<G> {
    /// Underlying [`GrainKey`].
    #[must_use]
    pub const fn key(&self) -> &GrainKey {
        &self.key
    }

    /// Invoke a synchronous request turn, activating the grain on demand if cold.
    ///
    /// # Errors
    ///
    /// Returns [`GrainError::CallTimedOut`] on timeout, or [`GrainError`] on `StaleEpoch`, quorum/lease rejection, or codec error.
    pub fn call_blocking(&self, req: G::Call, timeout: Duration) -> Result<G::Reply, GrainError> {
        if !self.host.in_cluster() && G::options().durability != DurabilityMode::Journal {
            let reply = self.host.dispatch_sync_local_call(
                &self.key,
                None,
                LocalPayload::Typed(Box::new(req)),
                instant_after(timeout),
            )?;
            return reply.into_typed::<G::Reply>();
        }
        let payload = encode_grain_bytes(&req)?;
        let reply_bytes = self
            .host
            .dispatch_sync_call(&self.key, None, None, payload, timeout)?;
        decode_grain_bytes(&reply_bytes)
    }

    /// Invoke a synchronous request turn with an explicit idempotency [`RequestId`].
    ///
    /// # Errors
    ///
    /// Returns [`GrainError::CallTimedOut`] on timeout, or [`GrainError`] on `StaleEpoch`, quorum/lease rejection, or codec error.
    pub fn call_blocking_with_id(
        &self,
        req_id: RequestId,
        req: G::Call,
        timeout: Duration,
    ) -> Result<G::Reply, GrainError> {
        let payload = encode_grain_bytes(&req)?;
        let reply_bytes =
            self.host
                .dispatch_sync_call(&self.key, None, Some(req_id), payload, timeout)?;
        decode_grain_bytes(&reply_bytes)
    }

    /// Send a fire-and-forget cast to this grain, activating on demand if cold.
    ///
    /// # Errors
    ///
    /// Returns [`GrainError`] if the grain type is unregistered or encoding fails.
    pub fn cast(&self, msg: G::Cast) -> Result<(), GrainError> {
        if !self.host.in_cluster() && G::options().durability != DurabilityMode::Journal {
            return self.host.dispatch_sync_local_cast(
                &self.key,
                None,
                LocalPayload::Typed(Box::new(msg)),
            );
        }
        let payload = encode_grain_bytes(&msg)?;
        self.host.dispatch_sync_cast(&self.key, None, payload)
    }

    /// Force immediate clean passivation of this grain, blocking until it
    /// completes or `timeout` elapses.
    ///
    /// Returns [`PassivationOutcome::AlreadyCold`] when no activation
    /// exists on this host.
    ///
    /// # Errors
    ///
    /// Returns [`GrainError::CallTimedOut`] if passivation does not complete
    /// within `timeout`.
    pub fn passivate_blocking(&self, timeout: Duration) -> Result<PassivationOutcome, GrainError> {
        self.host
            .passivate_grain_barrier_blocking(&self.key, timeout)
    }

    /// Force clean passivation from an asynchronous caller.
    ///
    /// # Errors
    ///
    /// Same as [`Self::passivate_blocking`].
    #[cfg(feature = "tokio")]
    pub async fn passivate(&self, timeout: Duration) -> Result<PassivationOutcome, GrainError> {
        self.host.passivate_grain_barrier(&self.key, timeout).await
    }

    /// Evict the activation without running its passivation hook.
    ///
    /// # Errors
    ///
    /// Returns [`GrainError::CallTimedOut`] if eviction misses its deadline.
    ///
    /// # Panics
    ///
    /// See [`GrainHost::evict_without_passivate_blocking`] for calling contexts.
    pub fn evict_without_passivate(&self, timeout: Duration) -> Result<(), GrainError> {
        self.host
            .evict_without_passivate_blocking(&self.key, timeout)
    }

    /// Evict the grain and delete its snapshot, journal, and reminders.
    ///
    /// # Errors
    ///
    /// Returns [`GrainError`] if eviction or storage deletion fails.
    ///
    /// # Panics
    ///
    /// See [`GrainHost::evict_and_purge_grain_blocking`] for calling contexts.
    pub fn purge_persistent(&self, timeout: Duration) -> Result<bool, GrainError> {
        self.host.evict_and_purge_grain_blocking(&self.key, timeout)
    }

    /// Observe the passivation of the activation the caller sees now, blocking
    /// until it reaches a terminal state or `timeout` elapses.
    ///
    /// Unlike [`Self::passivate_blocking`] this does not trigger passivation;
    /// it only waits for one that is already in progress or that the idle sweep
    /// will start.
    ///
    /// # Errors
    ///
    /// Returns [`GrainError::CallTimedOut`] if `timeout` elapses.
    pub fn await_passivation_blocking(
        &self,
        timeout: Duration,
    ) -> Result<PassivationOutcome, GrainError> {
        self.host.await_passivation_blocking(&self.key, timeout)
    }
}

// ============================================================================
// Asynchronous Reentrant `GrainSpec` Surface (`#[cfg(feature = "tokio")]`)
// ============================================================================

/// Trait mapping a request argument `Req` onto `G::Call` and extracting `Self::Reply`.
///
/// Automatically implemented for `G::Call` itself (`Reply = G::Reply`), so both
/// `ctx.grain::<Target>(&id).call(call)` and `grain_ref.call(call, timeout)` work out of the box.
#[cfg(feature = "tokio")]
pub trait GrainCall<G: GrainSpec + ?Sized>: Send + 'static {
    /// Decoded reply type returned to the caller.
    type Reply: GrainCodec;

    /// Convert into the target grain's `G::Call` protocol enum/struct.
    fn into_grain_call(self) -> G::Call;

    /// Project the target grain's `G::Reply` into `Self::Reply`.
    ///
    /// # Errors
    ///
    /// Returns [`GrainError`] if reply projection fails.
    fn from_grain_reply(reply: G::Reply) -> Result<Self::Reply, GrainError>;
}

#[cfg(feature = "tokio")]
impl<G: GrainSpec> GrainCall<G> for G::Call {
    type Reply = G::Reply;

    fn into_grain_call(self) -> G::Call {
        self
    }

    fn from_grain_reply(reply: G::Reply) -> Result<G::Reply, GrainError> {
        Ok(reply)
    }
}

/// Asynchronous, reentrancy-sound virtual actor specification (`feature = "tokio"`).
///
/// State lives inside [`GrainCtx<Self>`] and is accessed exclusively through synchronous
/// borrow-bounded [`GrainCtx::state`] and [`GrainCtx::update`] closures, guaranteeing at compile
/// time that no `&State` or `&mut State` reference ever crosses an `.await` point.
#[cfg(feature = "tokio")]
pub trait GrainSpec: Send + Sync + 'static {
    /// Unique atom-compatible grain type identifier (`<= 255` UTF-8 bytes).
    const GRAIN_TYPE: &'static str;

    /// Default static [`GrainOptions`] (overridable dynamically via [`Self::options`]).
    const OPTIONS: GrainOptions = GrainOptions::single();

    /// Strongly-typed grain key (`String`, `u64`, `Vec<u8>`, etc.).
    type Key: GrainId;
    /// Durable or volatile grain state.
    type State: GrainCodec;
    /// Inbound request message type.
    type Call: GrainCodec;
    /// Outbound reply message type.
    type Reply: GrainCodec;
    /// Fire-and-forget cast message type (`NoMessage` when unused).
    type Cast: GrainCodec;

    /// Effective [`GrainOptions`] for this grain type.
    #[must_use]
    fn options() -> GrainOptions {
        Self::OPTIONS
    }

    /// Construct the initial state for a brand-new activation with no prior snapshot.
    fn initial_state(key: &Self::Key) -> Self::State;

    /// Construct the initial state with access to per-registration configuration and VM
    /// extensions. Defaults to [`Self::initial_state`].
    fn initial_state_with(key: &Self::Key, _init: &GrainInitContext<'_>) -> Self::State {
        Self::initial_state(key)
    }

    /// Handle one asynchronous request turn.
    fn handle_call<'ctx>(
        req: Self::Call,
        ctx: &'ctx GrainCtx<Self>,
    ) -> impl Future<Output = Result<Self::Reply, GrainError>> + Send + use<'ctx, Self>;

    /// Handle one asynchronous fire-and-forget cast turn.
    fn handle_cast<'ctx>(
        _msg: Self::Cast,
        _ctx: &'ctx GrainCtx<Self>,
    ) -> impl Future<Output = Result<(), GrainError>> + Send + use<'ctx, Self> {
        async { Ok(()) }
    }

    /// Optional lifecycle hook invoked once state (and any trailing journal replay) is ready.
    fn on_activate<'ctx>(
        _ctx: &'ctx GrainCtx<Self>,
        _restored: bool,
    ) -> impl Future<Output = Result<(), GrainError>> + Send + use<'ctx, Self> {
        async { Ok(()) }
    }

    /// Optional lifecycle hook invoked right before clean idle passivation.
    ///
    /// Never called when a zombie activation is evicted due to [`StaleEpoch`] or lease expiry.
    ///
    /// # Errors
    ///
    /// During passivation, an error, like a failed passivation snapshot, cancels the
    /// passivation: the grain keeps running with its unsaved state, mail that arrived
    /// meanwhile runs next, and a blocking passivation request returns the error. An
    /// activation whose own write was fenced stops instead. During a live migration, an
    /// error fails the move and stops the activation.
    fn on_passivate<'ctx>(
        _ctx: &'ctx GrainCtx<Self>,
    ) -> impl Future<Output = Result<(), GrainError>> + Send + use<'ctx, Self> {
        async { Ok(()) }
    }

    /// Optional callback invoked when a durable [`ReminderId`] fires.
    fn on_reminder<'ctx>(
        _reminder: ReminderDelivery,
        _ctx: &'ctx GrainCtx<Self>,
    ) -> impl Future<Output = Result<(), GrainError>> + Send + use<'ctx, Self> {
        async { Ok(()) }
    }

    /// Single-step snapshot schema migration from `from_schema` to `from_schema + 1`.
    ///
    /// # Errors
    ///
    /// Defaults to [`GrainError::MissingUpcast`].
    fn upcast(from_schema: u32, _raw_bytes: &[u8]) -> Result<Vec<u8>, GrainError> {
        Err(GrainError::MissingUpcast {
            from_schema,
            target_schema: Self::options().schema,
        })
    }

    /// Single-step journal entry migration from `from_schema` to `from_schema + 1`.
    ///
    /// # Errors
    ///
    /// Defaults to [`GrainError::MissingJournalUpcast`].
    fn upcast_entry(from_schema: u32, _entry_bytes: &[u8]) -> Result<Vec<u8>, GrainError> {
        Err(GrainError::MissingJournalUpcast {
            from_schema,
            target_schema: Self::options().schema,
        })
    }

    /// Optional branch-merge callback required when
    /// `Self::options().partition == PartitionPolicy::Availability`.
    ///
    /// The main copy folds each stored branch into its state with it when it activates,
    /// after a heal, and when [`GrainHost::reconcile_branches`] merges into a running main
    /// copy.
    ///
    /// Leaving this as `None` when `PartitionPolicy::Availability` is configured causes
    /// `register_grain` to reject registration with [`GrainError::MissingMergeHandler`].
    const MERGE: Option<MergeFn<Self::State>> = None;

    /// Effective branch-merge callback (`Self::MERGE` by default).
    #[must_use]
    fn merge_fn() -> Option<MergeFn<Self::State>> {
        Self::MERGE
    }
}

#[cfg(feature = "tokio")]
struct SuspendCallbacks {
    on_begin_suspend: Box<dyn Fn(ChainId) + Send + Sync>,
    on_end_suspend: Box<dyn Fn(ChainId) + Send + Sync>,
}

#[cfg(feature = "tokio")]
struct SuspendGuard<'a> {
    callbacks: &'a SuspendCallbacks,
    explicit_depth: &'a AtomicU64,
    chain_id: ChainId,
}

#[cfg(feature = "tokio")]
impl<'a> SuspendGuard<'a> {
    fn enter(
        callbacks: &'a SuspendCallbacks,
        explicit_depth: &'a AtomicU64,
        chain_id: ChainId,
    ) -> Self {
        if explicit_depth.fetch_add(1, Ordering::AcqRel) == 0 {
            (callbacks.on_begin_suspend)(chain_id);
        }
        Self {
            callbacks,
            explicit_depth,
            chain_id,
        }
    }
}

#[cfg(feature = "tokio")]
impl Drop for SuspendGuard<'_> {
    fn drop(&mut self) {
        if self.explicit_depth.fetch_sub(1, Ordering::AcqRel) == 1 {
            (self.callbacks.on_end_suspend)(self.chain_id);
        }
    }
}

#[cfg(feature = "tokio")]
async fn within_call_deadline<T>(
    host: &GrainHost,
    deadline: Option<Instant>,
    call: impl Future<Output = Result<T, GrainError>>,
) -> Result<T, GrainError> {
    let Some(deadline) = deadline else {
        return call.await;
    };
    let runtime = host.tokio_handle_opt();
    let sleep = {
        let _entered = runtime.as_ref().map(tokio::runtime::Handle::enter);
        tokio::time::sleep_until(deadline.into())
    };
    let mut timer = std::pin::pin!(sleep);
    let mut call = std::pin::pin!(call);
    std::future::poll_fn(|cx| {
        if Instant::now() >= deadline {
            return std::task::Poll::Ready(Err(GrainError::CallTimedOut));
        }
        if let std::task::Poll::Ready(result) = call.as_mut().poll(cx) {
            return std::task::Poll::Ready(if Instant::now() >= deadline {
                Err(GrainError::CallTimedOut)
            } else {
                result
            });
        }
        let _entered = runtime.as_ref().map(tokio::runtime::Handle::enter);
        timer
            .as_mut()
            .poll(cx)
            .map(|()| Err(GrainError::CallTimedOut))
    })
    .await
}

fn tightest_deadline(inherited: Option<Instant>, timeout: Option<Duration>) -> Option<Instant> {
    match (inherited, timeout.map(instant_after)) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

/// Location-transparent typed handle to a virtual actor (`feature = "tokio"`).
#[cfg(feature = "tokio")]
pub struct GrainRef<G: GrainSpec + ?Sized> {
    host: Arc<GrainHost>,
    key: GrainKey,
    _marker: PhantomData<fn() -> G>,
}

#[cfg(feature = "tokio")]
impl<G: GrainSpec + ?Sized> Clone for GrainRef<G> {
    fn clone(&self) -> Self {
        Self {
            host: Arc::clone(&self.host),
            key: self.key.clone(),
            _marker: PhantomData,
        }
    }
}

#[cfg(feature = "tokio")]
impl<G: GrainSpec + ?Sized> fmt::Debug for GrainRef<G> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GrainRef").field("key", &self.key).finish()
    }
}

#[cfg(feature = "tokio")]
impl<G: GrainSpec> GrainRef<G> {
    /// Underlying [`GrainKey`].
    #[must_use]
    pub const fn key(&self) -> &GrainKey {
        &self.key
    }

    /// Call this grain asynchronously, activating it on demand, and wait up to `timeout`.
    ///
    /// # Errors
    ///
    /// Returns [`GrainError::CallTimedOut`] if the reply misses the deadline,
    /// or [`GrainError`] if routing or the handler fails.
    pub async fn call<Req>(&self, req: Req, timeout: Duration) -> Result<Req::Reply, GrainError>
    where
        Req: GrainCall<G>,
    {
        let deadline = Some(instant_after(timeout));
        within_call_deadline(&self.host, deadline, async {
            let call_val = req.into_grain_call();
            if !self.host.in_cluster() && G::options().durability != DurabilityMode::Journal {
                let reply = self
                    .host
                    .dispatch_async_local_call(
                        &self.key,
                        None,
                        LocalPayload::Typed(Box::new(call_val)),
                        deadline,
                    )
                    .await?;
                return Req::from_grain_reply(reply.into_typed::<G::Reply>()?);
            }
            let payload = encode_grain_bytes(&call_val)?;
            let reply = self
                .host
                .dispatch_async_call(&self.key, None, None, payload, deadline)
                .await?;
            Req::from_grain_reply(decode_grain_bytes(&reply)?)
        })
        .await
    }

    /// Call this grain asynchronously with an explicit idempotency [`RequestId`].
    ///
    /// Duplicate calls carrying a `RequestId` that is already in flight coalesce onto the active
    /// execution; retries arriving after commit (including across snapshot + passivation wake)
    /// return the cached reply without re-executing `handle_call`.
    ///
    /// # Errors
    ///
    /// Returns [`GrainError`] on `StaleEpoch`, quorum/lease rejection, or handler failure.
    pub async fn call_with_id<Req>(
        &self,
        req_id: RequestId,
        req: Req,
    ) -> Result<Req::Reply, GrainError>
    where
        Req: GrainCall<G>,
    {
        let call_val = req.into_grain_call();
        let payload = encode_grain_bytes(&call_val)?;
        let reply_bytes = self
            .host
            .dispatch_async_call(&self.key, None, Some(req_id), payload, None)
            .await?;
        let reply: G::Reply = decode_grain_bytes(&reply_bytes)?;
        Req::from_grain_reply(reply)
    }

    /// Call this grain from a blocking OS thread with a bounded `timeout`.
    ///
    /// The calling thread waits for the reply; inside a multi-thread Tokio runtime the wait
    /// moves off the runtime's worker. When the calling thread is the only one driving the
    /// runtime the grain runs on (a current-thread runtime), the grain cannot run during
    /// the wait and the call fails once `timeout` passes; from async code on that runtime,
    /// use [`Self::call`].
    ///
    /// # Errors
    ///
    /// Returns [`GrainError::CallTimedOut`] on timeout, or [`GrainError`] on `StaleEpoch`, quorum/lease rejection, or handler failure.
    pub fn call_blocking<Req>(&self, req: Req, timeout: Duration) -> Result<Req::Reply, GrainError>
    where
        Req: GrainCall<G>,
    {
        let call_val = req.into_grain_call();
        let payload = encode_grain_bytes(&call_val)?;
        let reply_bytes = self
            .host
            .dispatch_async_call_blocking(&self.key, None, None, payload, timeout)?;
        let reply: G::Reply = decode_grain_bytes(&reply_bytes)?;
        Req::from_grain_reply(reply)
    }

    /// Call this grain from a blocking OS thread with an explicit [`RequestId`] and `timeout`.
    ///
    /// The runtime rules of [`Self::call_blocking`] apply.
    ///
    /// # Errors
    ///
    /// Returns [`GrainError::CallTimedOut`] on timeout, or [`GrainError`] on `StaleEpoch`, quorum/lease rejection, or handler failure.
    pub fn call_blocking_with_id<Req>(
        &self,
        req_id: RequestId,
        req: Req,
        timeout: Duration,
    ) -> Result<Req::Reply, GrainError>
    where
        Req: GrainCall<G>,
    {
        let call_val = req.into_grain_call();
        let payload = encode_grain_bytes(&call_val)?;
        let reply_bytes = self.host.dispatch_async_call_blocking(
            &self.key,
            None,
            Some(req_id),
            payload,
            timeout,
        )?;
        let reply: G::Reply = decode_grain_bytes(&reply_bytes)?;
        Req::from_grain_reply(reply)
    }

    /// Send a fire-and-forget cast to this grain, activating on demand if cold.
    ///
    /// # Errors
    ///
    /// Returns [`GrainError`] if the grain type is unregistered or encoding fails, and
    /// [`GrainError::GrainNotFound`] if the activation stops before it accepts the cast.
    pub fn cast(&self, msg: G::Cast) -> Result<(), GrainError> {
        let payload = encode_grain_bytes(&msg)?;
        self.host.dispatch_async_cast(&self.key, None, payload)
    }

    /// Force immediate clean passivation of this grain.
    ///
    /// Returns [`PassivationOutcome::AlreadyCold`] when no activation
    /// exists on this host.
    ///
    /// # Errors
    ///
    /// Returns [`GrainError::CallTimedOut`] if passivation does not complete
    /// within `timeout`.
    pub async fn passivate(&self, timeout: Duration) -> Result<PassivationOutcome, GrainError> {
        self.host.passivate_grain_barrier(&self.key, timeout).await
    }

    /// Blocking twin of [`Self::passivate`].
    ///
    /// # Errors
    ///
    /// Same as [`Self::passivate`].
    pub fn passivate_blocking(&self, timeout: Duration) -> Result<PassivationOutcome, GrainError> {
        self.host
            .passivate_grain_barrier_blocking(&self.key, timeout)
    }

    /// Evict the activation without running its `on_passivate` hook.
    ///
    /// # Errors
    ///
    /// Returns [`GrainError::CallTimedOut`] if eviction does not complete
    /// within `timeout`.
    ///
    /// # Panics
    ///
    /// See [`GrainHost::evict_without_passivate_blocking`] for calling contexts.
    pub fn evict_without_passivate(&self, timeout: Duration) -> Result<(), GrainError> {
        self.host
            .evict_without_passivate_blocking(&self.key, timeout)
    }

    /// Evict the grain and delete its snapshot, journal, and reminders.
    ///
    /// # Errors
    ///
    /// Returns [`GrainError`] if eviction or storage deletion fails.
    ///
    /// # Panics
    ///
    /// See [`GrainHost::evict_and_purge_grain_blocking`] for calling contexts.
    pub fn purge_persistent(&self, timeout: Duration) -> Result<bool, GrainError> {
        self.host.evict_and_purge_grain_blocking(&self.key, timeout)
    }

    /// Observe the passivation of the activation the caller sees now,
    /// without triggering it.
    ///
    /// # Errors
    ///
    /// Returns [`GrainError::CallTimedOut`] if `timeout` elapses.
    pub async fn await_passivation(
        &self,
        timeout: Duration,
    ) -> Result<PassivationOutcome, GrainError> {
        self.host.await_passivation(&self.key, timeout).await
    }

    /// Teleport this live grain instance to `target_node` in `<= 64 KiB` state chunks
    /// (`features = ["grains", "cluster", "tokio"]`).
    ///
    /// The move completes once the grain has restored its state and finished `on_activate`
    /// on `target_node`. That wait counts toward the five-second limit on the target's
    /// confirmation, so a slower `on_activate` fails the move, as does a turn here that keeps
    /// the grain from pausing for five seconds. The move runs to its outcome even if this
    /// future is dropped.
    ///
    /// # Errors
    ///
    /// Returns [`GrainError`] if cluster routing is not attached, the grain is not hosted on
    /// this node, the grain fails to activate on `target_node`, or handoff framing/delivery
    /// fails. If mail is lost after the grain started on `target_node`, the
    /// [`GrainError::HandoffFailed`] says that the grain moved there.
    #[cfg(feature = "cluster")]
    pub async fn migrate_to(
        &self,
        target_node: &NodeName,
    ) -> Result<ClusterGrainResidence, GrainError> {
        self.host.migrate_grain_to(&self.key, target_node).await
    }

    /// Blocking twin of [`Self::migrate_to`] (`features = ["grains", "cluster", "tokio"]`).
    ///
    /// # Errors
    ///
    /// Returns [`GrainError::HandoffFailed`] if `timeout` elapses before migration finishes, or
    /// [`GrainError`] if cluster routing is inactive or handoff fails.
    #[cfg(feature = "cluster")]
    pub fn migrate_to_blocking(
        &self,
        target_node: &NodeName,
        timeout: Duration,
    ) -> Result<ClusterGrainResidence, GrainError> {
        let runtime = self
            .host
            .tokio_handle_opt()
            .ok_or_else(|| GrainError::HandoffFailed("no Tokio runtime for the move".into()))?;
        let host = Arc::clone(&self.host);
        let key = self.key.clone();
        let target = target_node.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        runtime.spawn(async move {
            let _ = tx.send(host.migrate_grain_to(&key, &target).await);
        });
        crate::blocking::run(|| match rx.recv_timeout(timeout) {
            Ok(res) => res,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Err(GrainError::HandoffFailed(
                "grain migration timed out".to_owned(),
            )),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Err(GrainError::HandoffFailed(
                "the runtime shut down during the move".into(),
            )),
        })
    }
}

// ============================================================================
// Type-Erased Host Drivers (Sync & Async Single-Activation + StatelessWorker)
// ============================================================================

/// Whether an activation took an envelope. The outer error hands it back because the
/// activation stopped. The inner one is [`GrainError::ActivationQueueFull`]: the activation
/// holds as many requests as it may, and has given whoever waits for this one the same error.
pub(crate) type Delivery = Result<Result<(), GrainError>, GrainEnvelope>;

/// The outcome of a local turn, or its payload back when the activation stopped before it
/// ran the turn.
type LocalTurn<T> = Result<Result<T, GrainError>, LocalPayload>;

pub(crate) trait SyncInstanceDriver: Send + Sync {
    fn handle_envelope(&self, env: GrainEnvelope) -> Delivery;
    fn handle_envelope_by(&self, env: GrainEnvelope, deadline: Option<Instant>) -> Delivery;
    /// [`Self::handle_envelope`] for a control envelope, or `None`, with the envelope dropped,
    /// if the running turn has not finished at `deadline`.
    fn handle_control_by(&self, env: GrainEnvelope, deadline: Instant) -> Option<Delivery>;
    fn handle_local_call(
        &self,
        chain_id: ChainId,
        payload: LocalPayload,
        deadline: Instant,
    ) -> LocalTurn<LocalReply>;
    fn handle_local_cast(&self, chain_id: ChainId, payload: LocalPayload) -> LocalTurn<()>;
    fn last_active_mono_ms(&self) -> u64;
    fn is_idle(&self) -> bool;
    fn turns_completed(&self) -> u64;
    /// The branch this activation started on in a minority partition.
    fn branch(&self) -> Option<BranchId>;
    /// The options and the type registration this activation started with.
    fn started_with(&self) -> (GrainOptions, u64);
    /// Set while a passivation request of the idle sweep waits for this activation.
    fn sweeping(&self) -> &AtomicBool;
    fn is_alive(&self) -> bool;
    /// Refuse every turn that has not started, without waiting for the one running.
    fn refuse_turns(&self);
    /// [`Self::refuse_turns`], and keep `key` reserved until the running turn, if any, ends.
    fn refuse_turns_reserving(&self, key: Arc<PurgeReservation>);
}

struct SyncActivation<G: SyncGrainSpec> {
    ctx: SyncGrainCtx<G>,
    turns: TurnGate,
    registration: u64,
    sweeping: AtomicBool,
    /// The activation's residence PID, released with it.
    pid: Option<OwnedGrainPid>,
    last_active_mono_ms: AtomicU64,
    turns_completed: AtomicU64,
    journal_records_since_snapshot: AtomicUsize,
    /// Cleared while the activation passivates, and set again if that fails.
    alive: AtomicBool,
    /// Set once the activation stopped or its process exited, for good: a passivation that
    /// fails afterwards does not bring it back.
    exited: AtomicBool,
    /// The branch this activation started on in a minority partition.
    branch: Option<BranchId>,
    /// A main copy's state while its node is in the minority, with the branch whose state
    /// its turns run on in `ctx.state`.
    main_aside: Mutex<Option<(BranchId, G::State)>>,
    turn_key: Option<Arc<GrainKey>>,
}

impl<G: SyncGrainSpec> SyncInstanceDriver for SyncActivation<G> {
    fn is_idle(&self) -> bool {
        self.turns.is_idle()
    }

    fn branch(&self) -> Option<BranchId> {
        self.branch
    }

    fn started_with(&self) -> (GrainOptions, u64) {
        (self.ctx.options, self.registration)
    }

    fn sweeping(&self) -> &AtomicBool {
        &self.sweeping
    }

    fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire) && !self.exited.load(Ordering::Acquire)
    }

    fn refuse_turns(&self) {
        self.exited.store(true, Ordering::Release);
    }

    fn refuse_turns_reserving(&self, key: Arc<PurgeReservation>) {
        self.refuse_turns();
        self.turns.hold_until_idle(key);
    }

    fn last_active_mono_ms(&self) -> u64 {
        self.last_active_mono_ms.load(Ordering::Acquire)
    }

    fn turns_completed(&self) -> u64 {
        self.turns_completed.load(Ordering::Acquire)
    }

    fn handle_local_call(
        &self,
        chain_id: ChainId,
        payload: LocalPayload,
        deadline: Instant,
    ) -> LocalTurn<LocalReply> {
        let _turn_guard = match self.turns.enter_request_by(Some(deadline)) {
            Ok(turn) => turn,
            Err(full) => return Ok(Err(full)),
        };
        let _turn_key = self.turn_key.as_ref().map(TurnKeyScope::enter);
        if !self.is_alive() {
            return Err(payload);
        }
        self.begin_request(chain_id);
        *lock(&self.ctx.deadline) = Some(deadline);
        let LocalPayload::Typed(boxed) = payload;
        let res = boxed
            .downcast::<G::Call>()
            .map_err(|_| GrainError::CorruptSnapshot("local call type mismatch".into()))
            .and_then(|req| self.execute_sync_local_call(*req));
        self.end_request(res.is_ok());
        if Instant::now() >= deadline {
            return Ok(Err(GrainError::CallTimedOut));
        }
        Ok(res.map(|rep| LocalReply::Typed(Box::new(rep))))
    }

    fn handle_local_cast(&self, chain_id: ChainId, payload: LocalPayload) -> LocalTurn<()> {
        let _turn_guard = match self.turns.enter_request() {
            Ok(turn) => turn,
            Err(full) => return Ok(Err(full)),
        };
        let _turn_key = self.turn_key.as_ref().map(TurnKeyScope::enter);
        if !self.is_alive() {
            return Err(payload);
        }
        self.begin_request(chain_id);
        let LocalPayload::Typed(boxed) = payload;
        let Ok(msg) = boxed.downcast::<G::Cast>() else {
            self.end_request(false);
            return Ok(Err(GrainError::CorruptSnapshot(
                "local cast type mismatch".into(),
            )));
        };
        let handled = self.execute_sync_local_cast(*msg);
        self.end_request(handled.is_ok());
        Ok(Ok(()))
    }

    fn handle_envelope(&self, env: GrainEnvelope) -> Delivery {
        self.handle_envelope_by(env, None)
    }

    fn handle_envelope_by(&self, env: GrainEnvelope, deadline: Option<Instant>) -> Delivery {
        let _turn_guard = if env.is_request() {
            match self.turns.enter_request_by(deadline) {
                Ok(turn) => turn,
                Err(full) => {
                    abort_envelope(env, &full);
                    return Ok(Err(full));
                }
            }
        } else {
            self.turns.enter_control()
        };
        self.handle_admitted(env)
    }

    fn handle_control_by(&self, env: GrainEnvelope, deadline: Instant) -> Option<Delivery> {
        let _turn_guard = self.turns.enter_control_by(deadline)?;
        Some(self.handle_admitted(env))
    }
}

impl<G: SyncGrainSpec> SyncActivation<G> {
    /// Handle `env`, whose turn it is.
    fn handle_admitted(&self, env: GrainEnvelope) -> Delivery {
        let _turn_key = self.turn_key.as_ref().map(TurnKeyScope::enter);
        if !self.is_alive() {
            return Err(env);
        }

        match env {
            GrainEnvelope::Call {
                chain_id,
                request_id,
                payload,
                reply,
            } => {
                if let Some(req_id) = request_id {
                    let cached = lock(&self.ctx.dedup_ring).lookup(DedupKey::Call(req_id));
                    if let Some(hit) = cached {
                        reply.resolve(effect_outcome(&hit).map(<[u8]>::to_vec));
                        return Ok(Ok(()));
                    }
                }
                self.begin_request(chain_id);
                *lock(&self.ctx.deadline) = reply.deadline();
                let res = self.execute_sync_call(request_id, &payload);
                self.end_request(res.is_ok());
                reply.resolve(res);
            }
            #[cfg(feature = "tokio")]
            GrainEnvelope::LocalCall {
                chain_id,
                payload,
                reply,
            } => {
                self.begin_request(chain_id);
                *lock(&self.ctx.deadline) = reply.deadline;
                let LocalPayload::Typed(boxed) = payload;
                let res = boxed
                    .downcast::<G::Call>()
                    .map_err(|_| GrainError::CorruptSnapshot("local call type mismatch".into()))
                    .and_then(|req| self.execute_sync_local_call(*req))
                    .map(|rep| LocalReply::Typed(Box::new(rep)));
                self.end_request(res.is_ok());
                reply.resolve(res);
            }
            GrainEnvelope::Cast { chain_id, payload } => {
                self.begin_request(
                    chain_id.unwrap_or_else(|| self.ctx.host.mint_chain_id(&self.ctx.key)),
                );
                let handled = self.execute_sync_cast(&payload);
                self.end_request(handled.is_ok());
            }
            GrainEnvelope::Reminder { delivery, ack_tx } => {
                self.begin_request(self.ctx.host.mint_chain_id(&self.ctx.key));
                let res = self.execute_sync_reminder(delivery);
                self.end_request(false);
                if let Some(ack) = ack_tx {
                    ack.resolve(res.map(|()| Vec::new()));
                }
            }
            GrainEnvelope::PassivateIfIdle {
                force,
                now_mono_ms,
                expected_epoch,
                done,
            } => {
                let epoch_ok = expected_epoch.is_none_or(|e| e == self.ctx.epoch);
                let should = epoch_ok
                    && (force
                        || is_idle(self.ctx.options, self.last_active_mono_ms(), now_mono_ms));
                let res = if should {
                    self.passivate_now().map(|()| Vec::new())
                } else {
                    Err(GrainError::PassivationRefused)
                };
                if let Some(d) = done {
                    d.resolve(res);
                }
            }
            GrainEnvelope::EvictWithoutPassivate { reason, done } => {
                if is_fence_error(&reason) {
                    self.ctx
                        .host
                        .record_stale_epoch_kill(&self.ctx.key, self.ctx.epoch);
                }
                self.stop_activation_with(|epoch| eviction_outcome(epoch, &reason));
                if let Some(d) = done {
                    d.resolve(Ok(Vec::new()));
                }
            }
            GrainEnvelope::MergeBranches { branches, done, .. } => {
                done.resolve(self.merge_branches(branches));
            }
            #[cfg(all(feature = "cluster", feature = "tokio"))]
            GrainEnvelope::FreezeForHandoff { reply } => {
                let _ = reply.send(Err(GrainError::HandoffFailed(
                    "sync grain handoff unsupported".into(),
                )));
            }
        }
        Ok(Ok(()))
    }
}

/// Whether an activation last active at `last_active_mono_ms` has outlasted its idle timeout.
pub(crate) fn is_idle(options: GrainOptions, last_active_mono_ms: u64, now_mono_ms: u64) -> bool {
    options.idle_timeout.is_some_and(|idle| {
        let idle_ms = u64::try_from(idle.as_millis()).unwrap_or(u64::MAX);
        now_mono_ms.saturating_sub(last_active_mono_ms) >= idle_ms
    })
}

/// Report a passivation that the grain asked for and that failed: no caller waits for it.
fn warn_failed_passivation(key: &GrainKey, err: &GrainError) {
    #[cfg(feature = "logging")]
    tracing::warn!(
        grain_type = key.grain_type.as_str(),
        error = %err,
        "a grain's requested deactivation failed; it keeps running and retries after its next turn"
    );
    #[cfg(not(feature = "logging"))]
    let _ = (key, err);
}

impl<G: SyncGrainSpec> SyncActivation<G> {
    fn begin_request(&self, chain_id: ChainId) {
        *lock(&self.ctx.chain_id) = chain_id;
        self.last_active_mono_ms
            .store(current_monotonic_ms(), Ordering::Release);
    }

    /// Finish a request whose turn just ran, `completed` if it counts as a completed turn:
    /// retire a fenced activation, or passivate one that asked to deactivate. When that
    /// passivation fails the activation keeps serving, and tries again after its next turn.
    fn end_request(&self, completed: bool) {
        *lock(&self.ctx.deadline) = None;
        if completed {
            self.turns_completed.fetch_add(1, Ordering::Relaxed);
        }
        self.retire_if_fenced();
        if self.is_alive()
            && self.ctx.deactivate_requested.swap(false, Ordering::AcqRel)
            && let Err(err) = self.passivate_now()
        {
            warn_failed_passivation(&self.ctx.key, &err);
            self.ctx.deactivate_requested.store(true, Ordering::Release);
        }
    }

    /// This activation's address, which tells it apart from a later activation of its key.
    fn identity(&self) -> *const () {
        core::ptr::from_ref(self).cast::<()>()
    }

    fn turn_mode(&self, now_ms: u64) -> Result<LocalTurnMode, GrainError> {
        let mode = self.ctx.host.check_local_turn_mode(
            &self.ctx.key,
            self.ctx.options.partition,
            self.ctx.options.schema,
            now_ms,
        )?;
        let mode = activation_turn_mode(mode, self.branch);
        if self.branch.is_none() {
            self.swap_state_for(mode)?;
        }
        Ok(mode)
    }

    /// A main copy whose node falls into the minority keeps its main state aside and runs
    /// its branch turns on the stored branch state (or `initial_state`), so the branch holds
    /// only what happened while the node was cut off. Majority turns get the main state back.
    fn swap_state_for(&self, mode: LocalTurnMode) -> Result<(), GrainError> {
        let mut aside = self
            .main_aside
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let mut state = self
            .ctx
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        match mode {
            LocalTurnMode::MinorityBranch(branch_id)
                if aside.as_ref().is_none_or(|(id, _)| *id != branch_id) =>
            {
                let ctx = &self.ctx;
                let stored = ctx
                    .store
                    .list_branches(&ctx.key)?
                    .into_iter()
                    .find(|b| b.branch_id == branch_id);
                let branch = match stored {
                    Some(b) => decode_grain_bytes(&hydrate_and_replay_isolated_sync::<G>(
                        &ctx.host,
                        &ctx.key,
                        &branch_loaded(&b),
                        &ctx.config,
                    )?)?,
                    None => {
                        let init_ctx = GrainInitContext {
                            config: &ctx.config,
                            extensions: &ctx.host.extensions,
                        };
                        G::initial_state_with(&ctx.typed_key, &init_ctx)
                    }
                };
                let previous = core::mem::replace(&mut *state, branch);
                // Moving to a newer branch keeps the main copy aside, not the old branch.
                let main = aside.take().map_or(previous, |(_, main)| main);
                *aside = Some((branch_id, main));
            }
            LocalTurnMode::Primary => {
                if let Some((_, main)) = aside.take() {
                    *state = main;
                }
            }
            LocalTurnMode::MinorityBranch(_) => {}
        }
        Ok(())
    }

    /// Folds reconciled branches into the live state and, when durable, persists the
    /// result as a snapshot at this activation's epoch.
    fn merge_branches(&self, branches: Vec<BranchState>) -> Result<Vec<u8>, GrainError> {
        if self.branch.is_some() {
            return Err(GrainError::MinorityPartition);
        }
        self.swap_state_for(LocalTurnMode::Primary)?;
        let ctx = &self.ctx;
        merge_branches_into(
            &ctx.host,
            ctx.store.as_ref(),
            &ctx.key,
            G::merge_fn(),
            &ctx.state,
            branches,
            |merged| merged_snapshot(ctx.options, ctx.epoch, &ctx.cursor, &ctx.dedup_ring, merged),
        )
    }

    /// Start a live main-copy turn. If an earlier turn was left open the activation stops,
    /// so the next one resumes it.
    fn begin_live_turn(&self, journaled: bool) -> Result<u64, GrainError> {
        self.ctx
            .cursor
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .begin_live_turn(journaled)
            .inspect_err(|_| self.stop_activation())
    }

    /// Commit the live main-copy turn `turn` and return its sequence. If its commit cannot be
    /// written the activation stops, so no later turn follows the open one and the next
    /// activation resumes it.
    fn commit_live_turn(&self, turn: &TurnRecord, reply_bytes: &[u8]) -> Result<u64, GrainError> {
        let ctx = &self.ctx;
        let committed = lock(&ctx.cursor).finish_turn(
            &ctx.key,
            ctx.epoch,
            ctx.options.durability,
            ctx.store.as_ref(),
            reply_bytes,
        );
        match committed {
            // A reply too large to journal fails the turn instead of leaving it open, which
            // would make every reactivation resume it and fail the same way. A retried call
            // gets the same error.
            Err(err) if is_too_large(&err) => {
                let receipt = turn
                    .dedup_key()
                    .filter(|_| turn.kind == JournalTurnKind::Call)
                    .map(|key| (key, effect_record(Err(err.clone()))));
                Err(self.abort_live_turn(err, receipt))
            }
            committed => committed.inspect_err(|_| self.stop_activation()),
        }
    }

    /// Pass on the result of one of this activation's own steps, noting a fence error so the
    /// activation retires after the turn.
    fn local<T>(&self, res: Result<T, GrainError>) -> Result<T, GrainError> {
        if let Err(err) = &res {
            self.ctx.note_local_error(err);
        }
        res
    }

    /// Retire this activation if the turn that just ran hit a fence on its own writes.
    fn retire_if_fenced(&self) {
        if let Some(fence_err) = lock(&self.ctx.fenced).take() {
            self.refuse_turns();
            self.ctx
                .host
                .record_stale_epoch_kill(&self.ctx.key, self.ctx.epoch);
            self.ctx.host.remove_sync_resident(
                &self.ctx.key,
                self.ctx.epoch,
                self.identity(),
                |_epoch| Ok(PassivationOutcome::Fenced(fence_err)),
            );
        }
    }

    /// Close the live main-copy turn that failed with `err`, journaling the abort so recovery
    /// skips the turn, with the `receipt` a retry of it gets. Returns the turn's error, or
    /// the storage error when the abort cannot be written; the activation then stops and the
    /// next one resumes the turn.
    fn abort_live_turn(&self, err: GrainError, receipt: Option<(DedupKey, Vec<u8>)>) -> GrainError {
        let ctx = &self.ctx;
        ctx.undo_failed_turn();
        let aborted = lock(&ctx.cursor).abort_turn(
            &ctx.key,
            ctx.epoch,
            ctx.options.durability,
            ctx.store.as_ref(),
            receipt.as_ref().map(|(_, bytes)| bytes.as_slice()),
        );
        match aborted {
            Ok(_) => {
                if let Some((key, bytes)) = receipt {
                    lock(&ctx.dedup_ring).record(key, Arc::from(bytes));
                }
                err
            }
            Err(write_err) => {
                self.stop_activation();
                write_err
            }
        }
    }

    /// A failed branch write drops the turn's branch state: a main copy's next branch turn
    /// starts again from the stored branch, and a branch activation stops.
    fn drop_failed_branch_turn(&self) {
        if self.branch.is_some() {
            self.stop_activation();
        } else if let Some((_, main)) = self
            .main_aside
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            *self
                .ctx
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = main;
        }
    }

    /// Stop this activation, whose process exited. No other turn starts on it, and it gives
    /// up its slot once its running turn finishes, so two activations never run at once.
    fn process_exited(self: Arc<Self>) {
        self.refuse_turns();
        let host = Arc::clone(&self.ctx.host);
        host.spawn_blocking_io(move || {
            drop(self.turns.enter_control());
            self.stop_activation();
        });
    }

    /// Stop this activation without passivating it: later calls activate the grain again.
    fn stop_activation(&self) {
        self.stop_activation_with(|epoch| Ok(PassivationOutcome::Evicted { epoch }));
    }

    fn stop_activation_with(
        &self,
        settlement: impl FnOnce(GrainEpoch) -> slot_table::PassivationResult,
    ) {
        self.refuse_turns();
        self.ctx.host.remove_sync_resident(
            &self.ctx.key,
            self.ctx.epoch,
            self.identity(),
            settlement,
        );
    }

    fn note_journal_write(&self, should_journal: bool) {
        if should_journal {
            let count = self
                .journal_records_since_snapshot
                .fetch_add(1, Ordering::AcqRel)
                + 1;
            if should_auto_compact_journal(self.ctx.options, count) {
                self.ctx.snapshot_on_commit.store(true, Ordering::Release);
            }
        }
    }

    /// Write the snapshot asked for by committed turn `turn_seq`, an earlier failed snapshot,
    /// or the journal's length. It holds the turn's `receipt`. The request stays until a
    /// snapshot is written.
    fn compact_if_requested(
        &self,
        turn_seq: u64,
        receipt: (Option<DedupKey>, &[u8]),
    ) -> Result<(), GrainError> {
        let ctx = &self.ctx;
        if !ctx.snapshot_on_commit.load(Ordering::Acquire)
            && !ctx.snapshot_retry.load(Ordering::Acquire)
        {
            return Ok(());
        }
        let written = (|| {
            let snap = snapshot_with_receipt(
                ctx.epoch,
                turn_seq,
                ctx.options.schema,
                (SnapshotPayloadKind::PortableEtf, ctx.state_bytes()?),
                &ctx.dedup_ring,
                receipt,
            );
            ctx.store
                .put_snapshot(&ctx.key, ctx.epoch.as_u64(), &snap, turn_seq)?;
            self.journal_records_since_snapshot
                .store(0, Ordering::Release);
            ctx.snapshot_on_commit.store(false, Ordering::Release);
            ctx.snapshot_retry.store(false, Ordering::Release);
            Ok(())
        })();
        defer_failed_snapshot(&ctx.key, written, &ctx.snapshot_retry)
    }

    /// Admit a turn and reset what the context keeps per turn.
    fn enter_turn(&self) -> Result<LocalTurnMode, GrainError> {
        let ctx = &self.ctx;
        let turn_mode = self.local(self.turn_mode(current_epoch_ms()))?;
        *lock(&ctx.turn_mode) = turn_mode;
        lock(&ctx.branch_effects).clear();
        ctx.snapshot_on_commit.store(false, Ordering::Release);
        ctx.reset_turn_undo();
        Ok(turn_mode)
    }

    /// Run `handle` as the admitted turn `turn` and commit it. `handle` returns the turn's
    /// value and the reply bytes its commit records.
    fn run_turn<R>(
        &self,
        turn_mode: LocalTurnMode,
        turn: &TurnRecord,
        handle: impl FnOnce() -> Result<(R, Vec<u8>), GrainError>,
    ) -> Result<(R, Vec<u8>), GrainError> {
        let ctx = &self.ctx;
        let (value, reply_bytes) = match turn_mode {
            LocalTurnMode::MinorityBranch(branch_id) => {
                *lock(&ctx.reminder_ids) = ReminderIds::default();
                let (value, reply_bytes) = handle().inspect_err(|_| ctx.undo_failed_turn())?;
                self.commit_branch_turn(branch_id, turn, &reply_bytes)?;
                (value, reply_bytes)
            }
            LocalTurnMode::Primary => {
                let journaled_seq = self.start_live_turn(turn)?;
                *lock(&ctx.reminder_ids) = ReminderIds::for_turn(turn.request_id, journaled_seq);
                // The handler may have ignored the fence one of its writes hit.
                let fenced = || lock(&ctx.fenced).clone().map_or(Ok(()), Err);
                let (value, reply_bytes) = handle()
                    .and_then(|handled| fenced().map(|()| handled))
                    .map_err(|err| self.abort_live_turn(err, None))?;
                let turn_seq = self.local(self.commit_live_turn(turn, &reply_bytes))?;
                self.note_journal_write(turn.journaled);
                // The turn is durable from here on. A fence found now retires the activation
                // before its ring holds the receipt: recovery replays the turn and its receipt.
                self.local(self.compact_if_requested(turn_seq, (turn.dedup_key(), &reply_bytes)))?;
                (value, reply_bytes)
            }
        };
        if let Some(key) = turn.dedup_key() {
            lock(&ctx.dedup_ring).record(key, Arc::from(reply_bytes.as_slice()));
        }
        Ok((value, reply_bytes))
    }

    /// Start `turn` on the main copy, journaling its start, and return the sequence it is
    /// journaled at. After a write with an unknown outcome the activation stops, and the next
    /// one resumes the turn if it was stored.
    fn start_live_turn(&self, turn: &TurnRecord) -> Result<Option<u64>, GrainError> {
        let ctx = &self.ctx;
        let turn_seq = self.begin_live_turn(turn.journaled)?;
        if !turn.journaled {
            return Ok(None);
        }
        let started = ctx
            .store
            .append_journal(
                &ctx.key,
                ctx.epoch.as_u64(),
                &[turn.start(turn_seq, ctx.options.schema)],
            )
            .map_err(GrainError::from);
        match &started {
            Ok(()) => {}
            Err(err) if append_is_ambiguous(err) => self.stop_activation(),
            // Nothing was written, so nothing is left to close in the journal.
            Err(_) => {
                let _ = lock(&ctx.cursor).abort_turn(
                    &ctx.key,
                    ctx.epoch,
                    DurabilityMode::None,
                    ctx.store.as_ref(),
                    None,
                );
            }
        }
        self.local(started.map(|()| Some(turn_seq)))
    }

    fn commit_branch_turn(
        &self,
        branch_id: BranchId,
        turn: &TurnRecord,
        reply_bytes: &[u8],
    ) -> Result<(), GrainError> {
        let ctx = &self.ctx;
        let state_bytes = ctx.state_bytes().inspect_err(|_| ctx.undo_failed_turn())?;
        let effects = core::mem::take(&mut *lock(&ctx.branch_effects));
        let dedup_entries =
            lock(&ctx.dedup_ring).snapshot_entries_with(turn.dedup_key(), reply_bytes);
        ctx.host
            .commit_minority_branch_turn(
                ctx.store.as_ref(),
                &ctx.key,
                branch_id,
                ctx.options.schema,
                state_bytes,
                dedup_entries,
                turn.journaled.then(|| {
                    (
                        turn.kind,
                        turn.request_id,
                        turn.payload.clone(),
                        effects,
                        reply_bytes.to_vec(),
                    )
                }),
                current_epoch_ms(),
            )
            .inspect_err(|_| {
                ctx.undo_failed_turn();
                self.drop_failed_branch_turn();
            })
    }

    fn execute_sync_local_call(&self, req: G::Call) -> Result<G::Reply, GrainError> {
        let turn_mode = self.enter_turn()?;
        let turn = TurnRecord::local(JournalTurnKind::Call);
        self.run_turn(turn_mode, &turn, || {
            Ok((G::handle_call(req, &self.ctx)?, Vec::new()))
        })
        .map(|(reply, _)| reply)
    }

    fn execute_sync_local_cast(&self, msg: G::Cast) -> Result<(), GrainError> {
        let turn_mode = self.enter_turn()?;
        let turn = TurnRecord::local(JournalTurnKind::Cast);
        self.run_turn(turn_mode, &turn, || {
            Ok((G::handle_cast(msg, &self.ctx)?, Vec::new()))
        })
        .map(drop)
    }

    fn execute_sync_call(
        &self,
        request_id: Option<RequestId>,
        payload: &[u8],
    ) -> Result<Vec<u8>, GrainError> {
        let turn_mode = self.enter_turn()?;
        let turn = TurnRecord::new(self.ctx.options, JournalTurnKind::Call, request_id, || {
            Ok(payload.to_vec())
        })?;
        self.run_turn(turn_mode, &turn, || {
            let reply = G::handle_call(decode_grain_bytes(payload)?, &self.ctx)?;
            Ok(((), encode_grain_bytes(&reply)?))
        })
        .map(|((), reply_bytes)| reply_bytes)
    }

    fn execute_sync_cast(&self, payload: &[u8]) -> Result<(), GrainError> {
        let turn_mode = self.enter_turn()?;
        let turn = TurnRecord::new(self.ctx.options, JournalTurnKind::Cast, None, || {
            Ok(payload.to_vec())
        })?;
        self.run_turn(turn_mode, &turn, || {
            G::handle_cast(decode_grain_bytes(payload)?, &self.ctx)?;
            Ok(((), Vec::new()))
        })
        .map(drop)
    }

    fn execute_sync_reminder(&self, delivery: ReminderDelivery) -> Result<(), GrainError> {
        let ctx = &self.ctx;
        let dispatch = delivery.dispatch();
        // Reminders belong to the main copy: its next dispatch on the majority side runs it.
        let LocalTurnMode::Primary = self.enter_turn()? else {
            return Err(GrainError::MinorityPartition);
        };
        let (occ_id, occ_key) = reminder_dedup_key(delivery.reminder_id, delivery.due_epoch_ms);
        if !reminder_already_committed(&mut lock(&ctx.dedup_ring), occ_key) {
            let turn =
                TurnRecord::new(ctx.options, JournalTurnKind::Reminder, Some(occ_id), || {
                    delivery.encode_journal_payload()
                })?;
            self.run_turn(LocalTurnMode::Primary, &turn, || {
                G::on_reminder(delivery, ctx)?;
                Ok(((), Vec::new()))
            })?;
        }
        self.local(ctx.host.ack_reminder(
            ctx.store.as_ref(),
            &ctx.key,
            ctx.options,
            ctx.epoch,
            dispatch,
        ))
    }

    fn passivate_now(&self) -> Result<(), GrainError> {
        // Passivation persists like a turn, so it needs the same admission: a consistency
        // grain that lost its quorum lease keeps its activation and writes nothing.
        self.ctx.host.check_local_turn_mode(
            &self.ctx.key,
            self.ctx.options.partition,
            self.ctx.options.schema,
            current_epoch_ms(),
        )?;
        if self.exited.load(Ordering::Acquire) || !self.alive.swap(false, Ordering::AcqRel) {
            return Ok(());
        }
        // A passivation that fails keeps the activation serving with its unsaved state, and
        // the caller gets the error; only an activation its own writes found fenced stops.
        let persisted = (|| -> Result<(), GrainError> {
            self.swap_state_for(LocalTurnMode::Primary)?;
            // The hook sees the state it persists: the main copy, or this activation's branch.
            *self
                .ctx
                .turn_mode
                .lock()
                .unwrap_or_else(PoisonError::into_inner) =
                activation_turn_mode(LocalTurnMode::Primary, self.branch);
            G::on_passivate(&self.ctx)?;
            if matches!(
                self.ctx.options.durability,
                DurabilityMode::Snapshot | DurabilityMode::Journal
            ) {
                let state_bytes = self.ctx.state_bytes()?;
                if let Some(branch_id) = self.branch {
                    let dedup_entries = self
                        .ctx
                        .dedup_ring
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .snapshot_entries();
                    self.ctx.host.persist_minority_branch_snapshot(
                        self.ctx.store.as_ref(),
                        &self.ctx.key,
                        branch_id,
                        self.ctx.options.schema,
                        state_bytes,
                        dedup_entries,
                        current_epoch_ms(),
                    )?;
                } else {
                    let last_seq = self
                        .ctx
                        .cursor
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .last_turn_seq();
                    let dedup = self
                        .ctx
                        .dedup_ring
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner);
                    let snap = build_snapshot_record(
                        self.ctx.epoch,
                        last_seq,
                        self.ctx.options.schema,
                        SnapshotPayloadKind::PortableEtf,
                        state_bytes,
                        &dedup,
                    );
                    drop(dedup);
                    self.ctx
                        .store
                        .put_snapshot(&self.ctx.key, self.ctx.epoch.as_u64(), &snap, last_seq)
                        .map_err(GrainError::from)
                        .inspect_err(|e| self.ctx.note_local_error(e))?;
                }
            }
            Ok(())
        })();
        if let Err(err) = persisted {
            // Only this activation's own writes mark it fenced: an epoch error the hook
            // passes on from another grain leaves it serving. One whose process exited
            // meanwhile stays stopped.
            if !self.exited.load(Ordering::Acquire) {
                self.alive.store(true, Ordering::Release);
            }
            self.retire_if_fenced();
            return Err(err);
        }
        self.ctx
            .host
            .record_passivation(&self.ctx.key, self.ctx.epoch);
        self.ctx.host.remove_sync_resident(
            &self.ctx.key,
            self.ctx.epoch,
            self.identity(),
            |epoch| Ok(PassivationOutcome::Passivated { epoch }),
        );
        Ok(())
    }
}

/// Identifies what a grain type is registered as. Registering the same thing again keeps the
/// registration's number, and anything else replaces it, which retires its activations.
struct TypeRegistration {
    number: u64,
    spec: std::any::TypeId,
    options: GrainOptions,
    store: Arc<dyn GrainStorageAdapter>,
    has_config: bool,
}

impl TypeRegistration {
    fn new<G: 'static>(
        host: &GrainHost,
        options: GrainOptions,
        store: Arc<dyn GrainStorageAdapter>,
        has_config: bool,
        replaced: Option<&Self>,
    ) -> Self {
        let spec = std::any::TypeId::of::<G>();
        // Bump when EITHER old OR new registration has config: config is opaque
        // and cannot be compared, so replacing a configured registration with a
        // plain one (or vice versa) must retire residents holding old config.
        let number = replaced
            .filter(|old| {
                !has_config
                    && !old.has_config
                    && old.spec == spec
                    && old.options == options
                    && Arc::ptr_eq(&old.store, &store)
            })
            .map_or_else(|| host.bump_seq(), |old| old.number);
        Self {
            number,
            spec,
            options,
            store,
            has_config,
        }
    }
}

/// A claimed activation with what it starts from. Dropped before it is published, it frees
/// its PID and permit, and then its slot, so the next activation of the key finds them free.
pub(crate) struct ProvisionedActivation<P> {
    pub(crate) pid: P,
    pub(crate) permit: OwnedActivationPermit,
    pub(crate) epoch: GrainEpoch,
    pub(crate) loaded: Option<LoadedGrainRecord>,
    /// The branch to run on in a minority partition.
    pub(crate) branch: Option<BranchId>,
    pub(crate) claim: SlotActivationClaim,
}

/// A synchronous activation to passivate, whether to force it, and the monotonic time its
/// idleness is judged at.
type SyncPassivation = (Arc<dyn SyncInstanceDriver>, bool, u64);

/// Passivate each activation, waiting for the turn it is running.
fn run_sync_passivations(passivations: Vec<SyncPassivation>) {
    for (driver, force, now_mono_ms) in passivations {
        let request = GrainEnvelope::PassivateIfIdle {
            force,
            now_mono_ms,
            expected_epoch: None,
            done: None,
        };
        // An activation that stopped meanwhile has nothing left to passivate, and one whose
        // hook panics does not keep the others from passivating.
        let _ = std::panic::catch_unwind(core::panic::AssertUnwindSafe(|| {
            let _ = driver.handle_envelope(request);
        }));
        driver.sweeping().store(false, Ordering::Release);
    }
}

/// Passivate the synchronous activations of a stopping host until `deadline`: first those
/// that are idle, then those whose running turn finishes in time.
fn passivate_until(mut drivers: Vec<Arc<dyn SyncInstanceDriver>>, deadline: Instant) {
    for busy in [false, true] {
        drivers.retain(|driver| {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let request = GrainEnvelope::PassivateIfIdle {
                force: true,
                now_mono_ms: 0,
                expected_epoch: None,
                done: None,
            };
            let wait_until = if busy { deadline } else { now };
            // A hook that panics does not keep the others from passivating.
            let handled = std::panic::catch_unwind(core::panic::AssertUnwindSafe(|| {
                driver.handle_control_by(request, wait_until).is_some()
            }));
            matches!(handled, Ok(false))
        });
    }
}

/// Passivate a synchronous activation once its running turn finishes, and return whether it
/// stopped. Its `alive` flag cannot tell: it is also clear while a passivation that may yet
/// fail runs.
fn passivate_sync(driver: &dyn SyncInstanceDriver) -> bool {
    let (done, slot) = ReplyResponder::new_sync();
    let request = GrainEnvelope::PassivateIfIdle {
        force: true,
        now_mono_ms: 0,
        expected_epoch: None,
        done: Some(done),
    };
    driver.handle_envelope(request).is_err() || matches!(*lock(&slot.0), Some(Ok(_)))
}

/// Let no other turn of a synchronous activation start, and return whether its running turn
/// finished by `deadline`.
fn stop_sync_by(driver: &dyn SyncInstanceDriver, deadline: Instant) -> bool {
    driver.refuse_turns();
    // Its place in line is what counts: a stopped activation handles no envelope.
    let evict = GrainEnvelope::EvictWithoutPassivate {
        reason: GrainError::GrainNotFound,
        done: None,
    };
    driver.handle_control_by(evict, deadline).is_some()
}

/// What a synchronous activation starts with besides its key.
struct SyncBoot {
    epoch: GrainEpoch,
    loaded: Option<LoadedGrainRecord>,
    branch: Option<BranchId>,
    pid: Option<OwnedGrainPid>,
}

trait SyncTypeFactory: Send + Sync {
    fn registration(&self) -> &TypeRegistration;
    fn options(&self) -> GrainOptions {
        self.registration().options
    }
    fn store(&self) -> &Arc<dyn GrainStorageAdapter> {
        &self.registration().store
    }
    fn spawn_sync_instance(
        &self,
        host: Arc<GrainHost>,
        key: GrainKey,
        boot: SyncBoot,
    ) -> Result<Arc<dyn SyncInstanceDriver>, GrainError>;
    fn reconcile_branches(
        &self,
        host: &Arc<GrainHost>,
        key: &GrainKey,
        activate: bool,
    ) -> Result<Option<usize>, GrainError>;
    fn rewrite_stored(&self, host: &GrainHost, grain_type: &Atom) -> Result<usize, GrainError>;
    #[cfg(feature = "beam-core")]
    fn rewrite_stored_page(
        &self,
        host: &GrainHost,
        grain_type: &Atom,
        cursor: u64,
        limit: usize,
    ) -> Result<(usize, Option<u64>), GrainError>;
}

struct SyncTypeEntry<G: SyncGrainSpec> {
    registration: TypeRegistration,
    config: Option<Arc<dyn std::any::Any + Send + Sync>>,
    _marker: PhantomData<fn() -> G>,
}

/// Wakes a branch in an isolated in-memory store, replays its trailing turns, and returns
/// the folded state as grain bytes.
fn hydrate_and_replay_isolated_sync<G: SyncGrainSpec>(
    host: &Arc<GrainHost>,
    key: &GrainKey,
    rec: &LoadedGrainRecord,
    config: &Option<Arc<dyn std::any::Any + Send + Sync>>,
) -> Result<Vec<u8>, GrainError> {
    let typed_key = G::Key::decode_grain_id(&key.grain_id)?;
    let options = G::options();
    let temp_store: Arc<dyn GrainStorageAdapter> = Arc::new(InMemoryGrainStore::new());
    let temp_epoch = GrainEpoch(temp_store.fence_bump_and_load(key, 1)?.epoch);
    let init_ctx = GrainInitContext {
        config,
        extensions: &host.extensions,
    };

    let rehydrated = wake_with_schema_upcast(
        rec,
        options.schema,
        options.dedup_capacity,
        G::upcast,
        |snap_opt| match snap_opt {
            Some((bytes, _)) => decode_restored_state::<G::State>(&bytes, options.schema),
            None => Ok(G::initial_state_with(&typed_key, &init_ctx)),
        },
        |schema, bytes| upcast_rust_journal_entry(G::upcast_entry, schema, bytes),
    )?;

    let ctx = SyncGrainCtx::<G> {
        host: Arc::clone(host),
        key: key.clone(),
        typed_key,
        epoch: temp_epoch,
        chain_id: Mutex::new(ChainId(mint_128_token(
            key.stable_hash(),
            temp_epoch.as_u64(),
            0,
        ))),
        deadline: Mutex::new(None),
        options,
        store: Arc::clone(&temp_store),
        config: config.clone(),
        state: Arc::new(Mutex::new(rehydrated.state)),
        turn_undo: Mutex::new(TurnUndoState::default()),
        cursor: Arc::new(Mutex::new(rehydrated.cursor)),
        dedup_ring: Arc::new(Mutex::new(rehydrated.dedup_ring)),
        turn_mode: Mutex::new(LocalTurnMode::Primary),
        branch_effects: Mutex::new(Vec::new()),
        reminder_ids: Mutex::default(),
        snapshot_on_commit: AtomicBool::new(false),
        snapshot_retry: AtomicBool::new(false),
        deactivate_requested: AtomicBool::new(false),
        fenced: Mutex::new(None),
    };

    loop {
        let next_turn = ctx
            .cursor
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .begin_next_replay_turn()?;
        let Some(turn) = next_turn else {
            break;
        };
        let reply_bytes = match turn.kind {
            JournalTurnKind::Call => {
                let req: G::Call = decode_grain_bytes(&turn.payload)?;
                let rep = G::handle_call(req, &ctx)?;
                encode_grain_bytes(&rep)?
            }
            JournalTurnKind::Cast => {
                let msg: G::Cast = decode_grain_bytes(&turn.payload)?;
                G::handle_cast(msg, &ctx)?;
                Vec::new()
            }
            JournalTurnKind::Reminder => {
                G::on_reminder(
                    ReminderDelivery::decode_journal_payload(turn.request_id, &turn.payload)?,
                    &ctx,
                )?;
                Vec::new()
            }
        };
        ctx.cursor
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .finish_turn(
                key,
                temp_epoch,
                options.durability,
                temp_store.as_ref(),
                &reply_bytes,
            )?;
    }

    let state = ctx.state.lock().unwrap_or_else(PoisonError::into_inner);
    encode_grain_bytes(&*state)
}

/// Folds every branch stored for the activation's key into its state with `MERGE` as the
/// activation's last start step, before it takes any turn, and commits the result. Returns how many
/// branches merged.
fn merge_stored_branches_sync<G: SyncGrainSpec>(
    ctx: &SyncGrainCtx<G>,
) -> Result<usize, GrainError> {
    let mut attempt = 1;
    loop {
        let mut branches = ctx.store.list_branches(&ctx.key)?;
        if branches.is_empty() {
            return Ok(0);
        }
        branches.sort_by_key(|b| b.branch_id);
        let mut states = Vec::with_capacity(branches.len());
        for branch in branches {
            let state = hydrate_and_replay_isolated_sync::<G>(
                &ctx.host,
                &ctx.key,
                &branch_loaded(&branch),
                &ctx.config,
            )?;
            states.push((state, branch));
        }
        let merged = merge_branches_into(
            &ctx.host,
            ctx.store.as_ref(),
            &ctx.key,
            G::merge_fn(),
            &ctx.state,
            states,
            |merged| merged_snapshot(ctx.options, ctx.epoch, &ctx.cursor, &ctx.dedup_ring, merged),
        );
        match merged {
            Err(GrainError::Storage(StorageError::BranchChanged))
                if attempt < RECONCILE_ATTEMPTS =>
            {
                attempt += 1;
            }
            reply => {
                let merged: u64 = decode_grain_bytes(&reply?)?;
                return Ok(merged as usize);
            }
        }
    }
}

/// Merges the stored branches of `key` into its main copy on this host, activating the main
/// copy here when `activate` is set; an activation merges the branches itself as it starts.
/// Returns how many branches this request merged, or `None` when the main copy is not active
/// here and `activate` is not set.
fn reconcile_branches_for_type_sync<G: SyncGrainSpec>(
    host: &Arc<GrainHost>,
    store: &Arc<dyn GrainStorageAdapter>,
    key: &GrainKey,
    activate: bool,
    config: &Option<Arc<dyn std::any::Any + Send + Sync>>,
) -> Result<Option<usize>, GrainError> {
    G::merge_fn().ok_or(GrainError::MissingMergeHandler)?;
    if !host.quorum.has_quorum() {
        return Err(GrainError::MinorityPartition);
    }
    let mut attempt = 1;
    loop {
        let driver = if activate {
            host.resolve_or_activate_sync(key)?
        } else {
            let resident = host.slots.lookup_resident(key).and_then(|(_, h)| match h {
                ResidentHandle::Sync { driver, .. } if driver.branch().is_none() => Some(driver),
                _ => None,
            });
            let Some(driver) = resident else {
                return Ok(None);
            };
            driver
        };
        let mut branches = store.list_branches(key)?;
        if branches.is_empty() {
            return Ok(Some(0));
        }
        branches.sort_by_key(|b| b.branch_id);

        let mut states = Vec::with_capacity(branches.len());
        for branch in branches {
            let state =
                hydrate_and_replay_isolated_sync::<G>(host, key, &branch_loaded(&branch), config)?;
            states.push((state, branch));
        }
        let (done, slot) = ReplyResponder::new_sync();
        // An activation that stopped drops the request, which answers that it did.
        let _ = driver.handle_envelope(GrainEnvelope::MergeBranches {
            branches: states,
            done,
            activate,
        });
        match wait_sync_reply(&slot, Duration::from_secs(30)).map_err(op_timed_out("merge")) {
            // The activation stopped before merging: resolve the grain again, or leave it
            // to the caller's routing when this host may not activate it.
            Err(GrainError::GrainNotFound) if !activate => return Ok(None),
            Err(GrainError::GrainNotFound | GrainError::Storage(StorageError::BranchChanged))
                if attempt < RECONCILE_ATTEMPTS =>
            {
                attempt += 1;
            }
            reply => {
                let merged: u64 = decode_grain_bytes(&reply?)?;
                return Ok(Some(merged as usize));
            }
        }
    }
}

/// A stored branch as a record its isolated replay can wake from.
fn branch_loaded(branch: &BranchRecord) -> LoadedGrainRecord {
    LoadedGrainRecord {
        epoch: 1,
        snapshot: branch.snapshot.clone(),
        journal: branch.journal_entries.clone(),
        reminders: Vec::new(),
    }
}

impl<G: SyncGrainSpec> SyncTypeFactory for SyncTypeEntry<G> {
    fn registration(&self) -> &TypeRegistration {
        &self.registration
    }

    fn reconcile_branches(
        &self,
        host: &Arc<GrainHost>,
        key: &GrainKey,
        activate: bool,
    ) -> Result<Option<usize>, GrainError> {
        reconcile_branches_for_type_sync::<G>(host, self.store(), key, activate, &self.config)
    }

    fn rewrite_stored(&self, host: &GrainHost, grain_type: &Atom) -> Result<usize, GrainError> {
        rewrite_stored_records_with_fns(
            grain_type,
            G::options().schema,
            self.store().as_ref(),
            &host.slots,
            G::upcast,
            |schema, bytes| upcast_rust_journal_entry(G::upcast_entry, schema, bytes),
        )
    }

    #[cfg(feature = "beam-core")]
    fn rewrite_stored_page(
        &self,
        host: &GrainHost,
        grain_type: &Atom,
        cursor: u64,
        limit: usize,
    ) -> Result<(usize, Option<u64>), GrainError> {
        rewrite_stored_records_page_with_fns(
            grain_type,
            G::options().schema,
            self.store().as_ref(),
            cursor,
            limit,
            &host.slots,
            G::upcast,
            |schema, bytes| upcast_rust_journal_entry(G::upcast_entry, schema, bytes),
        )
    }

    fn spawn_sync_instance(
        &self,
        host: Arc<GrainHost>,
        key: GrainKey,
        boot: SyncBoot,
    ) -> Result<Arc<dyn SyncInstanceDriver>, GrainError> {
        let SyncBoot {
            epoch,
            loaded,
            branch,
            pid,
        } = boot;
        let typed_key = G::Key::decode_grain_id(&key.grain_id)?;
        let options = self.registration.options;
        let had_snapshot = loaded.as_ref().is_some_and(|l| l.snapshot.is_some());
        let empty_loaded = LoadedGrainRecord {
            epoch: epoch.as_u64(),
            snapshot: None,
            journal: Vec::new(),
            reminders: Vec::new(),
        };
        let rec = loaded.as_ref().unwrap_or(&empty_loaded);
        let init_ctx = GrainInitContext {
            config: &self.config,
            extensions: &host.extensions,
        };
        let rehydrated = wake_with_schema_upcast(
            rec,
            options.schema,
            options.dedup_capacity,
            G::upcast,
            |snap_opt| match snap_opt {
                Some((bytes, _)) => decode_restored_state::<G::State>(&bytes, options.schema),
                None => Ok(G::initial_state_with(&typed_key, &init_ctx)),
            },
            |schema, bytes| upcast_rust_journal_entry(G::upcast_entry, schema, bytes),
        )?;

        for rem in &rec.reminders {
            host.schedule_reminder_local(key.clone(), epoch, rem.clone());
        }

        let ctx = SyncGrainCtx::<G> {
            host: Arc::clone(&host),
            key: key.clone(),
            typed_key,
            epoch,
            chain_id: Mutex::new(ChainId(mint_128_token(
                key.stable_hash(),
                epoch.as_u64(),
                1,
            ))),
            deadline: Mutex::new(None),
            options,
            store: Arc::clone(self.store()),
            config: self.config.clone(),
            state: Arc::new(Mutex::new(rehydrated.state)),
            turn_undo: Mutex::new(TurnUndoState::default()),
            cursor: Arc::new(Mutex::new(rehydrated.cursor)),
            dedup_ring: Arc::new(Mutex::new(rehydrated.dedup_ring)),
            turn_mode: Mutex::new(LocalTurnMode::Primary),
            branch_effects: Mutex::new(Vec::new()),
            reminder_ids: Mutex::default(),
            snapshot_on_commit: AtomicBool::new(false),
            snapshot_retry: AtomicBool::new(false),
            deactivate_requested: AtomicBool::new(false),
            fenced: Mutex::new(None),
        };

        // Replay any trailing committed or interrupted journal turns deterministically!
        loop {
            let next_replay = ctx
                .cursor
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .begin_next_replay_turn()?;
            let Some(turn) = next_replay else {
                break;
            };
            ctx.reset_turn_undo();
            *lock(&ctx.reminder_ids) = ReminderIds::for_turn(turn.request_id, Some(turn.turn_seq));
            let handled = (|| match turn.kind {
                JournalTurnKind::Call => {
                    let req: G::Call = decode_grain_bytes(&turn.payload)?;
                    let rep = G::handle_call(req, &ctx)?;
                    encode_grain_bytes(&rep)
                }
                JournalTurnKind::Cast => {
                    let msg: G::Cast = decode_grain_bytes(&turn.payload)?;
                    G::handle_cast(msg, &ctx)?;
                    Ok(Vec::new())
                }
                JournalTurnKind::Reminder => {
                    G::on_reminder(
                        ReminderDelivery::decode_journal_payload(turn.request_id, &turn.payload)?,
                        &ctx,
                    )?;
                    Ok(Vec::new())
                }
            })();
            // As for a live turn, whose handler may have ignored the fence. The turn is left
            // open for the next activation to resume.
            if let Some(err) = lock(&ctx.fenced).clone() {
                return Err(err);
            }
            let was_uncommitted = turn.committed_reply.is_none();
            let reply_bytes = match handled {
                Ok(bytes) => bytes,
                // The interrupted last turn failed when it resumed: it aborts like a live
                // turn. A committed turn that fails on replay fails the activation.
                Err(_) if was_uncommitted => {
                    ctx.undo_failed_turn();
                    ctx.cursor
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .abort_turn(&key, epoch, options.durability, self.store().as_ref(), None)?;
                    continue;
                }
                Err(err) => return Err(err),
            };
            let dedup_key = turn
                .request_id
                .and_then(|id| DedupKey::for_turn(turn.kind, id))
                .filter(|_| was_uncommitted);
            let (finished, no_more_replay) = {
                let mut c = lock(&ctx.cursor);
                let store = self.store().as_ref();
                let finished = c.finish_turn(&key, epoch, options.durability, store, &reply_bytes);
                (finished, c.remaining_turns() == 0)
            };
            let committed_seq = match finished {
                Ok(seq) => seq,
                // A resumed call whose reply is too large to journal fails like a live one.
                Err(err) if was_uncommitted && is_too_large(&err) => {
                    ctx.undo_failed_turn();
                    let receipt = dedup_key
                        .filter(|_| turn.kind == JournalTurnKind::Call)
                        .map(|key| (key, effect_record(Err(err))));
                    lock(&ctx.cursor).abort_turn(
                        &key,
                        epoch,
                        options.durability,
                        self.store().as_ref(),
                        receipt.as_ref().map(|(_, bytes)| bytes.as_slice()),
                    )?;
                    if let Some((key, bytes)) = receipt {
                        lock(&ctx.dedup_ring).record(key, Arc::from(bytes));
                    }
                    continue;
                }
                Err(err) => return Err(err),
            };
            // The replayed turns are committed, so a failed snapshot is retried after the
            // next committed turn instead of failing the activation.
            if no_more_replay && ctx.snapshot_on_commit.swap(false, Ordering::AcqRel) {
                let written = (|| {
                    let snap = snapshot_with_receipt(
                        epoch,
                        committed_seq,
                        options.schema,
                        (SnapshotPayloadKind::PortableEtf, ctx.state_bytes()?),
                        &ctx.dedup_ring,
                        (dedup_key, &reply_bytes),
                    );
                    Ok(self
                        .store()
                        .put_snapshot(&key, epoch.as_u64(), &snap, committed_seq)?)
                })();
                defer_failed_snapshot(&key, written, &ctx.snapshot_retry)?;
            }
            if let Some(key) = dedup_key {
                lock(&ctx.dedup_ring).record(key, Arc::from(reply_bytes.as_slice()));
            }
        }

        G::on_activate(&ctx, had_snapshot)?;

        // Last, so an activation that fails earlier leaves the stored branches in place.
        if branch.is_none() && merges_on_activation(&host, options) {
            merge_stored_branches_sync(&ctx)?;
        }

        let initial_journal_len = rec.journal.len();
        let activation = Arc::new(SyncActivation {
            ctx,
            turns: TurnGate::new(options.max_queued_requests),
            registration: self.registration.number,
            sweeping: AtomicBool::new(false),
            pid,
            last_active_mono_ms: AtomicU64::new(current_monotonic_ms()),
            turns_completed: AtomicU64::new(0),
            journal_records_since_snapshot: AtomicUsize::new(initial_journal_len),
            alive: AtomicBool::new(true),
            exited: AtomicBool::new(false),
            branch,
            main_aside: Mutex::new(None),
            turn_key: turn_key(&key, options),
        });
        if let Some(pid) = &activation.pid {
            let exited = Arc::downgrade(&activation);
            pid.on_exit(move || {
                if let Some(activation) = exited.upgrade() {
                    activation.process_exited();
                }
            })?;
        }
        Ok(activation)
    }
}

#[allow(clippy::too_many_arguments)]
fn rewrite_stored_records_page_with_fns(
    grain_type: &Atom,
    target_schema: u32,
    store: &dyn GrainStorageAdapter,
    cursor: u64,
    limit: usize,
    slots: &Arc<GrainSlotTable>,
    mut upcast_snap: impl FnMut(u32, &[u8]) -> Result<Vec<u8>, GrainError>,
    mut upcast_entry: impl FnMut(u32, &[u8]) -> Result<Vec<u8>, GrainError>,
) -> Result<(usize, Option<u64>), GrainError> {
    let mut rewritten_count = 0usize;
    let page = store.list_keys_by_type(grain_type, cursor, limit.max(1))?;
    for key in &page.keys {
        // Held until the key is rewritten, so a wake waits for the converted records instead
        // of racing their fence.
        let Some(_held) = slots.try_claim_cold_for_rewrite(key) else {
            continue;
        };
        let loaded = match store.fence_bump_and_load_if_rewrite_needed(key, target_schema, 1)? {
            RewriteLoadOutcome::UpToDate => continue,
            RewriteLoadOutcome::NewerSchema { found_schema } => {
                return Err(GrainError::NewerSchema {
                    stored: found_schema,
                    code: target_schema,
                });
            }
            RewriteLoadOutcome::FencedForRewrite(loaded) => loaded,
        };
        // Convert every stored record before writing anything, so a failed
        // upcast leaves the record as it was.
        let snapshot = match &loaded.snapshot {
            Some(snap) if snap.schema < target_schema => {
                let mut bytes = snap.bytes.clone();
                for schema in snap.schema..target_schema {
                    bytes = upcast_snap(schema, &bytes)?;
                }
                Some(SnapshotRecord {
                    epoch: loaded.epoch,
                    schema: target_schema,
                    payload_kind: SnapshotPayloadKind::PortableEtf,
                    bytes,
                    ..snap.clone()
                })
            }
            _ => None,
        };
        let mut journal = loaded.journal;
        for rec in &mut journal {
            if let JournalRecord::TurnStart {
                schema, payload, ..
            } = rec
            {
                while *schema < target_schema {
                    *payload = upcast_entry(*schema, payload)?;
                    *schema += 1;
                }
            }
        }
        store.replace_snapshot_and_journal(key, loaded.epoch, snapshot.as_ref(), &journal)?;
        rewritten_count += 1;
    }
    Ok((rewritten_count, page.next_cursor))
}

fn rewrite_stored_records_with_fns(
    grain_type: &Atom,
    target_schema: u32,
    store: &dyn GrainStorageAdapter,
    slots: &Arc<GrainSlotTable>,
    mut upcast_snap: impl FnMut(u32, &[u8]) -> Result<Vec<u8>, GrainError>,
    mut upcast_entry: impl FnMut(u32, &[u8]) -> Result<Vec<u8>, GrainError>,
) -> Result<usize, GrainError> {
    let mut cursor = 0u64;
    let mut rewritten_count = 0usize;
    loop {
        let (added, next_cursor) = rewrite_stored_records_page_with_fns(
            grain_type,
            target_schema,
            store,
            cursor,
            64,
            slots,
            &mut upcast_snap,
            &mut upcast_entry,
        )?;
        rewritten_count += added;
        let Some(next) = next_cursor else {
            break;
        };
        cursor = next;
    }
    Ok(rewritten_count)
}

// ============================================================================
// Async Actor Driver (`#[cfg(feature = "tokio")]` with `FuturesUnordered` Reentrancy)
// ============================================================================

/// The kinds of grain implementation a host activates, each from its own registry.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum GrainKind {
    Sync,
    #[cfg(feature = "tokio")]
    Async,
    #[cfg(feature = "beam-core")]
    Beam,
}

impl GrainKind {
    const fn describe(self) -> &'static str {
        match self {
            Self::Sync => "a synchronous Rust grain",
            #[cfg(feature = "tokio")]
            Self::Async => "an async Rust grain",
            #[cfg(feature = "beam-core")]
            Self::Beam => "an Erlang or Elixir grain",
        }
    }
}

#[cfg(feature = "tokio")]
#[derive(Clone)]
pub(crate) struct AsyncGrainHandle {
    pub(crate) epoch: GrainEpoch,
    /// The process that stands for this activation in the grain directory.
    #[cfg_attr(not(feature = "cluster"), allow(dead_code))]
    pub(crate) pid: Option<RawWord>,
    /// The branch this activation started on in a minority partition.
    pub(crate) branch: Option<BranchId>,
    /// Tells this activation apart from a later one of the same key.
    pub(crate) activation: u64,
    /// The type registration and the options this activation started with.
    pub(crate) registration: u64,
    pub(crate) options: Arc<GrainOptions>,
    pub(crate) mail: GrainMailbox,
    /// Set while a passivation request of the idle sweep waits for this activation.
    pub(crate) sweeping: Arc<AtomicBool>,
    pub(crate) last_active_mono_ms: Arc<AtomicU64>,
    /// Turns this activation has completed, for [`GrainHost::top_hot_grains`].
    pub(crate) turns_completed: Arc<AtomicU64>,
    pub(crate) in_flight_turns: Arc<AtomicU32>,
    pub(crate) finished: Arc<(Mutex<bool>, Condvar)>,
    /// Why the activation failed to wake, set before its mailbox closes, so a call that finds
    /// the mailbox closed reports that error rather than a missing grain.
    pub(crate) wake_error: Arc<Mutex<Option<GrainError>>>,
}

/// What an async grain actor shares with its handle.
#[cfg(feature = "tokio")]
struct ActorShared {
    sweeping: Arc<AtomicBool>,
    last_active_mono_ms: Arc<AtomicU64>,
    turns_completed: Arc<AtomicU64>,
    in_flight_turns: Arc<AtomicU32>,
    wake_error: Arc<Mutex<Option<GrainError>>>,
}

#[cfg(feature = "tokio")]
impl AsyncGrainHandle {
    pub(crate) fn wake_error(&self) -> Option<GrainError> {
        self.wake_error
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn evict_for_shutdown(&self) {
        let _ = self.mail.send(GrainEnvelope::EvictWithoutPassivate {
            reason: GrainError::GrainNotFound,
            done: None,
        });
    }
}

/// What an async activation starts with besides its key.
#[cfg(feature = "tokio")]
struct AsyncBoot {
    epoch: GrainEpoch,
    loaded: Option<LoadedGrainRecord>,
    branch: Option<BranchId>,
    activated: Option<ActivationSignal>,
    /// Counts this wake until the activation is ready or fails.
    permit: Option<OwnedActivationPermit>,
    /// The activation's residence PID, released when its task ends.
    pid: Option<OwnedGrainPid>,
}

#[cfg(feature = "tokio")]
impl AsyncBoot {
    /// Start a stateless worker, or a copy moved here, at `epoch`.
    const fn at(epoch: GrainEpoch) -> Self {
        Self {
            epoch,
            loaded: None,
            branch: None,
            activated: None,
            permit: None,
            pid: None,
        }
    }
}

/// An async activation whose task waits to start. It runs none of the grain's code before
/// [`Self::start`]; dropped instead, it answers its mail with [`GrainError::GrainNotFound`].
#[cfg(feature = "tokio")]
struct PendingAsyncActor {
    handle: AsyncGrainHandle,
    start: tokio::sync::oneshot::Sender<()>,
}

#[cfg(feature = "tokio")]
impl PendingAsyncActor {
    fn start(self) -> AsyncGrainHandle {
        let _ = self.start.send(());
        self.handle
    }
}

#[cfg(feature = "tokio")]
trait AsyncTypeFactory: Send + Sync {
    fn registration(&self) -> &TypeRegistration;
    fn options(&self) -> GrainOptions {
        self.registration().options
    }
    fn store(&self) -> &Arc<dyn GrainStorageAdapter> {
        &self.registration().store
    }
    fn spawn_async_actor(
        &self,
        host: Arc<GrainHost>,
        key: GrainKey,
        boot: AsyncBoot,
    ) -> Result<PendingAsyncActor, GrainError>;
    fn reconcile_branches(
        &self,
        host: Arc<GrainHost>,
        key: GrainKey,
        activate: bool,
    ) -> Pin<Box<dyn Future<Output = Result<Option<usize>, GrainError>> + Send>>;
    fn rewrite_stored(&self, host: &GrainHost, grain_type: &Atom) -> Result<usize, GrainError>;
    #[cfg(feature = "beam-core")]
    fn rewrite_stored_page(
        &self,
        host: &GrainHost,
        grain_type: &Atom,
        cursor: u64,
        limit: usize,
    ) -> Result<(usize, Option<u64>), GrainError>;
}

/// Reports whether a new activation restored its state and finished `on_activate`.
#[cfg(feature = "tokio")]
type ActivationSignal = tokio::sync::oneshot::Sender<Result<(), GrainError>>;

#[cfg(feature = "tokio")]
struct AsyncTypeEntry<G: GrainSpec> {
    registration: TypeRegistration,
    config: Option<Arc<dyn std::any::Any + Send + Sync>>,
    _marker: PhantomData<fn() -> G>,
}

#[cfg(feature = "tokio")]
enum AdmittedTurn {
    Call {
        deadline: Option<Instant>,
        chain_id: ChainId,
        request_id: Option<RequestId>,
        payload: Vec<u8>,
        primary_reply: Option<ReplyResponder>,
    },
    LocalCall {
        chain_id: ChainId,
        payload: LocalPayload,
        reply: LocalReplyResponder,
    },
    Cast {
        chain_id: Option<ChainId>,
        payload: Vec<u8>,
    },
    Reminder {
        delivery: ReminderDelivery,
        ack_tx: Option<ReplyResponder>,
    },
}

#[cfg(feature = "tokio")]
struct TurnCompletion {
    request_id: Option<RequestId>,
    primary_reply: Option<ReplyResponder>,
    local_reply: Option<LocalReplyResponder>,
    local_outcome: Option<Result<LocalReply, GrainError>>,
    outcome: Result<Vec<u8>, GrainError>,
}

#[cfg(feature = "tokio")]
impl TurnCompletion {
    const fn new(
        request_id: Option<RequestId>,
        primary_reply: Option<ReplyResponder>,
        outcome: Result<Vec<u8>, GrainError>,
    ) -> Self {
        Self {
            request_id,
            primary_reply,
            local_reply: None,
            local_outcome: None,
            outcome,
        }
    }

    const fn local(reply: LocalReplyResponder, outcome: Result<LocalReply, GrainError>) -> Self {
        Self {
            request_id: None,
            primary_reply: None,
            local_reply: Some(reply),
            local_outcome: Some(outcome),
            outcome: Ok(Vec::new()),
        }
    }

    /// The completion of a turn that could not start.
    fn failed(turn: AdmittedTurn, err: GrainError) -> Self {
        match turn {
            AdmittedTurn::Call {
                request_id,
                primary_reply,
                ..
            } => Self::new(request_id, primary_reply, Err(err)),
            AdmittedTurn::LocalCall { reply, .. } => Self::local(reply, Err(err)),
            AdmittedTurn::Cast { .. } => Self::new(None, None, Err(err)),
            AdmittedTurn::Reminder { ack_tx, .. } => Self::new(None, ack_tx, Err(err)),
        }
    }
}

#[cfg(feature = "tokio")]
struct TurnPollFuture {
    /// The request's place in the mailbox, freed with the turn.
    _slot: Option<MailSlot>,
    inner: Pin<Box<dyn Future<Output = TurnCompletion> + Send>>,
    policy: ReentrancyPolicy,
    chain_id: ChainId,
    explicit_suspend_depth: Arc<AtomicU64>,
    suspend_cb: Arc<SuspendCallbacks>,
    auto_suspended: bool,
    turn_key: Option<Arc<GrainKey>>,
    /// The caller's reply, answered with the activation's stop error when the activation
    /// drops the turn unfinished.
    reply: Option<ReplyResponder>,
    local_reply: Option<LocalReplyResponder>,
}

#[cfg(feature = "tokio")]
impl Future for TurnPollFuture {
    type Output = TurnCompletion;

    fn poll(
        mut self: Pin<&mut Self>,
        cx: &mut core::task::Context<'_>,
    ) -> core::task::Poll<Self::Output> {
        let this = &mut *self;
        if this.auto_suspended {
            this.auto_suspended = false;
            (this.suspend_cb.on_end_suspend)(this.chain_id);
        }
        let polled = {
            let _turn_key = this.turn_key.as_ref().map(TurnKeyScope::enter);
            this.inner.as_mut().poll(cx)
        };
        match polled {
            core::task::Poll::Ready(done) => core::task::Poll::Ready(done),
            core::task::Poll::Pending => {
                if this.policy == ReentrancyPolicy::Interleave
                    && this.explicit_suspend_depth.load(Ordering::Acquire) == 0
                {
                    this.auto_suspended = true;
                    (this.suspend_cb.on_begin_suspend)(this.chain_id);
                }
                core::task::Poll::Pending
            }
        }
    }
}

#[cfg(feature = "tokio")]
impl Drop for TurnPollFuture {
    fn drop(&mut self) {
        if self.auto_suspended {
            self.auto_suspended = false;
            (self.suspend_cb.on_end_suspend)(self.chain_id);
        }
    }
}

/// The state, journal cursor and receipts an async grain wakes with from `rec`.
#[cfg(feature = "tokio")]
fn rehydrate_async<G: GrainSpec>(
    typed_key: &G::Key,
    rec: &LoadedGrainRecord,
    init_ctx: &GrainInitContext<'_>,
) -> Result<RehydratedGrain<G::State>, GrainError> {
    let options = G::options();
    wake_with_schema_upcast(
        rec,
        options.schema,
        options.dedup_capacity,
        G::upcast,
        |snap_opt| match snap_opt {
            Some((bytes, _)) => decode_restored_state::<G::State>(&bytes, options.schema),
            None => Ok(G::initial_state_with(typed_key, init_ctx)),
        },
        |schema, bytes| upcast_rust_journal_entry(G::upcast_entry, schema, bytes),
    )
}

/// Async twin of [`hydrate_and_replay_isolated_sync`].
#[cfg(feature = "tokio")]
async fn hydrate_and_replay_isolated_async<G: GrainSpec>(
    host: &Arc<GrainHost>,
    key: &GrainKey,
    rec: &LoadedGrainRecord,
    config: &Option<Arc<dyn std::any::Any + Send + Sync>>,
) -> Result<Vec<u8>, GrainError> {
    let typed_key = G::Key::decode_grain_id(&key.grain_id)?;
    let temp_store: Arc<dyn GrainStorageAdapter> = Arc::new(InMemoryGrainStore::new());
    let temp_epoch = GrainEpoch(temp_store.fence_bump_and_load(key, 1)?.epoch);
    let init_ctx = GrainInitContext {
        config,
        extensions: &host.extensions,
    };
    let rehydrated = rehydrate_async::<G>(&typed_key, rec, &init_ctx)?;
    let act = AsyncActivation::<G>::new(
        Arc::clone(host),
        temp_store,
        key.clone(),
        typed_key,
        temp_epoch,
        config.clone(),
        None,
        rehydrated,
        0,
        Arc::new(SuspendCallbacks {
            on_begin_suspend: Box::new(|_| {}),
            on_end_suspend: Box::new(|_| {}),
        }),
        Arc::default(),
    );
    act.replay(&act.lifecycle_ctx(0)).await?;
    act.main_state_bytes()
}

#[cfg(feature = "tokio")]
async fn reconcile_branches_for_type_async<G: GrainSpec>(
    host: Arc<GrainHost>,
    store: Arc<dyn GrainStorageAdapter>,
    key: GrainKey,
    activate: bool,
    config: Option<Arc<dyn std::any::Any + Send + Sync>>,
) -> Result<Option<usize>, GrainError> {
    G::merge_fn().ok_or(GrainError::MissingMergeHandler)?;
    if !host.quorum.has_quorum() {
        return Err(GrainError::MinorityPartition);
    }
    let mut attempt = 1;
    loop {
        let handle = if activate {
            host.resolve_or_activate_async(&key).await?
        } else {
            let resident = host.slots.lookup_resident(&key).and_then(|(_, h)| match h {
                ResidentHandle::Async(handle)
                    if handle.branch.is_none() && !handle.mail.is_closed() =>
                {
                    Some(handle)
                }
                _ => None,
            });
            let Some(handle) = resident else {
                return Ok(None);
            };
            handle
        };
        // Even with nothing listed the request goes through the mailbox: a main copy that
        // is still starting answers it only once it is ready, or with its boot error.
        let listed = key.clone();
        let mut branches = host
            .storage_exec
            .run_async(&store, move |store| Ok(store.list_branches(&listed)?))
            .await?;
        branches.sort_by_key(|b| b.branch_id);

        let mut states = Vec::with_capacity(branches.len());
        for branch in branches {
            let state = hydrate_and_replay_isolated_async::<G>(
                &host,
                &key,
                &branch_loaded(&branch),
                &config,
            )
            .await?;
            states.push((state, branch));
        }
        let (done, merged) = ReplyResponder::new_async();
        // A send to a closed mailbox drops the request, which answers that the activation
        // stopped.
        let _ = handle.mail.send(GrainEnvelope::MergeBranches {
            branches: states,
            done,
            activate,
        });
        match merged
            .await
            .unwrap_or_else(|_| Err(handle.wake_error().unwrap_or(GrainError::GrainNotFound)))
        {
            // The activation stopped before merging: resolve the grain again, or leave it
            // to the caller's routing when this host may not activate it.
            Err(GrainError::GrainNotFound) if !activate => return Ok(None),
            Err(GrainError::GrainNotFound | GrainError::Storage(StorageError::BranchChanged))
                if attempt < RECONCILE_ATTEMPTS =>
            {
                attempt += 1;
            }
            reply => {
                let merged: u64 = decode_grain_bytes(&reply?)?;
                return Ok(Some(merged as usize));
            }
        }
    }
}

#[cfg(feature = "tokio")]
impl<G: GrainSpec> AsyncTypeFactory for AsyncTypeEntry<G> {
    fn registration(&self) -> &TypeRegistration {
        &self.registration
    }

    fn reconcile_branches(
        &self,
        host: Arc<GrainHost>,
        key: GrainKey,
        activate: bool,
    ) -> Pin<Box<dyn Future<Output = Result<Option<usize>, GrainError>> + Send>> {
        let store = Arc::clone(self.store());
        let config = self.config.clone();
        Box::pin(reconcile_branches_for_type_async::<G>(
            host, store, key, activate, config,
        ))
    }

    fn rewrite_stored(&self, host: &GrainHost, grain_type: &Atom) -> Result<usize, GrainError> {
        rewrite_stored_records_with_fns(
            grain_type,
            G::options().schema,
            self.store().as_ref(),
            &host.slots,
            G::upcast,
            |schema, bytes| upcast_rust_journal_entry(G::upcast_entry, schema, bytes),
        )
    }

    #[cfg(feature = "beam-core")]
    fn rewrite_stored_page(
        &self,
        host: &GrainHost,
        grain_type: &Atom,
        cursor: u64,
        limit: usize,
    ) -> Result<(usize, Option<u64>), GrainError> {
        rewrite_stored_records_page_with_fns(
            grain_type,
            G::options().schema,
            self.store().as_ref(),
            cursor,
            limit,
            &host.slots,
            G::upcast,
            |schema, bytes| upcast_rust_journal_entry(G::upcast_entry, schema, bytes),
        )
    }

    fn spawn_async_actor(
        &self,
        host: Arc<GrainHost>,
        key: GrainKey,
        boot: AsyncBoot,
    ) -> Result<PendingAsyncActor, GrainError> {
        let tokio_handle = host
            .tokio_handle
            .get()
            .cloned()
            .or_else(|| tokio::runtime::Handle::try_current().ok())
            .ok_or_else(|| {
                GrainError::HandoffFailed(
                    "tokio runtime handle required to spawn async GrainSpec".into(),
                )
            })?;
        let options = self.registration.options;
        let (mail, mut queue, evictions) = grain_mailbox(options.max_queued_requests);
        let shared = ActorShared {
            sweeping: Arc::default(),
            last_active_mono_ms: Arc::new(AtomicU64::new(current_monotonic_ms())),
            turns_completed: Arc::default(),
            in_flight_turns: Arc::default(),
            wake_error: Arc::default(),
        };
        let finished = Arc::new((Mutex::new(false), Condvar::new()));
        let finished_task = Arc::clone(&finished);
        let activation = host.bump_seq();
        let registration = self.registration.number;
        let handle = AsyncGrainHandle {
            epoch: boot.epoch,
            pid: boot.pid.as_ref().map(OwnedGrainPid::pid),
            branch: boot.branch,
            activation,
            registration,
            options: Arc::new(options),
            mail,
            sweeping: Arc::clone(&shared.sweeping),
            last_active_mono_ms: Arc::clone(&shared.last_active_mono_ms),
            turns_completed: Arc::clone(&shared.turns_completed),
            in_flight_turns: Arc::clone(&shared.in_flight_turns),
            finished,
            wake_error: Arc::clone(&shared.wake_error),
        };
        if let Some(pid) = &boot.pid {
            pid.on_exit(handle.mail.process_exit_eviction())?;
        }
        let store = Arc::clone(self.store());
        let config = self.config.clone();
        let (start, started) = tokio::sync::oneshot::channel();
        tokio_handle.spawn(async move {
            struct FinishGuard(Arc<(Mutex<bool>, Condvar)>);
            impl Drop for FinishGuard {
                fn drop(&mut self) {
                    let mut done = self.0.0.lock().unwrap_or_else(PoisonError::into_inner);
                    *done = true;
                    self.0.1.notify_all();
                }
            }
            let _guard = FinishGuard(finished_task);
            if started.await.is_err() {
                queue.close();
                while let Some(mail) = queue.try_next() {
                    abort_envelope(mail.env, &GrainError::GrainNotFound);
                }
                return;
            }
            let id = ActivationId {
                key,
                epoch: boot.epoch,
                activation,
                registration,
            };
            run_async_grain_actor::<G>(host, store, id, config, boot, queue, evictions, shared)
                .await;
        });
        Ok(PendingAsyncActor { handle, start })
    }
}

#[cfg(all(feature = "cluster", feature = "tokio"))]
impl AsyncGrainHandle {
    /// What tells this activation of `key` apart from every other.
    fn id(&self, key: &GrainKey) -> ActivationId {
        ActivationId {
            key: key.clone(),
            epoch: self.epoch,
            activation: self.activation,
            registration: self.registration,
        }
    }
}

/// What tells an async activation apart from every other.
#[cfg(feature = "tokio")]
#[derive(Clone)]
struct ActivationId {
    key: GrainKey,
    epoch: GrainEpoch,
    activation: u64,
    registration: u64,
}

#[cfg(feature = "tokio")]
fn abort_admitted_turn(turn: AdmittedTurn, err: &GrainError) {
    match turn {
        AdmittedTurn::Call {
            primary_reply: Some(reply),
            ..
        } => reply.resolve(Err(err.clone())),
        AdmittedTurn::LocalCall { reply, .. } => reply.resolve(Err(err.clone())),
        AdmittedTurn::Reminder {
            ack_tx: Some(ack), ..
        } => ack.resolve(Err(err.clone())),
        _ => {}
    }
}

/// The requests of a `turn` that was admitted and never started, to send again. Callers that
/// retried one request wait together for its turn in `in_flight`.
#[cfg(feature = "tokio")]
fn unstarted_requests(
    turn: AdmittedTurn,
    in_flight: &Mutex<InFlightDedup<ReplyResponder>>,
) -> Vec<GrainEnvelope> {
    match turn {
        AdmittedTurn::Call {
            chain_id,
            request_id,
            payload,
            primary_reply,
            ..
        } => {
            let callers = match request_id {
                Some(id) => lock(in_flight).withdraw(id),
                None => primary_reply.into_iter().collect(),
            };
            let call = |reply| GrainEnvelope::Call {
                chain_id,
                request_id,
                payload: payload.clone(),
                reply,
            };
            callers.into_iter().map(call).collect()
        }
        AdmittedTurn::LocalCall {
            chain_id,
            payload,
            reply,
        } => vec![GrainEnvelope::LocalCall {
            chain_id,
            payload,
            reply,
        }],
        AdmittedTurn::Cast { chain_id, payload } => vec![GrainEnvelope::Cast { chain_id, payload }],
        AdmittedTurn::Reminder { delivery, ack_tx } => {
            vec![GrainEnvelope::Reminder { delivery, ack_tx }]
        }
    }
}

/// Close the mailbox of a stopped activation and return the requests left in it. Control
/// requests, meant for that activation, are answered that it is gone.
#[cfg(feature = "tokio")]
async fn close_for_next_activation(mail: &mut MailQueue) -> Vec<GrainEnvelope> {
    mail.close();
    let mut requests = Vec::new();
    while let Some(queued) = mail.next().await {
        if queued.env.is_request() {
            requests.push(queued.env);
        } else {
            abort_envelope(queued.env, &GrainError::GrainNotFound);
        }
    }
    requests
}

/// Answer whoever waits for `env` with `err`.
pub(crate) fn abort_envelope(env: GrainEnvelope, err: &GrainError) {
    match env {
        GrainEnvelope::Call { reply, .. } => reply.resolve(Err(err.clone())),
        #[cfg(feature = "tokio")]
        GrainEnvelope::LocalCall { reply, .. } => reply.resolve(Err(err.clone())),
        GrainEnvelope::Reminder {
            ack_tx: Some(ack), ..
        }
        | GrainEnvelope::PassivateIfIdle {
            done: Some(ack), ..
        }
        | GrainEnvelope::EvictWithoutPassivate {
            done: Some(ack), ..
        }
        | GrainEnvelope::MergeBranches { done: ack, .. } => {
            ack.resolve(Err(err.clone()));
        }
        #[cfg(all(feature = "cluster", feature = "tokio"))]
        GrainEnvelope::FreezeForHandoff { reply } => {
            let _ = reply.send(Err(err.clone()));
        }
        _ => {}
    }
}

/// Folds every branch stored for a starting main copy's key into its state with `MERGE`, as
/// its last start step before it takes any turn, and commits the result.
#[cfg(feature = "tokio")]
async fn merge_stored_branches_async<G: GrainSpec>(
    act: &Arc<AsyncActivation<G>>,
) -> Result<(), GrainError> {
    let mut attempt = 1;
    loop {
        let branches = act.stored_branches().await?;
        if branches.is_empty() {
            return Ok(());
        }
        let mut states = Vec::with_capacity(branches.len());
        for branch in branches {
            let loaded = branch_loaded(&branch);
            let folded =
                hydrate_and_replay_isolated_async::<G>(&act.host, &act.key, &loaded, &act.config)
                    .await?;
            states.push((folded, branch));
        }
        match act.merge_branches(states).await {
            Err(GrainError::Storage(StorageError::BranchChanged))
                if attempt < RECONCILE_ATTEMPTS =>
            {
                attempt += 1;
            }
            merged => return merged.map(drop),
        }
    }
}

#[cfg(feature = "tokio")]
#[allow(clippy::too_many_arguments)]
async fn wake_and_replay_async<G: GrainSpec>(
    host: &Arc<GrainHost>,
    store: &Arc<dyn GrainStorageAdapter>,
    key: &GrainKey,
    epoch: GrainEpoch,
    config: Option<Arc<dyn std::any::Any + Send + Sync>>,
    loaded: Option<LoadedGrainRecord>,
    branch: Option<BranchId>,
    suspend_cb: Arc<SuspendCallbacks>,
    wake: Arc<tokio::sync::Notify>,
) -> Result<Arc<AsyncActivation<G>>, GrainError> {
    let typed_key = G::Key::decode_grain_id(&key.grain_id)?;
    let rec = loaded.unwrap_or_else(|| LoadedGrainRecord {
        epoch: epoch.as_u64(),
        snapshot: None,
        journal: Vec::new(),
        reminders: Vec::new(),
    });
    let options = G::options();
    let init_ctx = GrainInitContext {
        config: &config,
        extensions: &host.extensions,
    };
    let rehydrated = wake_with_schema_upcast(
        &rec,
        options.schema,
        options.dedup_capacity,
        G::upcast,
        |snap_opt| match snap_opt {
            Some((bytes, _)) => decode_restored_state::<G::State>(&bytes, options.schema),
            None => Ok(G::initial_state_with(&typed_key, &init_ctx)),
        },
        |schema, bytes| upcast_rust_journal_entry(G::upcast_entry, schema, bytes),
    )?;
    for rem in &rec.reminders {
        host.schedule_reminder_local(key.clone(), epoch, rem.clone());
    }
    let act = AsyncActivation::<G>::new(
        Arc::clone(host),
        Arc::clone(store),
        key.clone(),
        typed_key,
        epoch,
        config,
        branch,
        rehydrated,
        rec.journal.len(),
        suspend_cb,
        wake,
    );
    let boot_ctx = act.lifecycle_ctx(0);
    act.replay(&boot_ctx).await?;
    G::on_activate(&boot_ctx, rec.snapshot.is_some()).await?;

    // Last, so an activation that fails earlier leaves the stored branches in place.
    if branch.is_none() && merges_on_activation(host, act.options) {
        merge_stored_branches_async(&act).await?;
    }
    Ok(act)
}

/// A queued turn with its request's place in the mailbox.
#[cfg(feature = "tokio")]
type QueuedTurn = (AdmittedTurn, Option<MailSlot>);

#[cfg(feature = "tokio")]
#[derive(Default)]
struct PendingPassivation {
    force: bool,
    now_mono: u64,
    hand_on: bool,
    replies: Vec<ReplyResponder>,
}

#[cfg(feature = "tokio")]
impl PendingPassivation {
    fn add_reply(&mut self, epoch: Option<GrainEpoch>, reply: Option<ReplyResponder>) {
        self.hand_on |= epoch.is_none() && reply.is_some();
        self.replies.extend(reply);
    }

    fn resolve(self, result: Result<(), GrainError>) {
        for reply in self.replies {
            reply.resolve(result.clone().map(|()| Vec::new()));
        }
    }
}

/// Control requests an async activation serves once its running turns finish.
#[cfg(feature = "tokio")]
#[derive(Default)]
struct PendingControl {
    /// Passivation requests that arrived since the last quiescence, merged: forced if any
    /// was, sampled at the latest time, and answered together.
    passivate: Option<PendingPassivation>,
    merges: Vec<(Vec<BranchState>, ReplyResponder)>,
    #[cfg(feature = "cluster")]
    freeze: Option<tokio::sync::oneshot::Sender<Result<HandoffFreezeResult, GrainError>>>,
}

#[cfg(feature = "tokio")]
impl PendingControl {
    /// Whether later requests wait until this control is served, so steady traffic cannot
    /// hold it off. A request of the idle sweep only looks for a quiet moment.
    /// With [`ReentrancyPolicy::Interleave`] a running turn may wait for any later request,
    /// so nothing holds them back: control is served at a moment with no turn running.
    fn quiesces(&self, policy: ReentrancyPolicy) -> bool {
        #[cfg(feature = "cluster")]
        let freezes = self.freeze.is_some();
        #[cfg(not(feature = "cluster"))]
        let freezes = false;
        policy != ReentrancyPolicy::Interleave
            && (freezes
                || !self.merges.is_empty()
                || self.passivate.as_ref().is_some_and(|request| request.force))
    }

    /// Waits until the migrator gives up on a freeze that is still pending, and drops it.
    async fn freeze_given_up(&mut self) {
        #[cfg(feature = "cluster")]
        if let Some(freeze) = &mut self.freeze {
            freeze.closed().await;
            self.freeze = None;
            return;
        }
        std::future::pending().await
    }

    fn abort(&mut self, err: &GrainError) {
        let Self {
            passivate,
            merges,
            #[cfg(feature = "cluster")]
            freeze,
        } = core::mem::take(self);
        if let Some(request) = passivate {
            request.resolve(Err(err.clone()));
        }
        for (_, done) in merges {
            done.resolve(Err(err.clone()));
        }
        #[cfg(feature = "cluster")]
        if let Some(reply) = freeze {
            let _ = reply.send(Err(err.clone()));
        }
    }
}

/// Run `passivating`, a future that runs the grain's `on_passivate`, unless an eviction ends
/// it. Retiring a worker does not: it only closes `mail`.
#[cfg(feature = "tokio")]
async fn unless_evicted<T>(
    evictions: &mut tokio::sync::mpsc::UnboundedReceiver<Eviction>,
    mail: &mut MailQueue,
    passivating: impl Future<Output = T>,
) -> Result<T, Eviction> {
    let mut passivating = core::pin::pin!(passivating);
    loop {
        tokio::select! {
            biased;

            Some(eviction) = evictions.recv() => match eviction.cause {
                EvictionCause::Superseded => mail.close(),
                EvictionCause::Requested | EvictionCause::ProcessExited => return Err(eviction),
            },
            passivated = &mut passivating => return Ok(passivated),
        }
    }
}

#[cfg(feature = "tokio")]
#[allow(clippy::too_many_lines, clippy::too_many_arguments)]
async fn run_async_grain_actor<G: GrainSpec>(
    host: Arc<GrainHost>,
    store: Arc<dyn GrainStorageAdapter>,
    id: ActivationId,
    config: Option<Arc<dyn std::any::Any + Send + Sync>>,
    boot: AsyncBoot,
    mut mail: MailQueue,
    mut evictions: tokio::sync::mpsc::UnboundedReceiver<Eviction>,
    shared: ActorShared,
) {
    let ActivationId {
        key,
        epoch,
        activation,
        registration,
    } = id.clone();
    let AsyncBoot {
        loaded,
        branch,
        activated,
        permit,
        pid,
        ..
    } = boot;
    let ActorShared {
        sweeping,
        last_active_mono_ms,
        turns_completed,
        in_flight_turns: in_flight_count,
        wake_error,
    } = shared;
    let options = G::options();
    let gate = Arc::new(Mutex::new(ReentrancyGate::<QueuedTurn>::new(
        options.reentrancy,
    )));
    let wake_notify = Arc::new(tokio::sync::Notify::new());
    let pending_ready: Arc<Mutex<VecDeque<QueuedTurn>>> = Arc::new(Mutex::new(VecDeque::new()));

    let suspend_cb = {
        let gate_begin = Arc::clone(&gate);
        let ready_begin = Arc::clone(&pending_ready);
        let notify_begin = Arc::clone(&wake_notify);
        let gate_end = Arc::clone(&gate);
        Arc::new(SuspendCallbacks {
            on_begin_suspend: Box::new(move |cid| {
                let promoted = gate_begin
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .begin_suspend(Some(cid));
                if let Some(next_turn) = promoted {
                    ready_begin
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .push_back(next_turn);
                    notify_begin.notify_one();
                }
            }),
            on_end_suspend: Box::new(move |cid| {
                gate_end
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .end_suspend(Some(cid));
            }),
        })
    };

    // An eviction does not wait for replay or `on_activate`: dropping the wake ends them.
    let woken = tokio::select! {
        biased;

        Some(eviction) = evictions.recv() => Err((eviction.reason.clone(), Some(eviction))),
        woken = wake_and_replay_async::<G>(
            &host,
            &store,
            &key,
            epoch,
            config,
            loaded,
            branch,
            Arc::clone(&suspend_cb),
            Arc::clone(&wake_notify),
        ) => woken.map_err(|err| (err, None)),
    };
    let act = match woken {
        Ok(act) => {
            drop(permit);
            if let Some(signal) = activated {
                let _ = signal.send(Ok(()));
            }
            act
        }
        Err((err, eviction)) => {
            // An evicted grain can wake: a call that finds its mailbox closed starts it again.
            if eviction.is_none() {
                *lock(&wake_error) = Some(err.clone());
            }
            let mut requests = Vec::new();
            let mut successor = None;
            if eviction.as_ref().is_some_and(|e| e.cause.hands_on()) {
                requests = close_for_next_activation(&mut mail).await;
                successor = host.succeed_async_resident(&key, activation, |epoch| {
                    eviction_outcome(epoch, &err)
                });
            }
            mail.close();
            // Freed before anyone hears, so that a retry finds room.
            drop((permit, pid));
            host.remove_async_resident(&key, epoch, activation, |epoch| {
                eviction_outcome(epoch, &err)
            });
            if let Some(signal) = activated {
                let _ = signal.send(Err(err.clone()));
            }
            evictions.close();
            while let Some(queued) = mail.next().await {
                abort_envelope(queued.env, &err);
            }
            while let Ok(eviction) = evictions.try_recv() {
                eviction.confirm();
            }
            if let Some(eviction) = eviction {
                host.record_eviction(&key, epoch, &eviction.reason);
                eviction.confirm();
            }
            host.hand_on_async(&id, successor, requests).await;
            return;
        }
    };

    let in_flight_dedup: Arc<Mutex<InFlightDedup<ReplyResponder>>> =
        Arc::new(Mutex::new(InFlightDedup::new()));
    let mut in_flight_turns: FuturesUnordered<TurnPollFuture> = FuturesUnordered::new();
    let mut control = PendingControl::default();
    // Every sender is gone; the actor stops once its running turns finish.
    let mut mailbox_closed = false;
    let mut evicted: Option<Eviction> = None;
    // A deactivation the grain asked for failed: it is tried again after the next turn.
    let mut retry_deactivation = false;
    let turn_key = turn_key(&key, options);

    // Every exit of a started activation ends here: whoever still waits on it gets `err`.
    // Nothing is answered with a lock held, since an answer may run its caller's code.
    let abort_all_waiters = |err: &GrainError,
                             mail: &mut MailQueue,
                             evictions: &mut tokio::sync::mpsc::UnboundedReceiver<Eviction>,
                             in_flight_turns: &mut FuturesUnordered<TurnPollFuture>,
                             control: &mut PendingControl| {
        host.remove_async_resident(&key, epoch, activation, |epoch| {
            eviction_outcome(epoch, err)
        });
        mail.close();
        evictions.close();
        for turn in in_flight_turns.iter() {
            if let Some(reply) = &turn.reply {
                reply.resolve(Err(err.clone()));
            }
            if let Some(reply) = &turn.local_reply {
                reply.resolve(Err(err.clone()));
            }
        }
        in_flight_turns.clear();

        let coalesced = lock(&in_flight_dedup).drain_all();
        for waiter in coalesced.into_iter().flat_map(|(_, waiters)| waiters) {
            waiter.resolve(Err(err.clone()));
        }
        let promoted = core::mem::take(&mut *lock(&pending_ready));
        let queued = lock(&gate).drain_all();
        for (turn, _) in promoted.into_iter().chain(queued) {
            abort_admitted_turn(turn, err);
        }
        control.abort(err);
        while let Some(queued) = mail.try_next() {
            abort_envelope(queued.env, err);
        }
        while let Ok(eviction) = evictions.try_recv() {
            eviction.confirm();
        }
    };

    let make_turn_future = |(admitted, slot): QueuedTurn| -> TurnPollFuture {
        let explicit_suspend_depth = Arc::new(AtomicU64::new(0));
        let reply = match &admitted {
            AdmittedTurn::Call { primary_reply, .. } => primary_reply.clone(),
            AdmittedTurn::Reminder { ack_tx, .. } => ack_tx.clone(),
            AdmittedTurn::LocalCall { .. } | AdmittedTurn::Cast { .. } => None,
        };
        let local_reply = match &admitted {
            AdmittedTurn::LocalCall { reply, .. } => Some(reply.clone()),
            _ => None,
        };
        let poll_chain_id = match &admitted {
            AdmittedTurn::Call { chain_id, .. } | AdmittedTurn::LocalCall { chain_id, .. } => {
                *chain_id
            }
            AdmittedTurn::Cast { chain_id, .. } => chain_id.unwrap_or_else(|| {
                ChainId(mint_128_token(
                    key.stable_hash(),
                    epoch.as_u64(),
                    host.bump_seq(),
                ))
            }),
            AdmittedTurn::Reminder { delivery, .. } => ChainId(mint_128_token(
                key.stable_hash(),
                delivery.reminder_id.as_u128() as u64,
                host.bump_seq(),
            )),
        };

        TurnPollFuture {
            _slot: slot,
            inner: Box::pin(Arc::clone(&act).run_admitted(
                admitted,
                poll_chain_id,
                Arc::clone(&explicit_suspend_depth),
            )),
            policy: options.reentrancy,
            chain_id: poll_chain_id,
            explicit_suspend_depth,
            suspend_cb: Arc::clone(&suspend_cb),
            auto_suspended: false,
            turn_key: turn_key.clone(),
            reply,
            local_reply,
        }
    };
    let make_turn_future = {
        let counter = Arc::clone(&in_flight_count);
        move |turn: QueuedTurn| -> TurnPollFuture {
            counter.fetch_add(1, Ordering::Release);
            make_turn_future(turn)
        }
    };

    loop {
        if let Some(eviction) = evicted.take() {
            host.record_eviction(&key, epoch, &eviction.reason);
            let mut requests = Vec::new();
            let mut successor = None;
            if eviction.cause.hands_on() {
                let promoted = core::mem::take(&mut *lock(&pending_ready));
                let queued = lock(&gate).drain_queued();
                for (turn, _) in promoted.into_iter().chain(queued) {
                    requests.extend(unstarted_requests(turn, &in_flight_dedup));
                }
                requests.extend(close_for_next_activation(&mut mail).await);
                successor = host.succeed_async_resident(&key, activation, |epoch| {
                    eviction_outcome(epoch, &eviction.reason)
                });
            }
            abort_all_waiters(
                &eviction.reason,
                &mut mail,
                &mut evictions,
                &mut in_flight_turns,
                &mut control,
            );
            drop(pid);
            eviction.confirm();
            host.hand_on_async(&id, successor, requests).await;
            return;
        }

        // Drain any turns promoted by `on_begin_suspend`.
        loop {
            let promoted = pending_ready
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .pop_front();
            let Some(admitted) = promoted else {
                break;
            };
            in_flight_turns.push(make_turn_future(admitted));
        }

        // Check zombie kill immediately: wake ALL queued/in-flight/coalesced callers right now!
        if let Some(kill_err) = act.stop.reason() {
            abort_all_waiters(
                &kill_err,
                &mut mail,
                &mut evictions,
                &mut in_flight_turns,
                &mut control,
            );
            return;
        }

        // If completely idle (0 active turns and 0 queued in gate) and passivation/freeze was requested:
        let is_gate_idle = {
            let g = gate.lock().unwrap_or_else(PoisonError::into_inner);
            g.active_turns() == 0 && g.queued_len() == 0
        };
        if in_flight_turns.is_empty() && is_gate_idle {
            #[cfg(feature = "cluster")]
            if let Some(mut freeze_tx) = control.freeze.take() {
                let freezing = async {
                    G::on_passivate(&act.lifecycle_ctx(98)).await?;
                    Ok(FrozenGrainPayload {
                        from_epoch: epoch,
                        schema: options.schema,
                        state_bytes: act.main_state_bytes()?,
                        dedup_entries: lock(&act.dedup_ring).snapshot_entries(),
                        last_turn_seq: lock(&act.cursor).last_turn_seq(),
                        store: Arc::clone(&act.store),
                    })
                };
                let freezing = async {
                    tokio::select! {
                        biased;
                        () = freeze_tx.closed() => None,
                        frozen = freezing => Some(frozen),
                    }
                };
                let frozen_res: Result<FrozenGrainPayload, GrainError> =
                    match unless_evicted(&mut evictions, &mut mail, freezing).await {
                        Ok(Some(frozen_res)) => frozen_res,
                        // The migrator gave up: serve on.
                        Ok(None) => continue,
                        Err(eviction) => {
                            control.freeze = Some(freeze_tx);
                            evicted = Some(eviction);
                            continue;
                        }
                    };
                match frozen_res {
                    Ok(frozen) => {
                        // The handle stays published and its mailbox open while the mailbox
                        // goes to `migrate_grain_to`, so a call made during the move waits in
                        // it instead of activating the grain here again.
                        let (thaw_tx, mut thaw_rx) = tokio::sync::oneshot::channel();
                        let queue = core::mem::replace(&mut mail, MailQueue::ended());
                        if let Err(unsent) = freeze_tx.send(Ok((frozen, queue, thaw_tx))) {
                            // The migrator gave up: keep serving the mailbox it never took.
                            let Ok((_, kept, _)) = unsent else {
                                unreachable!("the freeze reply sent was Ok");
                            };
                            mail = kept;
                            continue;
                        }
                        // The move went through, or failed with the grain's state elsewhere,
                        // unless the migrator hands back a mailbox to resume on. A migrator
                        // dropped mid-move took the mailbox with it, so this activation must
                        // not stay published. The move owns the grain, so it refuses an
                        // eviction meanwhile. One that nobody waits for, as when the host
                        // stops or the grain's process exits, takes effect if it resumes.
                        let thawed = loop {
                            tokio::select! {
                                thawed = &mut thaw_rx => break thawed,
                                Some(eviction) = evictions.recv() => match &eviction.done {
                                    Some(done) => done.resolve(Err(GrainError::HandoffFailed(
                                        "control envelope interrupted by live handoff".into(),
                                    ))),
                                    None => evicted = Some(eviction),
                                }
                            }
                        };
                        if let Ok(thawed) = thawed {
                            mail = thawed;
                            continue;
                        }
                        abort_all_waiters(
                            &GrainError::GrainNotFound,
                            &mut mail,
                            &mut evictions,
                            &mut in_flight_turns,
                            &mut control,
                        );
                        return;
                    }
                    Err(err) => {
                        abort_all_waiters(
                            &err,
                            &mut mail,
                            &mut evictions,
                            &mut in_flight_turns,
                            &mut control,
                        );
                        let _ = freeze_tx.send(Err(err));
                        return;
                    }
                }
            }

            for (branches, done) in core::mem::take(&mut control.merges) {
                done.resolve(act.merge_branches(branches).await);
            }

            let coop = act.deactivate_requested.swap(false, Ordering::AcqRel);
            if coop || control.passivate.is_some() {
                let mut request = control.passivate.take().unwrap_or_default();
                sweeping.store(false, Ordering::Release);
                let last_active = last_active_mono_ms.load(Ordering::Acquire);
                let should_passivate =
                    coop || request.force || is_idle(options, last_active, request.now_mono);
                // Passivation persists like a turn, so it needs the same admission: a
                // consistency grain that lost its quorum lease keeps running and writes nothing.
                let mut passivated = Ok(());
                if should_passivate {
                    passivated = host
                        .minority_generation(&key, options.partition, current_epoch_ms())
                        .map(drop);
                    if passivated.is_ok() {
                        match unless_evicted(&mut evictions, &mut mail, act.passivate()).await {
                            Ok(outcome) => passivated = outcome,
                            Err(eviction) => {
                                control.passivate = Some(request);
                                evicted = Some(eviction);
                                continue;
                            }
                        }
                    }
                }
                // A passivation that fails keeps the activation serving with its unsaved
                // state, and the mail that arrived meanwhile runs next. Only an activation
                // its own writes found fenced stops: an epoch error the hook passes on from
                // another grain does not.
                if let Err(err) = &passivated {
                    if act.stop.is_stopped() {
                        abort_all_waiters(
                            err,
                            &mut mail,
                            &mut evictions,
                            &mut in_flight_turns,
                            &mut control,
                        );
                        request.resolve(Err(err.clone()));
                        return;
                    }
                    if coop {
                        warn_failed_passivation(&key, err);
                        retry_deactivation = true;
                    }
                } else if should_passivate {
                    // Requests that arrived meanwhile keep the activation, its state saved,
                    // unless its type was registered again: they then go to the activation
                    // that replaces it. A passivation request with none before it has what
                    // it asked for.
                    let mut late = Vec::new();
                    while let Some(queued) = mail.try_next() {
                        match queued.env {
                            GrainEnvelope::PassivateIfIdle {
                                done,
                                expected_epoch,
                                ..
                            } if late.is_empty() => {
                                sweeping.store(false, Ordering::Release);
                                request.add_reply(expected_epoch, done);
                            }
                            _ => late.push(queued),
                        }
                    }
                    // A legacy force request hands queued mail to a successor. Epoch
                    // barriers report when late mail keeps their activation resident.
                    if (request.force && request.hand_on)
                        || late.is_empty()
                        || !host.is_current_async_type(&key, registration)
                    {
                        host.record_passivation(&key, epoch);
                        let successor = host.succeed_async_resident(&key, activation, |epoch| {
                            Ok(PassivationOutcome::Passivated { epoch })
                        });
                        mail.close();
                        evictions.close();
                        // An eviction here asks for what just happened.
                        while let Ok(eviction) = evictions.try_recv() {
                            eviction.confirm();
                        }
                        // Mail that slipped in right before the mailbox closed.
                        while let Some(queued) = mail.next().await {
                            match queued.env {
                                GrainEnvelope::PassivateIfIdle {
                                    done,
                                    expected_epoch,
                                    ..
                                } if late.is_empty() => {
                                    request.add_reply(expected_epoch, done);
                                }
                                _ => late.push(queued),
                            }
                        }
                        // It passivated, whether or not its successor can start.
                        request.resolve(Ok(()));
                        let late = late.into_iter().map(|queued| queued.env).collect();
                        host.hand_on_async(&id, successor, late).await;
                        return;
                    }
                    mail.put_back(late);
                    passivated = Err(GrainError::PassivationRefused);
                } else {
                    passivated = Err(GrainError::PassivationRefused);
                }
                request.resolve(passivated);
            }

            if mailbox_closed {
                abort_all_waiters(
                    &GrainError::GrainNotFound,
                    &mut mail,
                    &mut evictions,
                    &mut in_flight_turns,
                    &mut control,
                );
                return;
            }
        }

        // While a control request waits for the running turns, later mail stays queued in
        // order. Only a request a running turn may itself be waiting for is still admitted.
        let quiescing = control.quiesces(options.reentrancy);
        tokio::select! {
            biased;

            // First, so no amount of finishing turns or waiting mail holds an eviction off.
            Some(eviction) = evictions.recv() => match eviction.cause {
                // Its running turns finish; what has not started goes to the next worker.
                EvictionCause::Superseded => mail.close(),
                EvictionCause::Requested | EvictionCause::ProcessExited => {
                    evicted = Some(eviction);
                }
            },

            Some(done_turn) = in_flight_turns.next(), if !in_flight_turns.is_empty() => {
                in_flight_count.fetch_sub(1, Ordering::Release);
                turns_completed.fetch_add(1, Ordering::Relaxed);
                if core::mem::take(&mut retry_deactivation) {
                    act.deactivate_requested.store(true, Ordering::Release);
                }
                // A turn that stopped this activation deregisters it before its
                // caller hears: a retry after the failure then reaches a fresh
                // activation, not this mailbox, which is about to fail with it.
                if act.stop.is_stopped() {
                    host.remove_async_resident(
                        &key,
                        epoch,
                        activation,
                        |epoch| {
                            let err = done_turn.outcome.as_ref().err().or_else(|| {
                                done_turn.local_outcome.as_ref().and_then(|res| res.as_ref().err())
                            });
                            err.map_or(Ok(PassivationOutcome::Evicted { epoch }), |err| eviction_outcome(epoch, err))
                        },
                    );
                }
                if let Some(local_reply) = done_turn.local_reply {
                    let out = done_turn
                        .local_outcome
                        .unwrap_or(Err(GrainError::GrainNotFound));
                    local_reply.resolve(out);
                } else if let Some(req_id) = done_turn.request_id {
                    let arc_outcome = done_turn
                        .outcome
                        .as_ref()
                        .map(|v| Arc::from(v.as_slice()))
                        .map_err(Clone::clone);
                    let waiters = {
                        let mut inf = in_flight_dedup.lock().unwrap_or_else(PoisonError::into_inner);
                        let mut ring = lock(&act.dedup_ring);
                        inf.complete(&mut ring, req_id, &arc_outcome)
                    };
                    if let Some((last, rest)) = waiters.split_last() {
                        for w in rest {
                            w.resolve(done_turn.outcome.clone());
                        }
                        last.resolve(done_turn.outcome);
                    }
                } else if let Some(reply) = done_turn.primary_reply {
                    reply.resolve(done_turn.outcome);
                }

                let next_eligible = gate
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .complete_turn();
                if let Some(next) = next_eligible {
                    in_flight_turns.push(make_turn_future(next));
                }
            }

            () = wake_notify.notified() => {}

            // The migrator gave up waiting for the running turns: admit mail again.
            () = control.freeze_given_up() => {}

            maybe_mail = async {
                if quiescing { mail.next_arrival().await } else { mail.next().await }
            }, if !mailbox_closed => {
                let Some(queued) = maybe_mail else {
                    mailbox_closed = true;
                    // A running turn may wait for a request that can no longer arrive, so
                    // nothing waits for it: what has not started goes to the next activation.
                    control.abort(&GrainError::GrainNotFound);
                    let mut requests = Vec::new();
                    let queued = lock(&gate).drain_queued();
                    for (turn, _) in queued {
                        requests.extend(unstarted_requests(turn, &in_flight_dedup));
                    }
                    requests.extend(close_for_next_activation(&mut mail).await);
                    if !requests.is_empty() {
                        let (host, id) = (Arc::clone(&host), id.clone());
                        tokio::spawn(async move {
                            host.hand_on_async(&id, None, requests).await;
                        });
                    }
                    continue;
                };
                if quiescing && !lock(&gate).reenters(queued.env.chain_id()) {
                    mail.hold(queued);
                    continue;
                }
                let QueuedMail { env, slot } = queued;
                match env {
                    GrainEnvelope::Call {
                        chain_id,
                        request_id,
                        payload,
                        reply,
                    } => {
                        last_active_mono_ms.store(current_monotonic_ms(), Ordering::Release);
                        reply.note_ran_in(None, || {
                            let (node_slot, creation) = host.local_slot_and_creation();
                            let main_copy = pid.as_ref().filter(|_| branch.is_none())?;
                            Some(GrainResidence {
                                pid: main_copy.pid(),
                                node_slot,
                                creation,
                                epoch,
                                schema: options.schema,
                            })
                        });
                        let deadline = reply.deadline();
                        if let Some(req_id) = request_id {
                            let hit_reply = reply.clone();
                            let mut pruned = Vec::new();
                            let admission = {
                                let mut inf = in_flight_dedup
                                    .lock()
                                    .unwrap_or_else(PoisonError::into_inner);
                                let mut ring = lock(&act.dedup_ring);
                                inf.admit_or_coalesce_with(
                                    &mut ring,
                                    req_id,
                                    reply,
                                    ReplyResponder::is_cancelled,
                                    &mut pruned,
                                )
                            };
                            // Dropping a responder may run its callback: only unlocked.
                            drop(pruned);
                            let admission = match admission {
                                Ok(admission) => admission,
                                Err(refused) => {
                                    refused.resolve(Err(GrainError::ActivationQueueFull));
                                    continue;
                                }
                            };
                            match admission {
                                DedupAdmission::CachedHit(cached) => {
                                    hit_reply.resolve(effect_outcome(&cached).map(<[u8]>::to_vec));
                                    continue;
                                }
                                DedupAdmission::CoalescedInFlight => continue,
                                DedupAdmission::ExecutePrimary => {
                                    let turn = AdmittedTurn::Call {
                                        deadline,
                                        chain_id,
                                        request_id: Some(req_id),
                                        payload,
                                        primary_reply: None,
                                    };
                                    let admitted = gate
                                        .lock()
                                        .unwrap_or_else(PoisonError::into_inner)
                                        .try_admit(Some(chain_id), (turn, slot));
                                    if let Some(t) = admitted {
                                        in_flight_turns.push(make_turn_future(t));
                                    }
                                    continue;
                                }
                            }
                        } else {
                            let turn = AdmittedTurn::Call {
                                        deadline,
                                chain_id,
                                request_id: None,
                                payload,
                                primary_reply: Some(reply),
                            };
                            let admitted = gate
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner)
                                .try_admit(Some(chain_id), (turn, slot));
                            if let Some(t) = admitted {
                                in_flight_turns.push(make_turn_future(t));
                            }
                        }
                    }
                    GrainEnvelope::LocalCall {
                        chain_id,
                        payload,
                        reply,
                    } => {
                        last_active_mono_ms.store(current_monotonic_ms(), Ordering::Release);
                        let turn = AdmittedTurn::LocalCall {
                            chain_id,
                            payload,
                            reply,
                        };
                        let admitted = gate
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .try_admit(Some(chain_id), (turn, slot));
                        if let Some(t) = admitted {
                            in_flight_turns.push(make_turn_future(t));
                        }
                    }
                    GrainEnvelope::Cast { chain_id, payload } => {
                        last_active_mono_ms.store(current_monotonic_ms(), Ordering::Release);
                        let turn = AdmittedTurn::Cast { chain_id, payload };
                        let admitted = gate
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .try_admit(chain_id, (turn, slot));
                        if let Some(t) = admitted {
                            in_flight_turns.push(make_turn_future(t));
                        }
                    }
                    GrainEnvelope::Reminder { delivery, ack_tx } => {
                        last_active_mono_ms.store(current_monotonic_ms(), Ordering::Release);
                        let turn = AdmittedTurn::Reminder { delivery, ack_tx };
                        let admitted = gate
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .try_admit(None, (turn, slot));
                        if let Some(t) = admitted {
                            in_flight_turns.push(make_turn_future(t));
                        }
                    }
                    GrainEnvelope::PassivateIfIdle {
                        force,
                        now_mono_ms,
                        expected_epoch,
                        done,
                    } => {
                        if expected_epoch.is_none_or(|e| e == epoch) {
                            let request = control.passivate.get_or_insert_with(PendingPassivation::default);
                            request.force |= force;
                            request.now_mono = now_mono_ms;
                            request.add_reply(expected_epoch, done);
                        } else if let Some(d) = done {
                            d.resolve(Ok(Vec::new()));
                        }
                    }
                    GrainEnvelope::MergeBranches { branches, done, .. } => {
                        control.merges.push((branches, done));
                    }
                    GrainEnvelope::EvictWithoutPassivate { .. } => {
                        unreachable!("the mailbox gives evictions their own channel");
                    }
                    #[cfg(feature = "cluster")]
                    GrainEnvelope::FreezeForHandoff { reply } => {
                        if control.freeze.is_some() {
                            let _ = reply.send(Err(GrainError::HandoffFailed(
                                "a handoff of this grain is already in progress".into(),
                            )));
                        } else {
                            control.freeze = Some(reply);
                        }
                    }
                }
            }
        }
    }
}

// ============================================================================
// VM-Scoped `GrainHost` Registry, Arbiter, Reminder Wheel, & Worker Pools
// ============================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LocalTurnMode {
    Primary,
    MinorityBranch(BranchId),
}

#[cfg(all(feature = "cluster", feature = "tokio"))]
const GRAIN_DIST_PROC_NAME: &str = "__dreamvm_grain_dist";

#[cfg(all(feature = "cluster", feature = "tokio"))]
/// Compute the deterministic non-zero `node_slot` shared across cluster peers for `node`.
#[must_use]
pub fn cluster_node_slot(node: &NodeName) -> u32 {
    const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const FNV_PRIME: u64 = 0x0100_0000_01b3;
    let mut h = FNV_OFFSET;
    for &b in node.as_str().as_bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(FNV_PRIME);
    }
    (((h >> 32) as u32) ^ (h as u32)).max(1)
}

#[cfg(all(feature = "cluster", feature = "tokio"))]
#[derive(Clone, Debug)]
enum ClusterGrainRpcReq {
    Hello,
    Wire(Bytes),
    Call {
        via_arbiter: bool,
        grain_type: String,
        grain_id: Bytes,
        expected_epoch: u64,
        op: RoutedOp,
    },
    Cast {
        via_arbiter: bool,
        grain_type: String,
        grain_id: Bytes,
        expected_epoch: u64,
        chain_id: Option<u128>,
        payload: Bytes,
    },
    PreflightHandoff {
        grain_type: String,
        grain_id: Bytes,
        from_epoch: u64,
    },
}

/// What a request routed to a grain's main copy asks of it.
#[cfg(all(feature = "cluster", feature = "tokio"))]
#[derive(Clone, Debug)]
enum RoutedOp {
    /// Run a call turn.
    Call {
        chain_id: ChainId,
        request_id: Option<RequestId>,
        deadline: Option<Instant>,
        payload: Vec<u8>,
    },
    /// Merge the stored branches into the main copy. The reply is how many this request
    /// merged, as grain bytes. With `activate` set, a main copy that is not running anywhere
    /// is activated, like a call would; without it, only a running main copy merges, and
    /// finding none fails with [`GrainError::GrainNotFound`].
    Merge { activate: bool },
}

#[cfg(all(feature = "cluster", feature = "tokio"))]
type RpcReqWireTuple = (u8, bool, String, Bytes, u64, u128, Option<u128>, Bytes);

#[cfg(all(feature = "cluster", feature = "tokio"))]
impl ClusterGrainRpcReq {
    fn encode_bytes(&self) -> Result<Vec<u8>, GrainError> {
        let tup: RpcReqWireTuple = match self {
            Self::Hello => (
                0,
                false,
                String::new(),
                Bytes::default(),
                0,
                0,
                None,
                Bytes::default(),
            ),
            Self::Wire(b) => (
                1,
                false,
                String::new(),
                b.clone(),
                0,
                0,
                None,
                Bytes::default(),
            ),
            Self::Call {
                via_arbiter,
                grain_type,
                grain_id,
                expected_epoch,
                op:
                    RoutedOp::Call {
                        chain_id,
                        request_id,
                        deadline,
                        payload,
                    },
            } => {
                let (tag, payload) = if let Some(deadline) = deadline {
                    let nanos = u64::try_from(
                        deadline
                            .saturating_duration_since(Instant::now())
                            .as_nanos(),
                    )
                    .unwrap_or(u64::MAX);
                    let mut timed = Vec::with_capacity(8 + payload.len());
                    timed.extend_from_slice(&nanos.to_le_bytes());
                    timed.extend_from_slice(payload);
                    (6, timed)
                } else {
                    (2, payload.clone())
                };
                (
                    tag,
                    *via_arbiter,
                    grain_type.clone(),
                    grain_id.clone(),
                    *expected_epoch,
                    chain_id.as_u128(),
                    request_id.map(RequestId::as_u128),
                    Bytes::from(payload),
                )
            }
            Self::Call {
                via_arbiter,
                grain_type,
                grain_id,
                expected_epoch,
                op: RoutedOp::Merge { activate },
            } => (
                4,
                *via_arbiter,
                grain_type.clone(),
                grain_id.clone(),
                *expected_epoch,
                u128::from(*activate),
                None,
                Bytes::default(),
            ),
            Self::Cast {
                via_arbiter,
                grain_type,
                grain_id,
                expected_epoch,
                chain_id,
                payload,
            } => (
                3,
                *via_arbiter,
                grain_type.clone(),
                grain_id.clone(),
                *expected_epoch,
                0,
                *chain_id,
                payload.clone(),
            ),
            Self::PreflightHandoff {
                grain_type,
                grain_id,
                from_epoch,
            } => (
                5,
                false,
                grain_type.clone(),
                grain_id.clone(),
                *from_epoch,
                0,
                None,
                Bytes::default(),
            ),
        };
        encode_grain_bytes(&tup)
    }

    fn decode_bytes(raw: &[u8]) -> Result<Self, GrainError> {
        let (tag, via_arbiter, grain_type, grain_id, expected_epoch, chain_id, opt_id, payload): RpcReqWireTuple =
            decode_grain_bytes(raw)?;
        match tag {
            0 => Ok(Self::Hello),
            1 => Ok(Self::Wire(grain_id)),
            2 | 6 => {
                let mut payload = payload.into_vec();
                let deadline = if tag == 6 {
                    let nanos = payload.first_chunk::<8>().copied().ok_or_else(|| {
                        GrainError::HandoffFailed("timed grain call has no deadline".into())
                    })?;
                    payload.drain(..8);
                    Some(instant_after(Duration::from_nanos(u64::from_le_bytes(
                        nanos,
                    ))))
                } else {
                    None
                };
                Ok(Self::Call {
                    via_arbiter,
                    grain_type,
                    grain_id,
                    expected_epoch,
                    op: RoutedOp::Call {
                        chain_id: ChainId(chain_id),
                        request_id: opt_id.map(RequestId),
                        deadline,
                        payload,
                    },
                })
            }
            3 => Ok(Self::Cast {
                via_arbiter,
                grain_type,
                grain_id,
                expected_epoch,
                chain_id: opt_id,
                payload,
            }),
            4 => Ok(Self::Call {
                via_arbiter,
                grain_type,
                grain_id,
                expected_epoch,
                op: RoutedOp::Merge {
                    activate: chain_id != 0,
                },
            }),
            5 => Ok(Self::PreflightHandoff {
                grain_type,
                grain_id,
                from_epoch: expected_epoch,
            }),
            other => Err(GrainError::HandoffFailed(format!(
                "unknown ClusterGrainRpcReq tag {other}"
            ))),
        }
    }
}

#[cfg(all(feature = "cluster", feature = "tokio"))]
#[derive(Clone, Debug)]
enum ClusterGrainRpcResp {
    Hello {
        creation: u32,
        slot: u32,
    },
    Wire(Option<Bytes>),
    HandoffInstalled(ClusterGrainResidence),
    CallOk {
        reply: Bytes,
        /// The activation that answered, if it is known and still runs.
        residence: Option<ClusterGrainResidence>,
    },
    Hint(Bytes),
    CastOk,
    Err(GrainError),
    PreflightOk,
}

#[cfg(all(feature = "cluster", feature = "tokio"))]
type RpcRespWireTuple = (u8, u32, u32, u32, u64, u64, String, Option<Bytes>);

/// A response `tag` that names `residence`, with an empty node name for none.
#[cfg(all(feature = "cluster", feature = "tokio"))]
fn residence_tuple(
    tag: u8,
    residence: Option<&ClusterGrainResidence>,
    reply: Option<Bytes>,
) -> RpcRespWireTuple {
    match residence {
        Some(res) => (
            tag,
            res.node_slot,
            res.creation,
            res.schema,
            res.pid.0,
            res.epoch.as_u64(),
            res.node.as_str().to_owned(),
            reply,
        ),
        None => (tag, 0, 0, 0, 0, 0, String::new(), reply),
    }
}

#[cfg(all(feature = "cluster", feature = "tokio"))]
impl ClusterGrainRpcResp {
    fn encode_bytes(&self) -> Result<Vec<u8>, GrainError> {
        let tup: RpcRespWireTuple = match self {
            Self::Hello { creation, slot } => (0, *creation, *slot, 0, 0, 0, String::new(), None),
            Self::Wire(opt_b) => (1, 0, 0, 0, 0, 0, String::new(), opt_b.clone()),
            Self::HandoffInstalled(residence) => residence_tuple(2, Some(residence), None),
            Self::CallOk { reply, residence } => {
                residence_tuple(3, residence.as_ref(), Some(reply.clone()))
            }
            Self::Hint(b) => (4, 0, 0, 0, 0, 0, String::new(), Some(b.clone())),
            Self::CastOk => (5, 0, 0, 0, 0, 0, String::new(), None),
            Self::Err(err) => {
                let mut bytes = Vec::new();
                effect_error::encode(err, &mut bytes);
                (6, 0, 0, 0, 0, 0, String::new(), Some(Bytes::from(bytes)))
            }
            Self::PreflightOk => (7, 0, 0, 0, 0, 0, String::new(), None),
        };
        encode_grain_bytes(&tup)
    }

    fn decode_bytes(raw: &[u8]) -> Result<Self, GrainError> {
        let (tag, u_a, u_b, u_c, w_a, w_b, text, opt_bytes): RpcRespWireTuple =
            decode_grain_bytes(raw)?;
        let malformed =
            |what: &str| GrainError::HandoffFailed(format!("cluster grain reply {tag} {what}"));
        let residence = || {
            Ok::<_, GrainError>(ClusterGrainResidence {
                node: NodeName::parse(&text).map_err(|_| malformed("names no node"))?,
                node_slot: u_a,
                creation: u_b,
                pid: RawWord(w_a),
                epoch: GrainEpoch(w_b),
                schema: u_c,
            })
        };
        match tag {
            0 => Ok(Self::Hello {
                creation: u_a,
                slot: u_b,
            }),
            1 => Ok(Self::Wire(opt_bytes)),
            2 => Ok(Self::HandoffInstalled(residence()?)),
            3 => Ok(Self::CallOk {
                residence: if text.is_empty() {
                    None
                } else {
                    Some(residence()?)
                },
                reply: opt_bytes.ok_or_else(|| malformed("has no reply"))?,
            }),
            4 => Ok(Self::Hint(
                opt_bytes.ok_or_else(|| malformed("has no hint"))?,
            )),
            5 => Ok(Self::CastOk),
            6 => Ok(Self::Err(
                opt_bytes
                    .as_ref()
                    .and_then(|bytes| effect_error::decode(bytes.as_slice()))
                    .ok_or_else(|| malformed("has no readable error"))?,
            )),
            7 => Ok(Self::PreflightOk),
            other => Err(GrainError::HandoffFailed(format!(
                "unknown ClusterGrainRpcResp tag {other}"
            ))),
        }
    }
}

#[cfg(all(feature = "cluster", feature = "tokio"))]
struct ClusterHostState {
    sdk_node: crate::Node,
    core_node: Arc<dreamvm_cluster::CoreDreamNode>,
    coord: Arc<ClusterGrainCoordinator>,
    pending_rpcs: Mutex<HashMap<u64, tokio::sync::oneshot::Sender<Vec<u8>>>>,
    /// Calls and merges that moved with their grain, until the target answers them.
    forwarded_calls: Mutex<HashMap<u64, handoff::ForwardedCall>>,
    /// Handoffs into this node. Taken innermost: no other lock is taken while it is held.
    incoming_handoffs: Mutex<HashMap<HandoffId, handoff::IncomingHandoff>>,
    handoff_hints: Mutex<HashMap<GrainKey, GrainCacheHint>>,
    lease_ticker_started: AtomicBool,
    /// Held for one lease round: a round only counts acknowledgements of its own heartbeat.
    lease_rounds: tokio::sync::Mutex<()>,
    /// Keys whose branches this node wrote, to merge into their running main copies once
    /// the node is back in the majority.
    heal_merges: Mutex<HealMerges>,
    /// The durable grain types each peer has reported hosting with a store other than this
    /// node's. A record outlasts the peer's disconnect and clears only when the peer reports
    /// the same store. Activating or receiving one of these types here is refused.
    store_conflicts: Mutex<HashMap<NodeName, Vec<Atom>>>,
    #[cfg(test)]
    frame_hook: Mutex<Option<handoff::FrameHook>>,
}

/// How many heal merges one node runs at a time.
#[cfg(all(feature = "cluster", feature = "tokio"))]
const HEAL_MERGES_IN_FLIGHT: usize = 16;

/// How many times a heal merge of one key runs before it is left to the main copy's next
/// activation or an explicit reconciliation.
#[cfg(all(feature = "cluster", feature = "tokio"))]
const HEAL_MERGE_ATTEMPTS: u32 = 3;

/// The keys a node wrote branches for while it was in the minority, which it merges into
/// their running main copies once it is back in the majority. Each lease tick in the
/// majority starts merges for pending keys, at most [`HEAL_MERGES_IN_FLIGHT`] at a time and
/// never two for one key. A branch written while a key's merge runs makes the key pending
/// again, so that write is merged too.
#[cfg(all(feature = "cluster", feature = "tokio"))]
#[derive(Debug, Default)]
struct HealMerges {
    /// Pending keys, with the merges each has already run.
    pending: HashMap<GrainKey, u32>,
    /// Keys merging now, with the merges each has run, this one included.
    in_flight: HashMap<GrainKey, u32>,
}

#[cfg(all(feature = "cluster", feature = "tokio"))]
impl HealMerges {
    /// A branch of `key` was written on this node.
    fn note_branch(&mut self, key: &GrainKey) {
        self.pending.entry(key.clone()).or_insert(0);
    }

    /// `key` was purged: it has no branch left to merge.
    fn forget(&mut self, key: &GrainKey) {
        self.pending.remove(key);
    }

    /// Start merges for pending keys that are not merging already, up to the in-flight
    /// bound, and return their keys.
    fn start_batch(&mut self) -> Vec<GrainKey> {
        let room = HEAL_MERGES_IN_FLIGHT.saturating_sub(self.in_flight.len());
        let batch: Vec<GrainKey> = self
            .pending
            .keys()
            .filter(|key| !self.in_flight.contains_key(*key))
            .take(room)
            .cloned()
            .collect();
        for key in &batch {
            let runs = self.pending.remove(key).unwrap_or(0);
            self.in_flight.insert(key.clone(), runs + 1);
        }
        batch
    }

    /// `key`'s merge finished with `outcome`. Done when it merged or found no running main
    /// copy, which merges the branches when it next activates. A merge that could not reach
    /// the main copy or failed there runs again at a later tick, up to
    /// [`HEAL_MERGE_ATTEMPTS`] runs in all.
    fn finish(&mut self, key: &GrainKey, outcome: &Result<Vec<u8>, GrainError>) {
        let runs = self.in_flight.remove(key).unwrap_or(HEAL_MERGE_ATTEMPTS);
        let retry = match outcome {
            Ok(_) => false,
            Err(err) => {
                runs < HEAL_MERGE_ATTEMPTS
                    && matches!(
                        err,
                        GrainError::MinorityPartition
                            | GrainError::LeaseExpired
                            | GrainError::StaleEpoch(_)
                            | GrainError::ActivationQueueFull
                            | GrainError::HandoffFailed(_)
                            | GrainError::CallTimedOut
                    )
            }
        };
        if retry {
            let pending = self.pending.entry(key.clone()).or_insert(0);
            *pending = (*pending).max(runs);
        }
    }
}

#[cfg(all(feature = "cluster", feature = "tokio"))]
impl ClusterHostState {
    /// Send `resp` to the grain endpoint on `from_node` as the answer to `rpc_id`.
    async fn reply_rpc(&self, from_node: &str, rpc_id: u64, resp: &ClusterGrainRpcResp) {
        self.send_response(2, from_node, rpc_id, resp).await;
    }

    /// Send `resp` to the grain endpoint on `to_node` as message `kind` for `id`: 2 answers
    /// an RPC, and 3 a call that moved here with its grain.
    async fn send_response(&self, kind: u8, to_node: &str, id: u64, resp: &ClusterGrainRpcResp) {
        let (Ok(to_node), Ok(resp_bytes)) = (NodeName::parse(to_node), resp.encode_bytes()) else {
            return;
        };
        let dest = crate::NodeDest::name_on_node(Atom::known(GRAIN_DIST_PROC_NAME), to_node);
        let local = self.coord.local_member().node.as_str().to_owned();
        let _ = self
            .sdk_node
            .send(dest, (kind, id, local, Bytes::from(resp_bytes)))
            .await;
    }

    /// Note that the call `reply` answers ran in `residence`.
    fn note_remote_run(&self, reply: &ReplyResponder, residence: Option<ClusterGrainResidence>) {
        let residence = residence.map(|residence| self.coord.localize(residence));
        let node = residence.as_ref().map(|residence| residence.node.clone());
        reply.note_ran_in(node, || residence.map(|r| r.to_local_residence()));
    }

    /// `ran` as other nodes know it.
    fn routed_residence(&self, ran: RanWhere) -> Option<ClusterGrainResidence> {
        let (node, residence) = ran?;
        let node = node.unwrap_or_else(|| self.coord.local_member().node.clone());
        Some(ClusterGrainResidence::from_local_residence(node, residence))
    }

    /// Remember where `key` runs, as the node that answered for it said. If that is here, the
    /// activation may have stopped since, which `host` knows.
    fn adopt_residence(
        &self,
        host: &GrainHost,
        key: &GrainKey,
        residence: Option<ClusterGrainResidence>,
    ) {
        if let Some(residence) = residence
            && (residence.node != self.coord.local_member().node
                || host.runs_here(key, residence.epoch))
        {
            let local = self.coord.localize(residence).to_local_residence();
            self.coord.directory().insert_or_adopt(key.clone(), local);
        }
    }
}

/// A routed call's reply, and the activation that answered it if it is known.
#[cfg(all(feature = "cluster", feature = "tokio"))]
type RoutedReply = (Vec<u8>, Option<ClusterGrainResidence>);

/// A cast for a grain on another node.
#[cfg(all(feature = "cluster", feature = "tokio"))]
struct RemoteCast {
    node: NodeName,
    /// The epoch the directory knows the grain to run at on `node`. Without one, `node` is
    /// the key's arbiter.
    cached_epoch: Option<GrainEpoch>,
    chain_id: Option<ChainId>,
    payload: Vec<u8>,
}

/// The answer to an inbound wire message.
#[cfg(all(feature = "cluster", feature = "tokio"))]
enum WireReply {
    Now(ClusterGrainRpcResp),
    /// A completed handoff, answered once the installed grain is ready.
    AfterActivation(Pin<Box<dyn Future<Output = ClusterGrainRpcResp> + Send>>),
}

/// The ring in a host's membership view.
#[cfg(all(feature = "cluster", feature = "tokio"))]
type HostRing = dreamvm_cluster::grain_dist::ConsistentHashRing;
#[cfg(not(all(feature = "cluster", feature = "tokio")))]
type HostRing = ();

type StandaloneHostEntry = (Weak<AtomTable>, Arc<GrainHost>);

static STANDALONE_GRAIN_HOSTS: LazyLock<RwLock<HashMap<usize, StandaloneHostEntry>>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));

/// Keeps a key that a purge or eviction took over from being activated. Dropping it frees
/// the key.
pub(crate) struct PurgeReservation {
    slots: Arc<GrainSlotTable>,
    key: GrainKey,
}

impl Drop for PurgeReservation {
    fn drop(&mut self) {
        self.slots.end_purge(&self.key);
    }
}

/// Wait on a synchronous slot transition pair with no timeout. A storage job that waits here
/// leaves its pool a thread, for the activation it waits for may be queued behind it.
pub(crate) fn wait_sync_slot(pair: &Arc<(Mutex<bool>, Condvar)>) {
    storage_exec::blocking(|| {
        let (lock, cvar) = &**pair;
        let mut done = lock.lock().unwrap_or_else(PoisonError::into_inner);
        while !*done {
            done = cvar.wait(done).unwrap_or_else(PoisonError::into_inner);
        }
    });
}

/// Wait on a synchronous slot transition pair until `deadline`; returns `true` if signalled.
fn wait_sync_slot_until(pair: &Arc<(Mutex<bool>, Condvar)>, deadline: Instant) -> bool {
    let (lock, cvar) = &**pair;
    let mut done = lock.lock().unwrap_or_else(PoisonError::into_inner);
    while !*done {
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return false;
        }
        let (next, res) = cvar
            .wait_timeout(done, rem)
            .unwrap_or_else(PoisonError::into_inner);
        done = next;
        if res.timed_out() && !*done {
            return false;
        }
    }
    true
}

/// Locks that order each grain's reminder writes; see [`GrainHost::reminder_io_stripe`].
const REMINDER_IO_STRIPES: usize = 64;

/// Per-VM Virtual Actor runtime coordinator shared across all [`crate::Node`] handles and
/// standalone [`crate::VmIsolate`] instances.
pub struct GrainHost {
    core: Option<Weak<CoreNodeInner>>,
    #[cfg(feature = "tokio")]
    standalone_atoms: Option<Weak<AtomTable>>,
    /// The runtime that runs async grains and the maintenance ticker. A standalone host
    /// first looked up outside a runtime adopts the runtime of a later lookup.
    #[cfg(feature = "tokio")]
    tokio_handle: std::sync::OnceLock<tokio::runtime::Handle>,
    default_store: Mutex<Arc<dyn GrainStorageAdapter>>,
    extensions: Arc<VmExtensions>,
    owns_extensions: bool,
    directory: Arc<GrainDirectory>,
    quorum: Arc<QuorumLease>,
    semaphore: Arc<ActivationSemaphore>,
    /// Reads the membership view that cluster routing publishes.
    arbiter: ArbiterShard<HostRing>,
    pub(crate) reminders: Mutex<ReminderScheduler>,
    reminder_io_stripes: Box<[CachePadded<Mutex<()>>]>,
    /// Unified 64-shard slot table owning resident handles, activation/purge reservations,
    /// minority branch state, passivation stubs, migration buffers, and O(1) active counts.
    pub(crate) slots: Arc<GrainSlotTable>,
    /// Write-locked while a grain that moved here takes the mail held in its slot and opens.
    /// Callers that queue behind a move read-lock it. Locked before every slot lock.
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    opening_moves: RwLock<()>,
    /// Bounded off-scheduler executor for blocking storage I/O and synchronous grain turns.
    pub(crate) storage_exec: StorageExecutor,
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    cluster_state: Mutex<Option<Arc<ClusterHostState>>>,
    /// Held while cluster routing is enabled, so concurrent callers share one coordinator.
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    cluster_enable: tokio::sync::Mutex<()>,
    /// Held from checking a grain type name's kind until the type is registered, so two
    /// kinds never both claim one name.
    registering: Mutex<()>,
    sync_types: RwLock<HashMap<Atom, Arc<dyn SyncTypeFactory>>>,
    sync_worker_pools: WorkerPools<Arc<dyn SyncInstanceDriver>>,
    #[cfg(feature = "tokio")]
    async_types: RwLock<HashMap<Atom, Arc<dyn AsyncTypeFactory>>>,
    #[cfg(feature = "tokio")]
    async_worker_pools: WorkerPools<AsyncGrainHandle>,
    #[cfg(feature = "beam-core")]
    pub(crate) beam: crate::grain_beam::BeamGrainState,
    seq_counter: AtomicU64,
    total_activations: AtomicU64,
    total_passivations: AtomicU64,
    stale_epoch_kills: AtomicU64,
    fast_lane_restores: AtomicU64,
    etf_fallback_restores: AtomicU64,
    stopped: AtomicBool,
    shutdown_active: (Mutex<bool>, Condvar),
}

impl fmt::Debug for GrainHost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GrainHost")
            .field("node", &self.node_name_str())
            .finish()
    }
}

impl GrainHost {
    fn new_host_instance(
        core: Option<Weak<CoreNodeInner>>,
        #[cfg(feature = "tokio")] standalone_atoms: Option<Weak<AtomTable>>,
        #[cfg(feature = "tokio")] tokio_handle: Option<tokio::runtime::Handle>,
        extensions: Option<Arc<VmExtensions>>,
    ) -> Arc<Self> {
        let now_ms = current_epoch_ms();
        let directory = Arc::new(GrainDirectory::new());
        let quorum = Arc::new(QuorumLease::single_node(now_ms));
        let semaphore = Arc::new(ActivationSemaphore::new(DEFAULT_MAX_CONCURRENT_ACTIVATIONS));
        let view = PublishedClusterView::new(Arc::<HostRing>::default(), 1);
        let arbiter = ArbiterShard::with_cluster_view(
            Arc::new(RwLock::new(Arc::new(view))),
            Arc::clone(&directory),
            Arc::clone(&quorum),
            Arc::clone(&semaphore),
        );

        let host = Arc::new(Self {
            core,
            #[cfg(feature = "tokio")]
            standalone_atoms,
            #[cfg(feature = "tokio")]
            tokio_handle: tokio_handle
                .map_or_else(std::sync::OnceLock::new, std::sync::OnceLock::from),
            default_store: Mutex::new(Arc::new(InMemoryGrainStore::new())),
            owns_extensions: extensions.is_none(),
            extensions: extensions.unwrap_or_default(),
            directory,
            quorum,
            semaphore,
            arbiter,
            reminders: Mutex::new(ReminderScheduler::new()),
            reminder_io_stripes: (0..REMINDER_IO_STRIPES)
                .map(|_| CachePadded(Mutex::new(())))
                .collect(),
            slots: GrainSlotTable::new(),
            #[cfg(all(feature = "cluster", feature = "tokio"))]
            opening_moves: RwLock::new(()),
            storage_exec: StorageExecutor::new(),
            #[cfg(all(feature = "cluster", feature = "tokio"))]
            cluster_state: Mutex::new(None),
            #[cfg(all(feature = "cluster", feature = "tokio"))]
            cluster_enable: tokio::sync::Mutex::new(()),
            registering: Mutex::new(()),
            sync_types: RwLock::new(HashMap::new()),
            sync_worker_pools: WorkerPools::default(),
            #[cfg(feature = "tokio")]
            async_types: RwLock::new(HashMap::new()),
            #[cfg(feature = "tokio")]
            async_worker_pools: WorkerPools::default(),
            #[cfg(feature = "beam-core")]
            beam: crate::grain_beam::BeamGrainState::new(),
            seq_counter: AtomicU64::new(1),
            total_activations: AtomicU64::new(0),
            total_passivations: AtomicU64::new(0),
            stale_epoch_kills: AtomicU64::new(0),
            fast_lane_restores: AtomicU64::new(0),
            etf_fallback_restores: AtomicU64::new(0),
            stopped: AtomicBool::new(false),
            shutdown_active: (Mutex::new(false), Condvar::new()),
        });

        #[cfg(feature = "tokio")]
        Self::spawn_background_ticker(&host);

        host
    }

    /// Look up or initialize the singleton [`GrainHost`] attached to `core`.
    #[must_use]
    pub fn get_or_init(core: &CoreNode) -> Arc<Self> {
        let mut reports = core
            .inner
            .boot_reports
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(existing) = reports
            .iter()
            .find_map(|entry| entry.downcast_ref::<Arc<Self>>().cloned())
        {
            #[cfg(feature = "beam-core")]
            existing.beam.bind_atoms(&core.inner.atoms);
            return existing;
        }

        let host = Self::new_host_instance(
            Some(Arc::downgrade(&core.inner)),
            #[cfg(feature = "tokio")]
            None,
            #[cfg(feature = "tokio")]
            Some(core.inner.tokio.clone()),
            Some(Arc::clone(&core.inner.extensions)),
        );
        #[cfg(feature = "beam-core")]
        host.beam.bind_atoms(&core.inner.atoms);

        let stop_ref = Arc::downgrade(&host);
        core.inner.register_on_stop_hook(move || {
            if let Some(host) = stop_ref.upgrade() {
                host.shutdown_and_release(None, false, Duration::from_secs(2));
            }
        });

        reports.push(Box::new(Arc::clone(&host)));
        host
    }

    pub(crate) fn shutdown_grains_if_present(core: &CoreNode, graceful: bool, timeout: Duration) {
        let host_opt = core
            .inner
            .boot_reports
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .find_map(|entry| entry.downcast_ref::<Arc<Self>>().cloned());
        let Some(host) = host_opt else {
            return;
        };
        host.shutdown_and_release(Some(core), graceful, timeout);
    }

    #[cfg(any(feature = "beam-core", feature = "tokio"))]
    pub(crate) fn shutdown_standalone_for_atoms(
        atoms: *const AtomTable,
        only_if_host: Option<&Arc<Self>>,
    ) {
        let ptr_key = atoms as usize;
        let host_opt = {
            let mut map = STANDALONE_GRAIN_HOSTS
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            let should_remove = match (map.get(&ptr_key), only_if_host) {
                (Some(_), None) => true,
                (Some((w, existing)), Some(target)) => {
                    w.strong_count() == 0 || Arc::ptr_eq(existing, target)
                }
                (None, _) => false,
            };
            if should_remove {
                map.remove(&ptr_key).map(|(_, host)| host)
            } else {
                None
            }
        };
        if let Some(host) = host_opt {
            host.shutdown_and_release(None, false, Duration::from_secs(2));
        } else if let Some(host) = only_if_host {
            host.shutdown_and_release(None, false, Duration::from_secs(2));
        }
    }

    pub(crate) fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }

    #[cfg(feature = "tokio")]
    fn is_core_stopped(self: &Arc<Self>) -> bool {
        if self.is_stopped() {
            return true;
        }
        if self.core.as_ref().is_some_and(|weak| {
            weak.upgrade()
                .is_none_or(|inner| inner.stopped.load(Ordering::Acquire))
        }) {
            return true;
        }
        if let Some(weak_atoms) = self.standalone_atoms.as_ref()
            && weak_atoms.strong_count() == 0
        {
            Self::shutdown_standalone_for_atoms(weak_atoms.as_ptr(), Some(self));
            return true;
        }
        false
    }

    /// [`passivate_until`] on a thread of its own, as a grain's hook may not return. The
    /// receiver disconnects once it is done.
    fn start_passivating(
        &self,
        drivers: Vec<Arc<dyn SyncInstanceDriver>>,
        deadline: Instant,
    ) -> std::sync::mpsc::Receiver<()> {
        let (running, done) = std::sync::mpsc::channel::<()>();
        // A grain's store may look for the runtime its turns run on.
        #[cfg(feature = "tokio")]
        let runtime = self.tokio_handle_opt();
        let spawned = std::thread::Builder::new()
            .name("dreamvm-grain-stop".into())
            .spawn(move || {
                let _running = running;
                #[cfg(feature = "tokio")]
                let _runtime = runtime.as_ref().map(tokio::runtime::Handle::enter);
                passivate_until(drivers, deadline);
            });
        // Without a thread the grains stop unpassivated, as at an expired deadline.
        drop(spawned);
        done
    }

    /// Stop every activation and drop what the host holds. All waits share one deadline,
    /// `timeout` from now; [`Duration::MAX`] sets none. A callback of a synchronous Rust grain
    /// that is still running then goes on by itself, and no other starts.
    pub(crate) fn shutdown_and_release(
        self: &Arc<Self>,
        core: Option<&CoreNode>,
        graceful: bool,
        timeout: Duration,
    ) {
        let deadline = instant_after(timeout);
        {
            let mut active = self
                .shutdown_active
                .0
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            while *active {
                let rem = deadline.saturating_duration_since(Instant::now());
                if rem.is_zero() {
                    return;
                }
                let (guard, res) = self
                    .shutdown_active
                    .1
                    .wait_timeout(active, rem)
                    .unwrap_or_else(PoisonError::into_inner);
                active = guard;
                if res.timed_out() && *active {
                    return;
                }
            }
            *active = true;
        }
        struct ShutdownActiveGuard<'a>(&'a (Mutex<bool>, Condvar));
        impl Drop for ShutdownActiveGuard<'_> {
            fn drop(&mut self) {
                let mut active = self.0.0.lock().unwrap_or_else(PoisonError::into_inner);
                *active = false;
                self.0.1.notify_all();
            }
        }
        let _shutdown_guard = ShutdownActiveGuard(&self.shutdown_active);
        self.stopped.store(true, Ordering::Release);
        // An activation starting now checks `stopped` while it holds its type registry, so
        // once each registry was free it is either published, and stopped below, or refused.
        drop(write_lock(&self.sync_types));
        #[cfg(feature = "tokio")]
        drop(write_lock(&self.async_types));
        #[cfg(feature = "beam-core")]
        self.beam.wait_for_publications();
        #[cfg(feature = "beam-core")]
        self.beam.release_awaited_calls();
        *self
            .reminders
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = ReminderScheduler::new();

        #[cfg(all(feature = "cluster", feature = "tokio"))]
        self.close_incoming_handoffs();

        let snapshot = self.slots.snapshot_residents();

        #[cfg(feature = "tokio")]
        let mut async_finish_guards: Vec<Arc<(Mutex<bool>, Condvar)>> = snapshot
            .iter()
            .filter_map(|(_, _, handle)| match handle {
                ResidentHandle::Async(h) => Some(Arc::clone(&h.finished)),
                _ => None,
            })
            .collect();

        let mut sync_drivers = Vec::new();
        for (_, _, handle) in &snapshot {
            match handle {
                ResidentHandle::Sync { driver, .. } => sync_drivers.push(Arc::clone(driver)),
                #[cfg(any(feature = "tokio", feature = "beam-core"))]
                _ => {}
            }
        }
        if graceful && Instant::now() < deadline {
            let sync_passivated =
                (!sync_drivers.is_empty()).then(|| self.start_passivating(sync_drivers, deadline));
            #[cfg(feature = "tokio")]
            for (key, _, handle) in &snapshot {
                if matches!(handle, ResidentHandle::Async(_)) {
                    let attempt = deadline.min(instant_after(Duration::from_millis(500)));
                    let _ = self.passivate_grain_by(key, attempt);
                }
            }
            if let Some(done) = sync_passivated {
                let _ = done.recv_timeout(deadline.saturating_duration_since(Instant::now()));
            }
        }
        // A branch activation that found its branch merged has left the slots, so nothing below
        // evicts it. It ends once no handle to its mailbox is left.
        drop(snapshot);

        #[cfg(feature = "beam-core")]
        {
            if let Some(core) = core {
                self.beam
                    .shutdown_all_actors(self, core, graceful, deadline);
            }
            self.beam.clear_all_registrations(self);
        }
        #[cfg(not(feature = "beam-core"))]
        let _ = core;

        let mut stopping = Vec::new();
        let remaining_residents = self.slots.drain_all_residents();
        for (key, epoch, handle) in remaining_residents {
            self.directory.invalidate_if_epoch_at_most(&key, epoch);
            match handle {
                #[cfg(feature = "tokio")]
                ResidentHandle::Async(h) => h.evict_for_shutdown(),
                ResidentHandle::Sync { driver, .. } => {
                    driver.refuse_turns();
                    stopping.push(driver);
                }
                #[cfg(feature = "beam-core")]
                ResidentHandle::Beam(_) => {}
            }
        }
        for driver in stopping {
            stop_sync_by(driver.as_ref(), deadline);
        }
        for worker in self.sync_worker_pools.close_all() {
            worker.refuse_turns();
        }

        #[cfg(feature = "tokio")]
        {
            for worker in self.async_worker_pools.close_all() {
                async_finish_guards.push(Arc::clone(&worker.finished));
                worker.evict_for_shutdown();
            }

            if !async_finish_guards.is_empty() {
                let wait_deadline = deadline.min(instant_after(Duration::from_secs(2)));
                let wait_all = || {
                    for finished in &async_finish_guards {
                        let mut done = finished.0.lock().unwrap_or_else(PoisonError::into_inner);
                        while !*done {
                            let rem = wait_deadline.saturating_duration_since(Instant::now());
                            if rem.is_zero() {
                                break;
                            }
                            let (guard, res) = finished
                                .1
                                .wait_timeout(done, rem)
                                .unwrap_or_else(PoisonError::into_inner);
                            done = guard;
                            if res.timed_out() {
                                break;
                            }
                        }
                    }
                };
                let grains_run_on_multithread = self.tokio_handle.get().is_some_and(|h| {
                    h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread
                });
                match tokio::runtime::Handle::try_current() {
                    Ok(h) if h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
                        tokio::task::block_in_place(wait_all);
                    }
                    Ok(_) if grains_run_on_multithread => {
                        wait_all();
                    }
                    Ok(_) => {
                        // Grain tasks share this current-thread Tokio runtime and cannot make
                        // progress while blocked here; channels are already closed and evicted.
                    }
                    Err(_) => wait_all(),
                }
            }
        }

        self.slots.clear_all();
        // Take both registry maps under their write locks and drop them outside
        // the locks so config destructors cannot deadlock the registry.
        let _sync_dropped = core::mem::take(
            &mut *self
                .sync_types
                .write()
                .unwrap_or_else(PoisonError::into_inner),
        );
        #[cfg(feature = "tokio")]
        let _async_dropped = core::mem::take(
            &mut *self
                .async_types
                .write()
                .unwrap_or_else(PoisonError::into_inner),
        );
        #[cfg(all(feature = "cluster", feature = "tokio"))]
        {
            *self
                .cluster_state
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = None;
        }
        *self
            .default_store
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Arc::new(InMemoryGrainStore::new());
        // Only a standalone GrainHost that created its own private extensions closes them.
        // A host sharing extensions from a VmIsolate or VM does not own the lifecycle.
        if self.core.is_none() && self.owns_extensions {
            self.extensions.close();
        }
    }

    /// Look up or initialize the singleton [`GrainHost`] attached to `atoms` (supporting
    /// standalone Tokio-free [`crate::VmIsolate`] instances as well as full `Vm`s).
    #[must_use]
    pub fn get_or_init_for_atoms(atoms: &Arc<AtomTable>) -> Arc<Self> {
        Self::get_or_init_for_atoms_inner(atoms, None)
    }

    /// Like [`Self::get_or_init_for_atoms`] but shares `extensions` from the
    /// owning [`crate::VmIsolate`] when creating a new standalone host.
    #[must_use]
    #[cfg(feature = "beam-core")]
    pub(crate) fn get_or_init_for_isolate(
        atoms: &Arc<AtomTable>,
        extensions: Arc<VmExtensions>,
    ) -> Arc<Self> {
        Self::get_or_init_for_atoms_inner(atoms, Some(extensions))
    }

    fn get_or_init_for_atoms_inner(
        atoms: &Arc<AtomTable>,
        extensions: Option<Arc<VmExtensions>>,
    ) -> Arc<Self> {
        #[cfg(feature = "beam-core")]
        if let Some(nch) = crate::native_children::NativeChildHost::for_vm(atoms) {
            let h = Self::get_or_init(nch.node.core());
            h.beam.bind_atoms(atoms);
            return h;
        }

        let ptr_key = Arc::as_ptr(atoms) as usize;
        let existing = STANDALONE_GRAIN_HOSTS
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&ptr_key)
            .filter(|(w, _)| w.strong_count() > 0)
            .map(|(_, host)| Arc::clone(host));
        if let Some(host) = existing {
            #[cfg(feature = "tokio")]
            host.adopt_current_runtime();
            return host;
        }

        let mut map = STANDALONE_GRAIN_HOSTS
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        map.retain(|_, (w, _)| w.strong_count() > 0);
        if let Some((_, existing)) = map.get(&ptr_key) {
            let host = Arc::clone(existing);
            drop(map);
            #[cfg(feature = "tokio")]
            host.adopt_current_runtime();
            return host;
        }

        let host = Self::new_host_instance(
            None,
            #[cfg(feature = "tokio")]
            Some(Arc::downgrade(atoms)),
            #[cfg(feature = "tokio")]
            tokio::runtime::Handle::try_current().ok(),
            extensions,
        );
        #[cfg(feature = "beam-core")]
        host.beam.bind_atoms(atoms);
        map.insert(ptr_key, (Arc::downgrade(atoms), Arc::clone(&host)));
        host
    }

    /// Run async grains and automatic reminder and idle maintenance on the current Tokio
    /// runtime when this host has none yet.
    #[cfg(feature = "tokio")]
    fn adopt_current_runtime(self: &Arc<Self>) {
        if self.tokio_handle.get().is_none()
            && let Ok(handle) = tokio::runtime::Handle::try_current()
            && self.tokio_handle.set(handle).is_ok()
        {
            Self::spawn_background_ticker(self);
        }
    }

    /// Resolve the [`GrainHost`] associated with `atoms`, lazily initializing one when `atoms`
    /// belongs to a registered [`crate::VmIsolate`].
    #[must_use]
    pub fn for_atoms(atoms: &AtomTable) -> Option<Arc<Self>> {
        #[cfg(feature = "beam-core")]
        if let Some(nch) = crate::native_children::NativeChildHost::for_vm(atoms) {
            let h = Self::get_or_init(nch.node.core());
            return Some(h);
        }
        let ptr_key = core::ptr::from_ref(atoms) as usize;
        let existing = STANDALONE_GRAIN_HOSTS
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&ptr_key)
            .filter(|(w, _)| w.strong_count() > 0)
            .map(|(_, host)| Arc::clone(host));
        if let Some(host) = existing {
            #[cfg(feature = "tokio")]
            host.adopt_current_runtime();
            return Some(host);
        }
        #[cfg(feature = "beam-core")]
        if let Some((atoms, extensions)) = crate::grain_beam::isolate_grain_attachment(atoms) {
            return Some(Self::get_or_init_for_isolate(&atoms, extensions));
        }
        None
    }

    /// Configure the default [`GrainStorageAdapter`] inherited by BEAM grains registered on this
    /// host without an explicit `storage_dir` option.
    pub fn set_default_store(&self, store: Arc<dyn GrainStorageAdapter>) {
        *self
            .default_store
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = store;
    }

    /// Current default [`GrainStorageAdapter`] used by BEAM grains on this host.
    #[must_use]
    pub fn default_store(&self) -> Arc<dyn GrainStorageAdapter> {
        Arc::clone(
            &self
                .default_store
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        )
    }

    /// Register a VM-scoped typed capability accessible from any grain in this VM via
    /// [`GrainCtx::extension`] or [`SyncGrainCtx::extension`] without process-global statics.
    pub fn insert_extension<T: Send + Sync + 'static>(&self, value: Arc<T>) {
        let _ = self.extensions.insert_arc(value);
    }

    /// Retrieve a VM-scoped typed capability previously registered via [`Self::insert_extension`].
    #[must_use]
    pub fn extension<T: std::any::Any + Send + Sync>(&self) -> Option<Arc<T>> {
        self.extensions.get::<T>()
    }

    /// The unified `VmExtensions` store backing this host.
    #[must_use]
    pub fn vm_extensions(&self) -> &Arc<VmExtensions> {
        &self.extensions
    }

    pub(crate) fn node_name_str(&self) -> String {
        self.core.as_ref().and_then(Weak::upgrade).map_or_else(
            || "nonode@nohost".to_owned(),
            |c| c.node_name_obj.as_str().to_owned(),
        )
    }

    pub(crate) fn local_creation(&self) -> u32 {
        self.core
            .as_ref()
            .and_then(Weak::upgrade)
            .map_or(0, |c| c.creation())
    }

    #[cfg(any(feature = "beam-core", feature = "tokio"))]
    pub(crate) fn local_slot_and_creation(&self) -> (u32, u32) {
        #[cfg(all(feature = "cluster", feature = "tokio"))]
        {
            if let Some(cs) = self
                .cluster_state
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .as_ref()
            {
                let m = cs.coord.local_member();
                return (m.node_slot, m.creation);
            }
        }
        (0, self.local_creation())
    }

    #[cfg(feature = "tokio")]
    fn spawn_background_ticker(host: &Arc<Self>) {
        let Some(th) = host.tokio_handle.get().cloned() else {
            return;
        };
        let weak = Arc::downgrade(host);
        th.spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_millis(25));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                interval.tick().await;
                let Some(strong) = weak.upgrade() else {
                    break;
                };
                if strong.is_core_stopped() {
                    break;
                }
                strong.tick_due_reminders_async(current_epoch_ms()).await;
                strong.sweep_idle_grains_async(current_monotonic_ms());
            }
        });
    }

    fn bump_seq(&self) -> u64 {
        self.seq_counter.fetch_add(1, Ordering::Relaxed)
    }

    /// A call chain of its own for a request to `key` that continues none.
    fn mint_chain_id(&self, key: &GrainKey) -> ChainId {
        ChainId(mint_128_token(
            key.stable_hash(),
            current_epoch_ms(),
            self.bump_seq(),
        ))
    }

    /// Take a PID for an activation of a Rust grain of `grain_type`. On a VM it is a place in
    /// the process table, held until dropped. A host with no VM numbers its own.
    ///
    /// # Errors
    ///
    /// Returns [`GrainError::HandoffFailed`] at the VM's process limit, or once a host with
    /// no VM has used every number.
    fn reserve_grain_pid(&self, grain_type: &Atom) -> Result<OwnedGrainPid, GrainError> {
        let reserved = match self.core.as_ref() {
            Some(core) => {
                let core = core.upgrade().ok_or(GrainError::GrainNotFound)?;
                OwnedGrainPid::reserve(&core, grain_type)?
            }
            None => OwnedGrainPid::numbered(self.bump_seq()),
        };
        reserved.ok_or_else(|| GrainError::HandoffFailed("process limit reached".into()))
    }

    #[cfg(feature = "beam-core")]
    pub(crate) fn next_seq(&self) -> u64 {
        self.bump_seq()
    }

    #[cfg(feature = "beam-core")]
    pub(crate) fn record_fast_lane_restore(&self) {
        self.fast_lane_restores.fetch_add(1, Ordering::Relaxed);
    }

    #[cfg(feature = "beam-core")]
    pub(crate) fn record_etf_fallback_restore(&self) {
        self.etf_fallback_restores.fetch_add(1, Ordering::Relaxed);
    }

    fn mint_reminder_id(&self, key: &GrainKey) -> ReminderId {
        ReminderId(mint_128_token(
            key.stable_hash(),
            current_epoch_ms(),
            self.bump_seq(),
        ))
    }

    /// Shared local [`GrainDirectory`].
    #[must_use]
    pub fn directory(&self) -> &Arc<GrainDirectory> {
        &self.directory
    }

    /// Shared [`QuorumLease`].
    #[must_use]
    pub fn quorum(&self) -> &Arc<QuorumLease> {
        &self.quorum
    }

    /// Shared [`ActivationSemaphore`].
    #[must_use]
    pub fn semaphore(&self) -> &Arc<ActivationSemaphore> {
        &self.semaphore
    }

    /// Snapshot live grain metrics for this VM.
    #[must_use]
    pub fn info(&self) -> GrainHostInfo {
        let sync_types_len = self
            .sync_types
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .len();
        #[cfg(feature = "tokio")]
        let async_types_len = self
            .async_types
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .len();
        #[cfg(not(feature = "tokio"))]
        let async_types_len = 0usize;

        #[cfg(feature = "beam-core")]
        let beam_types_len = self.beam.types_len();
        #[cfg(not(feature = "beam-core"))]
        let beam_types_len = 0usize;

        let slot_stubs_len = self.slots.forwarder_stubs_len(current_epoch_ms());

        #[cfg(all(feature = "cluster", feature = "tokio"))]
        let cluster_stubs_len = self
            .cluster_state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .map_or(0, |cs| {
                cs.handoff_hints
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .len()
            });
        #[cfg(not(all(feature = "cluster", feature = "tokio")))]
        let cluster_stubs_len = 0usize;

        let active_reminders = self
            .reminders
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .active_count();

        GrainHostInfo {
            registered_types: sync_types_len + async_types_len + beam_types_len,
            active_grains: self.slots.active_total(),
            forwarder_stubs: slot_stubs_len + cluster_stubs_len,
            total_activations: self.total_activations.load(Ordering::Acquire),
            total_passivations: self.total_passivations.load(Ordering::Acquire),
            stale_epoch_kills: self.stale_epoch_kills.load(Ordering::Acquire),
            active_reminders,
            activations_in_flight: self.semaphore.in_flight(),
            fast_lane_restores: self.fast_lane_restores.load(Ordering::Acquire),
            etf_fallback_restores: self.etf_fallback_restores.load(Ordering::Acquire),
        }
    }

    /// O(1) active single-activation grain count for `grain_type`.
    #[cfg(feature = "beam-core")]
    pub(crate) fn active_count_for_type(&self, grain_type: &Atom) -> usize {
        self.slots.active_count_for_type(grain_type)
    }

    /// Snapshot top `limit` currently active single-activation grains sorted by
    /// `(turns, mailbox_len, memory_bytes, execution_us)`, each descending. Stateless worker
    /// pools are not listed.
    #[must_use]
    pub fn top_hot_grains(&self, limit: usize) -> Vec<HotGrainSnapshot> {
        let mut out = Vec::new();
        #[cfg(feature = "beam-core")]
        let dir_opt = self.beam.vm_handles().map(|(_, d, _, _)| d).or_else(|| {
            self.core
                .as_ref()
                .and_then(Weak::upgrade)
                .map(|c| Arc::clone(&c.dir))
        });

        for (key, epoch, handle) in self.slots.snapshot_residents() {
            match handle {
                ResidentHandle::Sync { driver, .. } => {
                    out.push(HotGrainSnapshot {
                        key,
                        kind: "rust_sync",
                        pid: None,
                        epoch: epoch.as_u64(),
                        mailbox_len: 0,
                        turns: driver.turns_completed(),
                        execution_us: 0,
                        reductions: None,
                        memory_bytes: 0,
                    });
                }
                #[cfg(feature = "tokio")]
                ResidentHandle::Async(h) => {
                    out.push(HotGrainSnapshot {
                        key,
                        kind: "rust_async",
                        pid: None,
                        epoch: h.epoch.as_u64(),
                        mailbox_len: 0,
                        turns: h.turns_completed.load(Ordering::Relaxed),
                        execution_us: 0,
                        reductions: None,
                        memory_bytes: 0,
                    });
                }
                #[cfg(feature = "beam-core")]
                ResidentHandle::Beam(actor) => {
                    self.beam
                        .push_hot_grain_snapshot(&actor, dir_opt.as_deref(), &mut out);
                }
            }
        }

        out.sort_by(|a, b| {
            b.turns
                .cmp(&a.turns)
                .then_with(|| b.mailbox_len.cmp(&a.mailbox_len))
                .then_with(|| b.memory_bytes.cmp(&a.memory_bytes))
                .then_with(|| b.execution_us.cmp(&a.execution_us))
        });
        out.truncate(limit);
        out
    }

    /// Refuse to register `grain_type` as a `kind` grain when it already names a grain of
    /// another kind: each kind activates its keys on its own, so one key would get two
    /// activations. Registering the same kind again replaces the type. The caller holds the
    /// returned guard only while it inserts the type: nothing that may call back into the
    /// host, such as a storage adapter or a replaced type's drop, runs under it.
    pub(crate) fn claim_type_kind(
        &self,
        grain_type: &Atom,
        kind: GrainKind,
    ) -> Result<MutexGuard<'_, ()>, GrainError> {
        let registering = self
            .registering
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let registered = if self
            .sync_types
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .contains_key(grain_type)
        {
            Some(GrainKind::Sync)
        } else {
            None
        };
        #[cfg(feature = "tokio")]
        let registered = registered.or_else(|| {
            self.async_types
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .contains_key(grain_type)
                .then_some(GrainKind::Async)
        });
        #[cfg(feature = "beam-core")]
        let registered =
            registered.or_else(|| self.beam.get_type(grain_type).map(|_| GrainKind::Beam));
        match registered {
            Some(other) if other != kind => Err(GrainError::RegistrationKindMismatch {
                grain_type: grain_type.clone(),
                registered: other.describe().to_owned(),
                requested: kind.describe().to_owned(),
            }),
            _ => Ok(registering),
        }
    }

    /// Register a synchronous [`SyncGrainSpec`] backed by `store`.
    ///
    /// # Errors
    ///
    /// Returns [`GrainError::MissingMergeHandler`] if `PartitionPolicy::Availability` is
    /// configured without [`SyncGrainSpec::MERGE`], [`GrainError::InvalidKey`] if
    /// `G::GRAIN_TYPE` is not a valid atom or already names a grain type of another kind
    /// (synchronous Rust, async Rust, or Erlang/Elixir), or the error `store` returns while
    /// listing the type's stored reminders.
    pub fn register_sync_grain<G: SyncGrainSpec>(
        self: &Arc<Self>,
        store: impl IntoGrainStore,
    ) -> Result<(), GrainError> {
        self.register_sync_grain_inner::<G>(store.into_grain_store(), None)
    }

    /// Register a synchronous [`SyncGrainSpec`] with per-registration typed configuration.
    ///
    /// # Errors
    ///
    /// Same as [`Self::register_sync_grain`].
    pub fn register_sync_grain_with<G: SyncGrainSpec, C: Send + Sync + 'static>(
        self: &Arc<Self>,
        store: impl IntoGrainStore,
        config: C,
    ) -> Result<(), GrainError> {
        self.register_sync_grain_inner::<G>(
            store.into_grain_store(),
            Some(Arc::new(config) as Arc<dyn std::any::Any + Send + Sync>),
        )
    }

    fn register_sync_grain_inner<G: SyncGrainSpec>(
        self: &Arc<Self>,
        store: Arc<dyn GrainStorageAdapter>,
        config: Option<Arc<dyn std::any::Any + Send + Sync>>,
    ) -> Result<(), GrainError> {
        if G::options().partition == PartitionPolicy::Availability && G::merge_fn().is_none() {
            return Err(GrainError::MissingMergeHandler);
        }
        let type_atom = Atom::from_utf8(G::GRAIN_TYPE.as_bytes())
            .map_err(|e| GrainError::InvalidKey(e.to_string()))?;
        let reminders = Self::stored_reminders(&type_atom, store.as_ref())?;
        let options = G::options();
        let (replaced, retires) = {
            let _registering = self.claim_type_kind(&type_atom, GrainKind::Sync)?;
            let mut types = write_lock(&self.sync_types);
            let old_reg = types.get(&type_atom).map(|old| old.registration());
            let has_config = config.is_some();
            let registration =
                TypeRegistration::new::<G>(self, options, store, has_config, old_reg);
            let retires = old_reg.is_some_and(|old| old.number != registration.number);
            let replaced = types.insert(
                type_atom.clone(),
                Arc::new(SyncTypeEntry::<G> {
                    registration,
                    config,
                    _marker: PhantomData,
                }),
            );
            // Return the old entry strictly outside the registry write lock
            // so user config destructors cannot deadlock the registry.
            (replaced, retires)
        };
        if retires {
            self.retire_superseded(&type_atom);
        }
        drop(replaced);
        self.schedule_stored_reminders(reminders);
        self.sync_cluster_lease_ttl();
        Ok(())
    }

    /// Retire what an earlier registration of `grain_type` started. Workers finish their
    /// running turns, and async Rust ones still starting stop at once. Each activation
    /// passivates to the store it runs on once its running turns finish, and its later
    /// requests go to a new activation. One that fails to passivate keeps serving, and the
    /// idle sweep tries again.
    pub(crate) fn retire_superseded(self: &Arc<Self>, grain_type: &Atom) {
        let of_type = |key: &GrainKey| key.grain_type == *grain_type;
        let current = self.rust_registration(grain_type);
        drop(self.sync_worker_pools.close_superseded(grain_type, current));
        #[cfg(feature = "tokio")]
        for worker in self
            .async_worker_pools
            .close_superseded(grain_type, current)
        {
            worker.mail.supersede();
        }
        #[cfg(feature = "beam-core")]
        self.retire_beam_workers(grain_type);
        let mut residents = self.slots.snapshot_residents();
        residents.retain(|(key, ..)| of_type(key));
        let sync = self.request_passivations(residents, 0, false);
        if !sync.is_empty() {
            self.spawn_blocking_io(move || run_sync_passivations(sync));
        }
    }

    /// The number of `grain_type`'s registration as a Rust grain.
    fn rust_registration(&self, grain_type: &Atom) -> Option<u64> {
        #[cfg(feature = "tokio")]
        if let Some(factory) = read_lock(&self.async_types).get(grain_type) {
            return Some(factory.registration().number);
        }
        read_lock(&self.sync_types)
            .get(grain_type)
            .map(|factory| factory.registration().number)
    }

    /// Whether `registration` is still how the type of the async grain `key` is registered.
    #[cfg(feature = "tokio")]
    fn is_current_async_type(&self, key: &GrainKey, registration: u64) -> bool {
        read_lock(&self.async_types)
            .get(&key.grain_type)
            .is_some_and(|factory| factory.registration().number == registration)
    }

    /// Construct a typed [`SyncGrainRef<G>`] for `id`.
    ///
    /// # Errors
    ///
    /// Returns [`GrainError::InvalidKey`] if `G::GRAIN_TYPE` is not a valid atom.
    pub fn sync_grain<G: SyncGrainSpec>(
        self: &Arc<Self>,
        id: &<G::Key as GrainId>::Ref<'_>,
    ) -> Result<SyncGrainRef<G>, GrainError> {
        let owned_id = <G::Key as GrainId>::from_lookup(id);
        let key = GrainKey::from_type_str(G::GRAIN_TYPE, owned_id.encode_grain_id())
            .map_err(|e| GrainError::InvalidKey(e.to_string()))?;
        Ok(SyncGrainRef {
            host: Arc::clone(self),
            key,
            _marker: PhantomData,
        })
    }

    /// Register an asynchronous [`GrainSpec`] backed by `store` (`feature = "tokio"`).
    ///
    /// # Errors
    ///
    /// Returns [`GrainError::MissingMergeHandler`] if `PartitionPolicy::Availability` is
    /// configured without [`GrainSpec::MERGE`], [`GrainError::InvalidKey`] if
    /// `G::GRAIN_TYPE` is not a valid atom or already names a grain type of another kind
    /// (synchronous Rust, async Rust, or Erlang/Elixir), or the error `store` returns while
    /// listing the type's stored reminders.
    #[cfg(feature = "tokio")]
    pub fn register_grain<G: GrainSpec>(
        self: &Arc<Self>,
        store: impl IntoGrainStore,
    ) -> Result<(), GrainError> {
        self.register_grain_inner::<G>(store.into_grain_store(), None)
    }

    /// Register an asynchronous [`GrainSpec`] with per-registration typed configuration
    /// (`feature = "tokio"`).
    ///
    /// # Errors
    ///
    /// Same as [`Self::register_grain`].
    #[cfg(feature = "tokio")]
    pub fn register_grain_with<G: GrainSpec, C: Send + Sync + 'static>(
        self: &Arc<Self>,
        store: impl IntoGrainStore,
        config: C,
    ) -> Result<(), GrainError> {
        self.register_grain_inner::<G>(
            store.into_grain_store(),
            Some(Arc::new(config) as Arc<dyn std::any::Any + Send + Sync>),
        )
    }

    #[cfg(feature = "tokio")]
    fn register_grain_inner<G: GrainSpec>(
        self: &Arc<Self>,
        store: Arc<dyn GrainStorageAdapter>,
        config: Option<Arc<dyn std::any::Any + Send + Sync>>,
    ) -> Result<(), GrainError> {
        if G::options().partition == PartitionPolicy::Availability && G::merge_fn().is_none() {
            return Err(GrainError::MissingMergeHandler);
        }
        let type_atom = Atom::from_utf8(G::GRAIN_TYPE.as_bytes())
            .map_err(|e| GrainError::InvalidKey(e.to_string()))?;
        let reminders = Self::stored_reminders(&type_atom, store.as_ref())?;
        let options = G::options();
        let (replaced, retires) = {
            let _registering = self.claim_type_kind(&type_atom, GrainKind::Async)?;
            let mut types = write_lock(&self.async_types);
            let old_reg = types.get(&type_atom).map(|old| old.registration());
            let has_config = config.is_some();
            let registration =
                TypeRegistration::new::<G>(self, options, store, has_config, old_reg);
            let retires = old_reg.is_some_and(|old| old.number != registration.number);
            let replaced = types.insert(
                type_atom.clone(),
                Arc::new(AsyncTypeEntry::<G> {
                    registration,
                    config,
                    _marker: PhantomData,
                }),
            );
            // Return the old entry strictly outside the registry write lock.
            (replaced, retires)
        };
        if retires {
            self.retire_superseded(&type_atom);
        }
        drop(replaced);
        self.schedule_stored_reminders(reminders);
        self.sync_cluster_lease_ttl();
        Ok(())
    }

    /// Construct a typed [`GrainRef<G>`] for `id` (`feature = "tokio"`).
    ///
    /// # Errors
    ///
    /// Returns [`GrainError::InvalidKey`] if `G::GRAIN_TYPE` is not a valid atom.
    #[cfg(feature = "tokio")]
    pub fn grain<G: GrainSpec>(
        self: &Arc<Self>,
        id: &<G::Key as GrainId>::Ref<'_>,
    ) -> Result<GrainRef<G>, GrainError> {
        let owned_id = <G::Key as GrainId>::from_lookup(id);
        let key = GrainKey::from_type_str(G::GRAIN_TYPE, owned_id.encode_grain_id())
            .map_err(|e| GrainError::InvalidKey(e.to_string()))?;
        Ok(GrainRef {
            host: Arc::clone(self),
            key,
            _marker: PhantomData,
        })
    }

    /// Merge the stored `PartitionPolicy::Availability` branches of a registered
    /// [`SyncGrainSpec`] into its main copy now, without Tokio.
    ///
    /// A main copy folds the stored branches in by itself whenever it activates, so this is
    /// only needed to merge into a main copy that is already running. Each stored branch is
    /// replayed to its final state and folded with [`SyncGrainSpec::MERGE`] into the live
    /// main copy, so updates the main copy has not yet saved are kept. Durable grains then
    /// persist the merged state as a fenced snapshot, and the merged branch records are
    /// deleted. A main copy that is not running is activated, which merges the branches.
    /// Returns the number of branches this request merged, which is `0` when activation
    /// merged them.
    ///
    /// A synchronous call cannot reach another node: on a host with cluster routing, use
    /// [`Self::reconcile_branches`] or [`Self::reconcile_branches_blocking`], which route the
    /// merge to the main copy wherever it runs.
    ///
    /// # Errors
    ///
    /// Returns [`GrainError`] if the grain type is unknown, lacks a `MERGE` handler, majority
    /// quorum is absent, or storage fails, and [`GrainError::ReconcileRefused`] when called
    /// from inside one of the same grain's turns or, on a host with cluster routing, when
    /// the main copy is not running on this node.
    pub fn reconcile_sync_branches(self: &Arc<Self>, key: &GrainKey) -> Result<usize, GrainError> {
        refuse_reconcile_from_own_turn(key)?;
        let factory = self
            .sync_types
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&key.grain_type)
            .cloned()
            .ok_or_else(|| unregistered(&key.grain_type))?;
        // In a cluster, activating the main copy here could fence the one running elsewhere
        // and drop its unsaved updates.
        let activate = !self.in_cluster();
        factory
            .reconcile_branches(self, key, activate)?
            .ok_or(GrainError::ReconcileRefused(
                ReconcileRefusal::MainCopyNotLocal,
            ))
    }

    /// Merge the stored `PartitionPolicy::Availability` branches of `key` into its main copy
    /// now (`feature = "tokio"`).
    ///
    /// A main copy folds the stored branches in by itself whenever it activates, and with
    /// cluster routing a node that wrote branches merges them into their running main copies
    /// once it is back in the majority, so this is only needed to merge at a chosen moment.
    /// Call it from any node: like a call, the request goes to the main copy wherever it
    /// runs, activating it if it is not running anywhere and returning once that activation
    /// has finished or failed. Each stored branch is replayed to its final state and folded
    /// with [`GrainSpec::MERGE`] (or [`SyncGrainSpec::MERGE`] for synchronous grains, and
    /// `merge/3` for Erlang and Elixir grains) into the main copy between its turns, so
    /// updates it has not yet saved are kept. Durable grains then persist the merged state as
    /// a fenced snapshot, and the merged branch records are deleted. A failed merge leaves the
    /// main copy's state and the stored branches as they were. Returns the number of branches
    /// this request merged, which is `0` when an activation or a heal merged them first.
    ///
    /// # Errors
    ///
    /// Returns [`GrainError`] if the grain type is unknown, lacks a `MERGE` handler, majority
    /// quorum is absent, the request cannot reach the main copy, the merge fails, or storage
    /// fails, and [`GrainError::ReconcileRefused`] when called from inside one of the same
    /// grain's turns.
    #[cfg(feature = "tokio")]
    pub async fn reconcile_branches(self: &Arc<Self>, key: &GrainKey) -> Result<usize, GrainError> {
        refuse_reconcile_from_own_turn(key)?;
        #[cfg(feature = "cluster")]
        {
            let maybe_cs = self
                .cluster_state
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            if let Some(cs) = maybe_cs {
                let reply = self
                    .dispatch_clustered_async_call(&cs, key, RoutedOp::Merge { activate: true })
                    .await?;
                let merged: u64 = decode_grain_bytes(&reply)?;
                return Ok(merged as usize);
            }
        }
        self.merge_on_this_node(key, true)
            .await?
            .ok_or(GrainError::GrainNotFound)
    }

    /// Merges the stored branches of `key` into its main copy on this node, activating the
    /// main copy here when `activate` is set. `None` when the main copy is not running here,
    /// or its type is not registered here, and `activate` is not set.
    #[cfg(feature = "tokio")]
    async fn merge_on_this_node(
        self: &Arc<Self>,
        key: &GrainKey,
        activate: bool,
    ) -> Result<Option<usize>, GrainError> {
        let async_factory = self
            .async_types
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&key.grain_type)
            .cloned();
        if let Some(factory) = async_factory {
            return factory
                .reconcile_branches(Arc::clone(self), key.clone(), activate)
                .await;
        }
        let sync_factory = self
            .sync_types
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&key.grain_type)
            .cloned();
        if let Some(factory) = sync_factory {
            return factory.reconcile_branches(self, key, activate);
        }
        #[cfg(feature = "beam-core")]
        if self.beam.get_type(&key.grain_type).is_some() {
            return self.merge_beam_on_this_node(key, activate).await;
        }
        // A type this node does not host may still run on another node.
        if activate {
            Err(GrainError::GrainNotFound)
        } else {
            Ok(None)
        }
    }

    /// An Erlang or Elixir grain's main copy merges the stored branches between turns, like
    /// a call that runs after the turns admitted before it. One that is still starting merges
    /// once it has started, which merges the branches stored by then. Answers with the number
    /// this request merged, or the error that stopped the main copy or failed the merge. A
    /// main copy whose process exits is retired at once, which answers its merges, and when
    /// `activate` is set the merge goes to a new activation.
    #[cfg(all(feature = "beam-core", feature = "tokio"))]
    async fn merge_beam_on_this_node(
        self: &Arc<Self>,
        key: &GrainKey,
        activate: bool,
    ) -> Result<Option<usize>, GrainError> {
        if !self.quorum.has_quorum() {
            return Err(GrainError::MinorityPartition);
        }
        let mut attempt = 1;
        loop {
            let resident = self.slots.lookup_resident(key).and_then(|(_, h)| match h {
                ResidentHandle::Beam(a)
                    if a.branch.is_none() && a.owns_grain() && self.beam_actor_runs(&a) =>
                {
                    Some(a)
                }
                _ => None,
            });
            let actor = match resident {
                Some(actor) => actor,
                None if activate => self.resolve_or_activate_beam_async(key).await?,
                None => return Ok(None),
            };
            if actor.branch.is_some() {
                return Err(GrainError::MinorityPartition);
            }
            let (done, merged) = ReplyResponder::new_async();
            self.enqueue_envelope_to_beam_actor(
                &actor,
                GrainEnvelope::MergeBranches {
                    branches: Vec::new(),
                    done,
                    activate,
                },
            );
            // A main copy whose process exits answers the merge as it is retired.
            let reply = merged.await.unwrap_or(Err(GrainError::GrainNotFound));
            match reply {
                // It stopped before it merged: leave the grain to the caller's routing, or
                // merge into the activation that replaces it.
                Err(GrainError::GrainNotFound) if !activate => return Ok(None),
                Err(GrainError::GrainNotFound) if attempt < RECONCILE_ATTEMPTS => attempt += 1,
                reply => {
                    let merged: u64 = decode_grain_bytes(&reply?)?;
                    return Ok(Some(merged as usize));
                }
            }
        }
    }

    /// Blocking twin of [`Self::reconcile_branches`] (`feature = "tokio"`).
    ///
    /// # Errors
    ///
    /// Returns [`GrainError`] as [`Self::reconcile_branches`] does, and
    /// [`GrainError::HandoffFailed`] when called from inside a current-thread Tokio runtime,
    /// which has no other thread to run the reconciliation while this one blocks: await
    /// [`Self::reconcile_branches`] there instead.
    #[cfg(feature = "tokio")]
    pub fn reconcile_branches_blocking(
        self: &Arc<Self>,
        key: &GrainKey,
    ) -> Result<usize, GrainError> {
        // Before entering the runtime: a grain's own turn would wait on itself.
        refuse_reconcile_from_own_turn(key)?;
        let th = self
            .tokio_handle
            .get()
            .cloned()
            .or_else(|| tokio::runtime::Handle::try_current().ok())
            .ok_or_else(|| GrainError::HandoffFailed("tokio runtime handle unavailable".into()))?;
        let fut = self.reconcile_branches(key);
        match tokio::runtime::Handle::try_current().map(|h| h.runtime_flavor()) {
            Ok(tokio::runtime::RuntimeFlavor::MultiThread) => {
                tokio::task::block_in_place(|| th.block_on(fut))
            }
            Ok(_) => Err(GrainError::HandoffFailed(
                "reconcile_branches_blocking cannot block a current-thread Tokio runtime; \
                 await reconcile_branches instead"
                    .into(),
            )),
            Err(_) => th.block_on(fut),
        }
    }

    #[cfg(feature = "beam-core")]
    pub(crate) fn check_local_turn_mode_pub(
        &self,
        key: &GrainKey,
        policy: PartitionPolicy,
        schema: u32,
        now_ms: u64,
    ) -> Result<LocalTurnMode, GrainError> {
        self.check_local_turn_mode(key, policy, schema, now_ms)
    }

    /// Admit a turn of `key` on the side of a partition this node is on now. In the minority
    /// this may start the key's branch, which reads the store.
    fn check_local_turn_mode(
        &self,
        key: &GrainKey,
        policy: PartitionPolicy,
        schema: u32,
        now_ms: u64,
    ) -> Result<LocalTurnMode, GrainError> {
        Ok(match self.minority_generation(key, policy, now_ms)? {
            None => LocalTurnMode::Primary,
            Some(partition_gen) => {
                let fence = self
                    .store_for_grain_type(&key.grain_type)
                    .current_epoch(key)
                    .unwrap_or(0);
                self.local_branch_mode(key, partition_gen, fence, schema, now_ms)
            }
        })
    }

    /// [`Self::check_local_turn_mode`] that reads a blocking `store` off the polling thread.
    #[cfg(feature = "tokio")]
    async fn check_local_turn_mode_async(
        &self,
        store: &Arc<dyn GrainStorageAdapter>,
        key: &GrainKey,
        policy: PartitionPolicy,
        schema: u32,
    ) -> Result<LocalTurnMode, GrainError> {
        let mut generation = self.minority_generation(key, policy, current_epoch_ms())?;
        while let Some(partition_gen) = generation {
            let key_for_io = key.clone();
            let fence = self
                .storage_exec
                .run_async(store, move |s| Ok(s.current_epoch(&key_for_io)?))
                .await
                .unwrap_or(0);
            // The partition may have healed or split again during the read. A purge between
            // two partitions moves the fence, so a new partition needs a new read.
            let now_ms = current_epoch_ms();
            generation = self.minority_generation(key, policy, now_ms)?;
            if generation == Some(partition_gen) {
                return Ok(self.local_branch_mode(key, partition_gen, fence, schema, now_ms));
            }
        }
        Ok(LocalTurnMode::Primary)
    }

    /// The generation of the partition that leaves this node in the minority for a turn of
    /// `key`, or `None` in the majority. Reads no storage.
    pub(crate) fn minority_generation(
        &self,
        key: &GrainKey,
        policy: PartitionPolicy,
        now_ms: u64,
    ) -> Result<Option<u64>, GrainError> {
        #[cfg(all(feature = "cluster", feature = "tokio"))]
        if let Some(cs) = self.cluster_host_state() {
            return Ok(match cs.coord.check_turn_admission(key, policy, now_ms)? {
                TurnExecutionMode::Primary => None,
                TurnExecutionMode::MinorityBranch => Some(cs.coord.partition_generation()),
            });
        }
        #[cfg(not(all(feature = "cluster", feature = "tokio")))]
        let _ = key;
        match policy {
            PartitionPolicy::Consistency { .. } => {
                self.quorum.check_policy(policy, now_ms)?;
                Ok(None)
            }
            PartitionPolicy::Availability => Ok((!self.quorum.has_quorum()).then_some(0)),
        }
    }

    /// The branch `key`'s turns run on during partition `partition_gen`, started from the
    /// store's `fence` if there is none yet.
    fn local_branch_mode(
        &self,
        key: &GrainKey,
        partition_gen: u64,
        fence: u64,
        schema: u32,
        now_ms: u64,
    ) -> LocalTurnMode {
        let resident = self
            .slots
            .lookup_resident(key)
            .map_or(0, |(epoch, _)| epoch.as_u64());
        LocalTurnMode::MinorityBranch(self.slots.ensure_branch(
            key,
            partition_gen,
            fence.max(resident),
            schema,
            now_ms,
            self.node_name_str(),
            self.local_creation(),
            || self.bump_seq(),
        ))
    }

    /// Stops treating `branch_id` as `key`'s current branch on this node. A later branch
    /// of the same key is left alone.
    fn clear_local_branch(&self, key: &GrainKey, branch_id: BranchId) {
        self.slots.clear_branch(key, branch_id);
    }

    /// Forgets every branch of `key` this node tracks, after a purge.
    fn forget_local_branch(&self, key: &GrainKey) {
        self.slots.forget_branch(key);
        #[cfg(all(feature = "cluster", feature = "tokio"))]
        if let Some(cs) = self.cluster_host_state() {
            cs.heal_merges
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .forget(key);
        }
    }

    /// Extend and store the record of `key`'s branch `branch_id`: the cached record while
    /// `branch_id` is the key's current branch here, else the stored one, else a new record.
    /// Only the current branch is cached, so a retired branch's late turn never touches a
    /// later branch's record, and the cache takes the record only once the store has it.
    /// The current branch's write lock orders its concurrent turns.
    fn write_branch_record(
        &self,
        store: &dyn GrainStorageAdapter,
        key: &GrainKey,
        branch_id: BranchId,
        now_ms: u64,
        update: impl FnOnce(&mut BranchRecord),
    ) -> Result<(), GrainError> {
        let writes = self
            .slots
            .get_branch_write_context(key, branch_id)
            .map(|(w, _)| w);
        let _ordered = writes
            .as_ref()
            .map(|w| w.lock().unwrap_or_else(PoisonError::into_inner));
        // Read the cache again under the write lock: an earlier turn may have extended it.
        let cached = self
            .slots
            .get_branch_write_context(key, branch_id)
            .map(|(_, record)| record);
        let mut record = match cached {
            Some(record) => record,
            None => store
                .list_branches(key)?
                .into_iter()
                .find(|b| b.branch_id == branch_id)
                .unwrap_or_else(|| BranchRecord {
                    branch_id,
                    origin_epoch: store.current_epoch(key).unwrap_or(0),
                    schema: 0,
                    snapshot: None,
                    journal_entries: Vec::new(),
                    meta: BranchMeta {
                        branch_id,
                        created_epoch_ms: now_ms,
                        node_name: self.node_name_str(),
                        creation: self.local_creation(),
                    },
                }),
        };
        update(&mut record);
        let stored = store.put_branch(key, &record);
        #[cfg(all(feature = "cluster", feature = "tokio"))]
        if stored.is_ok()
            && let Some(cs) = self.cluster_host_state()
        {
            cs.heal_merges
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .note_branch(key);
        }
        if stored.is_ok() {
            self.slots.update_cached_branch(key, record);
        }
        if stored == Err(StorageError::BranchSealed) {
            // A branch already merged into the main copy is sealed: the key's next
            // partition starts a new branch.
            self.clear_local_branch(key, branch_id);
            self.retire_branch_resident(key, branch_id);
        }
        Ok(stored?)
    }

    #[cfg(feature = "beam-core")]
    pub(crate) fn clear_local_branch_pub(&self, key: &GrainKey, branch_id: BranchId) {
        self.clear_local_branch(key, branch_id);
    }

    #[allow(clippy::too_many_arguments)]
    fn persist_minority_branch_snapshot(
        &self,
        store: &dyn GrainStorageAdapter,
        key: &GrainKey,
        branch_id: BranchId,
        schema: u32,
        state_bytes: Vec<u8>,
        dedup_entries: Vec<DedupEntry>,
        now_ms: u64,
    ) -> Result<(), GrainError> {
        self.persist_minority_branch_snapshot_with_kind(
            store,
            key,
            branch_id,
            schema,
            SnapshotPayloadKind::PortableEtf,
            state_bytes,
            dedup_entries,
            now_ms,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn persist_minority_branch_snapshot_with_kind(
        &self,
        store: &dyn GrainStorageAdapter,
        key: &GrainKey,
        branch_id: BranchId,
        schema: u32,
        payload_kind: SnapshotPayloadKind,
        state_bytes: Vec<u8>,
        dedup_entries: Vec<DedupEntry>,
        now_ms: u64,
    ) -> Result<(), GrainError> {
        self.write_branch_record(store, key, branch_id, now_ms, |entry| {
            entry.schema = schema;
            let seq = entry
                .journal_entries
                .last()
                .map_or(0, JournalRecord::turn_seq);
            entry.snapshot = Some(SnapshotRecord {
                epoch: 0,
                last_turn_seq: seq,
                schema,
                payload_kind,
                bytes: state_bytes,
                dedup_entries,
            });
        })
    }

    /// Takes the activation serving branch `branch_id` of `key` out of `GrainSlotTable`, so
    /// the next turn for `key` starts a fresh activation. The removed activation drops after
    /// the shard lock is released.
    fn retire_branch_resident(&self, key: &GrainKey, branch_id: BranchId) {
        let _removed = self.slots.remove_resident_if(
            key,
            |_, handle| handle.branch() == Some(branch_id),
            |epoch| Ok(PassivationOutcome::Evicted { epoch }),
        );
    }

    #[allow(clippy::too_many_arguments, clippy::type_complexity)]
    fn commit_minority_branch_turn(
        &self,
        store: &dyn GrainStorageAdapter,
        key: &GrainKey,
        branch_id: BranchId,
        schema: u32,
        state_bytes: Vec<u8>,
        dedup_entries: Vec<DedupEntry>,
        journal_turn: Option<(
            JournalTurnKind,
            Option<RequestId>,
            Vec<u8>,
            Vec<Vec<u8>>,
            Vec<u8>,
        )>,
        now_ms: u64,
    ) -> Result<(), GrainError> {
        self.commit_minority_branch_turn_with_kind(
            store,
            key,
            branch_id,
            schema,
            SnapshotPayloadKind::PortableEtf,
            state_bytes,
            dedup_entries,
            journal_turn,
            now_ms,
        )
    }

    #[allow(clippy::too_many_arguments, clippy::type_complexity)]
    pub(crate) fn commit_minority_branch_turn_with_kind(
        &self,
        store: &dyn GrainStorageAdapter,
        key: &GrainKey,
        branch_id: BranchId,
        schema: u32,
        payload_kind: SnapshotPayloadKind,
        state_bytes: Vec<u8>,
        dedup_entries: Vec<DedupEntry>,
        journal_turn: Option<(
            JournalTurnKind,
            Option<RequestId>,
            Vec<u8>,
            Vec<Vec<u8>>,
            Vec<u8>,
        )>,
        now_ms: u64,
    ) -> Result<(), GrainError> {
        if let Some((_, _, _, effects, _)) = &journal_turn
            && let Some(last) = effects.len().checked_sub(1)
        {
            checked_effect_ordinal(last)?;
        }
        self.write_branch_record(store, key, branch_id, now_ms, |entry| {
            entry.schema = schema;
            let prev_seq = entry
                .journal_entries
                .last()
                .map_or(0, JournalRecord::turn_seq);
            let next_seq = if let Some((kind, req_id, payload, effects, reply_bytes)) = journal_turn
            {
                let turn_seq = prev_seq.saturating_add(1);
                entry.journal_entries.push(JournalRecord::TurnStart {
                    turn_seq,
                    schema,
                    request_id: req_id,
                    kind,
                    payload,
                });
                for (effect_idx, eff) in (0..).zip(effects) {
                    entry.journal_entries.push(JournalRecord::EffectCompletion {
                        turn_seq,
                        effect_idx,
                        result_bytes: eff,
                    });
                }
                entry.journal_entries.push(JournalRecord::TurnCommit {
                    turn_seq,
                    reply_bytes,
                });
                turn_seq
            } else {
                prev_seq
            };
            entry.snapshot = Some(SnapshotRecord {
                epoch: 0,
                last_turn_seq: next_seq,
                schema,
                payload_kind,
                bytes: state_bytes,
                dedup_entries,
            });
        })
    }

    /// The reminders `store` holds for `grain_type`. Registration reads them before it
    /// publishes the type and schedules them after, so a due reminder always finds its type.
    pub(crate) fn stored_reminders(
        grain_type: &Atom,
        store: &dyn GrainStorageAdapter,
    ) -> Result<Vec<(GrainKey, ReminderRecord)>, GrainError> {
        let mut items = store.list_shard_reminders(0, 1)?;
        items.retain(|(key, _)| &key.grain_type == grain_type);
        Ok(items)
    }

    /// Returns `true` when this node should own durable reminder timers for `key`.
    ///
    /// Standalone hosts own all reminders locally. Clustered hosts own a key's reminder timers
    /// only when the grain is currently resident on this node or this node is the current
    /// consistent-hash ring primary for `key` (preventing N-node simultaneous wake/fence wars).
    pub(crate) fn should_host_reminder_locally(&self, key: &GrainKey) -> bool {
        #[cfg(all(feature = "cluster", feature = "tokio"))]
        if let Some(cs) = self.cluster_host_state() {
            if self.slots.is_live_resident(key) || self.slots.is_moving_in(key) {
                return true;
            }
            if self.slots.is_migrating_out_or_moved(key) {
                return false;
            }
            if cs
                .handoff_hints
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .contains_key(key)
            {
                return false;
            }
            let ring = cs.coord.current_ring();
            let local_member = cs.coord.local_member();
            if let Some(cached) = self.directory.lookup(key)
                && cached.node_slot != local_member.node_slot
                && ring.member_at(cached.node_slot, cached.creation).is_some()
            {
                return false;
            }
            return ring
                .owner_for(key)
                .is_some_and(|member| member.node == local_member.node);
        }
        #[cfg(not(all(feature = "cluster", feature = "tokio")))]
        let _ = key;
        true
    }

    pub(crate) fn schedule_stored_reminders(&self, reminders: Vec<(GrainKey, ReminderRecord)>) {
        let filtered: Vec<(GrainKey, ReminderRecord)> = reminders
            .into_iter()
            .filter(|(key, _)| self.should_host_reminder_locally(key))
            .collect();
        let mut sched = self
            .reminders
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        // A stored reminder does not record the activation that set it, so it is scheduled
        // under the first activation epoch: a live activation scheduling it again replaces it.
        for (key, rem) in filtered {
            sched.schedule_local(key, GrainEpoch(1), rem);
        }
    }

    /// Reconcile local reminder timers against current cluster ring ownership:
    /// drop timers for keys this node no longer owns, and arm stored reminders for keys
    /// whose ownership moved to this node.
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    pub(crate) fn reconcile_clustered_reminders(&self) {
        let keys_to_drop: Vec<GrainKey> = {
            let mut sched = self
                .reminders
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let mut kept_check = Vec::new();
            // Collect keys via retain_keys without holding reminders lock while checking slots/cluster
            sched.retain_keys(|k| {
                kept_check.push(k.clone());
                true
            });
            kept_check
                .into_iter()
                .filter(|k| !self.should_host_reminder_locally(k))
                .collect()
        };
        if !keys_to_drop.is_empty() {
            let mut sched = self
                .reminders
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            for key in &keys_to_drop {
                sched.clear_for_key(key);
            }
        }

        let mut stores: Vec<(Atom, Arc<dyn GrainStorageAdapter>)> = Vec::new();
        {
            let map = self
                .sync_types
                .read()
                .unwrap_or_else(PoisonError::into_inner);
            for (gt, f) in map.iter() {
                stores.push((gt.clone(), Arc::clone(f.store())));
            }
        }
        {
            let map = self
                .async_types
                .read()
                .unwrap_or_else(PoisonError::into_inner);
            for (gt, f) in map.iter() {
                stores.push((gt.clone(), Arc::clone(f.store())));
            }
        }
        #[cfg(feature = "beam-core")]
        {
            for (gt, store) in self.beam.registered_type_stores() {
                stores.push((gt, store));
            }
        }
        for (gt, store) in stores {
            if let Ok(reminders) = Self::stored_reminders(&gt, store.as_ref()) {
                self.schedule_stored_reminders(reminders);
            }
        }
    }

    /// Orders the storage writes of `key`'s reminders. It is taken on the thread that does
    /// the storage I/O, before and never while holding `self.reminders`.
    fn reminder_io_stripe(&self, key: &GrainKey) -> MutexGuard<'_, ()> {
        lock(&self.reminder_io_stripes[key.shard_index(REMINDER_IO_STRIPES)].0)
    }

    /// The epoch an activation at `epoch` writes `key`'s reminders under. Stateless workers
    /// own no grain, so none supersedes another: they write under the current fence.
    fn reminder_epoch(
        store: &dyn GrainStorageAdapter,
        key: &GrainKey,
        options: GrainOptions,
        epoch: GrainEpoch,
    ) -> Result<GrainEpoch, StorageError> {
        match (options.durability, options.activation) {
            (DurabilityMode::None, ActivationMode::StatelessWorker { .. }) => {
                Ok(GrainEpoch(store.current_epoch(key)?.max(1)))
            }
            _ => Ok(epoch),
        }
    }

    /// Make sure the store's fence is at the `epoch` of a grain without durability. Only a
    /// stateless worker starts without it. A grain that was superseded is refused here.
    fn claim_reminder_fence(
        store: &dyn GrainStorageAdapter,
        key: &GrainKey,
        options: GrainOptions,
        epoch: GrainEpoch,
    ) -> Result<(), StorageError> {
        match options.durability {
            DurabilityMode::None => store.claim_fence(key, epoch.as_u64()),
            DurabilityMode::Snapshot | DurabilityMode::Journal => Ok(()),
        }
    }

    /// Store and arm a reminder for the activation of `key` at `epoch`, which runs with
    /// `options`.
    pub(crate) fn register_reminder(
        &self,
        store: &dyn GrainStorageAdapter,
        key: GrainKey,
        options: GrainOptions,
        epoch: GrainEpoch,
        reminder: ReminderRecord,
    ) -> Result<(), GrainError> {
        let _ordered = self.reminder_io_stripe(&key);
        let epoch = Self::reminder_epoch(store, &key, options, epoch)?;
        Self::claim_reminder_fence(store, &key, options, epoch)?;
        store.put_reminder(&key, epoch.as_u64(), &reminder)?;
        self.schedule_reminder_local(key, epoch, reminder);
        Ok(())
    }

    pub(crate) fn schedule_reminder_local(
        &self,
        key: GrainKey,
        epoch: GrainEpoch,
        reminder: ReminderRecord,
    ) {
        lock(&self.reminders).schedule_local(key, epoch, reminder);
    }

    /// Acknowledge one dispatch of a reminder for the activation of `key` at `epoch`.
    pub(crate) fn ack_reminder(
        &self,
        store: &dyn GrainStorageAdapter,
        key: &GrainKey,
        options: GrainOptions,
        epoch: GrainEpoch,
        (id, lease): ReminderDispatch,
    ) -> Result<(), GrainError> {
        let _ordered = self.reminder_io_stripe(key);
        // A failed read of the fence settles the claim like a failed write, so it is retried.
        let (epoch, read) = match Self::reminder_epoch(store, key, options, epoch) {
            Ok(epoch) => (epoch, Ok(())),
            Err(err) => (epoch, Err(err)),
        };
        // The claim checks the whole lease before anything is written, and the scheduler is
        // unlocked during the write.
        let prepared = lock(&self.reminders).prepare_ack(key, epoch, id, lease)?;
        let written = read
            .and_then(|()| Self::claim_reminder_fence(store, key, options, epoch))
            .and_then(|()| prepared.write(store));
        lock(&self.reminders).commit_ack(prepared, written)
    }

    /// Cancel a reminder for the activation of `key` at `epoch`, and journal the result with
    /// the deletion when there is a `receipt` for it.
    pub(crate) fn cancel_reminder(
        &self,
        store: &dyn GrainStorageAdapter,
        key: &GrainKey,
        options: GrainOptions,
        epoch: GrainEpoch,
        id: ReminderId,
        receipt: Option<&CancelReceipt<'_>>,
    ) -> Result<bool, GrainError> {
        let _ordered = self.reminder_io_stripe(key);
        let epoch = Self::reminder_epoch(store, key, options, epoch)?;
        Self::claim_reminder_fence(store, key, options, epoch)?;
        let tracked = lock(&self.reminders).tracks(key, epoch, id);
        let stored = match receipt {
            Some(receipt) => {
                let receipt = |stored| receipt(tracked || stored);
                store.cancel_reminder(key, epoch.as_u64(), id, Some(&receipt))?
            }
            None => store.cancel_reminder(key, epoch.as_u64(), id, None)?,
        };
        lock(&self.reminders).commit_cancel(key, epoch, id);
        Ok(tracked || stored)
    }

    /// Disarm a reminder whose journaled cancellation a resumed turn replays: the
    /// activation that stored it may have stopped before it heard.
    pub(crate) fn forget_cancelled_reminder(
        &self,
        key: &GrainKey,
        epoch: GrainEpoch,
        id: ReminderId,
    ) {
        lock(&self.reminders).forget_cancelled(key, epoch, id);
    }

    /// [`Self::cancel_reminder`] as the operation of a Rust grain's `live` effect.
    fn cancel_reminder_effect(
        &self,
        store: &dyn GrainStorageAdapter,
        key: &GrainKey,
        options: GrainOptions,
        epoch: GrainEpoch,
        id: ReminderId,
        live: Option<&mut OwnedLiveEffectGuard>,
    ) -> Result<bool, GrainError> {
        let cancel = |receipt: Option<&CancelReceipt<'_>>| {
            self.cancel_reminder(store, key, options, epoch, id, receipt)
        };
        let Some(live) = live else {
            return cancel(None);
        };
        let [absent, removed] = [encode_grain_bytes(&false)?, encode_grain_bytes(&true)?];
        live.cancel_reminder([&absent, &removed], cancel)
    }

    /// Hold `store`'s fence for a grain that moves here, before it starts, and return the
    /// epoch it runs at. The source has moved a durable grain's fence to the `offered` epoch,
    /// so in any other place it is a later activation's, or `store` is not the source's. The
    /// nodes need not share the store of a grain without durability: one already at `offered`
    /// gives the grain its next fence. An error fails the move.
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    fn fence_moved(
        store: &dyn GrainStorageAdapter,
        key: &GrainKey,
        options: GrainOptions,
        offered: GrainEpoch,
    ) -> Result<GrainEpoch, GrainError> {
        let current_epoch = store.current_epoch(key)?;
        let attempted_epoch = offered.as_u64();
        if options.durability != DurabilityMode::None {
            if current_epoch == attempted_epoch {
                return Ok(offered);
            }
            return Err(GrainError::StaleEpoch(StaleEpoch {
                attempted_epoch,
                current_epoch,
            }));
        }
        if current_epoch >= attempted_epoch {
            let fenced = store.fence_bump_and_load(key, attempted_epoch)?;
            return Ok(GrainEpoch(fenced.epoch));
        }
        Self::claim_reminder_fence(store, key, options, offered)?;
        Ok(offered)
    }

    fn record_passivation(&self, key: &GrainKey, epoch: GrainEpoch) {
        self.directory.invalidate_if_epoch_at_most(key, epoch);
        self.total_passivations.fetch_add(1, Ordering::AcqRel);
    }

    #[cfg(feature = "beam-core")]
    pub(crate) fn record_passivation_pub(&self, key: &GrainKey, epoch: GrainEpoch) {
        self.record_passivation(key, epoch);
    }

    fn record_stale_epoch_kill(&self, key: &GrainKey, epoch: GrainEpoch) {
        self.directory.invalidate_if_epoch_at_most(key, epoch);
        self.stale_epoch_kills.fetch_add(1, Ordering::AcqRel);
    }

    /// Count the eviction of `key`'s activation at `epoch` if a fence was the `reason`.
    #[cfg(feature = "tokio")]
    fn record_eviction(&self, key: &GrainKey, epoch: GrainEpoch, reason: &GrainError) {
        if matches!(
            reason,
            GrainError::StaleEpoch(_) | GrainError::MinorityPartition | GrainError::LeaseExpired
        ) {
            self.record_stale_epoch_kill(key, epoch);
        }
    }

    #[cfg(feature = "beam-core")]
    pub(crate) fn record_stale_epoch_kill_pub(&self, key: &GrainKey, epoch: GrainEpoch) {
        self.record_stale_epoch_kill(key, epoch);
    }

    /// Whether the activation of `key` for branch `branch_id` should retire: this node is
    /// back in the majority, or a later partition started a new branch. Its turns are
    /// already stored in its branch record, which reconciliation merges into the main copy.
    pub(crate) fn branch_outdated(
        &self,
        key: &GrainKey,
        options: GrainOptions,
        branch_id: BranchId,
    ) -> bool {
        self.minority_generation(key, options.partition, current_epoch_ms())
            .is_ok_and(|generation| match generation {
                None => true,
                Some(generation) => !self.slots.is_current_branch(key, generation, branch_id),
            })
    }

    /// The local BEAM resident of `key`, retiring a minority-branch activation whose node is
    /// back in the majority so the caller routes to the main copy instead.
    #[cfg(all(feature = "beam-core", feature = "cluster", feature = "tokio"))]
    fn local_beam_resident(
        self: &Arc<Self>,
        key: &GrainKey,
        options: GrainOptions,
    ) -> Option<Arc<crate::grain_beam::BeamGrainActor>> {
        let actor = match self.slots.lookup_resident(key) {
            Some((_, ResidentHandle::Beam(actor))) => actor,
            _ => return None,
        };
        if actor
            .branch
            .is_some_and(|id| self.branch_outdated(key, options, id))
        {
            self.retire_healed_beam_branch(&actor);
            return None;
        }
        Some(actor)
    }

    /// The local resident of `key`, retiring a minority-branch activation whose node is
    /// back in the majority so the caller routes to the main copy instead.
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    fn local_async_resident(
        &self,
        key: &GrainKey,
        options: GrainOptions,
    ) -> Option<AsyncGrainHandle> {
        let handle = match self.slots.lookup_resident(key) {
            Some((_, ResidentHandle::Async(handle))) if !handle.mail.is_closed() => handle,
            _ => return None,
        };
        if let Some(branch_id) = handle.branch
            && self.branch_outdated(key, options, branch_id)
        {
            // The branch activation finishes the turns it accepted, then stops once its
            // last sender is gone; new work goes to the main copy.
            let _ = self.slots.remove_resident_if(
                key,
                |_, h| match h {
                    ResidentHandle::Async(cur) => cur.activation == handle.activation,
                    _ => false,
                },
                |epoch| Ok(PassivationOutcome::Evicted { epoch }),
            );
            self.clear_local_branch(key, branch_id);
            return None;
        }
        Some(handle)
    }

    /// Whether this host routes grains across a cluster. A synchronous reconciliation there
    /// merges only into a main copy already running on this node: activating one here could
    /// fence the copy running on another node and drop its unsaved state.
    fn in_cluster(&self) -> bool {
        #[cfg(all(feature = "cluster", feature = "tokio"))]
        {
            self.cluster_state
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .is_some()
        }
        #[cfg(not(all(feature = "cluster", feature = "tokio")))]
        {
            false
        }
    }

    /// Removes `key`'s resident if it is the activation at `identity`. Branch activations
    /// all use epoch 1, so only the activation itself tells an older one from a newer one.
    /// Settles passivation waiters with the given `settlement`.
    fn remove_sync_resident(
        &self,
        key: &GrainKey,
        epoch: GrainEpoch,
        identity: *const (),
        settlement: impl FnOnce(GrainEpoch) -> slot_table::PassivationResult,
    ) {
        self.directory.invalidate_if_epoch_at_most(key, epoch);
        let removed = self.slots.remove_resident_if(
            key,
            |_, h| {
                matches!(h, ResidentHandle::Sync { driver } if Arc::as_ptr(driver).cast() == identity)
            },
            settlement,
        );
        drop(removed);
    }

    #[cfg(feature = "tokio")]
    /// Removes `key`'s resident if it is the activation numbered `activation`.
    /// Settles passivation waiters with the given `settlement`.
    fn remove_async_resident(
        &self,
        key: &GrainKey,
        epoch: GrainEpoch,
        activation: u64,
        settlement: impl FnOnce(GrainEpoch) -> slot_table::PassivationResult,
    ) {
        self.directory.invalidate_if_epoch_at_most(key, epoch);
        let _ = self.slots.remove_resident_if(
            key,
            |_, h| match h {
                ResidentHandle::Async(handle) => handle.activation == activation,
                _ => false,
            },
            settlement,
        );
    }

    /// Claim `key` for the successor of its resident, the activation numbered `activation`.
    #[cfg(feature = "tokio")]
    fn succeed_async_resident(
        &self,
        key: &GrainKey,
        activation: u64,
        settlement: impl FnOnce(GrainEpoch) -> slot_table::PassivationResult,
    ) -> Option<SlotActivationClaim> {
        self.slots.succeed_resident(
            key,
            |_, h| match h {
                ResidentHandle::Async(handle) => handle.activation == activation,
                _ => false,
            },
            settlement,
        )
    }

    /// The factory `key`'s type is registered with and, for a stateless type, `key`'s worker
    /// pool. `registered` gives the factory's activation mode and registration number. The
    /// pool is that registration's own, and is found with the registry locked: registering
    /// the type again then closes it.
    pub(crate) fn factory_and_pool<F: Clone, W: Clone>(
        &self,
        types: &RwLock<HashMap<Atom, F>>,
        pools: &WorkerPools<W>,
        key: &GrainKey,
        registered: impl Fn(&F) -> (ActivationMode, u64),
    ) -> Result<(F, KeyPool<W>), GrainError> {
        let types = read_lock(types);
        if self.is_stopped() {
            return Err(GrainError::GrainNotFound);
        }
        let factory = types
            .get(&key.grain_type)
            .ok_or_else(|| unregistered(&key.grain_type))?;
        let pool = match registered(factory) {
            (ActivationMode::StatelessWorker { max_local_workers }, registration) => {
                Some(pools.pool(key, registration, max_local_workers))
            }
            (ActivationMode::Single { .. }, _) => None,
        };
        Ok((factory.clone(), pool))
    }

    /// Prepare the activation `claim` is for: take a permit and a PID, then fence and load
    /// the grain's record, or find its branch in a minority partition. Nothing here holds a
    /// registry, directory or slot lock, so the storage adapter may call back into this host.
    /// `reserve` runs before the directory or the store is touched.
    pub(crate) fn provision_activation<P>(
        &self,
        key: &GrainKey,
        options: GrainOptions,
        store: &dyn GrainStorageAdapter,
        claim: SlotActivationClaim,
        reserve: impl FnOnce() -> Result<P, GrainError>,
    ) -> Result<ProvisionedActivation<P>, GrainError> {
        if self.is_stopped() {
            return Err(GrainError::GrainNotFound);
        }
        let permit = self
            .semaphore
            .try_acquire_for(&key.grain_type, options.activation)?;
        let pid = reserve()?;
        let now_ms = current_epoch_ms();
        if options.partition == PartitionPolicy::Availability
            && let Ok(LocalTurnMode::MinorityBranch(branch_id)) =
                self.check_local_turn_mode(key, options.partition, options.schema, now_ms)
        {
            // Start from the branch stored here, if any, without bumping the main copy's
            // epoch fence.
            let stored = store
                .list_branches(key)?
                .into_iter()
                .find(|branch| branch.branch_id == branch_id);
            return Ok(ProvisionedActivation {
                epoch: GrainEpoch(1),
                loaded: stored.as_ref().map(branch_loaded),
                branch: Some(branch_id),
                pid,
                permit,
                claim,
            });
        }
        self.check_shared_store(key, options)?;
        let (epoch, loaded) = self.arbiter.provision(key, options, store, now_ms)?;
        Ok(ProvisionedActivation {
            epoch,
            loaded,
            branch: None,
            pid,
            permit,
            claim,
        })
    }

    /// Publish a started activation in the slot that `claim` holds, as
    /// [`Self::publish_if_current`] does. Whoever waits for the slot wakes after every lock is
    /// released. `fill` queues mail that goes ahead of all other; it runs only if the checks
    /// pass, and must only queue. The claim must not be one that keeps casts.
    pub(crate) fn try_publish_activation<V>(
        &self,
        types: &RwLock<HashMap<Atom, V>>,
        is_current: impl FnOnce(&V) -> bool,
        key: &GrainKey,
        claim: SlotActivationClaim,
        started: (GrainEpoch, Option<GrainResidence>, ResidentHandle),
        fill: impl FnOnce(),
    ) -> Result<(), GrainError> {
        let queue_casts = |casts: Vec<GrainEnvelope>| {
            debug_assert!(casts.is_empty(), "a claim that keeps casts must queue them");
        };
        self.try_publish_activation_with_casts(
            types,
            is_current,
            key,
            claim,
            started,
            fill,
            queue_casts,
        )
    }

    /// [`Self::try_publish_activation`] for a claim that keeps casts: `queue_casts` takes
    /// each batch that reached the slot, in arrival order, after the `fill` mail and until
    /// none is left. Like `fill`, it must only queue.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn try_publish_activation_with_casts<V>(
        &self,
        types: &RwLock<HashMap<Atom, V>>,
        is_current: impl FnOnce(&V) -> bool,
        key: &GrainKey,
        claim: SlotActivationClaim,
        (epoch, residence, handle): (GrainEpoch, Option<GrainResidence>, ResidentHandle),
        fill: impl FnOnce(),
        mut queue_casts: impl FnMut(Vec<GrainEnvelope>),
    ) -> Result<(), GrainError> {
        // Both drop after everything unlocks: dropping either wakes whoever waits for the slot.
        let mut claim = Some(claim);
        let mut waiters = None;
        let published = self.publish_if_current(types, is_current, key, residence, || {
            fill();
            claim.take().is_some_and(|claim| {
                let (published, woken) = claim.publish(epoch, handle, &mut queue_casts);
                waiters = Some(woken);
                published
            })
        })?;
        if published {
            Ok(())
        } else {
            Err(GrainError::GrainNotFound)
        }
    }

    /// Run `publish`, which makes an activation of `key` the slot's resident, unless the host
    /// stopped or `key`'s type was registered again since the activation was prepared. The
    /// directory and the slot start to name the activation together: the locks of `types`, of
    /// `key`'s directory stripe and of its slot shard nest in that order. Returns whether it
    /// was published: a known `residence` at least as new prevents it, as does `publish`
    /// returning `false`.
    fn publish_if_current<V>(
        &self,
        types: &RwLock<HashMap<Atom, V>>,
        is_current: impl FnOnce(&V) -> bool,
        key: &GrainKey,
        residence: Option<GrainResidence>,
        publish: impl FnOnce() -> bool,
    ) -> Result<bool, GrainError> {
        let registered = read_lock(types);
        let current = registered.get(&key.grain_type).map(is_current);
        if self.is_stopped() || current != Some(true) {
            return Err(match current {
                Some(false) if !self.is_stopped() => GrainError::HandoffFailed(
                    "the grain type was registered again while the grain started".into(),
                ),
                _ => GrainError::GrainNotFound,
            });
        }
        let published = match residence {
            Some(residence) => self.directory.publish_residence(key, residence, publish),
            None => publish(),
        };
        drop(registered);
        if published {
            self.total_activations.fetch_add(1, Ordering::AcqRel);
        }
        Ok(published)
    }

    fn resolve_or_activate_sync(
        self: &Arc<Self>,
        key: &GrainKey,
    ) -> Result<Arc<dyn SyncInstanceDriver>, GrainError> {
        self.resolve_or_activate_sync_by(key, None)
    }

    fn resolve_or_activate_sync_by(
        self: &Arc<Self>,
        key: &GrainKey,
        deadline: Option<Instant>,
    ) -> Result<Arc<dyn SyncInstanceDriver>, GrainError> {
        let (factory, claim) = loop {
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                return Err(GrainError::CallTimedOut);
            }
            let (factory, pool) =
                self.factory_and_pool(&self.sync_types, &self.sync_worker_pools, key, |f| {
                    (f.options().activation, f.registration().number)
                })?;
            if let Some(pool) = pool {
                let worker = pool.select_or_spawn(
                    |worker| worker.is_alive(),
                    |place| {
                        factory.spawn_sync_instance(
                            Arc::clone(self),
                            key.clone(),
                            SyncBoot {
                                epoch: GrainEpoch(place as u64),
                                loaded: None,
                                branch: None,
                                pid: None,
                            },
                        )
                    },
                );
                if worker.is_err() && pool.is_closed() {
                    continue;
                }
                return worker;
            }

            let mut wait_pair: Option<Arc<(Mutex<bool>, Condvar)>> = None;
            let (probe, _retired, _pw) = self.slots.probe_or_claim(
                key,
                |_| false,
                || {
                    let p = Arc::new((Mutex::new(false), Condvar::new()));
                    wait_pair = Some(Arc::clone(&p));
                    SlotWaiter::Sync(p)
                },
            );
            match probe {
                SlotProbe::Resident(ResidentHandle::Sync { driver, .. }) => {
                    if let Some(branch_id) = driver
                        .branch()
                        .filter(|&id| self.branch_outdated(key, factory.options(), id))
                    {
                        self.remove_sync_driver(key, &driver);
                        self.clear_local_branch(key, branch_id);
                        continue;
                    }
                    // Its type was registered again: start anew unless its state cannot be
                    // saved, which keeps it serving.
                    if driver.started_with().1 != factory.registration().number
                        && passivate_sync(driver.as_ref())
                    {
                        self.remove_sync_driver(key, &driver);
                        continue;
                    }
                    return Ok(driver);
                }
                #[cfg(any(feature = "beam-core", feature = "tokio"))]
                SlotProbe::Resident(_) => return Err(GrainError::GrainNotFound),
                SlotProbe::Claimed(claim) => break (factory, claim),
                SlotProbe::Waiting => {
                    if let Some(pair) = wait_pair {
                        if let Some(deadline) = deadline {
                            if !wait_sync_slot_until(&pair, deadline) {
                                return Err(GrainError::CallTimedOut);
                            }
                        } else {
                            wait_sync_slot(&pair);
                        }
                    }
                }
                #[cfg(all(feature = "cluster", feature = "tokio"))]
                SlotProbe::MigratingOut => return Err(GrainError::GrainNotFound),
            }
        };

        let options = factory.options();
        let ProvisionedActivation {
            claim,
            permit: _permit,
            pid,
            epoch,
            loaded,
            branch,
        } = self.provision_activation(key, options, factory.store().as_ref(), claim, || {
            self.reserve_grain_pid(&key.grain_type)
        })?;
        let residence = branch.is_none().then(|| GrainResidence {
            pid: pid.pid(),
            node_slot: 0,
            creation: self.local_creation(),
            epoch,
            schema: options.schema,
        });
        let driver = factory.spawn_sync_instance(
            Arc::clone(self),
            key.clone(),
            SyncBoot {
                epoch,
                loaded,
                branch,
                pid: Some(pid),
            },
        )?;
        let number = factory.registration().number;
        self.try_publish_activation(
            &self.sync_types,
            |current| current.registration().number == number,
            key,
            claim,
            (
                epoch,
                residence,
                ResidentHandle::Sync {
                    driver: Arc::clone(&driver),
                },
            ),
            || {},
        )?;
        Ok(driver)
    }

    fn remove_sync_driver(&self, key: &GrainKey, driver: &Arc<dyn SyncInstanceDriver>) {
        let removed = self.slots.remove_resident_if(
            key,
            |_, h| matches!(h, ResidentHandle::Sync { driver: cur } if Arc::ptr_eq(cur, driver)),
            |epoch| Ok(PassivationOutcome::Evicted { epoch }),
        );
        drop(removed);
    }

    /// Run `work` on the synchronous grain `key`. `run` hands the work back when the
    /// activation stopped before its turn, and the grain is then resolved again.
    fn run_on_sync_grain<W, T>(
        self: &Arc<Self>,
        key: &GrainKey,
        mut work: W,
        deadline: Option<Instant>,
        run: impl Fn(&dyn SyncInstanceDriver, W) -> Result<T, W>,
    ) -> Result<T, (GrainError, W)> {
        loop {
            let driver = match self.resolve_or_activate_sync_by(key, deadline) {
                Ok(driver) => driver,
                Err(err) => return Err((err, work)),
            };
            match run(driver.as_ref(), work) {
                Ok(done) => return Ok(done),
                Err(unsent) => work = unsent,
            }
            // A panicking passivation hook stops an activation without removing it.
            self.remove_sync_driver(key, &driver);
        }
    }

    /// Run the request `env` on the synchronous grain `key`. A grain that refuses it has
    /// given whoever waits for it the returned error.
    fn deliver_sync(
        self: &Arc<Self>,
        key: &GrainKey,
        env: GrainEnvelope,
    ) -> Result<(), GrainError> {
        let deadline = match &env {
            GrainEnvelope::Call { reply, .. } => reply.deadline(),
            #[cfg(feature = "tokio")]
            GrainEnvelope::LocalCall { reply, .. } => reply.deadline,
            _ => None,
        };
        self.deliver_sync_by(key, env, deadline)
    }

    fn deliver_sync_by(
        self: &Arc<Self>,
        key: &GrainKey,
        env: GrainEnvelope,
        deadline: Option<Instant>,
    ) -> Result<(), GrainError> {
        self.run_on_sync_grain(key, env, deadline, |driver, env| {
            driver.handle_envelope_by(env, deadline)
        })
        .unwrap_or_else(|(err, env)| {
            abort_envelope(env, &err);
            Err(err)
        })
    }

    fn dispatch_sync_local_call(
        self: &Arc<Self>,
        key: &GrainKey,
        chain_id: Option<ChainId>,
        payload: LocalPayload,
        deadline: Instant,
    ) -> Result<LocalReply, GrainError> {
        let cid = chain_id.unwrap_or_else(|| self.mint_chain_id(key));
        self.run_on_sync_grain(key, payload, Some(deadline), |driver, payload| {
            driver.handle_local_call(cid, payload, deadline)
        })
        .map_err(|(err, _)| err)?
    }

    fn dispatch_sync_local_cast(
        self: &Arc<Self>,
        key: &GrainKey,
        chain_id: Option<ChainId>,
        payload: LocalPayload,
    ) -> Result<(), GrainError> {
        let cid = chain_id.unwrap_or_else(|| self.mint_chain_id(key));
        self.run_on_sync_grain(key, payload, None, |driver, payload| {
            driver.handle_local_cast(cid, payload)
        })
        .map_err(|(err, _)| err)?
    }

    fn dispatch_sync_call(
        self: &Arc<Self>,
        key: &GrainKey,
        chain_id: Option<ChainId>,
        request_id: Option<RequestId>,
        payload: Vec<u8>,
        timeout: Duration,
    ) -> Result<Vec<u8>, GrainError> {
        self.dispatch_sync_call_by(key, chain_id, request_id, payload, instant_after(timeout))
    }

    fn dispatch_sync_call_by(
        self: &Arc<Self>,
        key: &GrainKey,
        chain_id: Option<ChainId>,
        request_id: Option<RequestId>,
        payload: Vec<u8>,
        deadline: Instant,
    ) -> Result<Vec<u8>, GrainError> {
        let (reply, slot) = ReplyResponder::new_sync_by(Some(deadline));
        self.send_sync_call(key, chain_id, request_id, payload, reply)?;
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(GrainError::CallTimedOut);
        }
        wait_sync_reply(&slot, left)
    }

    /// Run a call on the synchronous grain `key`, which answers `reply`.
    pub(crate) fn send_sync_call(
        self: &Arc<Self>,
        key: &GrainKey,
        chain_id: Option<ChainId>,
        request_id: Option<RequestId>,
        payload: Vec<u8>,
        reply: ReplyResponder,
    ) -> Result<(), GrainError> {
        let call = GrainEnvelope::Call {
            chain_id: chain_id.unwrap_or_else(|| self.mint_chain_id(key)),
            request_id,
            payload,
            reply,
        };
        self.deliver_sync(key, call)
    }

    fn dispatch_sync_cast(
        self: &Arc<Self>,
        key: &GrainKey,
        chain_id: Option<ChainId>,
        payload: Vec<u8>,
    ) -> Result<(), GrainError> {
        self.deliver_sync(key, GrainEnvelope::Cast { chain_id, payload })
    }

    #[cfg(feature = "tokio")]
    fn local_node_slot_and_creation_for_async(&self) -> (u32, u32) {
        #[cfg(feature = "cluster")]
        {
            if let Some(cs) = self
                .cluster_state
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .as_ref()
            {
                let m = cs.coord.local_member();
                return (m.node_slot, m.creation);
            }
        }
        (0, self.local_creation())
    }

    /// The factory of the async grain `key`, or a worker if its type is stateless.
    #[cfg(feature = "tokio")]
    fn async_factory_or_worker(
        self: &Arc<Self>,
        key: &GrainKey,
    ) -> Result<Result<AsyncGrainHandle, Arc<dyn AsyncTypeFactory>>, GrainError> {
        loop {
            let (factory, pool) =
                self.factory_and_pool(&self.async_types, &self.async_worker_pools, key, |f| {
                    (f.options().activation, f.registration().number)
                })?;
            let Some(pool) = pool else {
                return Ok(Err(factory));
            };
            let mut started = None;
            let worker = pool.select_or_spawn(
                |worker| !worker.mail.is_closed(),
                |place| {
                    let worker = factory
                        .spawn_async_actor(
                            Arc::clone(self),
                            key.clone(),
                            AsyncBoot::at(GrainEpoch(place as u64)),
                        )?
                        .start();
                    started = Some(worker.clone());
                    Ok(worker)
                },
            );
            if worker.is_ok() || !pool.is_closed() {
                return worker.map(Ok);
            }
            // The pool closed while this worker started, so nobody else has it.
            if let Some(worker) = started {
                worker.mail.supersede();
            }
        }
    }

    /// Complete a claimed async grain activation, with storage I/O off the polling thread.
    /// The claim, permit and PID go with that I/O, so dropping this future frees them once
    /// the I/O ends, and never while it runs.
    #[cfg(feature = "tokio")]
    async fn finish_claimed_async_activation(
        self: &Arc<Self>,
        key: &GrainKey,
        factory: &Arc<dyn AsyncTypeFactory>,
        claim: SlotActivationClaim,
        backlog: &mut Vec<GrainEnvelope>,
    ) -> Result<AsyncGrainHandle, GrainError> {
        let options = factory.options();
        let host = Arc::clone(self);
        let key_for_io = key.clone();
        let provisioned = self
            .storage_exec
            .run_async(factory.store(), move |store| {
                host.provision_activation(&key_for_io, options, store.as_ref(), claim, || {
                    host.reserve_grain_pid(&key_for_io.grain_type)
                })
            })
            .await?;
        self.start_async_activation(key, factory, provisioned, backlog)
    }

    #[cfg(feature = "tokio")]
    fn finish_claimed_async_activation_sync(
        self: &Arc<Self>,
        key: &GrainKey,
        factory: &Arc<dyn AsyncTypeFactory>,
        claim: SlotActivationClaim,
        backlog: &mut Vec<GrainEnvelope>,
    ) -> Result<AsyncGrainHandle, GrainError> {
        let provisioned = self.provision_activation(
            key,
            factory.options(),
            factory.store().as_ref(),
            claim,
            || self.reserve_grain_pid(&key.grain_type),
        )?;
        self.start_async_activation(key, factory, provisioned, backlog)
    }

    /// Publish a provisioned async activation and start it. It takes `backlog` ahead of all
    /// other mail; a start refused before that leaves `backlog` as it was.
    #[cfg(feature = "tokio")]
    fn start_async_activation(
        self: &Arc<Self>,
        key: &GrainKey,
        factory: &Arc<dyn AsyncTypeFactory>,
        provisioned: ProvisionedActivation<OwnedGrainPid>,
        backlog: &mut Vec<GrainEnvelope>,
    ) -> Result<AsyncGrainHandle, GrainError> {
        let ProvisionedActivation {
            claim,
            permit,
            pid,
            epoch,
            loaded,
            branch,
        } = provisioned;
        let (node_slot, creation) = self.local_node_slot_and_creation_for_async();
        let residence = branch.is_none().then(|| GrainResidence {
            pid: pid.pid(),
            node_slot,
            creation,
            epoch,
            schema: factory.options().schema,
        });
        let actor = factory.spawn_async_actor(
            Arc::clone(self),
            key.clone(),
            AsyncBoot {
                epoch,
                loaded,
                branch,
                activated: None,
                permit: Some(permit),
                pid: Some(pid),
            },
        )?;
        let number = factory.registration().number;
        self.try_publish_activation(
            &self.async_types,
            |current| current.registration().number == number,
            key,
            claim,
            (
                epoch,
                residence,
                ResidentHandle::Async(actor.handle.clone()),
            ),
            || {
                for env in backlog.drain(..) {
                    let _ = actor.handle.mail.send_accepted(env);
                }
            },
        )?;
        Ok(actor.start())
    }

    #[cfg(feature = "tokio")]
    async fn resolve_or_activate_async(
        self: &Arc<Self>,
        key: &GrainKey,
    ) -> Result<AsyncGrainHandle, GrainError> {
        let (factory, claim) = loop {
            let factory = match self.async_factory_or_worker(key)? {
                Ok(worker) => return Ok(worker),
                Err(factory) => factory,
            };
            let options = factory.options();
            let mut wait_rx: Option<tokio::sync::oneshot::Receiver<()>> = None;
            let (probe, _retired, _pw) = self.slots.probe_or_claim(
                key,
                |_| false,
                || {
                    let (tx, rx) = tokio::sync::oneshot::channel();
                    wait_rx = Some(rx);
                    SlotWaiter::Async(tx)
                },
            );
            match probe {
                SlotProbe::Resident(ResidentHandle::Async(existing)) => {
                    if existing.mail.is_closed() {
                        let _ = self.slots.remove_resident_if(
                            key,
                            |_, h| !h.is_live(),
                            |epoch| Ok(PassivationOutcome::Evicted { epoch }),
                        );
                        if let Some(err) = existing.wake_error() {
                            return Err(err);
                        }
                        continue;
                    }
                    if let Some(branch_id) = existing
                        .branch
                        .filter(|&id| self.branch_outdated(key, options, id))
                    {
                        let _ = self.slots.remove_resident_if(
                            key,
                            |_, h| match h {
                                ResidentHandle::Async(cur) => cur.activation == existing.activation,
                                _ => false,
                            },
                            |epoch| Ok(PassivationOutcome::Evicted { epoch }),
                        );
                        self.clear_local_branch(key, branch_id);
                        continue;
                    }
                    return Ok(existing);
                }
                SlotProbe::Resident(_) => {
                    let _ = self.slots.remove_resident_if(
                        key,
                        |_, h| !h.is_live(),
                        |epoch| Ok(PassivationOutcome::Evicted { epoch }),
                    );
                    continue;
                }
                SlotProbe::Claimed(claim) => break (factory, claim),
                SlotProbe::Waiting => {
                    if let Some(rx) = wait_rx {
                        let _ = rx.await;
                    }
                }
                #[cfg(all(feature = "cluster", feature = "tokio"))]
                SlotProbe::MigratingOut => return Err(GrainError::GrainNotFound),
            }
        };

        self.finish_claimed_async_activation(key, &factory, claim, &mut Vec::new())
            .await
    }

    #[cfg(feature = "tokio")]
    fn resolve_or_activate_async_blocking(
        self: &Arc<Self>,
        key: &GrainKey,
        deadline: Instant,
    ) -> Result<AsyncGrainHandle, GrainError> {
        let (factory, claim) = loop {
            let factory = match self.async_factory_or_worker(key)? {
                Ok(worker) => return Ok(worker),
                Err(factory) => factory,
            };
            let options = factory.options();
            let mut wait_pair: Option<Arc<(Mutex<bool>, Condvar)>> = None;
            let (probe, _retired, _pw) = self.slots.probe_or_claim(
                key,
                |_| false,
                || {
                    let p = Arc::new((Mutex::new(false), Condvar::new()));
                    wait_pair = Some(Arc::clone(&p));
                    SlotWaiter::Sync(p)
                },
            );
            match probe {
                SlotProbe::Resident(ResidentHandle::Async(existing)) => {
                    if existing.mail.is_closed() {
                        let _ = self.slots.remove_resident_if(
                            key,
                            |_, h| !h.is_live(),
                            |epoch| Ok(PassivationOutcome::Evicted { epoch }),
                        );
                        if let Some(err) = existing.wake_error() {
                            return Err(err);
                        }
                        continue;
                    }
                    if let Some(branch_id) = existing
                        .branch
                        .filter(|&id| self.branch_outdated(key, options, id))
                    {
                        let _ = self.slots.remove_resident_if(
                            key,
                            |_, h| match h {
                                ResidentHandle::Async(cur) => cur.activation == existing.activation,
                                _ => false,
                            },
                            |epoch| Ok(PassivationOutcome::Evicted { epoch }),
                        );
                        self.clear_local_branch(key, branch_id);
                        continue;
                    }
                    return Ok(existing);
                }
                SlotProbe::Resident(_) => {
                    let _ = self.slots.remove_resident_if(
                        key,
                        |_, h| !h.is_live(),
                        |epoch| Ok(PassivationOutcome::Evicted { epoch }),
                    );
                    continue;
                }
                SlotProbe::Claimed(claim) => break (factory, claim),
                SlotProbe::Waiting => {
                    if let Some(pair) = wait_pair {
                        let waited =
                            if tokio::runtime::Handle::try_current().ok().is_some_and(|h| {
                                h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread
                            }) {
                                tokio::task::block_in_place(|| {
                                    wait_sync_slot_until(&pair, deadline)
                                })
                            } else {
                                wait_sync_slot_until(&pair, deadline)
                            };
                        if !waited {
                            return Err(GrainError::CallTimedOut);
                        }
                    }
                }
                #[cfg(all(feature = "cluster", feature = "tokio"))]
                SlotProbe::MigratingOut => return Err(GrainError::GrainNotFound),
            }
        };

        self.finish_claimed_async_activation_sync(key, &factory, claim, &mut Vec::new())
    }

    #[cfg(feature = "beam-core")]
    pub(crate) fn has_sync_type(&self, grain_type: &Atom) -> bool {
        self.sync_types
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .contains_key(grain_type)
    }

    #[cfg(all(feature = "beam-core", feature = "tokio"))]
    pub(crate) fn has_async_type(&self, grain_type: &Atom) -> bool {
        self.async_types
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .contains_key(grain_type)
    }

    #[cfg(feature = "beam-core")]
    pub(crate) fn is_cluster_active(&self) -> bool {
        #[cfg(all(feature = "cluster", feature = "tokio"))]
        {
            return self
                .cluster_state
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .is_some();
        }
        #[cfg(not(all(feature = "cluster", feature = "tokio")))]
        {
            false
        }
    }

    #[cfg(feature = "tokio")]
    pub(crate) fn tokio_handle_opt(&self) -> Option<tokio::runtime::Handle> {
        self.tokio_handle
            .get()
            .cloned()
            .or_else(|| tokio::runtime::Handle::try_current().ok())
    }

    #[cfg(any(feature = "beam-core", all(feature = "cluster", feature = "tokio")))]
    pub(crate) fn lookup_type_options(&self, grain_type: &Atom) -> Option<GrainOptions> {
        #[cfg(feature = "tokio")]
        if let Some(f) = self
            .async_types
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(grain_type)
        {
            return Some(f.options());
        }
        if let Some(f) = self
            .sync_types
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(grain_type)
        {
            return Some(f.options());
        }
        #[cfg(feature = "beam-core")]
        if let Some(bt) = self.beam.get_type(grain_type) {
            return Some(bt.options);
        }
        None
    }

    /// Rewrite all stored non-resident snapshots and trailing journal entries for a
    /// registered Rust grain type (`GrainSpec` or `SyncGrainSpec`) to its current schema version.
    ///
    /// The rewrite runs on the calling thread and returns the number of keys it rewrote once
    /// every stored key has been visited; run it on a blocking thread from async code. A grain
    /// being rewritten starts only once its rewrite is done, so an upcast must not call grains
    /// of `grain_type`.
    ///
    /// # Errors
    ///
    /// Returns [`GrainError`] if `grain_type` is invalid or unregistered, an upcast callback or
    /// a storage write fails, or a stored schema is newer than the registered one.
    /// Keys rewritten before the error stay rewritten and a rerun skips them, so retry once the
    /// cause is fixed.
    pub fn rewrite_grain_type(&self, grain_type: &str) -> Result<usize, GrainError> {
        let gt_atom = Atom::from_utf8(grain_type.as_bytes())
            .map_err(|_| GrainError::InvalidKey(grain_type.to_owned()))?;
        self.rewrite_registered_rust_grain_type(&gt_atom)
    }

    fn rewrite_registered_rust_grain_type(&self, grain_type: &Atom) -> Result<usize, GrainError> {
        // Each factory is taken out of its registry before the rewrite runs, so upcasts and
        // the storage adapter run with no registry lock held and may call back into this host.
        #[cfg(feature = "tokio")]
        {
            let factory = self
                .async_types
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .get(grain_type)
                .cloned();
            if let Some(f) = factory {
                return f.rewrite_stored(self, grain_type);
            }
        }
        let factory = self
            .sync_types
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(grain_type)
            .cloned();
        match factory {
            Some(f) => f.rewrite_stored(self, grain_type),
            None => Err(unregistered(grain_type)),
        }
    }

    #[cfg(feature = "beam-core")]
    pub(crate) fn rewrite_rust_grain_type_page(
        &self,
        grain_type: &Atom,
        cursor: u64,
        limit: usize,
    ) -> Result<(usize, Option<u64>), GrainError> {
        #[cfg(feature = "tokio")]
        {
            let factory = self
                .async_types
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .get(grain_type)
                .cloned();
            if let Some(f) = factory {
                return f.rewrite_stored_page(self, grain_type, cursor, limit);
            }
        }
        let factory = self
            .sync_types
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(grain_type)
            .cloned();
        match factory {
            Some(f) => f.rewrite_stored_page(self, grain_type, cursor, limit),
            None => Err(unregistered(grain_type)),
        }
    }

    #[cfg(feature = "beam-core")]
    pub(crate) fn dispatch_sync_cast_pub(
        self: &Arc<Self>,
        key: &GrainKey,
        chain_id: Option<ChainId>,
        payload: Vec<u8>,
    ) -> Result<(), GrainError> {
        self.dispatch_sync_cast(key, chain_id, payload)
    }

    /// Invoke any registered local or remote grain (`GrainSpec`, `SyncGrainSpec`, Erlang
    /// `dreamvm_grain`, or Elixir `DreamVM.Grain`) by `(grain_type, id)` (`feature = "tokio"`).
    ///
    /// # Errors
    ///
    /// Returns [`GrainError`] on invalid key, codec failure, or grain error.
    #[cfg(feature = "tokio")]
    pub async fn call_dynamic_grain<K, Req, Resp>(
        self: &Arc<Self>,
        grain_type: &str,
        id: &K::Ref<'_>,
        req: &Req,
    ) -> Result<Resp, GrainError>
    where
        K: GrainId,
        Req: GrainCodec,
        Resp: GrainCodec,
    {
        let owned_id = K::from_lookup(id);
        let key = GrainKey::from_type_str(grain_type, owned_id.encode_grain_id())
            .map_err(|e| GrainError::InvalidKey(e.to_string()))?;
        let payload = encode_grain_bytes(req)?;
        let reply_bytes = self
            .dispatch_polyglot_async_call(&key, None, None, payload)
            .await?;
        decode_grain_bytes(&reply_bytes)
    }

    /// Blocking twin of [`Self::call_dynamic_grain`] with a bounded `timeout` (`feature = "tokio"`).
    ///
    /// # Errors
    ///
    /// Returns [`GrainError::CallTimedOut`] on timeout, or [`GrainError`] on invalid key,
    /// codec failure, or grain error.
    #[cfg(feature = "tokio")]
    pub fn call_dynamic_grain_blocking<K, Req, Resp>(
        self: &Arc<Self>,
        grain_type: &str,
        id: &K::Ref<'_>,
        req: &Req,
        timeout: Duration,
    ) -> Result<Resp, GrainError>
    where
        K: GrainId,
        Req: GrainCodec,
        Resp: GrainCodec,
    {
        let owned_id = K::from_lookup(id);
        let key = GrainKey::from_type_str(grain_type, owned_id.encode_grain_id())
            .map_err(|e| GrainError::InvalidKey(e.to_string()))?;
        let payload = encode_grain_bytes(req)?;
        let Some(runtime) = self.tokio_handle_opt() else {
            let reply_bytes =
                self.dispatch_async_call_blocking(&key, None, None, payload, timeout)?;
            return decode_grain_bytes(&reply_bytes);
        };
        let host = Arc::clone(self);
        let (tx, rx) = std::sync::mpsc::channel();
        runtime.spawn(async move {
            let _ = tx.send(
                host.dispatch_polyglot_async_call(&key, None, None, payload)
                    .await,
            );
        });
        let reply_bytes = crate::blocking::run(|| match rx.recv_timeout(timeout) {
            Ok(res) => res,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Err(GrainError::CallTimedOut),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Err(GrainError::GrainNotFound),
        })?;
        decode_grain_bytes(&reply_bytes)
    }

    /// Invoke any registered local or remote grain with an explicit [`RequestId`] for
    /// deduplication and retry coalescing (`feature = "tokio"`).
    ///
    /// # Errors
    ///
    /// Returns [`GrainError`] on invalid key, codec failure, or grain error.
    #[cfg(feature = "tokio")]
    pub async fn call_dynamic_grain_with_id<K, Req, Resp>(
        self: &Arc<Self>,
        grain_type: &str,
        id: &K::Ref<'_>,
        request_id: RequestId,
        req: &Req,
    ) -> Result<Resp, GrainError>
    where
        K: GrainId,
        Req: GrainCodec,
        Resp: GrainCodec,
    {
        let owned_id = K::from_lookup(id);
        let key = GrainKey::from_type_str(grain_type, owned_id.encode_grain_id())
            .map_err(|e| GrainError::InvalidKey(e.to_string()))?;
        let payload = encode_grain_bytes(req)?;
        let reply_bytes = self
            .dispatch_polyglot_async_call(&key, None, Some(request_id), payload)
            .await?;
        decode_grain_bytes(&reply_bytes)
    }

    /// Send a fire-and-forget cast to any registered local or remote grain (`feature = "tokio"`).
    ///
    /// # Errors
    ///
    /// Returns [`GrainError`] on invalid key or codec failure,
    /// [`GrainError::ActivationQueueFull`] if the queue of a running grain, or of an Erlang or
    /// Elixir grain that is starting, is full, and [`GrainError::GrainNotFound`] if the
    /// activation stops before it accepts the cast.
    #[cfg(feature = "tokio")]
    pub fn cast_dynamic_grain<K, Msg>(
        self: &Arc<Self>,
        grain_type: &str,
        id: &K::Ref<'_>,
        msg: &Msg,
    ) -> Result<(), GrainError>
    where
        K: GrainId,
        Msg: GrainCodec,
    {
        let owned_id = K::from_lookup(id);
        let key = GrainKey::from_type_str(grain_type, owned_id.encode_grain_id())
            .map_err(|e| GrainError::InvalidKey(e.to_string()))?;
        let payload = encode_grain_bytes(msg)?;
        self.dispatch_polyglot_cast(&key, None, payload)
    }

    #[cfg(feature = "tokio")]
    pub(crate) async fn dispatch_polyglot_async_call(
        self: &Arc<Self>,
        key: &GrainKey,
        chain_id: Option<ChainId>,
        request_id: Option<RequestId>,
        payload: Vec<u8>,
    ) -> Result<Vec<u8>, GrainError> {
        self.dispatch_async_call(key, chain_id, request_id, payload, None)
            .await
    }

    #[cfg(feature = "tokio")]
    pub(crate) fn dispatch_polyglot_cast(
        self: &Arc<Self>,
        key: &GrainKey,
        chain_id: Option<ChainId>,
        payload: Vec<u8>,
    ) -> Result<(), GrainError> {
        self.dispatch_async_cast(key, chain_id, payload)
    }

    #[cfg(all(feature = "cluster", feature = "tokio"))]
    pub(crate) async fn dispatch_polyglot_cast_await(
        self: &Arc<Self>,
        key: &GrainKey,
        chain_id: Option<ChainId>,
        payload: Vec<u8>,
    ) -> Result<(), GrainError> {
        let maybe_cs = self
            .cluster_state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(cs) = maybe_cs {
            return self
                .dispatch_clustered_cast_await(&cs, key, chain_id, payload)
                .await;
        }
        self.dispatch_local_cast_only(key, chain_id, payload)
    }

    #[cfg(feature = "tokio")]
    async fn dispatch_async_local_call(
        self: &Arc<Self>,
        key: &GrainKey,
        chain_id: Option<ChainId>,
        payload: LocalPayload,
        deadline: Option<Instant>,
    ) -> Result<LocalReply, GrainError> {
        let cid = chain_id.unwrap_or_else(|| self.mint_chain_id(key));
        let mut payload_opt = Some(payload);
        for _attempt in 0..2 {
            let handle = self.resolve_or_activate_async(key).await?;
            let (reply, rx) = LocalReplyResponder::new(deadline);
            let Some(p) = payload_opt.take() else {
                return Err(GrainError::GrainNotFound);
            };
            let env = GrainEnvelope::LocalCall {
                chain_id: cid,
                payload: p,
                reply,
            };
            match handle.mail.deliver(env) {
                Ok(()) => {
                    if let Ok(res) = rx.await {
                        return res;
                    }
                    if let Some(err) = handle.wake_error() {
                        return Err(err);
                    }
                    return Err(GrainError::GrainNotFound);
                }
                Err(GrainEnvelope::LocalCall {
                    payload: unsent, ..
                }) => {
                    // An activation that failed to wake closed its mailbox: report why.
                    if let Some(err) = handle.wake_error() {
                        return Err(err);
                    }
                    payload_opt = Some(unsent);
                    tokio::task::yield_now().await;
                }
                Err(_) => {
                    if let Some(err) = handle.wake_error() {
                        return Err(err);
                    }
                    return Err(GrainError::GrainNotFound);
                }
            }
        }
        Err(GrainError::GrainNotFound)
    }

    #[cfg(all(feature = "beam-core", feature = "tokio"))]
    async fn resolve_or_activate_beam_async(
        self: &Arc<Self>,
        key: &GrainKey,
    ) -> Result<Arc<crate::grain_beam::BeamGrainActor>, GrainError> {
        if let Some((_, ResidentHandle::Beam(actor))) = self.slots.lookup_resident(key)
            && actor.branch.is_none()
            && actor.owns_grain()
            && self.beam_actor_runs(&actor)
        {
            return Ok(actor);
        }
        let host = Arc::clone(self);
        let key = key.clone();
        match tokio::task::spawn_blocking(move || host.resolve_or_activate_beam(&key)).await {
            Ok(res) => res,
            Err(join) if join.is_panic() => std::panic::resume_unwind(join.into_panic()),
            Err(_) => Err(GrainError::GrainNotFound),
        }
    }

    /// Run a call on this node. Also returns the activation that ran it, if it is a main copy.
    #[cfg(feature = "tokio")]
    async fn dispatch_local_async_call_only(
        self: &Arc<Self>,
        key: &GrainKey,
        cid: ChainId,
        request_id: Option<RequestId>,
        payload: Vec<u8>,
        deadline: Option<Instant>,
    ) -> Result<(Vec<u8>, RanWhere), GrainError> {
        let is_async_rust = self
            .async_types
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .contains_key(&key.grain_type);
        if is_async_rust {
            for _attempt in 0..2 {
                let handle = self.resolve_or_activate_async(key).await?;
                let (reply, rx, ran_in) = ReplyResponder::new_routed(deadline);
                let env = GrainEnvelope::Call {
                    chain_id: cid,
                    request_id,
                    payload: payload.clone(),
                    reply,
                };
                if handle.mail.deliver(env).is_ok()
                    && let Ok(res) = rx.await
                {
                    return Ok((res?, lock(&ran_in).take()));
                }
                // An activation that failed to wake closed its mailbox: report why.
                if let Some(err) = handle.wake_error() {
                    return Err(err);
                }
                tokio::task::yield_now().await;
            }
            return Err(GrainError::GrainNotFound);
        }

        #[cfg(feature = "beam-core")]
        if self.beam.get_type(&key.grain_type).is_some() {
            let actor = self.resolve_or_activate_beam_async(key).await?;
            let (reply, rx, ran_in) = ReplyResponder::new_routed(deadline);
            self.enqueue_envelope_to_beam_actor(
                &actor,
                GrainEnvelope::Call {
                    chain_id: cid,
                    request_id,
                    payload,
                    reply,
                },
            );
            let reply = rx.await.map_err(|_| GrainError::GrainNotFound)??;
            return Ok((reply, lock(&ran_in).take()));
        }

        let is_sync_rust = self
            .sync_types
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .contains_key(&key.grain_type);
        if is_sync_rust {
            // A synchronous grain runs its turn on the calling thread, behind its turn lock,
            // so the call runs on a blocking thread instead of this task's polling thread.
            let host = Arc::clone(self);
            let key = key.clone();
            let call = tokio::task::spawn_blocking(move || {
                host.dispatch_sync_call(
                    &key,
                    Some(cid),
                    request_id,
                    payload,
                    deadline.map_or(Duration::from_secs(30), |deadline| {
                        deadline.saturating_duration_since(Instant::now())
                    }),
                )
            });
            return match call.await {
                Ok(res) => Ok((res?, None)),
                Err(join) if join.is_panic() => std::panic::resume_unwind(join.into_panic()),
                Err(_) => Err(GrainError::GrainNotFound),
            };
        }

        Err(unregistered(&key.grain_type))
    }

    /// Whether `key` runs here at `epoch`, or is still moving here.
    #[cfg(feature = "tokio")]
    #[cfg_attr(not(feature = "cluster"), allow(dead_code))]
    fn runs_here(&self, key: &GrainKey, epoch: GrainEpoch) -> bool {
        self.slots.runs_at(key, epoch)
    }

    /// Where `handle`'s activation runs, unless it is a branch or has stopped.
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    fn async_residence(&self, handle: &AsyncGrainHandle) -> Option<GrainResidence> {
        let (node_slot, creation) = self.local_slot_and_creation();
        let runs = handle.branch.is_none() && !handle.mail.is_closed();
        Some(GrainResidence {
            pid: handle.pid.filter(|_| runs)?,
            node_slot,
            creation,
            epoch: handle.epoch,
            schema: handle.options.schema,
        })
    }

    /// Where `actor` runs, unless it is a branch or has stopped.
    #[cfg(all(feature = "beam-core", feature = "cluster", feature = "tokio"))]
    fn beam_residence(&self, actor: &crate::grain_beam::BeamGrainActor) -> Option<GrainResidence> {
        self.beam_main_copy(actor).filter(|_| actor.owns_grain())
    }

    /// Where `actor` runs, or last ran, unless it is a branch.
    #[cfg(all(feature = "beam-core", feature = "tokio"))]
    pub(crate) fn beam_main_copy(
        &self,
        actor: &crate::grain_beam::BeamGrainActor,
    ) -> Option<GrainResidence> {
        let (node_slot, creation) = self.local_slot_and_creation();
        let is_main_copy = actor.branch.is_none() && !actor.is_stateless_worker;
        is_main_copy.then_some(GrainResidence {
            pid: actor.pid,
            node_slot,
            creation,
            epoch: actor.epoch,
            schema: actor.options.schema,
        })
    }

    #[cfg(feature = "tokio")]
    fn dispatch_local_cast_only(
        self: &Arc<Self>,
        key: &GrainKey,
        chain_id: Option<ChainId>,
        payload: Vec<u8>,
    ) -> Result<(), GrainError> {
        if read_lock(&self.async_types).contains_key(&key.grain_type) {
            let factory = match self.async_factory_or_worker(key)? {
                Ok(worker) => {
                    return worker
                        .mail
                        .send(GrainEnvelope::Cast { chain_id, payload })
                        .map_err(|_| worker.wake_error().unwrap_or(GrainError::GrainNotFound))?;
                }
                Err(factory) => factory,
            };
            let options = factory.options();

            let mut cast = GrainEnvelope::Cast { chain_id, payload };
            for _attempt in 0..2 {
                let mut wait_rx: Option<tokio::sync::oneshot::Receiver<()>> = None;
                let (probe, _retired, _pw) = self.slots.probe_or_claim(
                    key,
                    |_| false,
                    || {
                        let (tx, rx) = tokio::sync::oneshot::channel();
                        wait_rx = Some(rx);
                        SlotWaiter::Async(tx)
                    },
                );
                match probe {
                    SlotProbe::Resident(ResidentHandle::Async(handle)) => {
                        if handle.mail.is_closed() {
                            let _ = self.slots.remove_resident_if(
                                key,
                                |_, h| !h.is_live(),
                                |epoch| Ok(PassivationOutcome::Evicted { epoch }),
                            );
                            if let Some(err) = handle.wake_error() {
                                return Err(err);
                            }
                            continue;
                        }
                        if let Some(branch_id) = handle
                            .branch
                            .filter(|&id| self.branch_outdated(key, options, id))
                        {
                            let _ = self.slots.remove_resident_if(
                                key,
                                |_, h| match h {
                                    ResidentHandle::Async(cur) => {
                                        cur.activation == handle.activation
                                    }
                                    _ => false,
                                },
                                |epoch| Ok(PassivationOutcome::Evicted { epoch }),
                            );
                            self.clear_local_branch(key, branch_id);
                            continue;
                        }
                        match handle.mail.send(cast) {
                            Ok(sent) => return sent,
                            Err(unsent) => {
                                if let Some(err) = handle.wake_error() {
                                    return Err(err);
                                }
                                cast = unsent;
                                continue;
                            }
                        }
                    }
                    SlotProbe::Resident(_) => {
                        let _ = self.slots.remove_resident_if(
                            key,
                            |_, h| !h.is_live(),
                            |epoch| Ok(PassivationOutcome::Evicted { epoch }),
                        );
                        continue;
                    }
                    SlotProbe::Claimed(claim) => {
                        if self.stopped.load(Ordering::Acquire) {
                            drop(claim);
                            return Err(GrainError::GrainNotFound);
                        }
                        if factory.store().is_blocking_io()
                            && let Ok(rt) = tokio::runtime::Handle::try_current()
                        {
                            // Hold `claim` inside the spawned activation task and enqueue `cast`
                            // before `claim.publish`, preserving causal FIFO against subsequent
                            // calls without blocking any Tokio worker thread.
                            let host = Arc::clone(self);
                            let key = key.clone();
                            rt.spawn(async move {
                                let _ = host
                                    .finish_claimed_async_activation(
                                        &key,
                                        &factory,
                                        claim,
                                        &mut vec![cast],
                                    )
                                    .await;
                            });
                            return Ok(());
                        }
                        let _handle = self.finish_claimed_async_activation_sync(
                            key,
                            &factory,
                            claim,
                            &mut vec![cast],
                        )?;
                        return Ok(());
                    }
                    SlotProbe::Waiting => {
                        // Another activation or purge holds the slot: await it asynchronously
                        // instead of blocking the caller thread on a `Condvar`.
                        if let Some(th) = self.tokio_handle_opt() {
                            let host = Arc::clone(self);
                            let key = key.clone();
                            th.spawn(async move {
                                if let Some(rx) = wait_rx {
                                    let _ = rx.await;
                                }
                                if let Ok(handle) = host.resolve_or_activate_async(&key).await {
                                    let _ = handle.mail.deliver(cast);
                                }
                            });
                            return Ok(());
                        }
                        return Err(GrainError::GrainNotFound);
                    }
                    #[cfg(all(feature = "cluster", feature = "tokio"))]
                    SlotProbe::MigratingOut => return Err(GrainError::GrainNotFound),
                }
            }
            return Err(GrainError::GrainNotFound);
        }

        #[cfg(feature = "beam-core")]
        if self.beam.get_type(&key.grain_type).is_some() {
            if self.stopped.load(Ordering::Acquire) {
                return Err(GrainError::GrainNotFound);
            }
            return self.cast_to_beam_grain(key, chain_id, payload);
        }

        let is_sync_rust = self
            .sync_types
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .contains_key(&key.grain_type);
        if is_sync_rust {
            if tokio::runtime::Handle::try_current().is_ok() {
                if self.stopped.load(Ordering::Acquire) {
                    return Err(GrainError::GrainNotFound);
                }
                let host = Arc::clone(self);
                let key = key.clone();
                self.spawn_blocking_io(move || {
                    let _ = host.dispatch_sync_cast(&key, chain_id, payload);
                });
                return Ok(());
            }
            return self.dispatch_sync_cast(key, chain_id, payload);
        }

        Err(unregistered(&key.grain_type))
    }

    #[cfg(feature = "tokio")]
    async fn dispatch_async_call(
        self: &Arc<Self>,
        key: &GrainKey,
        chain_id: Option<ChainId>,
        request_id: Option<RequestId>,
        payload: Vec<u8>,
        deadline: Option<Instant>,
    ) -> Result<Vec<u8>, GrainError> {
        let cid = chain_id.unwrap_or_else(|| self.mint_chain_id(key));

        #[cfg(feature = "cluster")]
        {
            let maybe_cs = self
                .cluster_state
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            if let Some(cs) = maybe_cs {
                return self
                    .dispatch_clustered_async_call(
                        &cs,
                        key,
                        RoutedOp::Call {
                            chain_id: cid,
                            request_id,
                            deadline,
                            payload,
                        },
                    )
                    .await;
            }
        }

        self.dispatch_local_async_call_only(key, cid, request_id, payload, deadline)
            .await
            .map(|(reply, _)| reply)
    }

    #[cfg(feature = "tokio")]
    fn dispatch_async_call_blocking(
        self: &Arc<Self>,
        key: &GrainKey,
        chain_id: Option<ChainId>,
        request_id: Option<RequestId>,
        payload: Vec<u8>,
        timeout: Duration,
    ) -> Result<Vec<u8>, GrainError> {
        let deadline = instant_after(timeout);
        let cid = chain_id.unwrap_or_else(|| self.mint_chain_id(key));
        // The grain may run on another node, so routing runs as it does for an async call.
        #[cfg(feature = "cluster")]
        if let Some(cs) = self.cluster_host_state() {
            let runtime = self.tokio_handle_opt().ok_or_else(|| {
                GrainError::HandoffFailed("no Tokio runtime to route the call".into())
            })?;
            let (reply, slot) = ReplyResponder::new_sync();
            let host = Arc::clone(self);
            let key = key.clone();
            let op = RoutedOp::Call {
                chain_id: cid,
                request_id,
                payload,
                deadline: Some(deadline),
            };
            runtime.spawn(async move {
                reply.resolve(host.dispatch_clustered_async_call(&cs, &key, op).await);
            });
            return wait_sync_reply_blocking(&slot, timeout);
        }
        for _attempt in 0..2 {
            let handle = self.resolve_or_activate_async_blocking(key, deadline)?;
            let rem = deadline.saturating_duration_since(Instant::now());
            let (reply, slot) = ReplyResponder::new_sync_by(Some(deadline));
            let env = GrainEnvelope::Call {
                chain_id: cid,
                request_id,
                payload: payload.clone(),
                reply,
            };
            if handle.mail.deliver(env).is_ok() {
                return wait_sync_reply_blocking(&slot, rem);
            }
            // An activation that failed to wake closed its mailbox: report why.
            if let Some(err) = handle.wake_error() {
                return Err(err);
            }
        }
        Err(GrainError::GrainNotFound)
    }

    #[cfg(feature = "tokio")]
    fn dispatch_async_cast(
        self: &Arc<Self>,
        key: &GrainKey,
        chain_id: Option<ChainId>,
        payload: Vec<u8>,
    ) -> Result<(), GrainError> {
        #[cfg(feature = "cluster")]
        {
            let maybe_cs = self
                .cluster_state
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            if let Some(cs) = maybe_cs {
                return self.dispatch_clustered_async_cast(&cs, key, chain_id, payload);
            }
        }
        self.dispatch_local_cast_only(key, chain_id, payload)
    }

    /// Give `mail`, left by the stopped activation `from`, to its `successor` ahead of any
    /// other mail. Without one, each goes to whichever activation runs next.
    #[cfg(feature = "tokio")]
    async fn hand_on_async(
        self: &Arc<Self>,
        from: &ActivationId,
        mut successor: Option<SlotActivationClaim>,
        mut mail: Vec<GrainEnvelope>,
    ) {
        let key = &from.key;
        for env in mail.extract_if(.., |env| !env.starts_activation()) {
            abort_envelope(env, &GrainError::GrainNotFound);
        }
        if successor.is_none() && !mail.is_empty() {
            successor = self.slots.succeed_or_return(key, from.epoch, &mut mail, |resident| {
                matches!(resident, ResidentHandle::Async(h) if h.activation == from.activation)
            });
        }
        if mail.is_empty() {
            return;
        }
        if let Some(claim) = successor
            && let Ok(Err(factory)) = self.async_factory_or_worker(key)
        {
            let number = factory.registration().number;
            let started = self
                .finish_claimed_async_activation(key, &factory, claim, &mut mail)
                .await;
            // A type registered again meanwhile refused only this start.
            if let Err(err) = started
                && (self.is_stopped() || self.is_current_async_type(key, number))
            {
                for env in mail.drain(..) {
                    abort_envelope(env, &err);
                }
            }
        }
        for env in mail {
            self.reroute_late_envelope(key, env).await;
        }
    }

    /// Send `env`, left in the mailbox of an activation of `key` that stopped, to the next
    /// activation.
    #[cfg(feature = "tokio")]
    pub(crate) async fn reroute_late_envelope(
        self: &Arc<Self>,
        key: &GrainKey,
        env: GrainEnvelope,
    ) {
        match self.resolve_or_activate_async(key).await {
            Ok(handle) => {
                if let Err(unsent) = handle.mail.send_accepted(env) {
                    let err = handle.wake_error().unwrap_or(GrainError::GrainNotFound);
                    abort_envelope(unsent, &err);
                }
            }
            Err(err) => abort_envelope(env, &err),
        }
    }

    /// Advance the durable reminder wheel to `now_epoch_ms` and dispatch any due reminders,
    /// waking passivated target grains.
    ///
    /// Returns how many due reminders this node owns and attempted to dispatch. A dispatch
    /// that fails to reach its grain still counts; its reminder is retried on a later tick.
    pub fn tick_due_reminders(self: &Arc<Self>, now_epoch_ms: u64) -> usize {
        let (due_list, acknowledgements) = self
            .reminders
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .poll_due(now_epoch_ms);
        for due in acknowledgements {
            if !self.should_host_reminder_locally(&due.key) {
                continue;
            }
            if let Some((options, store)) = self.lookup_type_and_store(&due.key.grain_type) {
                let _ = self.ack_reminder(
                    store.as_ref(),
                    &due.key,
                    options,
                    due.lease.scheduled_epoch,
                    (due.reminder.reminder_id, due.lease),
                );
            }
        }

        let mut count = 0usize;
        for DueReminder {
            key,
            reminder,
            lease,
        } in due_list
        {
            if !self.should_host_reminder_locally(&key) {
                self.reminders
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clear_for_key(&key);
                continue;
            }
            // Its grain is moving here: the next tick tries again.
            #[cfg(all(feature = "cluster", feature = "tokio"))]
            if self.slots.is_moving_in(&key) {
                lock(&self.reminders).retry_dispatch(reminder.reminder_id, lease);
                continue;
            }
            count += 1;
            let reminder_id = reminder.reminder_id;
            let delivery = ReminderDelivery {
                reminder_id,
                name: reminder.name,
                schedule: reminder.schedule,
                payload: reminder.payload,
                due_epoch_ms: lease.due_epoch_ms,
                scheduled_epoch: lease.scheduled_epoch,
                dispatch_gen: lease.dispatch_gen,
            };
            let host = Arc::downgrade(self);
            let ack = ReplyResponder::from_callback(move |result| {
                if result.is_err()
                    && let Some(host) = host.upgrade()
                {
                    host.reminders
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .retry_dispatch(reminder_id, lease);
                }
            });
            let envelope = GrainEnvelope::Reminder {
                delivery,
                ack_tx: Some(ack),
            };

            #[cfg(feature = "tokio")]
            if self
                .async_types
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .contains_key(&key.grain_type)
            {
                let mut env = envelope;
                if let Some((_, ResidentHandle::Async(handle))) = self.slots.lookup_resident(&key) {
                    match handle.mail.deliver(env) {
                        Ok(()) => continue,
                        Err(unsent) => env = unsent,
                    }
                }
                if let Some(th) = self.tokio_handle_opt() {
                    let host_spawn = Arc::clone(self);
                    let key_spawn = key.clone();
                    th.spawn(async move {
                        host_spawn.reroute_late_envelope(&key_spawn, env).await;
                    });
                } else {
                    abort_envelope(env, &GrainError::GrainNotFound);
                }
                continue;
            }

            #[cfg(feature = "beam-core")]
            if self.beam.get_type(&key.grain_type).is_some() {
                match self.resolve_or_activate_beam(&key) {
                    Ok(actor) => self.enqueue_envelope_to_beam_actor(&actor, envelope),
                    Err(err) => abort_envelope(envelope, &err),
                }
                continue;
            }

            let _ = self.deliver_sync(&key, envelope);
        }
        count
    }

    /// Async ticker helper that never blocks Tokio workers on `FsWalGrainStore` or `SyncGrainSpec`
    /// reminder delivery.
    #[cfg(feature = "tokio")]
    async fn tick_due_reminders_async(self: &Arc<Self>, now_epoch_ms: u64) -> usize {
        let (due_list, acknowledgements) = self
            .reminders
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .poll_due(now_epoch_ms);
        for due in acknowledgements {
            if !self.should_host_reminder_locally(&due.key) {
                continue;
            }
            if let Some((options, store)) = self.lookup_type_and_store(&due.key.grain_type) {
                let host_ack = Arc::clone(self);
                let key = due.key;
                let epoch = due.lease.scheduled_epoch;
                let dispatch = (due.reminder.reminder_id, due.lease);
                let _ = self
                    .storage_exec
                    .run_async(&store, move |s| {
                        host_ack.ack_reminder(s.as_ref(), &key, options, epoch, dispatch)
                    })
                    .await;
            }
        }

        let mut count = 0usize;
        for DueReminder {
            key,
            reminder,
            lease,
        } in due_list
        {
            if !self.should_host_reminder_locally(&key) {
                self.reminders
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clear_for_key(&key);
                continue;
            }
            // Its grain is moving here: the next tick tries again.
            #[cfg(all(feature = "cluster", feature = "tokio"))]
            if self.slots.is_moving_in(&key) {
                lock(&self.reminders).retry_dispatch(reminder.reminder_id, lease);
                continue;
            }
            count += 1;
            let reminder_id = reminder.reminder_id;
            let delivery = ReminderDelivery {
                reminder_id,
                name: reminder.name,
                schedule: reminder.schedule,
                payload: reminder.payload,
                due_epoch_ms: lease.due_epoch_ms,
                scheduled_epoch: lease.scheduled_epoch,
                dispatch_gen: lease.dispatch_gen,
            };
            let host = Arc::downgrade(self);
            let ack = ReplyResponder::from_callback(move |result| {
                if result.is_err()
                    && let Some(host) = host.upgrade()
                {
                    host.reminders
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .retry_dispatch(reminder_id, lease);
                }
            });
            let envelope = GrainEnvelope::Reminder {
                delivery,
                ack_tx: Some(ack),
            };

            if self
                .async_types
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .contains_key(&key.grain_type)
            {
                let host_spawn = Arc::clone(self);
                let key_spawn = key.clone();
                tokio::spawn(async move {
                    if !host_spawn.should_host_reminder_locally(&key_spawn) {
                        host_spawn
                            .reminders
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .clear_for_key(&key_spawn);
                        return;
                    }
                    host_spawn.reroute_late_envelope(&key_spawn, envelope).await;
                });
                continue;
            }

            #[cfg(feature = "beam-core")]
            if self.beam.get_type(&key.grain_type).is_some() {
                let host_spawn = Arc::clone(self);
                let key_spawn = key.clone();
                let th = self.tokio_handle_opt();
                self.storage_exec.spawn_blocking(th.as_ref(), move || {
                    if !host_spawn.should_host_reminder_locally(&key_spawn) {
                        host_spawn
                            .reminders
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .clear_for_key(&key_spawn);
                        return;
                    }
                    match host_spawn.resolve_or_activate_beam(&key_spawn) {
                        Ok(actor) => host_spawn.enqueue_envelope_to_beam_actor(&actor, envelope),
                        Err(err) => abort_envelope(envelope, &err),
                    }
                });
                continue;
            }

            let host_spawn = Arc::clone(self);
            let key_spawn = key.clone();
            let th = self.tokio_handle_opt();
            self.storage_exec.spawn_blocking(th.as_ref(), move || {
                if !host_spawn.should_host_reminder_locally(&key_spawn) {
                    host_spawn
                        .reminders
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .clear_for_key(&key_spawn);
                    return;
                }
                let _ = host_spawn.deliver_sync(&key_spawn, envelope);
            });
        }
        count
    }

    pub(crate) fn spawn_blocking_io(&self, f: impl FnOnce() + Send + 'static) {
        #[cfg(feature = "tokio")]
        {
            let th = self.tokio_handle_opt();
            self.storage_exec.spawn_blocking(th.as_ref(), f);
        }
        #[cfg(not(feature = "tokio"))]
        {
            self.storage_exec.spawn_blocking(f);
        }
    }

    /// Sweep all resident grains whose `idle_timeout` has elapsed as of `now_mono_ms`. A
    /// grain keeps the `idle_timeout` it was activated with.
    pub fn sweep_idle_grains(self: &Arc<Self>, now_mono_ms: u64) {
        let residents = self.slots.snapshot_residents();
        run_sync_passivations(self.request_passivations(residents, now_mono_ms, false));
    }

    /// Idle sweep of the Tokio maintenance ticker: synchronous grains passivate on a blocking
    /// thread, and a grain still busy with the last sweep's request gets no other.
    #[cfg(feature = "tokio")]
    fn sweep_idle_grains_async(self: &Arc<Self>, now_mono_ms: u64) {
        let residents = self.slots.snapshot_residents();
        let sync = self.request_passivations(residents, now_mono_ms, true);
        if !sync.is_empty() {
            self.spawn_blocking_io(move || run_sync_passivations(sync));
        }
    }

    /// Ask each of `residents` that is idle as of `now_mono_ms`, or whose type was registered
    /// again since it started, to passivate. Returns the synchronous ones for the caller to
    /// run, since that waits for their turns. `skip_asked` passes over those with a request
    /// still waiting.
    fn request_passivations(
        self: &Arc<Self>,
        residents: Vec<(GrainKey, GrainEpoch, ResidentHandle)>,
        now_mono_ms: u64,
        skip_asked: bool,
    ) -> Vec<SyncPassivation> {
        let mut sync = Vec::new();
        // Decides whether to ask an activation, and whether to force it.
        let wants = |key: &GrainKey, options, last_active, registration, sweeping: &AtomicBool| {
            let force = self
                .rust_registration(&key.grain_type)
                .is_some_and(|current| current != registration);
            ((force || is_idle(options, last_active, now_mono_ms))
                && !(sweeping.swap(true, Ordering::AcqRel) && skip_asked))
                .then_some(force)
        };
        for (key, _, handle) in residents {
            match handle {
                ResidentHandle::Sync { driver, .. } => {
                    let (options, registration) = driver.started_with();
                    let last_active = driver.last_active_mono_ms();
                    if let Some(force) =
                        wants(&key, options, last_active, registration, driver.sweeping())
                    {
                        sync.push((driver, force, now_mono_ms));
                    }
                }
                #[cfg(feature = "tokio")]
                ResidentHandle::Async(handle) => {
                    let last_active = handle.last_active_mono_ms.load(Ordering::Acquire);
                    if let Some(force) = wants(
                        &key,
                        *handle.options,
                        last_active,
                        handle.registration,
                        &handle.sweeping,
                    ) {
                        let _ = handle.mail.send(GrainEnvelope::PassivateIfIdle {
                            force,
                            now_mono_ms,
                            expected_epoch: None,
                            done: None,
                        });
                    }
                }
                #[cfg(feature = "beam-core")]
                ResidentHandle::Beam(actor) => {
                    self.sweep_beam_actor(&actor, now_mono_ms, skip_asked);
                }
            }
        }
        sync
    }

    /// Force immediate clean passivation of `key` (writing its fenced snapshot if durable).
    ///
    /// Returns `Ok(())` without doing anything when `key` has no activation on this host.
    ///
    /// # Errors
    ///
    /// Returns [`GrainError`] if passivation fails, and [`GrainError::GrainNotFound`] when
    /// the activation stopped before it could take the request. A failed passivation
    /// leaves the grain running with its unsaved state, unless its own write was fenced. A
    /// synchronous grain still busy with a turn after `timeout` is left running too.
    pub fn passivate_grain_blocking(
        self: &Arc<Self>,
        key: &GrainKey,
        timeout: Duration,
    ) -> Result<(), GrainError> {
        self.passivate_grain_by(key, instant_after(timeout))
    }

    /// [`Self::passivate_grain_blocking`], giving up at `deadline`.
    pub(crate) fn passivate_grain_by(
        self: &Arc<Self>,
        key: &GrainKey,
        deadline: Instant,
    ) -> Result<(), GrainError> {
        let Some((_, resident)) = self.slots.lookup_resident(key) else {
            return Ok(());
        };
        let (done, slot) = ReplyResponder::new_sync();
        match resident {
            #[cfg(feature = "tokio")]
            ResidentHandle::Async(handle) => {
                handle
                    .mail
                    .deliver(GrainEnvelope::PassivateIfIdle {
                        force: true,
                        now_mono_ms: current_monotonic_ms(),
                        expected_epoch: None,
                        done: Some(done),
                    })
                    .map_err(|_| GrainError::GrainNotFound)?;
            }
            #[cfg(feature = "beam-core")]
            ResidentHandle::Beam(actor) => {
                self.enqueue_envelope_to_beam_actor(
                    &actor,
                    GrainEnvelope::PassivateIfIdle {
                        force: true,
                        now_mono_ms: current_monotonic_ms(),
                        expected_epoch: None,
                        done: Some(done),
                    },
                );
            }
            ResidentHandle::Sync { driver, .. } => {
                let request = GrainEnvelope::PassivateIfIdle {
                    force: true,
                    now_mono_ms: current_monotonic_ms(),
                    expected_epoch: None,
                    done: Some(done),
                };
                // An activation that stopped drops the request, which answers that it did.
                if driver.handle_control_by(request, deadline).is_none() {
                    return Err(GrainError::CallTimedOut);
                }
            }
        }
        wait_sync_reply_blocking(&slot, deadline.saturating_duration_since(Instant::now()))
            .map(drop)
    }

    /// Force passivation and return the barrier outcome.
    ///
    /// Atomically observes the slot state and attaches a passivation waiter under a single
    /// shard lock, dispatches passivation to a live resident, and awaits the waiter for the
    /// actual outcome. An RAII guard unregisters on timeout or panic.
    ///
    /// Returns [`PassivationOutcome::AlreadyCold`] when no activation exists.
    ///
    /// # Errors
    ///
    /// Returns [`GrainError::CallTimedOut`] if passivation does not complete within `timeout`.
    pub fn passivate_grain_barrier_blocking(
        self: &Arc<Self>,
        key: &GrainKey,
        timeout: Duration,
    ) -> Result<PassivationOutcome, GrainError> {
        self.passivation_barrier_blocking(key, timeout, true)
    }

    /// Force passivation and wait for the observed activation to depart
    /// (`features = ["grains", "tokio"]`).
    ///
    /// # Errors
    ///
    /// Returns the passivation error if the activation stays resident, or
    /// [`GrainError::CallTimedOut`] if the deadline elapses.
    #[cfg(feature = "tokio")]
    pub async fn passivate_grain_barrier(
        self: &Arc<Self>,
        key: &GrainKey,
        timeout: Duration,
    ) -> Result<PassivationOutcome, GrainError> {
        self.passivation_barrier_async(key, timeout, true).await
    }

    fn passivation_barrier_blocking(
        self: &Arc<Self>,
        key: &GrainKey,
        timeout: Duration,
        force: bool,
    ) -> slot_table::PassivationResult {
        let deadline = instant_after(timeout);
        let (waiter, pair) = Self::blocking_passivation_waiter();
        let Some(_guard) = self.start_passivation_barrier(key, waiter, deadline, force)? else {
            return Ok(PassivationOutcome::AlreadyCold);
        };
        Self::wait_blocking_passivation(&pair, deadline)
    }

    #[cfg(feature = "tokio")]
    async fn passivation_barrier_async(
        self: &Arc<Self>,
        key: &GrainKey,
        timeout: Duration,
        force: bool,
    ) -> slot_table::PassivationResult {
        let deadline = instant_after(timeout);
        let (tx, rx) = tokio::sync::oneshot::channel();
        let waiter = slot_table::PassivationWaiter::Async(tx);
        let Some(_guard) = self.start_passivation_barrier(key, waiter, deadline, force)? else {
            return Ok(PassivationOutcome::AlreadyCold);
        };
        Self::wait_async_passivation(rx, deadline).await
    }

    fn start_passivation_barrier(
        self: &Arc<Self>,
        key: &GrainKey,
        waiter: slot_table::PassivationWaiter,
        deadline: Instant,
        force: bool,
    ) -> Result<Option<PassivationWaiterGuard>, GrainError> {
        use slot_table::ObserveOrAttach;
        let on_resident = force.then(|| self.force_when_resident(key, Some(deadline)));
        match self
            .slots
            .observe_or_attach_passivation_waiter(key, waiter, None, on_resident)
        {
            ObserveOrAttach::AlreadyCold(waiter) => {
                drop(waiter);
                Ok(None)
            }
            ObserveOrAttach::QueueFull(waiter) => {
                drop(waiter);
                Err(GrainError::ActivationQueueFull)
            }
            ObserveOrAttach::Attached {
                waiter_id,
                epoch,
                handle,
            } => {
                let guard = PassivationWaiterGuard::new(&self.slots, key, waiter_id);
                if force && let Some(handle) = handle {
                    self.dispatch_force_passivate(key, epoch, &handle, waiter_id, Some(deadline));
                }
                Ok(Some(guard))
            }
        }
    }

    fn wait_blocking_passivation(
        pair: &BlockingPassivation,
        deadline: Instant,
    ) -> slot_table::PassivationResult {
        storage_exec::blocking(|| {
            let (lock, ready) = &**pair;
            let slot = lock.lock().unwrap_or_else(PoisonError::into_inner);
            let remaining = deadline.saturating_duration_since(Instant::now());
            let (mut slot, _) = ready
                .wait_timeout_while(slot, remaining, |result| result.is_none())
                .unwrap_or_else(PoisonError::into_inner);
            slot.take().unwrap_or(Err(GrainError::CallTimedOut))
        })
    }

    #[cfg(feature = "tokio")]
    async fn wait_async_passivation(
        rx: tokio::sync::oneshot::Receiver<slot_table::PassivationResult>,
        deadline: Instant,
    ) -> slot_table::PassivationResult {
        tokio::time::timeout_at(deadline.into(), rx)
            .await
            .map_err(|_| GrainError::CallTimedOut)?
            .unwrap_or(Err(GrainError::GrainNotFound))
    }

    pub(crate) fn force_when_resident(
        self: &Arc<Self>,
        key: &GrainKey,
        deadline: Option<Instant>,
    ) -> slot_table::OnResident {
        let host = Arc::downgrade(self);
        let key = key.clone();
        Box::new(move |epoch, handle, waiter_id| {
            if let Some(host) = host.upgrade() {
                host.dispatch_force_passivate(&key, epoch, handle, waiter_id, deadline);
            }
        })
    }

    pub(crate) fn dispatch_force_passivate(
        self: &Arc<Self>,
        key: &GrainKey,
        epoch: GrainEpoch,
        handle: &ResidentHandle,
        waiter_id: u64,
        deadline: Option<Instant>,
    ) {
        self.dispatch_grain_control(
            handle,
            GrainEnvelope::PassivateIfIdle {
                force: true,
                now_mono_ms: current_monotonic_ms(),
                expected_epoch: Some(epoch),
                done: Some(self.passivation_attempt_reply(key, waiter_id)),
            },
            deadline,
        );
    }

    fn passivation_attempt_reply(&self, key: &GrainKey, waiter_id: u64) -> ReplyResponder {
        let slots = Arc::downgrade(&self.slots);
        let key = key.clone();
        ReplyResponder::from_callback(move |result| {
            if let Err(err) = result
                && let Some(slots) = slots.upgrade()
                && let Some(waiter) = slots.unregister_passivation_waiter(&key, waiter_id)
            {
                waiter.settle(Err(err));
            }
        })
    }

    fn dispatch_grain_control(
        self: &Arc<Self>,
        handle: &ResidentHandle,
        env: GrainEnvelope,
        deadline: Option<Instant>,
    ) {
        match handle {
            ResidentHandle::Sync { driver } => {
                let driver = Arc::clone(driver);
                self.spawn_blocking_io(move || {
                    let result = if let Some(deadline) = deadline {
                        let done = match &env {
                            GrainEnvelope::PassivateIfIdle { done, .. } => done.clone(),
                            _ => None,
                        };
                        let result = driver.handle_control_by(env, deadline);
                        if result.is_none()
                            && let Some(done) = done
                        {
                            done.resolve(Err(GrainError::CallTimedOut));
                        }
                        result
                    } else {
                        Some(driver.handle_envelope(env))
                    };
                    if let Some(Err(env)) = result {
                        abort_envelope(env, &GrainError::GrainNotFound);
                    }
                });
            }
            #[cfg(feature = "tokio")]
            ResidentHandle::Async(handle) => {
                if let Err(env) = handle.mail.deliver(env) {
                    abort_envelope(env, &GrainError::GrainNotFound);
                }
            }
            #[cfg(feature = "beam-core")]
            ResidentHandle::Beam(actor) => self.enqueue_envelope_to_beam_actor(actor, env),
        }
    }

    fn capture_passivation<T>(
        &self,
        key: &GrainKey,
        epoch: GrainEpoch,
        make_waiter: impl FnOnce() -> (slot_table::PassivationWaiter, T),
    ) -> Result<Option<(PassivationWaiterGuard, T)>, GrainError> {
        use slot_table::ObserveOrAttach;
        let (waiter, receiver) = make_waiter();
        match self
            .slots
            .observe_or_attach_passivation_waiter(key, waiter, Some(epoch), None)
        {
            ObserveOrAttach::Attached { waiter_id, .. } => Ok(Some((
                PassivationWaiterGuard::new(&self.slots, key, waiter_id),
                receiver,
            ))),
            ObserveOrAttach::AlreadyCold(waiter) => {
                drop(waiter);
                Ok(None)
            }
            ObserveOrAttach::QueueFull(waiter) => {
                drop(waiter);
                Err(GrainError::ActivationQueueFull)
            }
        }
    }

    fn blocking_passivation_waiter() -> (slot_table::PassivationWaiter, BlockingPassivation) {
        let pair = Arc::new((Mutex::new(None), Condvar::new()));
        (slot_table::PassivationWaiter::Sync(Arc::clone(&pair)), pair)
    }

    fn start_idle_sweep<T>(
        self: &Arc<Self>,
        deadline: Instant,
        mut make_waiter: impl FnMut() -> (slot_table::PassivationWaiter, T),
    ) -> (SweepOutcome, Vec<(PassivationWaiterGuard, T)>) {
        let now = current_monotonic_ms();
        let mut outcome = SweepOutcome::default();
        let mut batch = Vec::new();
        for (key, epoch, handle) in self.slots.snapshot_residents() {
            if !handle.is_idle_at(now) {
                continue;
            }
            match self.capture_passivation(&key, epoch, &mut make_waiter) {
                Ok(Some(waiter)) => batch.push((waiter, epoch, handle)),
                Ok(None) => outcome.already_cold += 1,
                Err(err) => outcome.failed.push((key, err)),
            }
        }
        let waiters = batch
            .into_iter()
            .map(|((guard, receiver), epoch, handle)| {
                self.dispatch_grain_control(
                    &handle,
                    GrainEnvelope::PassivateIfIdle {
                        force: false,
                        now_mono_ms: now,
                        expected_epoch: Some(epoch),
                        done: Some(self.passivation_attempt_reply(&guard.key, guard.waiter_id)),
                    },
                    Some(deadline),
                );
                (guard, receiver)
            })
            .collect();
        (outcome, waiters)
    }

    /// Sweep idle-eligible resident grains and wait for their settlements under one deadline.
    pub fn sweep_idle_grains_now(self: &Arc<Self>, timeout: Duration) -> SweepOutcome {
        let deadline = instant_after(timeout);
        let (mut outcome, batch) =
            self.start_idle_sweep(deadline, Self::blocking_passivation_waiter);
        // Each cell is independently settled by its activation while this thread waits.
        for (guard, pair) in batch {
            Self::classify_sweep_result(
                &mut outcome,
                &guard.key,
                Self::wait_blocking_passivation(&pair, deadline),
            );
        }
        outcome
    }

    fn classify_sweep_result(
        outcome: &mut SweepOutcome,
        key: &GrainKey,
        result: slot_table::PassivationResult,
    ) {
        match result {
            Ok(PassivationOutcome::Passivated { .. }) => outcome.passivated += 1,
            Ok(PassivationOutcome::Fenced(e)) => outcome.failed.push((key.clone(), e)),
            Ok(_) => outcome.already_cold += 1,
            Err(GrainError::CallTimedOut) => outcome.timed_out += 1,
            Err(e) => outcome.failed.push((key.clone(), e)),
        }
    }

    /// Sweep idle-eligible resident grains concurrently under one deadline
    /// (`feature = "tokio"`).
    #[cfg(feature = "tokio")]
    pub async fn sweep_idle_grains_now_async(self: &Arc<Self>, timeout: Duration) -> SweepOutcome {
        let deadline = instant_after(timeout);
        let (mut outcome, batch) = self.start_idle_sweep(deadline, || {
            let (tx, rx) = tokio::sync::oneshot::channel();
            (slot_table::PassivationWaiter::Async(tx), rx)
        });
        let mut waiters: FuturesUnordered<_> = batch
            .into_iter()
            .map(|(guard, rx)| async move {
                let result = Self::wait_async_passivation(rx, deadline).await;
                (guard, result)
            })
            .collect();
        while let Some((guard, result)) = waiters.next().await {
            Self::classify_sweep_result(&mut outcome, &guard.key, result);
        }
        outcome
    }

    /// Wait for the observed activation to depart.
    ///
    /// # Errors
    ///
    /// Returns [`GrainError::CallTimedOut`] if `timeout` elapses.
    pub fn await_passivation_blocking(
        self: &Arc<Self>,
        key: &GrainKey,
        timeout: Duration,
    ) -> Result<PassivationOutcome, GrainError> {
        self.passivation_barrier_blocking(key, timeout, false)
    }

    /// Async twin of [`Self::await_passivation_blocking`] (`feature = "tokio"`).
    ///
    /// # Errors
    ///
    /// Returns [`GrainError::CallTimedOut`] if `timeout` elapses.
    #[cfg(feature = "tokio")]
    pub async fn await_passivation(
        self: &Arc<Self>,
        key: &GrainKey,
        timeout: Duration,
    ) -> Result<PassivationOutcome, GrainError> {
        self.passivation_barrier_async(key, timeout, false).await
    }

    /// Abruptly drop an in-memory resident grain **without** calling `on_passivate` or writing
    /// a snapshot (used to test ungraceful crash recovery and `EffectCompletion` journal replay).
    /// Returns once the activation has stopped; a key with no activation returns at once.
    ///
    /// Calls that would activate the key again wait for the eviction.
    ///
    /// A synchronous grain still busy with a turn after `timeout` starts no other turn, and
    /// calls to its key wait until that turn ends. Meanwhile another eviction or purge of the
    /// key finds no activation to wait for.
    ///
    /// # Errors
    ///
    /// Returns [`GrainError::CallTimedOut`] if the activation does not confirm it stopped
    /// within `timeout`.
    ///
    /// # Panics
    ///
    /// Panics on a DREAM scheduler or fiber, or when called directly on a single-threaded
    /// Tokio runtime. From such a Tokio runtime, use `tokio::task::spawn_blocking`.
    pub fn evict_without_passivate_blocking(
        self: &Arc<Self>,
        key: &GrainKey,
        timeout: Duration,
    ) -> Result<(), GrainError> {
        crate::blocking::run(|| {
            let deadline = instant_after(timeout);
            let (removed, reserved) = self.begin_purge_blocking(key, deadline)?;
            match removed {
                Some(resident) => {
                    self.evict_removed_blocking(resident, deadline, |_| drop(reserved))
                }
                None => Ok(()),
            }
        })
    }

    /// Take over `key`, which a purge has just acquired, from the activation it `removed`.
    ///
    /// The directory entry of a main copy goes too. Without one, the entry names a copy on
    /// another node, which the purge did not stop. A synchronous activation starts no other
    /// turn, and the one it is running shares the reservation: however soon the purge gives
    /// up, no second activation runs beside it.
    fn reserve_purged(
        &self,
        key: &GrainKey,
        removed: Option<(GrainEpoch, ResidentHandle)>,
    ) -> (Option<ResidentHandle>, Arc<PurgeReservation>) {
        let reserved = Arc::new(PurgeReservation {
            slots: Arc::clone(&self.slots),
            key: key.clone(),
        });
        let removed = removed.map(|(epoch, resident)| {
            if resident.branch().is_none() {
                self.directory.invalidate_if_epoch_at_most(key, epoch);
            }
            match &resident {
                ResidentHandle::Sync { driver } => {
                    driver.refuse_turns_reserving(Arc::clone(&reserved));
                }
                #[cfg(any(feature = "tokio", feature = "beam-core"))]
                _ => {}
            }
            resident
        });
        (removed, reserved)
    }

    /// Reserve `key` and remove its activation, waiting until `deadline` for one that is
    /// starting.
    fn begin_purge_blocking(
        &self,
        key: &GrainKey,
        deadline: Instant,
    ) -> Result<(Option<ResidentHandle>, Arc<PurgeReservation>), GrainError> {
        loop {
            let mut wait_pair: Option<Arc<(Mutex<bool>, Condvar)>> = None;
            match self.slots.try_begin_purge(key, || {
                let p = Arc::new((Mutex::new(false), Condvar::new()));
                wait_pair = Some(Arc::clone(&p));
                SlotWaiter::Sync(p)
            }) {
                PurgeProbe::Acquired(removed) => return Ok(self.reserve_purged(key, removed)),
                PurgeProbe::Waiting => {
                    if let Some(pair) = wait_pair
                        && !wait_sync_slot_until(&pair, deadline)
                    {
                        return Err(GrainError::CallTimedOut);
                    }
                }
            }
        }
    }

    /// Stop a resident already removed from `GrainSlotTable` without passivating it, and wait
    /// until it confirms. `fenced` runs once on every path, as soon as the activation can
    /// serve nothing more (a Rust activation has then stopped, and a BEAM activation is
    /// fenced while its process may still finish the callback it is running), or once
    /// waiting for that times out; its argument says which.
    fn evict_removed_blocking(
        self: &Arc<Self>,
        removed: ResidentHandle,
        deadline: Instant,
        fenced: impl FnOnce(bool),
    ) -> Result<(), GrainError> {
        #[cfg(any(feature = "tokio", feature = "beam-core"))]
        let (done, slot) = ReplyResponder::new_sync();
        #[cfg(any(feature = "tokio", feature = "beam-core"))]
        let left = || deadline.saturating_duration_since(Instant::now());
        match removed {
            #[cfg(feature = "tokio")]
            ResidentHandle::Async(handle) => {
                // A closed mailbox means the activation already stopped.
                if handle
                    .mail
                    .send(GrainEnvelope::EvictWithoutPassivate {
                        reason: GrainError::GrainNotFound,
                        done: Some(done),
                    })
                    .is_err()
                {
                    fenced(true);
                    return Ok(());
                }
                let stopped = wait_sync_reply_blocking(&slot, left());
                fenced(stopped.is_ok());
                stopped.map(drop)
            }
            #[cfg(feature = "beam-core")]
            ResidentHandle::Beam(actor) => {
                // The eviction fences and unregisters the activation at once, but its process
                // stops only when it reads the eviction.
                self.enqueue_envelope_to_beam_actor(
                    &actor,
                    GrainEnvelope::EvictWithoutPassivate {
                        reason: GrainError::GrainNotFound,
                        done: Some(done),
                    },
                );
                fenced(true);
                wait_sync_reply(&slot, left())?;
                self.beam.wait_for_actor_exit(&actor, deadline)
            }
            ResidentHandle::Sync { driver, .. } => {
                let stopped = stop_sync_by(driver.as_ref(), deadline);
                fenced(stopped);
                if stopped {
                    Ok(())
                } else {
                    Err(GrainError::CallTimedOut)
                }
            }
        }
    }

    /// Purge a reserved `key`'s storage, local reminders, and cached minority branch, then
    /// admit activation again. No slot shard lock is held, so the adapter may call back into
    /// this host.
    fn purge_reserved(
        &self,
        key: &GrainKey,
        reserved: Arc<PurgeReservation>,
    ) -> Result<bool, GrainError> {
        let store = self.store_for_grain_type(&key.grain_type);
        let purged = store.purge_grain(key);
        self.forget_local_branch(key);
        self.reminders
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear_for_key(key);
        drop(reserved);
        Ok(purged?)
    }

    fn store_for_grain_type(&self, grain_type: &Atom) -> Arc<dyn GrainStorageAdapter> {
        #[cfg(feature = "tokio")]
        if let Some(f) = self
            .async_types
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(grain_type)
        {
            return Arc::clone(f.store());
        }
        if let Some(f) = self
            .sync_types
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(grain_type)
        {
            return Arc::clone(f.store());
        }
        #[cfg(feature = "beam-core")]
        if let Some(bt) = self.beam.get_type(grain_type) {
            return Arc::clone(&bt.store);
        }
        self.default_store()
    }

    /// Evict `key` from in-memory residents (without writing a snapshot), clear its local
    /// scheduled reminders and cached minority branch, and purge its
    /// snapshot/journal/reminders/branches from its backing [`GrainStorageAdapter`] while
    /// advancing its monotonic fencing epoch. The store keeps the IDs of branches already
    /// merged, so a late write of one still fails with `StorageError::BranchSealed`.
    ///
    /// # Errors
    ///
    /// Returns [`GrainError`] if the backing storage purge fails, or
    /// [`GrainError::HandoffFailed`] if the activation does not confirm it stopped within
    /// `timeout`; storage is then left as it was.
    ///
    /// # Panics
    ///
    /// Panics on a DREAM scheduler or fiber, or when called directly on a single-threaded
    /// Tokio runtime. From Tokio, you can await `evict_and_purge_grain`.
    pub fn evict_and_purge_grain_blocking(
        self: &Arc<Self>,
        key: &GrainKey,
        timeout: Duration,
    ) -> Result<bool, GrainError> {
        crate::blocking::run(|| {
            let deadline = instant_after(timeout);
            let (removed, reserved) = self.begin_purge_blocking(key, deadline)?;
            let Some(removed) = removed else {
                return self.purge_reserved(key, reserved);
            };
            let mut purged = None;
            let evicted = self.evict_removed_blocking(removed, deadline, |stopped| {
                if stopped {
                    purged = Some(self.purge_reserved(key, reserved));
                }
            });
            match purged {
                Some(purged) => purged,
                None => evicted.map(|()| false),
            }
        })
    }

    /// Async counterpart to [`Self::evict_and_purge_grain_blocking`] (`feature = "tokio"`).
    ///
    /// Awaits slot transitions and eviction asynchronously without blocking any Tokio worker
    /// (safe on both `current_thread` and `multi_thread` runtimes), offloads blocking storage
    /// purge I/O off-scheduler, and finishes releasing the purge reservation even if
    /// the returned future is dropped.
    ///
    /// # Errors
    ///
    /// As [`Self::evict_and_purge_grain_blocking`].
    #[cfg(feature = "tokio")]
    pub async fn evict_and_purge_grain(
        self: &Arc<Self>,
        key: &GrainKey,
        timeout: Duration,
    ) -> Result<bool, GrainError> {
        let host = Arc::clone(self);
        let key = key.clone();
        let runtime = self
            .tokio_handle_opt()
            .ok_or_else(|| GrainError::HandoffFailed("tokio runtime handle unavailable".into()))?;
        let deadline = instant_after(timeout);
        let purge = runtime.spawn(async move {
            let left = || deadline.saturating_duration_since(Instant::now());
            let timed_out = || GrainError::CallTimedOut;
            let (removed, reserved) = loop {
                let mut wait_rx: Option<tokio::sync::oneshot::Receiver<()>> = None;
                match host.slots.try_begin_purge(&key, || {
                    let (tx, rx) = tokio::sync::oneshot::channel();
                    wait_rx = Some(rx);
                    SlotWaiter::Async(tx)
                }) {
                    PurgeProbe::Acquired(removed) => break host.reserve_purged(&key, removed),
                    PurgeProbe::Waiting => {
                        if let Some(rx) = wait_rx
                            && tokio::time::timeout(left(), rx).await.is_err()
                        {
                            return Err(timed_out());
                        }
                    }
                }
            };

            if let Some(resident) = removed {
                let (done, done_rx) = ReplyResponder::new_async();
                let done = Some(done);
                match resident {
                    ResidentHandle::Async(handle) => {
                        if handle
                            .mail
                            .send(GrainEnvelope::EvictWithoutPassivate {
                                reason: GrainError::GrainNotFound,
                                done,
                            })
                            .is_ok()
                        {
                            match tokio::time::timeout(left(), done_rx).await {
                                Ok(Ok(Ok(_))) => {}
                                Ok(Ok(Err(e))) => return Err(e),
                                Ok(Err(_)) => {}
                                Err(_) => return Err(timed_out()),
                            }
                        }
                    }
                    #[cfg(feature = "beam-core")]
                    ResidentHandle::Beam(actor) => {
                        host.enqueue_envelope_to_beam_actor(
                            &actor,
                            GrainEnvelope::EvictWithoutPassivate {
                                reason: GrainError::GrainNotFound,
                                done,
                            },
                        );
                        match tokio::time::timeout(left(), done_rx).await {
                            Ok(Ok(Ok(_))) => {}
                            Ok(Ok(Err(e))) => return Err(e),
                            Ok(Err(_)) => {}
                            Err(_) => return Err(timed_out()),
                        }
                        let host_wait = Arc::clone(&host);
                        let wait_res = tokio::task::spawn_blocking(move || {
                            host_wait.beam.wait_for_actor_exit(&actor, deadline)
                        })
                        .await;
                        match wait_res {
                            Ok(Ok(())) => {}
                            Ok(Err(e)) => return Err(e),
                            Err(join) if join.is_panic() => {
                                std::panic::resume_unwind(join.into_panic())
                            }
                            Err(_) => {
                                return Err(GrainError::HandoffFailed(
                                    "the runtime shut down during the purge".into(),
                                ));
                            }
                        }
                    }
                    ResidentHandle::Sync { driver, .. } => {
                        let stop = tokio::task::spawn_blocking(move || {
                            stop_sync_by(driver.as_ref(), deadline)
                        });
                        if !matches!(tokio::time::timeout(left(), stop).await, Ok(Ok(true))) {
                            return Err(timed_out());
                        }
                    }
                }
            }

            let store = host.store_for_grain_type(&key.grain_type);
            let key_for_store = key.clone();
            let purged = host
                .storage_exec
                .run_async(&store, move |s| Ok(s.purge_grain(&key_for_store)?))
                .await;
            host.forget_local_branch(&key);
            host.reminders
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clear_for_key(&key);
            drop(reserved);
            purged
        });
        match purge.await {
            Ok(purged) => purged,
            Err(join) if join.is_panic() => std::panic::resume_unwind(join.into_panic()),
            Err(_) => Err(GrainError::HandoffFailed(
                "the runtime shut down during the purge".into(),
            )),
        }
    }

    // ========================================================================
    // Multi-Node `dreamvm_cluster::grain_dist` Arbiter, Probes, & Live Handoffs
    // ========================================================================

    /// Attach a [`dreamvm_cluster::CoreDreamNode`] to this [`GrainHost`], spawning the
    /// `__dreamvm_grain_dist` RPC endpoint and discovering connected peers' `(NodeName, creation)`
    /// incarnations (`features = ["grains", "cluster", "tokio"]`).
    ///
    /// # Errors
    ///
    /// Returns [`GrainError`] if spawning the cluster endpoint fails; routing then stays as
    /// it was before the call.
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    pub async fn enable_cluster_routing(
        self: &Arc<Self>,
        sdk_node: &crate::Node,
        core_node: Arc<dreamvm_cluster::CoreDreamNode>,
        configured_voters: impl IntoIterator<Item = NodeName>,
    ) -> Result<Arc<ClusterGrainCoordinator>, GrainError> {
        let _enabling = self.cluster_enable.lock().await;
        if let Some(cs) = self.cluster_host_state() {
            Self::spawn_cluster_lease_ticker(self, &cs);
            self.refresh_connected_ring_members().await;
            return Ok(Arc::clone(&cs.coord));
        }

        // The endpoint is admitted first and serves once routing is published; until then
        // its mail waits in order. A refused or cancelled spawn publishes nothing.
        let (published_tx, published_rx) = tokio::sync::oneshot::channel::<Arc<ClusterHostState>>();
        let host_for_proc = Arc::clone(self);
        sdk_node
            .spawn_process(
                crate::ProcessSpec::async_task(move |mut ctx| async move {
                    ctx.ready();
                    let Ok(cs_for_proc) = published_rx.await else {
                        return Ok(());
                    };
                    while let Some(delivery) = ctx.recv::<(u8, u64, String, Bytes)>().await {
                        let crate::Delivery::Info((kind, rpc_id, from_node_str, body)) = delivery
                        else {
                            continue;
                        };
                        if kind == 2 {
                            // Inbound RPC response
                            let tx_opt = cs_for_proc
                                .pending_rpcs
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner)
                                .remove(&rpc_id);
                            if let Some(tx) = tx_opt {
                                let _ = tx.send(body.into_vec());
                            }
                            continue;
                        }
                        if kind == 3 {
                            // Forwarded live-handoff `Call` reply from target node
                            let waiter_opt = cs_for_proc.take_forwarded(rpc_id);
                            if let Some(waiter) = waiter_opt {
                                let res = match ClusterGrainRpcResp::decode_bytes(body.as_slice()) {
                                    Ok(ClusterGrainRpcResp::CallOk { reply, residence }) => {
                                        cs_for_proc.note_remote_run(&waiter, residence);
                                        Ok(reply.into_vec())
                                    }
                                    Ok(ClusterGrainRpcResp::Err(e)) => Err(e),
                                    Ok(other) => Err(GrainError::HandoffFailed(format!(
                                        "unexpected forwarded call reply {other:?}"
                                    ))),
                                    Err(e) => Err(e),
                                };
                                waiter.resolve(res);
                            }
                            continue;
                        }
                        if kind == 1 {
                            // Decode once. Process `Hello` and `Wire` (`HandoffFrame`,
                            // `LeaseReq`, `ProbeReq`, `CacheHint`) inline in strict mailbox
                            // FIFO order so streamed `StateChunk` / `ForwardedEnvelope` /
                            // `HandoffFlushed` frames NEVER race ahead of `BeginHandoff`
                            // across spawned tasks!
                            let req = match ClusterGrainRpcReq::decode_bytes(body.as_slice()) {
                                Ok(req) => req,
                                Err(e) => {
                                    cs_for_proc
                                        .reply_rpc(
                                            &from_node_str,
                                            rpc_id,
                                            &ClusterGrainRpcResp::Err(e),
                                        )
                                        .await;
                                    continue;
                                }
                            };
                            let inline_resp = match &req {
                                ClusterGrainRpcReq::Hello => {
                                    let m = cs_for_proc.coord.local_member();
                                    Some(ClusterGrainRpcResp::Hello {
                                        creation: m.creation,
                                        slot: m.node_slot,
                                    })
                                }
                                ClusterGrainRpcReq::PreflightHandoff {
                                    grain_type,
                                    grain_id,
                                    ..
                                } => Some(
                                    host_for_proc
                                        .handle_preflight_handoff(grain_type, grain_id.as_slice()),
                                ),
                                ClusterGrainRpcReq::Wire(wire_bytes) => {
                                    match host_for_proc.handle_inbound_wire_message(
                                        &cs_for_proc,
                                        wire_bytes.as_slice(),
                                    ) {
                                        WireReply::Now(resp) => Some(resp),
                                        WireReply::AfterActivation(pending) => {
                                            // Answer once the grain has activated, without
                                            // holding up the frames that follow.
                                            let cs_reply = Arc::clone(&cs_for_proc);
                                            if let Some(th) = host_for_proc.tokio_handle_opt() {
                                                th.spawn(async move {
                                                    let resp = pending.await;
                                                    cs_reply
                                                        .reply_rpc(&from_node_str, rpc_id, &resp)
                                                        .await;
                                                });
                                            }
                                            continue;
                                        }
                                    }
                                }
                                _ => None,
                            };
                            if let Some(resp) = inline_resp {
                                cs_for_proc.reply_rpc(&from_node_str, rpc_id, &resp).await;
                                continue;
                            }

                            let host_spawn = Arc::clone(&host_for_proc);
                            let cs_spawn = Arc::clone(&cs_for_proc);
                            if let Some(th) = host_for_proc.tokio_handle_opt() {
                                th.spawn(async move {
                                    let resp =
                                        host_spawn.handle_inbound_cluster_rpc(&cs_spawn, req).await;
                                    cs_spawn.reply_rpc(&from_node_str, rpc_id, &resp).await;
                                });
                            }
                        }
                    }
                    Ok(())
                })
                .registered(Atom::known(GRAIN_DIST_PROC_NAME)),
            )
            .await
            .map_err(|e| {
                GrainError::HandoffFailed(format!("spawn grain_dist daemon failed: {e}"))
            })?;

        let local_name = core_node.local_name();
        let local_creation = core_node.creation();
        let local_slot = cluster_node_slot(&local_name);
        let local_member = RingMember::new(local_name, local_creation, local_slot);
        let coord = Arc::new(ClusterGrainCoordinator::with_shared_state(
            local_member,
            configured_voters,
            current_epoch_ms(),
            self.arbiter.shared_cluster_view().clone(),
            Arc::clone(&self.directory),
            Arc::clone(&self.quorum),
            Arc::clone(&self.semaphore),
        ));
        coord.set_lease_ttl(self.min_registered_lease_ttl());
        let cs = Arc::new(ClusterHostState {
            sdk_node: sdk_node.clone(),
            core_node,
            coord: Arc::clone(&coord),
            pending_rpcs: Mutex::new(HashMap::new()),
            forwarded_calls: Mutex::new(HashMap::new()),
            incoming_handoffs: Mutex::new(HashMap::new()),
            handoff_hints: Mutex::new(HashMap::new()),
            lease_ticker_started: AtomicBool::new(false),
            lease_rounds: tokio::sync::Mutex::new(()),
            heal_merges: Mutex::new(HealMerges::default()),
            store_conflicts: Mutex::new(HashMap::new()),
            #[cfg(test)]
            frame_hook: Mutex::new(None),
        });
        *self
            .cluster_state
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(Arc::clone(&cs));
        let _ = published_tx.send(Arc::clone(&cs));
        Self::spawn_cluster_lease_ticker(self, &cs);

        self.refresh_connected_ring_members().await;
        Ok(coord)
    }

    pub(crate) fn sync_cluster_lease_ttl(&self) {
        #[cfg(all(feature = "cluster", feature = "tokio"))]
        {
            if let Some(cs) = self
                .cluster_state
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .as_ref()
            {
                let effective = cs.coord.lease_ttl().min(self.min_registered_lease_ttl());
                cs.coord.set_lease_ttl(effective);
            }
        }
    }

    #[cfg(all(feature = "cluster", feature = "tokio"))]
    fn effective_cluster_lease_ttl(&self, cs: &ClusterHostState) -> Duration {
        cs.coord
            .lease_ttl()
            .min(self.min_registered_lease_ttl())
            .max(MIN_LEASE_TTL)
    }

    #[cfg(all(feature = "cluster", feature = "tokio"))]
    fn min_registered_lease_ttl(&self) -> Duration {
        let mut min_ttl = DEFAULT_LEASE_TTL;
        for f in self
            .sync_types
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
        {
            if let PartitionPolicy::Consistency { lease_ttl } = f.options().partition {
                min_ttl = min_ttl.min(lease_ttl);
            }
        }
        for f in self
            .async_types
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
        {
            if let PartitionPolicy::Consistency { lease_ttl } = f.options().partition {
                min_ttl = min_ttl.min(lease_ttl);
            }
        }
        #[cfg(feature = "beam-core")]
        if let Some(b_ttl) = self.beam.min_lease_ttl() {
            min_ttl = min_ttl.min(b_ttl);
        }
        min_ttl.max(MIN_LEASE_TTL)
    }

    #[cfg(all(feature = "cluster", feature = "tokio"))]
    fn spawn_cluster_lease_ticker(host: &Arc<Self>, cs: &Arc<ClusterHostState>) {
        // Without a runtime yet, a later call starts the ticker.
        let Some(th) = host.tokio_handle_opt() else {
            return;
        };
        if cs.lease_ticker_started.swap(true, Ordering::AcqRel) {
            return;
        }
        let weak = Arc::downgrade(host);
        let cs_weak = Arc::downgrade(cs);
        th.spawn(async move {
            let mut round_start = tokio::time::Instant::now();
            loop {
                let interval = match (weak.upgrade(), cs_weak.upgrade()) {
                    (Some(strong), Some(cs_strong)) => {
                        (strong.effective_cluster_lease_ttl(&cs_strong) / 3)
                            .min(Duration::from_millis(500))
                    }
                    _ => break,
                };
                // From the last round's start, as its lease runs, not from its end.
                tokio::time::sleep_until(round_start + interval).await;
                let (Some(strong), Some(cs_strong)) = (weak.upgrade(), cs_weak.upgrade()) else {
                    break;
                };
                if strong.is_core_stopped() {
                    break;
                }
                round_start = tokio::time::Instant::now();
                strong.sweep_handoffs(&cs_strong);
                strong
                    .renew_cluster_lease_once(&cs_strong)
                    .await
                    .detach_all();
            }
        });
    }

    /// Ask the connected ring members to renew this node's lease, until a majority has. The
    /// heartbeats still unanswered then are returned: they only note their peers' stores.
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    async fn renew_cluster_lease_once(
        self: &Arc<Self>,
        cs: &Arc<ClusterHostState>,
    ) -> tokio::task::JoinSet<Option<LeaseHeartbeatAck>> {
        let _round = cs.lease_rounds.lock().await;
        let mut heartbeats = tokio::task::JoinSet::new();
        let hb_req = cs
            .coord
            .build_lease_heartbeat(current_epoch_ms(), self.durable_store_ids());
        let sent_at_ms = hb_req.sent_at_ms;
        let Ok(wire_bytes) = GrainWireMessage::LeaseReq(hb_req).encode_etf() else {
            return heartbeats;
        };
        let connected: HashSet<NodeName> = cs.core_node.cluster_members().into_iter().collect();
        let ring = cs.coord.current_ring();
        let rpc_timeout = (self.effective_cluster_lease_ttl(cs) / 2)
            .min(Duration::from_millis(400))
            .max(Duration::from_millis(20));

        for member in ring.members() {
            if member.node == cs.coord.local_member().node || !connected.contains(&member.node) {
                continue;
            }
            let host = Arc::clone(self);
            let cs = Arc::clone(cs);
            let peer = member.node.clone();
            let req = ClusterGrainRpcReq::Wire(Bytes::from(wire_bytes.clone()));
            heartbeats.spawn(async move {
                let resp = host.send_cluster_rpc(&cs, &peer, &req, rpc_timeout).await;
                let Ok(ClusterGrainRpcResp::Wire(Some(ack))) = resp else {
                    return None;
                };
                match GrainWireMessage::decode_etf(ack.as_slice()) {
                    Ok(GrainWireMessage::LeaseAck(ack)) if ack.echoed_sent_at_ms == sent_at_ms => {
                        host.note_peer_stores(&cs, &ack.voter_node, &ack.durable_stores);
                        Some(ack)
                    }
                    _ => None,
                }
            });
        }

        // This node alone may be the majority.
        let mut acks = Vec::new();
        while !cs.coord.record_lease_acks(&acks, current_epoch_ms()) {
            let Some(answer) = heartbeats.join_next().await else {
                break;
            };
            acks.extend(answer.ok().flatten());
        }
        self.start_heal_merges(cs);
        heartbeats
    }

    /// Back in the majority, merge the branches this node wrote into their running main
    /// copies. Each merge routes like a call but never activates a main copy: one that is
    /// not running merges the branches when it next activates.
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    fn start_heal_merges(self: &Arc<Self>, cs: &Arc<ClusterHostState>) {
        if !self
            .quorum
            .is_lease_valid(cs.coord.lease_ttl(), current_epoch_ms())
        {
            return;
        }
        let Some(th) = self.tokio_handle_opt() else {
            return;
        };
        let batch = cs
            .heal_merges
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .start_batch();
        for key in batch {
            let host = Arc::clone(self);
            let cs = Arc::clone(cs);
            th.spawn(async move {
                let outcome = host
                    .dispatch_clustered_async_call(&cs, &key, RoutedOp::Merge { activate: false })
                    .await;
                cs.heal_merges
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .finish(&key, &outcome);
            });
        }
    }

    /// The cluster-wide key of the store of each durable grain type registered here, as
    /// heartbeats name them. The stores are collected under the registry locks and asked for
    /// their IDs after those are released, so an adapter's `store_id` may call back into
    /// this host.
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    fn durable_store_ids(&self) -> Vec<(Atom, u128)> {
        let durable = |options: GrainOptions| options.durability != DurabilityMode::None;
        let mut stores: Vec<(Atom, Arc<dyn GrainStorageAdapter>)> = self
            .sync_types
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .filter(|(_, f)| durable(f.options()))
            .map(|(t, f)| (t.clone(), Arc::clone(f.store())))
            .collect();
        stores.extend(
            self.async_types
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .iter()
                .filter(|(_, f)| durable(f.options()))
                .map(|(t, f)| (t.clone(), Arc::clone(f.store()))),
        );
        #[cfg(feature = "beam-core")]
        stores.extend(
            self.beam
                .types
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .iter()
                .filter(|(_, t)| durable(t.options))
                .map(|(name, t)| (name.clone(), Arc::clone(&t.store))),
        );
        stores
            .into_iter()
            .map(|(grain_type, store)| (grain_type, cluster_store_key(store.store_id())))
            .collect()
    }

    /// The options `grain_type` is registered with here, whatever kind of grain it is.
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    fn hosted_options(&self, grain_type: &Atom) -> Option<GrainOptions> {
        #[cfg(feature = "beam-core")]
        if let Some(t) = self.beam.get_type(grain_type) {
            return Some(t.options);
        }
        if let Some(f) = self
            .async_types
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(grain_type)
        {
            return Some(f.options());
        }
        self.sync_types
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(grain_type)
            .map(|f| f.options())
    }

    /// Refuse a move of `key` into or out of this node while a peer stores its type
    /// elsewhere: the target would keep writing the grain to a store the others do not read.
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    fn check_shared_store_for_move(&self, key: &GrainKey) -> Result<(), GrainError> {
        match self.hosted_options(&key.grain_type) {
            Some(options) => self.check_shared_store(key, options),
            None => Ok(()),
        }
    }

    /// Record which of `peer`'s durable grain types use a store other than this node's.
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    fn note_peer_stores(
        &self,
        cs: &ClusterHostState,
        peer: &NodeName,
        peer_stores: &[(Atom, u128)],
    ) {
        let local = self.durable_store_ids();
        let mut recorded = cs
            .store_conflicts
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let types = recorded.entry(peer.clone()).or_default();
        for (grain_type, id) in peer_stores {
            match local
                .iter()
                .find(|(local_type, _)| local_type == grain_type)
            {
                Some((_, local_id)) if local_id != id => {
                    if !types.contains(grain_type) {
                        types.push(grain_type.clone());
                    }
                }
                // Only a report of the same store clears a recorded conflict: a peer that
                // went away may have written state this node's store lacks.
                Some(_) => types.retain(|t| t != grain_type),
                None => {}
            }
        }
        if types.is_empty() {
            recorded.remove(peer);
        }
    }

    /// Refuse to activate a durable grain whose type a peer stores elsewhere: the activation
    /// would read this node's copy of its state, which that peer does not write.
    fn check_shared_store(&self, key: &GrainKey, options: GrainOptions) -> Result<(), GrainError> {
        #[cfg(all(feature = "cluster", feature = "tokio"))]
        if options.durability != DurabilityMode::None
            && let Some(cs) = self.cluster_host_state()
            && let Some(node) = cs
                .store_conflicts
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .iter()
                .find(|(_, types)| types.contains(&key.grain_type))
                .map(|(node, _)| node.clone())
        {
            return Err(GrainError::StoreMismatch {
                grain_type: key.grain_type.clone(),
                node,
            });
        }
        #[cfg(not(all(feature = "cluster", feature = "tokio")))]
        let _ = (key, options);
        Ok(())
    }

    #[cfg(all(feature = "cluster", feature = "tokio"))]
    fn cluster_host_state(&self) -> Option<Arc<ClusterHostState>> {
        self.cluster_state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Borrow the attached [`ClusterGrainCoordinator`] if cluster routing is enabled.
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    #[must_use]
    pub fn cluster_coordinator(&self) -> Option<Arc<ClusterGrainCoordinator>> {
        self.cluster_state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .map(|cs| Arc::clone(&cs.coord))
    }

    /// Number of cluster grain RPCs sent from this node that have not received
    /// their reply yet. Test observability for peer discovery concurrency.
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    #[doc(hidden)]
    #[must_use]
    pub fn pending_cluster_rpc_count(&self) -> usize {
        self.cluster_state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .map_or(0, |cs| {
                cs.pending_rpcs
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .len()
            })
    }

    /// Expire the quorum lease, evict local Consistency residents, and wait for their departure.
    ///
    /// Heartbeat renewals remain paused until [`Self::restore_grain_lease_heartbeats`].
    ///
    /// # Errors
    ///
    /// Returns an error if clustering is disabled, an eviction cannot be observed by
    /// `timeout`, or a captured epoch remains in the slots or directory.
    #[cfg(all(feature = "cluster", feature = "tokio", feature = "test-observability"))]
    pub fn expire_cluster_lease_now_and_wait(
        self: &Arc<Self>,
        timeout: Duration,
    ) -> Result<Vec<(GrainKey, GrainEpoch)>, GrainError> {
        let deadline = instant_after(timeout);
        let coord = self
            .cluster_coordinator()
            .ok_or_else(|| GrainError::HandoffFailed("grain cluster is disabled".into()))?;
        coord.force_expire_lease_now();

        let batch: Vec<_> = self
            .slots
            .snapshot_residents()
            .into_iter()
            .filter(|(_, _, handle)| handle.is_consistency_policy())
            .map(|(key, epoch, handle)| {
                let waiter =
                    self.capture_passivation(&key, epoch, Self::blocking_passivation_waiter);
                (key, epoch, handle, waiter)
            })
            .collect();
        for (_, _, handle, _) in &batch {
            self.dispatch_grain_control(
                handle,
                GrainEnvelope::EvictWithoutPassivate {
                    reason: GrainError::LeaseExpired,
                    done: None,
                },
                None,
            );
        }
        let mut departed = Vec::with_capacity(batch.len());
        let mut failure = None;
        for (key, epoch, _, waiter) in batch {
            let result = waiter.and_then(|waiter| {
                if let Some((_guard, pair)) = waiter {
                    Self::wait_blocking_passivation(&pair, deadline)?;
                }
                if self.slots.contains_epoch(&key, epoch)
                    || self
                        .directory
                        .lookup(&key)
                        .is_some_and(|res| res.epoch == epoch)
                {
                    return Err(GrainError::HandoffFailed(format!(
                        "grain {} still holds expired epoch {}",
                        key.grain_type, epoch.0
                    )));
                }
                Ok(())
            });
            match result {
                Ok(()) => departed.push((key, epoch)),
                Err(err) => {
                    failure.get_or_insert(err);
                }
            }
        }
        failure.map_or(Ok(departed), Err)
    }

    /// Resume heartbeat renewals after [`Self::expire_cluster_lease_now_and_wait`].
    #[cfg(all(feature = "cluster", feature = "tokio", feature = "test-observability"))]
    pub fn restore_grain_lease_heartbeats(&self) {
        if let Some(coord) = self.cluster_coordinator() {
            coord.restore_lease_heartbeats();
        }
    }

    /// Discover `(NodeName, creation)` across all currently connected distribution peers and
    /// update the consistent-hash arbiter ring and majority quorum lease.
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    pub async fn refresh_connected_ring_members(self: &Arc<Self>) -> u32 {
        let Some(cs) = self
            .cluster_state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
        else {
            return self.arbiter.ring_view_epoch();
        };

        // Numbered before the peers are read, so a refresh that finishes late cannot bring
        // back an older membership.
        let refresh = cs.coord.begin_membership_refresh();
        let peers = cs.core_node.cluster_members();
        // Probe every peer concurrently: one slow peer must not stretch the
        // whole discovery round by its timeout.
        let mut futs = FuturesUnordered::new();
        for peer in peers {
            if peer == cs.coord.local_member().node {
                continue;
            }
            let cs = Arc::clone(&cs);
            futs.push(async move {
                let resp = self
                    .send_cluster_rpc(
                        &cs,
                        &peer,
                        &ClusterGrainRpcReq::Hello,
                        Duration::from_millis(750),
                    )
                    .await;
                (peer, resp)
            });
        }
        let mut live_members = vec![cs.coord.local_member().clone()];
        while let Some((peer, res)) = futs.next().await {
            if let Ok(ClusterGrainRpcResp::Hello { creation, slot }) = res {
                live_members.push(RingMember::new(peer, creation, slot));
            }
        }
        let view = cs.coord.apply_membership(refresh, live_members);
        // Every peer's stores are known once this returns.
        let _ = self.renew_cluster_lease_once(&cs).await.join_all().await;
        self.reconcile_clustered_reminders();
        view
    }

    #[cfg(all(feature = "cluster", feature = "tokio"))]
    fn handle_preflight_handoff(&self, grain_type: &str, grain_id: &[u8]) -> ClusterGrainRpcResp {
        let key = match GrainKey::from_type_str(grain_type, grain_id) {
            Ok(k) => k,
            Err(e) => return ClusterGrainRpcResp::Err(GrainError::InvalidKey(e.to_string())),
        };
        if self.hosted_options(&key.grain_type).is_none() {
            return ClusterGrainRpcResp::Err(GrainError::GrainNotFound);
        }
        if let Err(err) = self.check_shared_store_for_move(&key) {
            return ClusterGrainRpcResp::Err(err);
        }
        ClusterGrainRpcResp::PreflightOk
    }

    #[cfg(all(feature = "cluster", feature = "tokio"))]
    async fn preflight_handoff(
        &self,
        cs: &Arc<ClusterHostState>,
        target_node: &NodeName,
        key: &GrainKey,
        from_epoch: GrainEpoch,
    ) -> Result<(), GrainError> {
        let req = ClusterGrainRpcReq::PreflightHandoff {
            grain_type: key.grain_type.as_str().to_owned(),
            grain_id: Bytes::from(key.grain_id.to_vec()),
            from_epoch: from_epoch.as_u64(),
        };
        match self
            .send_cluster_rpc(cs, target_node, &req, handoff::HANDOFF_FRAME_TIMEOUT)
            .await?
        {
            ClusterGrainRpcResp::PreflightOk => Ok(()),
            ClusterGrainRpcResp::Err(e) => Err(e),
            other => Err(GrainError::HandoffFailed(format!(
                "target refused preflight handoff, got {other:?}"
            ))),
        }
    }

    #[cfg(all(feature = "cluster", feature = "tokio"))]
    async fn send_cluster_rpc(
        &self,
        cs: &Arc<ClusterHostState>,
        target_node: &NodeName,
        req: &ClusterGrainRpcReq,
        timeout: Duration,
    ) -> Result<ClusterGrainRpcResp, GrainError> {
        /// Removes the pending reply entry however the RPC ends, including when its caller
        /// drops the future.
        struct PendingRpc<'a> {
            cs: &'a ClusterHostState,
            rpc_id: u64,
        }
        impl Drop for PendingRpc<'_> {
            fn drop(&mut self) {
                self.cs
                    .pending_rpcs
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&self.rpc_id);
            }
        }

        let req_bytes = req.encode_bytes()?;
        let rpc_id = self.bump_seq();
        let (tx, rx) = tokio::sync::oneshot::channel();
        cs.pending_rpcs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(rpc_id, tx);
        let _pending = PendingRpc { cs, rpc_id };

        let dest =
            crate::NodeDest::name_on_node(Atom::known(GRAIN_DIST_PROC_NAME), target_node.clone());
        let from_str = cs.coord.local_member().node.as_str().to_owned();
        if let Err(send_err) = cs
            .sdk_node
            .send(dest, (1_u8, rpc_id, from_str, Bytes::from(req_bytes)))
            .await
        {
            return Err(GrainError::HandoffFailed(format!(
                "cluster grain RPC send to {target_node} failed: {send_err}"
            )));
        }

        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(resp_bytes)) => ClusterGrainRpcResp::decode_bytes(&resp_bytes),
            Ok(Err(_)) => Err(GrainError::HandoffFailed(
                "cluster RPC reply channel closed".into(),
            )),
            Err(_) => Err(GrainError::CallTimedOut),
        }
    }

    /// Record that `key` moved from here, as `move_hint`, when the directory admits the move.
    /// A move that loses to a newer residence published meanwhile records nothing.
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    fn publish_handoff_hint(
        &self,
        cs: &ClusterHostState,
        key: &GrainKey,
        move_hint: GrainCacheHint,
    ) {
        if cs.coord.apply_cache_hint(&move_hint) {
            cs.handoff_hints
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(key.clone(), move_hint);
        }
    }

    /// This node's record that `key` moved, while the directory still names the residence it
    /// moved to. A record the directory has since replaced is dropped.
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    fn current_handoff_hint(
        &self,
        cs: &ClusterHostState,
        key: &GrainKey,
    ) -> Option<GrainCacheHint> {
        let mut hints = cs
            .handoff_hints
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let hint = hints.get(key)?.clone();
        if let GrainCacheHint::GrainMoved {
            new_node_slot,
            new_creation,
            new_pid,
            new_epoch,
            schema,
            ..
        } = &hint
        {
            let moved = GrainResidence {
                pid: *new_pid,
                node_slot: *new_node_slot,
                creation: *new_creation,
                epoch: *new_epoch,
                schema: *schema,
            };
            if self.directory.lookup(key) != Some(moved) {
                hints.remove(key);
                return None;
            }
        }
        Some(hint)
    }

    #[cfg(all(feature = "cluster", feature = "tokio"))]
    fn no_local_activation_hint(
        &self,
        cs: &ClusterHostState,
        key: GrainKey,
        expected_epoch: u64,
    ) -> ClusterGrainRpcResp {
        if let Some(hint) = self.current_handoff_hint(cs, &key)
            && let Ok(b) = GrainWireMessage::CacheHint(hint).encode_etf()
        {
            return ClusterGrainRpcResp::Hint(Bytes::from(b));
        }
        let passivated = GrainCacheHint::GrainPassivated {
            key,
            epoch: GrainEpoch(expected_epoch),
        };
        match GrainWireMessage::CacheHint(passivated).encode_etf() {
            Ok(b) => ClusterGrainRpcResp::Hint(Bytes::from(b)),
            Err(e) => ClusterGrainRpcResp::Err(e),
        }
    }

    #[cfg(all(feature = "cluster", feature = "tokio"))]
    fn handle_inbound_wire_message(
        self: &Arc<Self>,
        cs: &Arc<ClusterHostState>,
        wire_bytes: &[u8],
    ) -> WireReply {
        let resp = match GrainWireMessage::decode_etf(wire_bytes) {
            Ok(GrainWireMessage::ProbeReq(probe)) => {
                let resp = cs.coord.handle_residence_probe(&probe);
                match GrainWireMessage::ProbeResp(resp).encode_etf() {
                    Ok(b) => ClusterGrainRpcResp::Wire(Some(Bytes::from(b))),
                    Err(e) => ClusterGrainRpcResp::Err(e),
                }
            }
            Ok(GrainWireMessage::LeaseReq(hb)) => {
                self.note_peer_stores(cs, &hb.from_node, &hb.durable_stores);
                if let Some(ack) = cs
                    .coord
                    .handle_lease_heartbeat(&hb, self.durable_store_ids())
                {
                    match GrainWireMessage::LeaseAck(ack).encode_etf() {
                        Ok(b) => ClusterGrainRpcResp::Wire(Some(Bytes::from(b))),
                        Err(e) => ClusterGrainRpcResp::Err(e),
                    }
                } else {
                    ClusterGrainRpcResp::Wire(None)
                }
            }
            Ok(GrainWireMessage::CacheHint(hint)) => {
                cs.coord.apply_cache_hint(&hint);
                ClusterGrainRpcResp::Wire(None)
            }
            Ok(GrainWireMessage::Handoff(frame)) => {
                return self
                    .accept_handoff_frame(cs, frame)
                    .unwrap_or_else(|err| WireReply::Now(ClusterGrainRpcResp::Err(err)));
            }
            Ok(_) => ClusterGrainRpcResp::Wire(None),
            Err(e) => ClusterGrainRpcResp::Err(e),
        };
        WireReply::Now(resp)
    }

    /// Answer a `Call` or `Cast`. The grain_dist daemon answers the other requests itself, in
    /// the order they arrive.
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    async fn handle_inbound_cluster_rpc(
        self: &Arc<Self>,
        cs: &Arc<ClusterHostState>,
        req: ClusterGrainRpcReq,
    ) -> ClusterGrainRpcResp {
        let grain_key = |grain_type: &str, grain_id: &Bytes| {
            GrainKey::from_type_str(grain_type, grain_id.as_slice())
                .map_err(|e| GrainError::InvalidKey(e.to_string()))
        };
        match req {
            ClusterGrainRpcReq::Call {
                via_arbiter,
                grain_type,
                grain_id,
                expected_epoch,
                op,
            } => {
                let key = match grain_key(&grain_type, &grain_id) {
                    Ok(key) => key,
                    Err(err) => return ClusterGrainRpcResp::Err(err),
                };
                let ran = if via_arbiter {
                    self.arbiter_execute_or_forward_call(cs, &key, op)
                        .await
                        .map(Some)
                } else {
                    if let Some(hint) = self.current_handoff_hint(cs, &key)
                        && let Ok(b) = GrainWireMessage::CacheHint(hint).encode_etf()
                    {
                        return ClusterGrainRpcResp::Hint(Bytes::from(b));
                    }
                    self.run_if_here(cs, &key, expected_epoch, &op).await
                };
                match ran {
                    Ok(Some((reply, residence))) => ClusterGrainRpcResp::CallOk {
                        reply: Bytes::from(reply),
                        residence,
                    },
                    // The caller resolves the grain again.
                    Ok(None) => self.no_local_activation_hint(cs, key, expected_epoch),
                    Err(err) => ClusterGrainRpcResp::Err(err),
                }
            }
            ClusterGrainRpcReq::Cast {
                via_arbiter,
                grain_type,
                grain_id,
                expected_epoch,
                chain_id,
                payload,
            } => {
                let key = match grain_key(&grain_type, &grain_id) {
                    Ok(key) => key,
                    Err(err) => return ClusterGrainRpcResp::Err(err),
                };
                let chain_id = chain_id.map(ChainId);
                let payload = payload.into_vec();
                let sent = if via_arbiter {
                    self.dispatch_clustered_cast_await(cs, &key, chain_id, payload)
                        .await
                } else {
                    match self.cast_if_here(&key, chain_id, payload) {
                        Ok(sent) => sent,
                        // The caller resolves the grain again.
                        Err(_) => return self.no_local_activation_hint(cs, key, expected_epoch),
                    }
                };
                match sent {
                    Ok(()) => ClusterGrainRpcResp::CastOk,
                    Err(err) => ClusterGrainRpcResp::Err(err),
                }
            }
            ClusterGrainRpcReq::Hello
            | ClusterGrainRpcReq::PreflightHandoff { .. }
            | ClusterGrainRpcReq::Wire(_) => ClusterGrainRpcResp::Err(GrainError::HandoffFailed(
                "inline-only request reached the delegated endpoint".into(),
            )),
        }
    }

    /// Run `op` on the activation of `key` that runs here at `expected_epoch` or later, behind
    /// a move of the grain from or to this node, or on the activation that starts here after
    /// one. `None` if there is none of them.
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    async fn run_if_here(
        self: &Arc<Self>,
        cs: &ClusterHostState,
        key: &GrainKey,
        expected_epoch: u64,
        op: &RoutedOp,
    ) -> Result<Option<RoutedReply>, GrainError> {
        let options = self
            .lookup_type_options(&key.grain_type)
            .unwrap_or_else(GrainOptions::single);
        let ran_where = |ran_in: &RanIn| cs.routed_residence(lock(ran_in).take());
        let deadline = match op {
            RoutedOp::Call { deadline, .. } => *deadline,
            RoutedOp::Merge { .. } => None,
        };
        let envelope = |reply: ReplyResponder| match op {
            RoutedOp::Call {
                chain_id,
                request_id,
                payload,
                ..
            } => GrainEnvelope::Call {
                chain_id: *chain_id,
                request_id: *request_id,
                payload: payload.clone(),
                reply,
            },
            RoutedOp::Merge { activate } => GrainEnvelope::MergeBranches {
                branches: Vec::new(),
                done: reply,
                activate: *activate,
            },
        };
        // Twice, because a move may open the slot between the two looks.
        for _ in 0..2 {
            let mut found = false;
            if matches!(op, RoutedOp::Merge { .. }) {
                // Only a main copy that runs here at this moment takes a merge.
                if let Some(merged) = self.merge_on_this_node(key, false).await? {
                    return Ok(Some((encode_grain_bytes(&(merged as u64))?, None)));
                }
            } else {
                #[cfg(feature = "beam-core")]
                if let Some(actor) = self
                    .local_beam_resident(key, options)
                    .filter(|actor| actor.epoch.as_u64() >= expected_epoch && actor.owns_grain())
                {
                    found = true;
                    let (reply, rx, ran_in) = ReplyResponder::new_routed(deadline);
                    self.enqueue_envelope_to_beam_actor(&actor, envelope(reply));
                    match rx.await {
                        // It stopped before it accepted the call, as one that handed its
                        // grain to another node.
                        Ok(Err(GrainError::GrainNotFound)) | Err(_) => {}
                        Ok(ran) => return Ok(Some((ran?, ran_where(&ran_in)))),
                    }
                }
                if let Some(handle) = self
                    .local_async_resident(key, options)
                    .filter(|handle| handle.epoch.as_u64() >= expected_epoch)
                {
                    found = true;
                    let (reply, rx, ran_in) = ReplyResponder::new_routed(deadline);
                    if handle.mail.deliver(envelope(reply)).is_ok()
                        && let Ok(ran) = rx.await
                    {
                        return Ok(Some((ran?, ran_where(&ran_in))));
                    }
                    if let Some(err) = handle.wake_error() {
                        return Err(err);
                    }
                }
            }
            if self.slots.holds_mail(key) {
                let (reply, rx, ran_in) = ReplyResponder::new_routed(deadline);
                if let Ok(queued) = self.queue_behind_move(key, envelope(reply)) {
                    queued?;
                    let ran = rx.await.map_err(|_| GrainError::GrainNotFound)??;
                    return Ok(Some((ran, ran_where(&ran_in))));
                }
            }
            if self.slots.keeps_callers(key) && matches!(op, RoutedOp::Call { .. }) {
                let (reply, ran) = Box::pin(self.run_routed_here(key, op.clone())).await?;
                return Ok(Some((reply, cs.routed_residence(ran))));
            }
            if found {
                break;
            }
        }
        Ok(None)
    }

    /// [`GrainSlotTable::queue_behind_move`], once no grain that moved here is opening.
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    fn queue_behind_move(
        &self,
        key: &GrainKey,
        env: GrainEnvelope,
    ) -> Result<Result<(), GrainError>, GrainEnvelope> {
        let _closed = read_lock(&self.opening_moves);
        self.slots.queue_behind_move(key, env)
    }

    /// Send a cast to the activation of `key` that runs here, behind a move of the grain from
    /// or to this node, or to the activation that starts here after one. Hands the cast back
    /// if there is none of them.
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    fn cast_if_here(
        self: &Arc<Self>,
        key: &GrainKey,
        chain_id: Option<ChainId>,
        payload: Vec<u8>,
    ) -> Result<Result<(), GrainError>, (Option<ChainId>, Vec<u8>)> {
        let options = self
            .lookup_type_options(&key.grain_type)
            .unwrap_or_else(GrainOptions::single);
        let mut cast = GrainEnvelope::Cast { chain_id, payload };
        // Twice, because a move may open the slot between the two looks.
        for _ in 0..2 {
            #[cfg(feature = "beam-core")]
            if let Some(actor) = self
                .local_beam_resident(key, options)
                .filter(|actor| actor.owns_grain())
                && let GrainEnvelope::Cast { chain_id, payload } = cast
            {
                return Ok(self.cast_to_beam_actor(&actor, chain_id, payload, false));
            }
            if let Some(handle) = self.local_async_resident(key, options) {
                match handle.mail.send(cast) {
                    Ok(sent) => return Ok(sent),
                    Err(unsent) => {
                        if let Some(err) = handle.wake_error() {
                            return Ok(Err(err));
                        }
                        cast = unsent;
                    }
                }
            }
            match self.queue_behind_move(key, cast) {
                Ok(queued) => return Ok(queued),
                Err(unsent) => cast = unsent,
            }
            if self.slots.keeps_callers(key)
                && let GrainEnvelope::Cast { chain_id, payload } = cast
            {
                return Ok(self.dispatch_local_cast_only(key, chain_id, payload));
            }
        }
        match cast {
            GrainEnvelope::Cast { chain_id, payload } => Err((chain_id, payload)),
            other => unreachable!("a cast came back as {other:?}"),
        }
    }

    pub(crate) fn lookup_type_and_store(
        &self,
        grain_type: &Atom,
    ) -> Option<(GrainOptions, Arc<dyn GrainStorageAdapter>)> {
        #[cfg(feature = "tokio")]
        if let Some(f) = self
            .async_types
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(grain_type)
            .cloned()
        {
            return Some((f.options(), Arc::clone(f.store())));
        }
        #[cfg(feature = "beam-core")]
        if let Some(bt) = self.beam.get_type(grain_type) {
            return Some((bt.options, bt.store));
        }
        if let Some(f) = self
            .sync_types
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(grain_type)
            .cloned()
        {
            return Some((f.options(), Arc::clone(f.store())));
        }
        None
    }

    #[cfg(all(feature = "cluster", feature = "tokio"))]
    async fn arbiter_execute_or_forward_call(
        self: &Arc<Self>,
        cs: &Arc<ClusterHostState>,
        key: &GrainKey,
        op: RoutedOp,
    ) -> Result<RoutedReply, GrainError> {
        // 1. The grain runs on this Arbiter, or is moving from or to it. A branch activation
        // whose node is back in the majority retires here, so the probe below finds the main
        // copy wherever it runs instead of a local activation replacing it.
        if let Some(ran) = self.run_if_here(cs, key, 0, &op).await? {
            return Ok(ran);
        }
        let local_type_opt = self.lookup_type_and_store(&key.grain_type);
        let options = local_type_opt
            .as_ref()
            .map_or_else(GrainOptions::single, |(o, _)| *o);

        // 2. If cached on a live remote peer in our directory, try forwarding there first.
        let ring = cs.coord.current_ring();
        if let Some(cached) = self.directory.lookup(key)
            && let Some(peer) = ring.member_at(cached.node_slot, cached.creation)
            && peer.node != cs.coord.local_member().node
            && let Some(ok_out) = self
                .forward_direct_call_to_peer(cs, &peer.node, key, cached.epoch, &op)
                .await?
        {
            return Ok(ok_out);
        }

        // 3. 1-RTT cluster residence probe across surviving peers before minting a new activation.
        let probe_req = cs.coord.build_residence_probe(key.clone());
        let probe_wire = GrainWireMessage::ProbeReq(probe_req).encode_etf()?;
        let mut probe_futs = FuturesUnordered::new();
        for member in ring.members() {
            if member.node == cs.coord.local_member().node {
                continue;
            }
            let peer_node = member.node.clone();
            let wire_clone = probe_wire.clone();
            probe_futs.push(async move {
                self.send_cluster_rpc(
                    cs,
                    &peer_node,
                    &ClusterGrainRpcReq::Wire(Bytes::from(wire_clone)),
                    Duration::from_millis(500),
                )
                .await
            });
        }
        let mut probe_responses: Vec<GrainProbeResp> = Vec::new();
        while let Some(res) = probe_futs.next().await {
            if let Ok(ClusterGrainRpcResp::Wire(Some(resp_bytes))) = res
                && let Ok(GrainWireMessage::ProbeResp(p_resp)) =
                    GrainWireMessage::decode_etf(resp_bytes.as_slice())
            {
                probe_responses.push(p_resp);
            }
        }

        if probe_responses
            .iter()
            .filter(|r| ring.contains_incarnation(&r.responder, r.responder_creation))
            .filter_map(|r| r.residence.as_ref())
            .any(|res| ring.contains_incarnation(&res.node, res.creation))
        {
            let fallback_store: Arc<dyn GrainStorageAdapter> = self.default_store();
            let store_ref = local_type_opt
                .as_ref()
                .map_or(fallback_store.as_ref(), |(_, s)| s.as_ref());
            let outcome = cs
                .coord
                .complete_failover_probe::<fn(GrainEpoch) -> RawWord>(
                    key,
                    options,
                    store_ref,
                    current_epoch_ms(),
                    &probe_responses,
                    None,
                );
            let outcome = match outcome {
                Err(GrainError::GrainNotFound) => None,
                outcome => Some(outcome?),
            };
            if let Some(FailoverResolveOutcome::AdoptedExisting(adopted)) = outcome
                && adopted.node != cs.coord.local_member().node
                && let Some(ok_out) = self
                    .forward_direct_call_to_peer(cs, &adopted.node, key, adopted.epoch, &op)
                    .await?
            {
                return Ok(ok_out);
            }
        }

        // No main copy runs anywhere: a merge that may not activate one has nothing to do.
        if local_type_opt.is_none() || matches!(op, RoutedOp::Merge { activate: false }) {
            return Err(GrainError::GrainNotFound);
        }

        // 4. Activate locally on this Arbiter and execute the turn!
        cs.handoff_hints
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(key);
        let (reply, ran) = self.run_routed_here(key, op).await?;
        Ok((reply, cs.routed_residence(ran)))
    }

    /// Routes a merge request that reached an activation handing its grain to another node,
    /// once the move's outcome is known, and answers `done` with the result. A grain that
    /// moved is running on its new node; after a failed move a merge with `activate` set
    /// activates it again, as a call would, and any other merge finds no main copy.
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    pub(crate) fn reroute_merge(
        self: &Arc<Self>,
        key: &GrainKey,
        done: ReplyResponder,
        activate: bool,
    ) {
        // Without a runtime `done` drops, which answers that the activation stopped.
        if let Some(th) = self.tokio_handle_opt() {
            let host = Arc::clone(self);
            let key = key.clone();
            th.spawn(async move {
                done.resolve(host.route_merge_again(&key, activate).await);
            });
        }
    }

    /// Routes a merge request again, as [`RoutedOp::Merge`] with `activate`, after the
    /// activation it reached handed its grain on; without cluster routing, merges on this
    /// node.
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    pub(crate) async fn route_merge_again(
        self: &Arc<Self>,
        key: &GrainKey,
        activate: bool,
    ) -> Result<Vec<u8>, GrainError> {
        if let Some(cs) = self.cluster_host_state() {
            return self
                .dispatch_clustered_async_call(&cs, key, RoutedOp::Merge { activate })
                .await;
        }
        let merged = self
            .merge_on_this_node(key, activate)
            .await?
            .ok_or(GrainError::GrainNotFound)?;
        encode_grain_bytes(&(merged as u64))
    }

    /// Runs `op` on this node, activating the grain here if it is not running: the routing
    /// has chosen this node.
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    async fn run_routed_here(
        self: &Arc<Self>,
        key: &GrainKey,
        op: RoutedOp,
    ) -> Result<(Vec<u8>, RanWhere), GrainError> {
        match op {
            RoutedOp::Call {
                chain_id,
                request_id,
                deadline,
                payload,
            } => {
                self.dispatch_local_async_call_only(key, chain_id, request_id, payload, deadline)
                    .await
            }
            RoutedOp::Merge { activate } => {
                let merged = self
                    .merge_on_this_node(key, activate)
                    .await?
                    .ok_or(GrainError::GrainNotFound)?;
                Ok((encode_grain_bytes(&(merged as u64))?, None))
            }
        }
    }

    #[cfg(all(feature = "cluster", feature = "tokio"))]
    async fn forward_direct_call_to_peer(
        self: &Arc<Self>,
        cs: &Arc<ClusterHostState>,
        peer_node: &NodeName,
        key: &GrainKey,
        expected_epoch: GrainEpoch,
        op: &RoutedOp,
    ) -> Result<Option<RoutedReply>, GrainError> {
        let mut target = peer_node.clone();
        let mut exp_ep = expected_epoch;
        for _hop in 0..2 {
            let rpc = ClusterGrainRpcReq::Call {
                via_arbiter: false,
                grain_type: key.grain_type.as_str().to_owned(),
                grain_id: Bytes::from(key.grain_id.to_vec()),
                expected_epoch: exp_ep.as_u64(),
                op: op.clone(),
            };
            match self
                .send_cluster_rpc(cs, &target, &rpc, Duration::from_secs(5))
                .await?
            {
                ClusterGrainRpcResp::CallOk { reply, residence } => {
                    cs.adopt_residence(self, key, residence.clone());
                    return Ok(Some((reply.into_vec(), residence)));
                }
                ClusterGrainRpcResp::Hint(hint_bytes) => {
                    if let Ok(GrainWireMessage::CacheHint(hint)) =
                        GrainWireMessage::decode_etf(hint_bytes.as_slice())
                    {
                        // A hint the directory does not admit is stale: the retry follows
                        // the route the directory keeps, if it names another live peer.
                        if !cs.coord.apply_cache_hint(&hint) {
                            let ring = cs.coord.current_ring();
                            let Some((peer, epoch)) = self.directory.lookup(key).and_then(|kept| {
                                let peer = ring.member_at(kept.node_slot, kept.creation)?;
                                Some((peer.node.clone(), kept.epoch))
                            }) else {
                                return Ok(None);
                            };
                            if peer == cs.coord.local_member().node {
                                return Ok(None);
                            }
                            target = peer;
                            exp_ep = epoch;
                            continue;
                        }
                        if let GrainCacheHint::GrainMoved {
                            new_node,
                            new_epoch,
                            ..
                        } = hint
                        {
                            if new_node == cs.coord.local_member().node {
                                return Ok(None);
                            }
                            target = new_node;
                            exp_ep = new_epoch;
                            continue;
                        }
                    }
                    return Ok(None);
                }
                ClusterGrainRpcResp::Err(e) => return Err(e),
                _ => return Ok(None),
            }
        }
        Ok(None)
    }

    /// Deliver a cast on this node if it belongs here. Otherwise returns the node it goes to:
    /// the one the directory names, if `try_cached`, or else the key's arbiter.
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    fn route_clustered_cast(
        self: &Arc<Self>,
        cs: &ClusterHostState,
        key: &GrainKey,
        (chain_id, payload): (Option<ChainId>, Vec<u8>),
        try_cached: bool,
    ) -> Result<Option<RemoteCast>, GrainError> {
        let options = self
            .lookup_type_options(&key.grain_type)
            .unwrap_or_else(GrainOptions::single);
        let run_here = |chain_id, payload| {
            self.dispatch_local_cast_only(key, chain_id, payload)
                .map(|()| None)
        };
        if matches!(options.activation, ActivationMode::StatelessWorker { .. }) {
            return run_here(chain_id, payload);
        }
        let (chain_id, payload) = match self.cast_if_here(key, chain_id, payload) {
            Ok(sent) => return sent.map(|()| None),
            Err(unsent) => unsent,
        };
        let admission =
            cs.coord
                .check_turn_admission(key, options.partition, current_epoch_ms())?;
        if matches!(admission, TurnExecutionMode::MinorityBranch) {
            return run_here(chain_id, payload);
        }

        let ring = cs.coord.current_ring();
        let local_node = &cs.coord.local_member().node;
        let cached = self
            .directory
            .lookup(key)
            .filter(|_| try_cached)
            .and_then(|cached| {
                let member = ring.member_at(cached.node_slot, cached.creation)?;
                (&member.node != local_node).then_some((member, cached.epoch))
            });
        let (member, cached_epoch) = match cached {
            Some((member, epoch)) => (member, Some(epoch)),
            None => (ring.owner_for(key).ok_or(GrainError::GrainNotFound)?, None),
        };
        if &member.node == local_node {
            return run_here(chain_id, payload);
        }
        Ok(Some(RemoteCast {
            node: member.node.clone(),
            cached_epoch,
            chain_id,
            payload,
        }))
    }

    /// Send `cast`, and return once the grain's node has accepted or refused it. A node that
    /// no longer runs the grain says so, and the cast is routed again.
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    async fn send_remote_cast(
        self: &Arc<Self>,
        cs: &Arc<ClusterHostState>,
        key: &GrainKey,
        mut cast: RemoteCast,
    ) -> Result<(), GrainError> {
        let mut try_cached = true;
        loop {
            let via_arbiter = cast.cached_epoch.is_none();
            let rpc = ClusterGrainRpcReq::Cast {
                via_arbiter,
                grain_type: key.grain_type.as_str().to_owned(),
                grain_id: Bytes::from(key.grain_id.to_vec()),
                expected_epoch: cast.cached_epoch.map_or(0, GrainEpoch::as_u64),
                chain_id: cast.chain_id.map(ChainId::as_u128),
                payload: Bytes::from(cast.payload.clone()),
            };
            match self
                .send_cluster_rpc(cs, &cast.node, &rpc, Duration::from_secs(5))
                .await?
            {
                ClusterGrainRpcResp::CastOk => return Ok(()),
                ClusterGrainRpcResp::Err(err) => return Err(err),
                ClusterGrainRpcResp::Hint(hint) if !via_arbiter => {
                    if let Ok(GrainWireMessage::CacheHint(hint)) =
                        GrainWireMessage::decode_etf(hint.as_slice())
                    {
                        cs.coord.apply_cache_hint(&hint);
                    }
                }
                other => {
                    return Err(GrainError::HandoffFailed(format!(
                        "unexpected answer to a cast: {other:?}"
                    )));
                }
            }
            let unsent = (cast.chain_id, cast.payload);
            match self.route_clustered_cast(cs, key, unsent, try_cached)? {
                Some(next) => cast = next,
                None => return Ok(()),
            }
            // A second node without the grain leaves it to the arbiter, which never hints.
            try_cached = false;
        }
    }

    #[cfg(all(feature = "cluster", feature = "tokio"))]
    fn dispatch_clustered_async_cast(
        self: &Arc<Self>,
        cs: &Arc<ClusterHostState>,
        key: &GrainKey,
        chain_id: Option<ChainId>,
        payload: Vec<u8>,
    ) -> Result<(), GrainError> {
        let Some(cast) = self.route_clustered_cast(cs, key, (chain_id, payload), true)? else {
            return Ok(());
        };
        let runtime = self.tokio_handle_opt().ok_or_else(|| {
            GrainError::HandoffFailed(format!(
                "no Tokio runtime to send the cast to {}",
                cast.node
            ))
        })?;
        let host = Arc::clone(self);
        let cs = Arc::clone(cs);
        let key = key.clone();
        runtime.spawn(async move {
            let _ = host.send_remote_cast(&cs, &key, cast).await;
        });
        Ok(())
    }

    /// [`Self::dispatch_clustered_async_cast`] that waits until the grain's node has the cast.
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    async fn dispatch_clustered_cast_await(
        self: &Arc<Self>,
        cs: &Arc<ClusterHostState>,
        key: &GrainKey,
        chain_id: Option<ChainId>,
        payload: Vec<u8>,
    ) -> Result<(), GrainError> {
        match self.route_clustered_cast(cs, key, (chain_id, payload), true)? {
            Some(cast) => self.send_remote_cast(cs, key, cast).await,
            None => Ok(()),
        }
    }

    #[cfg(all(feature = "cluster", feature = "tokio"))]
    async fn dispatch_clustered_async_call(
        self: &Arc<Self>,
        cs: &Arc<ClusterHostState>,
        key: &GrainKey,
        op: RoutedOp,
    ) -> Result<Vec<u8>, GrainError> {
        let (reply, _) = self.route_clustered_call(cs, key, op).await?;
        Ok(reply)
    }

    /// Run `op` wherever the main copy of `key` runs, activating it if need be.
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    async fn route_clustered_call(
        self: &Arc<Self>,
        cs: &Arc<ClusterHostState>,
        key: &GrainKey,
        op: RoutedOp,
    ) -> Result<RoutedReply, GrainError> {
        let options = self
            .lookup_type_options(&key.grain_type)
            .unwrap_or_else(GrainOptions::single);

        // StatelessWorker bypasses the arbiter ring, epochs, and directory completely!
        if matches!(options.activation, ActivationMode::StatelessWorker { .. }) {
            let (reply, _) = self.run_routed_here(key, op).await?;
            return Ok((reply, None));
        }
        // Without a hop if the grain runs here. Mail that reaches it while it moves waits for
        // the move, so it never starts a second activation.
        if let Some(ran) = self.run_if_here(cs, key, 0, &op).await? {
            return Ok(ran);
        }

        // Gate quorum/lease admission BEFORE making outbound peer RPCs so expired leases or
        // minority partitions fail immediately (`Consistency`) or divert locally (`Availability`)!
        let admission =
            cs.coord
                .check_turn_admission(key, options.partition, current_epoch_ms())?;
        if matches!(admission, TurnExecutionMode::MinorityBranch) {
            return match op {
                RoutedOp::Call { .. } => {
                    let (reply, _) = self.run_routed_here(key, op).await?;
                    Ok((reply, None))
                }
                // A branch is not a main copy: there is nothing to merge into.
                RoutedOp::Merge { .. } => Err(GrainError::MinorityPartition),
            };
        }

        let connected: HashSet<NodeName> = cs.core_node.cluster_members().into_iter().collect();

        // Check local GrainDirectory residence cache (1 hop direct to hosting peer).
        let ring = cs.coord.current_ring();
        if let Some(cached) = self.directory.lookup(key)
            && let Some(peer) = ring.member_at(cached.node_slot, cached.creation)
            && peer.node != cs.coord.local_member().node
            && connected.contains(&peer.node)
            && let Some(ran) = self
                .forward_direct_call_to_peer(cs, &peer.node, key, cached.epoch, &op)
                .await?
        {
            return Ok(ran);
        }

        // Directory miss (or invalidated hint): route to the consistent-hash Arbiter!
        let owner = ring
            .owner_for(key)
            .cloned()
            .ok_or(GrainError::GrainNotFound)?;
        if owner.node == cs.coord.local_member().node {
            return self.arbiter_execute_or_forward_call(cs, key, op).await;
        }
        if !connected.contains(&owner.node) {
            return Err(GrainError::HandoffFailed(format!(
                "arbiter node {} is disconnected",
                owner.node
            )));
        }

        let rpc = ClusterGrainRpcReq::Call {
            via_arbiter: true,
            grain_type: key.grain_type.as_str().to_owned(),
            grain_id: Bytes::from(key.grain_id.to_vec()),
            expected_epoch: 0,
            op,
        };
        match self
            .send_cluster_rpc(cs, &owner.node, &rpc, Duration::from_secs(5))
            .await?
        {
            ClusterGrainRpcResp::CallOk { reply, residence } => {
                cs.adopt_residence(self, key, residence.clone());
                Ok((reply.into_vec(), residence))
            }
            ClusterGrainRpcResp::Err(e) => Err(e),
            other => Err(GrainError::HandoffFailed(format!(
                "unexpected arbiter RPC response: {other:?}"
            ))),
        }
    }
}

#[cfg(all(test, feature = "cluster", feature = "tokio"))]
mod cluster_wire_tests {
    use super::*;

    #[test]
    fn a_relayed_error_keeps_its_variant() {
        for err in [
            GrainError::Storage(StorageError::Io("disk full".into())),
            GrainError::Storage(StorageError::RecordTooLarge { len: 9, max: 8 }),
            GrainError::HandoffFailed("peer gone".into()),
            GrainError::ReconcileRefused(ReconcileRefusal::MainCopyNotLocal),
            GrainError::NewerSchema { stored: 3, code: 2 },
        ] {
            let bytes = ClusterGrainRpcResp::Err(err.clone())
                .encode_bytes()
                .expect("encode");
            match ClusterGrainRpcResp::decode_bytes(&bytes) {
                Ok(ClusterGrainRpcResp::Err(relayed)) => assert_eq!(relayed, err),
                other => panic!("{err:?} came back as {other:?}"),
            }
        }
    }

    #[test]
    fn a_reply_without_its_payload_is_refused() {
        for tag in [3_u8, 4, 6] {
            let bytes = encode_grain_bytes(&(
                tag,
                0_u32,
                0_u32,
                0_u32,
                0_u64,
                0_u64,
                String::new(),
                None::<Bytes>,
            ))
            .expect("encode");
            assert!(
                matches!(
                    ClusterGrainRpcResp::decode_bytes(&bytes),
                    Err(GrainError::HandoffFailed(_))
                ),
                "reply {tag} without a payload decoded"
            );
        }
    }
}

#[cfg(all(test, feature = "tokio"))]
mod purge_tests {
    use std::sync::{Arc, OnceLock, Weak};
    use std::time::Duration;

    use dreamvm_core_actor::grain::{
        BranchRecord, DurabilityMode, GrainError, GrainKey, GrainOptions, GrainStorageAdapter,
        InMemoryGrainStore, JournalRecord, ListKeysPage, LoadedGrainRecord, ReminderId,
        ReminderRecord, RewriteLoadOutcome, SnapshotRecord, StorageError,
    };
    use dreamvm_core_word::AtomTable;
    use erly_symbols::Atom;

    use super::NoMessage;
    use super::{GrainCtx, GrainHost, GrainSpec, SyncGrainCtx, SyncGrainSpec};

    struct Counter;

    struct SyncCounter;

    impl SyncGrainSpec for SyncCounter {
        const GRAIN_TYPE: &'static str = "purge_probe_sync_counter";
        const OPTIONS: GrainOptions = GrainOptions::single().durability(DurabilityMode::Journal);

        type Key = String;
        type State = u64;
        type Call = u64;
        type Reply = u64;
        type Cast = NoMessage;

        fn initial_state(_key: &String) -> u64 {
            0
        }

        fn handle_call(delta: u64, ctx: &SyncGrainCtx<Self>) -> Result<u64, GrainError> {
            Ok(ctx.update(|n| {
                *n += delta;
                *n
            }))
        }
    }

    /// The activation's request to hold its turn, taken by the turn that holds.
    static HOLD: std::sync::Mutex<Option<std::sync::mpsc::Receiver<()>>> =
        std::sync::Mutex::new(None);
    static HOLDING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

    struct Stalling;

    impl GrainSpec for Stalling {
        const GRAIN_TYPE: &'static str = "purge_probe_stalling";
        const OPTIONS: GrainOptions = GrainOptions::single();

        type Key = String;
        type State = ();
        type Call = bool;
        type Reply = ();
        type Cast = NoMessage;

        fn initial_state(_key: &String) {}

        async fn handle_call(hold: bool, _ctx: &GrainCtx<Self>) -> Result<(), GrainError> {
            if hold {
                // Blocks its worker, so the activation reads nothing else until released.
                let release = HOLD.lock().expect("hold").take().expect("one hold");
                HOLDING.store(true, std::sync::atomic::Ordering::Release);
                let _ = release.recv_timeout(Duration::from_secs(10));
            }
            Ok(())
        }
    }

    impl GrainSpec for Counter {
        const GRAIN_TYPE: &'static str = "purge_probe_counter";
        const OPTIONS: GrainOptions = GrainOptions::single().durability(DurabilityMode::Journal);

        type Key = String;
        type State = u64;
        type Call = u64;
        type Reply = u64;
        type Cast = NoMessage;

        fn initial_state(_key: &String) -> u64 {
            0
        }

        async fn handle_call(delta: u64, ctx: &GrainCtx<Self>) -> Result<u64, GrainError> {
            Ok(ctx.update(|n| {
                *n += delta;
                *n
            }))
        }
    }

    /// Records, at the moment of each purge, whether activation was excluded.
    #[derive(Default)]
    struct PurgeProbe {
        inner: InMemoryGrainStore,
        host: OnceLock<Weak<GrainHost>>,
        activation_excluded: std::sync::Mutex<Vec<bool>>,
        /// Run once inside the next purge, while `key` is reserved.
        during_purge: std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>>,
        /// Ask the host for its info inside each fence and store ID read, as an adapter may.
        ask_host_on_fence: std::sync::atomic::AtomicBool,
    }

    impl GrainStorageAdapter for PurgeProbe {
        fn store_id(&self) -> dreamvm_core_actor::grain::StoreId {
            if self
                .ask_host_on_fence
                .load(std::sync::atomic::Ordering::Acquire)
            {
                let host = self.host.get().and_then(Weak::upgrade).expect("host");
                let _ = host.info();
            }
            self.inner.store_id()
        }

        fn current_epoch(&self, key: &GrainKey) -> Result<u64, StorageError> {
            GrainStorageAdapter::current_epoch(&self.inner, key)
        }

        fn claim_fence(&self, key: &GrainKey, epoch: u64) -> Result<(), StorageError> {
            self.inner.claim_fence(key, epoch)
        }

        fn fence_bump_and_load(
            &self,
            key: &GrainKey,
            min_next_epoch: u64,
        ) -> Result<LoadedGrainRecord, StorageError> {
            if self
                .ask_host_on_fence
                .load(std::sync::atomic::Ordering::Acquire)
            {
                let host = self.host.get().and_then(Weak::upgrade).expect("host");
                let _ = host.info();
            }
            self.inner.fence_bump_and_load(key, min_next_epoch)
        }

        fn put_snapshot(
            &self,
            key: &GrainKey,
            epoch: u64,
            snapshot: &SnapshotRecord,
            prune_journal_through: u64,
        ) -> Result<(), StorageError> {
            self.inner
                .put_snapshot(key, epoch, snapshot, prune_journal_through)
        }

        fn replace_snapshot_and_journal(
            &self,
            key: &GrainKey,
            epoch: u64,
            snapshot: Option<&SnapshotRecord>,
            journal: &[JournalRecord],
        ) -> Result<(), StorageError> {
            self.inner
                .replace_snapshot_and_journal(key, epoch, snapshot, journal)
        }

        fn append_journal(
            &self,
            key: &GrainKey,
            epoch: u64,
            records: &[JournalRecord],
        ) -> Result<(), StorageError> {
            self.inner.append_journal(key, epoch, records)
        }

        fn put_reminder(
            &self,
            key: &GrainKey,
            epoch: u64,
            reminder: &ReminderRecord,
        ) -> Result<(), StorageError> {
            self.inner.put_reminder(key, epoch, reminder)
        }

        fn ack_or_advance_reminder(
            &self,
            key: &GrainKey,
            epoch: u64,
            reminder_id: ReminderId,
            expected_due_epoch_ms: u64,
            next_due_ms: Option<u64>,
        ) -> Result<bool, StorageError> {
            self.inner.ack_or_advance_reminder(
                key,
                epoch,
                reminder_id,
                expected_due_epoch_ms,
                next_due_ms,
            )
        }

        fn fence_bump_and_load_if_rewrite_needed(
            &self,
            key: &GrainKey,
            target_schema: u32,
            min_next_epoch: u64,
        ) -> Result<RewriteLoadOutcome, StorageError> {
            self.inner
                .fence_bump_and_load_if_rewrite_needed(key, target_schema, min_next_epoch)
        }

        fn fence_bump_and_snapshot_if_epoch(
            &self,
            key: &GrainKey,
            expected_from_epoch: u64,
            new_epoch: u64,
            prune_through: u64,
            snapshot: &SnapshotRecord,
        ) -> Result<(), StorageError> {
            self.inner.fence_bump_and_snapshot_if_epoch(
                key,
                expected_from_epoch,
                new_epoch,
                prune_through,
                snapshot,
            )
        }

        fn cancel_reminder(
            &self,
            key: &GrainKey,
            epoch: u64,
            reminder_id: ReminderId,
            receipt: Option<&super::CancelReceipt<'_>>,
        ) -> Result<bool, StorageError> {
            self.inner.cancel_reminder(key, epoch, reminder_id, receipt)
        }

        fn list_shard_reminders(
            &self,
            shard_idx: usize,
            shard_count: usize,
        ) -> Result<Vec<(GrainKey, ReminderRecord)>, StorageError> {
            self.inner.list_shard_reminders(shard_idx, shard_count)
        }

        fn put_branch(&self, key: &GrainKey, branch: &BranchRecord) -> Result<(), StorageError> {
            self.inner.put_branch(key, branch)
        }

        fn list_branches(&self, key: &GrainKey) -> Result<Vec<BranchRecord>, StorageError> {
            self.inner.list_branches(key)
        }

        fn merge_branches(
            &self,
            key: &GrainKey,
            epoch: u64,
            snapshot: Option<(&SnapshotRecord, u64)>,
            merged: &[BranchRecord],
        ) -> Result<(), StorageError> {
            self.inner.merge_branches(key, epoch, snapshot, merged)
        }

        fn has_state(&self, key: &GrainKey) -> Result<bool, StorageError> {
            self.inner.has_state(key)
        }

        fn purge_grain(&self, key: &GrainKey) -> Result<bool, StorageError> {
            // Activation is reserved off, and no registry lock is held, so an adapter may call
            // back into the host.
            let host = self.host.get().and_then(Weak::upgrade).expect("host");
            let _ = host.info();
            let excluded = host.slots.is_purging(key);
            self.activation_excluded
                .lock()
                .expect("probe")
                .push(excluded);
            let during = self.during_purge.lock().expect("probe").take();
            if let Some(during) = during {
                during();
            }
            self.inner.purge_grain(key)
        }

        fn list_keys_by_type(
            &self,
            grain_type: &Atom,
            cursor: u64,
            limit: usize,
        ) -> Result<ListKeysPage, StorageError> {
            self.inner.list_keys_by_type(grain_type, cursor, limit)
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn async_purge_excludes_activation_until_the_store_is_purged() {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let host = GrainHost::get_or_init_for_atoms(&atoms);
        let probe = Arc::new(PurgeProbe::default());
        probe.host.set(Arc::downgrade(&host)).expect("host once");
        host.register_grain::<Counter>(Arc::clone(&probe) as Arc<dyn GrainStorageAdapter>)
            .expect("register");
        let grain = host.grain::<Counter>("acct").expect("grain ref");
        assert_eq!(
            grain.call(5, Duration::from_secs(5)).await.expect("call"),
            5
        );

        let timeout = Duration::from_secs(5);
        assert!(
            host.evict_and_purge_grain(grain.key(), timeout)
                .await
                .expect("purge")
        );
        assert_eq!(*probe.activation_excluded.lock().expect("probe"), [true]);
        assert_eq!(
            grain
                .call(1, Duration::from_secs(5))
                .await
                .expect("call after purge"),
            1
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn purge_of_a_dormant_key_keeps_the_activation_that_waited_for_it() {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let host = GrainHost::get_or_init_for_atoms(&atoms);
        let probe = Arc::new(PurgeProbe::default());
        probe.host.set(Arc::downgrade(&host)).expect("host once");
        host.register_grain::<Counter>(Arc::clone(&probe) as Arc<dyn GrainStorageAdapter>)
            .expect("register");
        let grain = host.grain::<Counter>("dormant").expect("grain ref");
        let timeout = Duration::from_secs(5);
        assert_eq!(
            grain.call(5, Duration::from_secs(5)).await.expect("call"),
            5
        );
        host.evict_without_passivate_blocking(grain.key(), timeout)
            .expect("evict");

        // A call issued during the purge activates only after it, from fresh state.
        let (tx, rx) = std::sync::mpsc::channel();
        let caller = host.grain::<Counter>("dormant").expect("grain ref");
        *probe.during_purge.lock().expect("probe") = Some(Box::new(move || {
            std::thread::spawn(move || {
                let _ = tx.send(caller.call_blocking(1, timeout));
            });
        }));
        assert!(
            host.evict_and_purge_grain(grain.key(), timeout)
                .await
                .expect("purge")
        );
        let waited = tokio::task::spawn_blocking(move || rx.recv_timeout(timeout))
            .await
            .expect("join");
        assert_eq!(waited.expect("caller finished").expect("fresh call"), 1);
        // The purge did not evict the activation that waited for it.
        assert_eq!(
            grain.call(0, Duration::from_secs(5)).await.expect("call"),
            1
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_purge_finishing_first_keeps_a_concurrent_purge_reserved() {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let host = GrainHost::get_or_init_for_atoms(&atoms);
        let probe = Arc::new(PurgeProbe::default());
        probe.host.set(Arc::downgrade(&host)).expect("host once");
        host.register_grain::<Counter>(Arc::clone(&probe) as Arc<dyn GrainStorageAdapter>)
            .expect("register");
        let grain = host.grain::<Counter>("twice").expect("grain ref");
        let timeout = Duration::from_secs(5);
        assert_eq!(
            grain.call(5, Duration::from_secs(5)).await.expect("call"),
            5
        );

        // While the first purge is in its adapter call, a second purge of the same key runs to
        // completion; the first must still hold its reservation afterward.
        let (tx, rx) = std::sync::mpsc::channel();
        let second_host = Arc::clone(&host);
        let key = grain.key().clone();
        *probe.during_purge.lock().expect("probe") = Some(Box::new(move || {
            let (purger, purged_key) = (Arc::clone(&second_host), key.clone());
            std::thread::spawn(move || {
                purger
                    .evict_and_purge_grain_blocking(&purged_key, timeout)
                    .expect("second purge");
            })
            .join()
            .expect("second purge thread");
            let still_reserved = second_host.slots.is_purging(&key);
            let _ = tx.send(still_reserved);
        }));
        host.evict_and_purge_grain(grain.key(), timeout)
            .await
            .expect("first purge");
        assert!(
            rx.recv().expect("probe ran"),
            "the second purge lifted the first's reservation"
        );
        assert!(!host.slots.is_purging(grain.key()));
        assert_eq!(
            grain
                .call(1, Duration::from_secs(5))
                .await
                .expect("call after purges"),
            1
        );
    }

    /// A purge whose caller stops waiting still finishes, so the key is not left held
    /// against activation.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_dropped_purge_still_releases_its_key() {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let host = GrainHost::get_or_init_for_atoms(&atoms);
        host.register_grain::<Stalling>(Arc::new(InMemoryGrainStore::new()))
            .expect("register");
        let grain = host.grain::<Stalling>("k").expect("grain ref");
        let (release, held) = std::sync::mpsc::channel();
        *HOLD.lock().expect("hold") = Some(held);
        let holder = {
            let grain = grain.clone();
            tokio::spawn(async move { grain.call(true, Duration::from_secs(5)).await })
        };
        while !HOLDING.load(std::sync::atomic::Ordering::Acquire) {
            tokio::task::yield_now().await;
        }

        // The purge waits for the stalled activation to read its eviction; drop it there.
        let purge = host.evict_and_purge_grain(grain.key(), Duration::from_secs(10));
        assert!(
            tokio::time::timeout(Duration::from_millis(100), purge)
                .await
                .is_err()
        );
        release.send(()).expect("release the held turn");
        let _ = holder.await;

        // A later call activates the grain once the purge has finished.
        let (done, later) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = done.send(grain.call_blocking(false, Duration::from_secs(10)));
        });
        let called =
            tokio::task::spawn_blocking(move || later.recv_timeout(Duration::from_secs(15)))
                .await
                .expect("join");
        called
            .expect("the later call finished")
            .expect("the later call");
    }

    /// A storage adapter may call back into the host while it loads a grain for activation.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn activation_storage_may_call_back_into_the_host() {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let host = GrainHost::get_or_init_for_atoms(&atoms);
        let probe = Arc::new(PurgeProbe::default());
        probe.host.set(Arc::downgrade(&host)).expect("host once");
        probe
            .ask_host_on_fence
            .store(true, std::sync::atomic::Ordering::Release);
        host.register_grain::<Counter>(Arc::clone(&probe) as Arc<dyn GrainStorageAdapter>)
            .expect("register");
        host.register_sync_grain::<SyncCounter>(Arc::clone(&probe) as Arc<dyn GrainStorageAdapter>)
            .expect("register sync");
        let grain = host.grain::<Counter>("acct").expect("grain ref");
        let sync_grain = host
            .sync_grain::<SyncCounter>("acct")
            .expect("sync grain ref");

        let (done, finished) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = done.send((
                grain.call_blocking(2, Duration::from_secs(5)),
                sync_grain.call_blocking(3, Duration::from_secs(5)),
            ));
        });
        let called =
            tokio::task::spawn_blocking(move || finished.recv_timeout(Duration::from_secs(15)))
                .await
                .expect("join")
                .expect("the activations finished instead of deadlocking on the resident map");
        assert_eq!(called, (Ok(2), Ok(3)));
    }

    /// A storage adapter may call back into the host while the host reads its store ID for
    /// a cluster heartbeat.
    #[cfg(feature = "cluster")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn store_ids_may_call_back_into_the_host() {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let host = GrainHost::get_or_init_for_atoms(&atoms);
        let probe = Arc::new(PurgeProbe::default());
        probe.host.set(Arc::downgrade(&host)).expect("host once");
        host.register_grain::<Counter>(Arc::clone(&probe) as Arc<dyn GrainStorageAdapter>)
            .expect("register");
        host.register_sync_grain::<SyncCounter>(Arc::clone(&probe) as Arc<dyn GrainStorageAdapter>)
            .expect("register sync");
        probe
            .ask_host_on_fence
            .store(true, std::sync::atomic::Ordering::Release);

        let (done, finished) = std::sync::mpsc::channel();
        let reading = Arc::clone(&host);
        std::thread::spawn(move || {
            let _ = done.send(reading.durable_store_ids().len());
        });
        let read =
            tokio::task::spawn_blocking(move || finished.recv_timeout(Duration::from_secs(15)))
                .await
                .expect("join")
                .expect("the store IDs were read instead of deadlocking on the registries");
        assert_eq!(read, 2);
    }

    /// One grain type name names one kind of grain: registering it as another kind fails,
    /// so a key never gets an activation of each kind.
    #[test]
    fn a_type_name_registers_as_one_kind_of_grain() {
        struct SameName;

        impl SyncGrainSpec for SameName {
            const GRAIN_TYPE: &'static str = "purge_probe_counter";

            type Key = String;
            type State = u64;
            type Call = u64;
            type Reply = u64;
            type Cast = NoMessage;

            fn initial_state(_key: &String) -> u64 {
                0
            }

            fn handle_call(_req: u64, _ctx: &SyncGrainCtx<Self>) -> Result<u64, GrainError> {
                Ok(0)
            }
        }

        let atoms = Arc::new(AtomTable::with_bootstrap());
        let host = GrainHost::get_or_init_for_atoms(&atoms);
        host.register_grain::<Counter>(Arc::new(InMemoryGrainStore::new()))
            .expect("register async");
        assert!(matches!(
            host.register_sync_grain::<SameName>(Arc::new(InMemoryGrainStore::new())),
            Err(GrainError::RegistrationKindMismatch { .. })
        ));
        // Registering the same kind again still replaces the type.
        host.register_grain::<Counter>(Arc::new(InMemoryGrainStore::new()))
            .expect("register async again");
    }
}

#[cfg(all(test, feature = "tokio"))]
mod branch_failure_tests {
    use std::sync::Arc;
    use std::time::Duration;

    use dreamvm_core_actor::grain::{
        BranchMeta, ChainId, DurabilityMode, FaultAction, FaultOp, GrainError, GrainOptions,
        InMemoryGrainStore, PartitionPolicy,
    };
    use dreamvm_core_word::AtomTable;

    use super::{
        GrainCtx, GrainEnvelope, GrainHost, GrainSpec, MergeFn, NoMessage, ReplyResponder,
        encode_grain_bytes,
    };

    struct BranchCounter;

    impl GrainSpec for BranchCounter {
        const GRAIN_TYPE: &'static str = "branch_failure_counter";
        const OPTIONS: GrainOptions = GrainOptions::single()
            .durability(DurabilityMode::Snapshot)
            .partition(PartitionPolicy::Availability);
        const MERGE: Option<MergeFn<i64>> = Some(add_branch);

        type Key = String;
        type State = i64;
        type Call = i64;
        type Reply = i64;
        type Cast = NoMessage;

        fn initial_state(_key: &String) -> i64 {
            0
        }

        async fn handle_call(delta: i64, ctx: &GrainCtx<Self>) -> Result<i64, GrainError> {
            Ok(ctx.update(|n| {
                *n += delta;
                *n
            }))
        }
    }

    fn add_branch(main: &mut i64, branch: i64, _meta: &BranchMeta) -> Result<(), GrainError> {
        *main += branch;
        Ok(())
    }

    /// When a failed branch write stops a branch activation, the activation is
    /// already deregistered as its caller is told, so the caller's retry starts a
    /// fresh activation instead of landing in the stopping one's mailbox.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_failed_branch_write_deregisters_the_activation_before_replying() {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let host = GrainHost::get_or_init_for_atoms(&atoms);
        host.quorum().set_voters(3, 1);
        let store = Arc::new(InMemoryGrainStore::new());
        host.register_grain::<BranchCounter>(store.clone())
            .expect("register");
        let key = host
            .grain::<BranchCounter>("api")
            .expect("ref")
            .key()
            .clone();
        store.faults().inject(
            Some(FaultOp::PutBranch),
            Some(key.clone()),
            1,
            FaultAction::FailIo("branch write failed".into()),
        );

        let handle = host
            .resolve_or_activate_async(&key)
            .await
            .expect("activate");
        let (tx, rx) = std::sync::mpsc::channel();
        let (observer, observed_key, activation) =
            (Arc::clone(&host), key.clone(), handle.activation);
        let reply = ReplyResponder::from_callback(move |outcome| {
            // Runs on the activation as it answers the caller.
            let still_resident = matches!(
                observer.slots.lookup_resident(&observed_key),
                Some((_, super::ResidentHandle::Async(h))) if h.activation == activation
            );
            let _ = tx.send((outcome, still_resident));
        });
        handle
            .mail
            .deliver(GrainEnvelope::Call {
                chain_id: ChainId(1),
                request_id: None,
                payload: encode_grain_bytes(&40_i64).expect("payload"),
                reply,
            })
            .expect("send");
        let (outcome, still_resident) = tokio::task::spawn_blocking(move || {
            rx.recv_timeout(Duration::from_secs(5)).expect("reply")
        })
        .await
        .expect("join");

        assert!(outcome.is_err(), "the branch write fails the turn");
        assert!(
            !still_resident,
            "the stopping activation was still registered when its caller heard"
        );
    }
}

#[cfg(test)]
mod healed_branch_tests {
    use std::sync::Arc;
    use std::time::Duration;

    use super::PassivationOutcome;
    use dreamvm_core_actor::grain::{
        BranchMeta, DurabilityMode, GrainError, GrainOptions, GrainStorageAdapter,
        InMemoryGrainStore, PartitionPolicy, StorageError,
    };
    use dreamvm_core_word::AtomTable;

    use super::{
        ChainId, GrainEnvelope, GrainEpoch, GrainHost, NoMessage, ReplyResponder, SyncGrainCtx,
        SyncGrainSpec, encode_grain_bytes, wait_sync_reply,
    };

    struct Counter;

    impl SyncGrainSpec for Counter {
        const GRAIN_TYPE: &'static str = "healed_branch_counter";
        const OPTIONS: GrainOptions = GrainOptions::single()
            .durability(DurabilityMode::Snapshot)
            .partition(PartitionPolicy::Availability);

        type Key = String;
        type State = i64;
        type Call = i64;
        type Reply = i64;
        type Cast = NoMessage;

        const MERGE: Option<super::MergeFn<i64>> =
            Some(|main: &mut i64, branch: i64, _meta: &BranchMeta| {
                *main += branch;
                Ok(())
            });

        fn initial_state(_key: &String) -> i64 {
            0
        }

        fn handle_call(delta: i64, ctx: &SyncGrainCtx<Self>) -> Result<i64, GrainError> {
            Ok(ctx.update(|n| {
                *n += delta;
                *n
            }))
        }
    }

    /// A call a branch activation accepted just before its node regained the majority runs
    /// once, on the branch, and never writes the main copy.
    #[test]
    fn a_branch_activation_runs_an_accepted_turn_on_its_branch() {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let host = GrainHost::get_or_init_for_atoms(&atoms);
        let store = Arc::new(InMemoryGrainStore::new());
        host.register_sync_grain::<Counter>(store.clone())
            .expect("register");
        let key = host
            .sync_grain::<Counter>("api")
            .expect("ref")
            .key()
            .clone();

        host.quorum().set_voters(3, 1);
        let branch = host
            .resolve_or_activate_sync(&key)
            .expect("branch activation");
        assert!(branch.branch().is_some());
        host.quorum().set_voters(3, 2);

        let (reply, slot) = ReplyResponder::new_sync();
        branch
            .handle_envelope(GrainEnvelope::Call {
                chain_id: ChainId(1),
                request_id: None,
                payload: encode_grain_bytes(&7_i64).expect("encode"),
                reply,
            })
            .expect("running")
            .expect("admitted");
        assert_eq!(
            wait_sync_reply(&slot, Duration::from_secs(1)),
            Ok(encode_grain_bytes(&7_i64).expect("encode"))
        );
        let branches = store.list_branches(&key).expect("branches");
        let snap = branches[0].snapshot.as_ref().expect("branch snapshot");
        assert_eq!(super::decode_grain_bytes::<i64>(&snap.bytes), Ok(7));
        assert!(
            store
                .fence_bump_and_load(&key, 1)
                .expect("load")
                .snapshot
                .is_none()
        );
    }

    /// A main copy leaving under its own epoch never removes the branch activation that
    /// holds the key now, even though branch activations use epoch 1.
    #[test]
    fn removing_a_main_copy_by_epoch_keeps_a_branch_activation() {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let host = GrainHost::get_or_init_for_atoms(&atoms);
        host.register_sync_grain::<Counter>(Arc::new(InMemoryGrainStore::new()))
            .expect("register");
        let key = host
            .sync_grain::<Counter>("api")
            .expect("ref")
            .key()
            .clone();

        host.quorum().set_voters(3, 2);
        let main = host.resolve_or_activate_sync(&key).expect("main copy");
        let main_epoch = host.slots.lookup_resident(&key).expect("resident").0;
        assert!(main_epoch > GrainEpoch(1));
        host.evict_without_passivate_blocking(&key, Duration::from_secs(1))
            .expect("evict");
        host.quorum().set_voters(3, 1);
        let branch = host
            .resolve_or_activate_sync(&key)
            .expect("branch activation");

        host.remove_sync_resident(&key, main_epoch, Arc::as_ptr(&main).cast::<()>(), |epoch| {
            Ok(PassivationOutcome::Passivated { epoch })
        });
        assert!(Arc::ptr_eq(
            &host.resolve_or_activate_sync(&key).expect("resident"),
            &branch
        ));
        drop(main);
    }

    /// A turn the branch accepted before the heal that commits after reconciliation
    /// consumed the branch fails instead of recreating the branch with its old contents.
    #[test]
    fn a_late_branch_turn_cannot_recreate_a_consumed_branch() {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let host = GrainHost::get_or_init_for_atoms(&atoms);
        let store = Arc::new(InMemoryGrainStore::new());
        host.register_sync_grain::<Counter>(store.clone())
            .expect("register");
        let key = host
            .sync_grain::<Counter>("api")
            .expect("ref")
            .key()
            .clone();
        let call = |driver: &Arc<dyn super::SyncInstanceDriver>, delta: i64| {
            let (reply, slot) = ReplyResponder::new_sync();
            driver
                .handle_envelope(GrainEnvelope::Call {
                    chain_id: ChainId(1),
                    request_id: None,
                    payload: encode_grain_bytes(&delta).expect("encode"),
                    reply,
                })
                .expect("running")
                .expect("admitted");
            wait_sync_reply(&slot, Duration::from_secs(1))
        };

        host.quorum().set_voters(3, 1);
        let branch = host
            .resolve_or_activate_sync(&key)
            .expect("branch activation");
        assert!(call(&branch, 40).is_ok());
        host.quorum().set_voters(3, 2);
        // The main copy merges the branch as it activates.
        let main = host.resolve_or_activate_sync(&key).expect("main copy");
        assert!(main.branch().is_none());

        // The branch activation still runs a turn it accepted before the heal.
        assert_eq!(
            call(&branch, 5),
            Err(GrainError::Storage(StorageError::BranchSealed))
        );
        assert!(store.list_branches(&key).expect("branches").is_empty());
        assert_eq!(host.reconcile_sync_branches(&key), Ok(0));
    }

    /// A retired branch's late turn writes its own branch, never the branch of a later
    /// split.
    #[test]
    fn a_retired_branch_never_writes_a_later_branch() {
        // The main copy runs on another host sharing the store, so it never activates on
        // this one and the first branch stays unmerged.
        let main_atoms = Arc::new(AtomTable::with_bootstrap());
        let main_host = GrainHost::get_or_init_for_atoms(&main_atoms);
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let host = GrainHost::get_or_init_for_atoms(&atoms);
        let store = Arc::new(InMemoryGrainStore::new());
        for host in [&main_host, &host] {
            host.register_sync_grain::<Counter>(store.clone())
                .expect("register");
        }
        let key = host
            .sync_grain::<Counter>("api")
            .expect("ref")
            .key()
            .clone();
        let call = |driver: &Arc<dyn super::SyncInstanceDriver>, delta: i64| {
            let (reply, slot) = ReplyResponder::new_sync();
            driver
                .handle_envelope(GrainEnvelope::Call {
                    chain_id: ChainId(1),
                    request_id: None,
                    payload: encode_grain_bytes(&delta).expect("encode"),
                    reply,
                })
                .expect("running")
                .expect("admitted");
            wait_sync_reply(&slot, Duration::from_secs(1))
        };
        let branch_value = |id| {
            let branches = store.list_branches(&key).expect("branches");
            let branch = branches.iter().find(|b| b.branch_id == id).expect("branch");
            let snap = branch.snapshot.as_ref().expect("snapshot");
            super::decode_grain_bytes::<i64>(&snap.bytes).expect("decode")
        };

        main_host.quorum().set_voters(3, 2);
        let main = main_host.resolve_or_activate_sync(&key).expect("main copy");
        assert!(call(&main, 100).is_ok());

        host.quorum().set_voters(3, 1);
        let first = host.resolve_or_activate_sync(&key).expect("first branch");
        assert!(call(&first, 40).is_ok());
        let first_id = store.list_branches(&key).expect("branches")[0].branch_id;

        // The node heals, and routing retires its branch without activating a main copy
        // here; then the node falls into the minority again and starts a new branch.
        host.quorum().set_voters(3, 2);
        host.clear_local_branch(&key, first_id);
        host.quorum().set_voters(3, 1);
        let second = host.resolve_or_activate_sync(&key).expect("second branch");
        assert!(call(&second, 2).is_ok());
        let second_id = store
            .list_branches(&key)
            .expect("branches")
            .into_iter()
            .map(|b| b.branch_id)
            .find(|id| *id != first_id)
            .expect("second branch");

        // The first branch finishes a turn it accepted before the heal.
        assert!(call(&first, 7).is_ok());
        assert_eq!(branch_value(first_id), 47);
        assert_eq!(branch_value(second_id), 2);
    }

    /// Two reconciliations that listed the same branch merge it once.
    #[test]
    fn a_branch_merges_into_the_main_copy_once() {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let host = GrainHost::get_or_init_for_atoms(&atoms);
        let store = Arc::new(InMemoryGrainStore::new());
        host.register_sync_grain::<Counter>(store.clone())
            .expect("register");
        let grain = host.sync_grain::<Counter>("api").expect("ref");
        let timeout = Duration::from_secs(1);

        // The main copy is already running when its node falls into the minority, so it
        // does not merge the branch as it activates.
        host.quorum().set_voters(3, 2);
        let main = host
            .resolve_or_activate_sync(grain.key())
            .expect("main copy");
        host.quorum().set_voters(3, 1);
        assert_eq!(grain.call_blocking(40, timeout), Ok(40));
        host.quorum().set_voters(3, 2);
        let stored = store.list_branches(grain.key()).expect("branches");
        let listed = vec![(
            encode_grain_bytes(&40_i64).expect("encode"),
            stored[0].clone(),
        )];

        for expected in [1_u64, 0] {
            let (done, slot) = ReplyResponder::new_sync();
            main.handle_envelope(GrainEnvelope::MergeBranches {
                branches: listed.clone(),
                done,
                activate: true,
            })
            .expect("running")
            .expect("admitted");
            let merged = wait_sync_reply(&slot, timeout).expect("merge");
            assert_eq!(merged, encode_grain_bytes(&expected).expect("encode"));
        }
        assert_eq!(grain.call_blocking(0, timeout), Ok(40));
    }
}

#[cfg(all(test, feature = "tokio"))]
mod merge_order_tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use dreamvm_core_actor::grain::{
        BranchId, BranchMeta, BranchRecord, DurabilityMode, GrainError, GrainOptions,
        GrainStorageAdapter, InMemoryGrainStore, PartitionPolicy,
    };
    use dreamvm_core_word::AtomTable;
    use tokio::sync::Notify;

    use super::{
        ChainId, GrainCtx, GrainEnvelope, GrainHost, GrainSpec, NoMessage, ReplyResponder,
        decode_grain_bytes, encode_grain_bytes,
    };

    static HOLDING: AtomicBool = AtomicBool::new(false);
    static RELEASE: Notify = Notify::const_new();

    /// A counter whose zero call holds its turn until released.
    struct HeldMain;

    impl GrainSpec for HeldMain {
        const GRAIN_TYPE: &'static str = "merge_order_counter";
        const OPTIONS: GrainOptions = GrainOptions::single()
            .durability(DurabilityMode::Snapshot)
            .partition(PartitionPolicy::Availability);

        type Key = String;
        type State = i64;
        type Call = i64;
        type Reply = i64;
        type Cast = NoMessage;

        const MERGE: Option<super::MergeFn<i64>> =
            Some(|main: &mut i64, branch: i64, _meta: &BranchMeta| {
                *main += branch;
                Ok(())
            });

        fn initial_state(_key: &String) -> i64 {
            0
        }

        async fn handle_call(delta: i64, ctx: &GrainCtx<Self>) -> Result<i64, GrainError> {
            if delta == 0 {
                HOLDING.store(true, Ordering::SeqCst);
                RELEASE.notified().await;
            }
            Ok(ctx.update(|n| {
                *n += delta;
                *n
            }))
        }
    }

    /// An old branch activation that finishes after a later partition installed a new one
    /// leaves the new one resident.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_old_branch_exit_keeps_the_new_branch_resident() {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let host = GrainHost::get_or_init_for_atoms(&atoms);
        host.register_grain::<HeldMain>(Arc::new(InMemoryGrainStore::new()))
            .expect("register");
        let key = host.grain::<HeldMain>("api").expect("ref").key().clone();

        host.quorum().set_voters(3, 1);
        let old = host
            .resolve_or_activate_async(&key)
            .await
            .expect("first branch");
        host.quorum().set_voters(3, 2);
        let main = host
            .resolve_or_activate_async(&key)
            .await
            .expect("main copy");
        assert!(main.branch.is_none());
        host.evict_without_passivate_blocking(&key, Duration::from_secs(1))
            .expect("evict");
        host.quorum().set_voters(3, 1);
        let new = host
            .resolve_or_activate_async(&key)
            .await
            .expect("second branch");
        assert!(new.branch.is_some() && new.activation != old.activation);

        // The old branch's last sender goes away, so it stops.
        let finished = Arc::clone(&old.finished);
        drop(old);
        {
            let (done, cvar) = &*finished;
            let guard = done.lock().unwrap();
            let (guard, timeout) = cvar
                .wait_timeout_while(guard, Duration::from_secs(5), |done| !*done)
                .unwrap();
            assert!(
                *guard && !timeout.timed_out(),
                "the old branch never stopped"
            );
        }

        let resident = host
            .resolve_or_activate_async(&key)
            .await
            .expect("resident");
        assert_eq!(resident.activation, new.activation);
    }

    /// Work that arrives after a merge waits for it, even while an earlier turn is running.
    /// One runtime thread makes the order deterministic: each yield lets the actor take what
    /// is in its mailbox before the held turn is released.
    #[tokio::test(flavor = "current_thread")]
    async fn a_call_after_a_merge_sees_the_merged_state() {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let host = GrainHost::get_or_init_for_atoms(&atoms);
        let store = Arc::new(InMemoryGrainStore::new());
        host.register_grain::<HeldMain>(store.clone())
            .expect("register");
        let grain = Arc::new(host.grain::<HeldMain>("api").expect("ref"));
        let key = grain.key().clone();
        let meta = BranchMeta {
            branch_id: BranchId(9),
            created_epoch_ms: 1,
            node_name: "cut@127.0.0.1".into(),
            creation: 1,
        };
        let branch = BranchRecord {
            branch_id: BranchId(9),
            origin_epoch: 0,
            schema: 1,
            snapshot: None,
            journal_entries: Vec::new(),
            meta,
        };

        let held = tokio::spawn({
            let grain = Arc::clone(&grain);
            async move { grain.call(0, Duration::from_secs(5)).await }
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !HOLDING.load(Ordering::SeqCst) {
            assert!(std::time::Instant::now() < deadline, "turn never started");
            tokio::task::yield_now().await;
        }
        // Stored once the main copy runs, so its activation did not merge it.
        store.put_branch(&key, &branch).expect("branch");
        let handle = host
            .resolve_or_activate_async(&key)
            .await
            .expect("main copy");
        let (merge_done, merged) = ReplyResponder::new_async();
        let (read_reply, read) = ReplyResponder::new_async();
        handle
            .mail
            .deliver(GrainEnvelope::MergeBranches {
                branches: vec![(encode_grain_bytes(&40_i64).expect("encode"), branch)],
                done: merge_done,
                activate: true,
            })
            .expect("merge");
        handle
            .mail
            .deliver(GrainEnvelope::Call {
                chain_id: ChainId(2),
                request_id: None,
                payload: encode_grain_bytes(&1_i64).expect("encode"),
                reply: read_reply,
            })
            .expect("read");
        for _ in 0..16 {
            tokio::task::yield_now().await;
        }
        RELEASE.notify_one();

        assert_eq!(held.await.expect("join"), Ok(0));
        let merged = merged.await.expect("merge reply").expect("merge");
        assert_eq!(decode_grain_bytes::<u64>(&merged), Ok(1));
        let read = read.await.expect("read reply").expect("read");
        assert_eq!(decode_grain_bytes::<i64>(&read), Ok(41));
    }
}

#[cfg(all(test, feature = "tokio"))]
mod pending_passivation_tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use dreamvm_core_actor::grain::{GrainError, GrainOptions, InMemoryGrainStore, StaleEpoch};
    use dreamvm_core_word::AtomTable;
    use tokio::sync::Notify;

    use super::NoMessage;
    use super::{GrainCtx, GrainEnvelope, GrainHost, GrainSpec, ReplyResponder};

    static HOLDING: AtomicBool = AtomicBool::new(false);
    static RELEASE: Notify = Notify::const_new();

    /// A grain whose call holds its turn until released.
    struct Held;

    impl GrainSpec for Held {
        const GRAIN_TYPE: &'static str = "pending_passivation_held";
        const OPTIONS: GrainOptions = GrainOptions::single();

        type Key = String;
        type State = i64;
        type Call = i64;
        type Reply = i64;
        type Cast = NoMessage;

        fn initial_state(_key: &String) -> i64 {
            0
        }

        async fn handle_call(delta: i64, _ctx: &GrainCtx<Self>) -> Result<i64, GrainError> {
            HOLDING.store(true, Ordering::SeqCst);
            RELEASE.notified().await;
            Ok(delta)
        }
    }

    /// A forced passivation request and a later idle check that finds the grain busy both
    /// wait for the running turn; the forced request still passivates and is answered.
    #[tokio::test(flavor = "current_thread")]
    async fn a_later_idle_check_keeps_a_forced_request() {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let host = GrainHost::get_or_init_for_atoms(&atoms);
        host.register_grain::<Held>(Arc::new(InMemoryGrainStore::new()))
            .expect("register");
        let grain = Arc::new(host.grain::<Held>("k").expect("ref"));
        let key = grain.key().clone();

        let held = tokio::spawn({
            let grain = Arc::clone(&grain);
            async move { grain.call(7, Duration::from_secs(5)).await }
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !HOLDING.load(Ordering::SeqCst) {
            assert!(std::time::Instant::now() < deadline, "turn never started");
            tokio::task::yield_now().await;
        }
        let handle = host
            .resolve_or_activate_async(&key)
            .await
            .expect("resident");
        let (forced_done, forced) = ReplyResponder::new_async();
        for (force, done) in [(true, Some(forced_done)), (false, None)] {
            handle
                .mail
                .deliver(GrainEnvelope::PassivateIfIdle {
                    force,
                    now_mono_ms: 0,
                    expected_epoch: None,
                    done,
                })
                .expect("send");
        }
        for _ in 0..16 {
            tokio::task::yield_now().await;
        }
        RELEASE.notify_one();

        assert_eq!(held.await.expect("join"), Ok(7));
        assert_eq!(forced.await.expect("forced reply"), Ok(Vec::new()));
        assert!(!host.slots.is_live_resident(&key));

        // An eviction while a forced request waits on a held turn ends the request with
        // the eviction's error for this activation.
        HOLDING.store(false, Ordering::SeqCst);
        let held = tokio::spawn({
            let grain = Arc::clone(&grain);
            async move { grain.call(8, Duration::from_secs(5)).await }
        });
        while !HOLDING.load(Ordering::SeqCst) {
            assert!(std::time::Instant::now() < deadline, "turn never started");
            tokio::task::yield_now().await;
        }
        let handle = host
            .resolve_or_activate_async(&key)
            .await
            .expect("resident");
        let epoch = handle.epoch.as_u64();
        let (forced_done, forced) = ReplyResponder::new_async();
        let (evict_done, evicted) = ReplyResponder::new_async();
        for envelope in [
            GrainEnvelope::PassivateIfIdle {
                force: true,
                now_mono_ms: 0,
                expected_epoch: None,
                done: Some(forced_done),
            },
            GrainEnvelope::EvictWithoutPassivate {
                reason: GrainError::StaleEpoch(StaleEpoch {
                    attempted_epoch: epoch,
                    current_epoch: epoch + 1,
                }),
                done: Some(evict_done),
            },
        ] {
            handle.mail.deliver(envelope).expect("send");
        }
        assert_eq!(evicted.await.expect("evict reply"), Ok(Vec::new()));
        assert_eq!(
            forced.await.expect("forced reply"),
            Err(GrainError::StaleEpoch(StaleEpoch {
                attempted_epoch: epoch,
                current_epoch: epoch + 1,
            }))
        );
        assert!(held.await.expect("join").is_err());
    }
}

#[cfg(test)]
mod effect_record_tests {
    use dreamvm_core_actor::grain::{
        GrainError, ReconcileRefusal, ReminderId, StaleEpoch, StorageError,
    };

    use super::{effect_outcome, effect_record, encode_grain_bytes};

    #[test]
    fn every_recorded_outcome_comes_back_unchanged() {
        let stale = StaleEpoch {
            attempted_epoch: 3,
            current_epoch: u64::MAX,
        };
        let storage = [
            StorageError::StaleEpoch(stale),
            StorageError::NonMonotonicJournal {
                last_seq: 9,
                last_step: 2,
                attempted_seq: 8,
                attempted_step: u32::MAX,
            },
            StorageError::CorruptData("bad".into()),
            StorageError::Io("disk gone".into()),
            StorageError::NotFound,
            StorageError::InjectedFault("é".into()),
            StorageError::BranchChanged,
            StorageError::BranchSealed,
            StorageError::RecordTooLarge { len: 10, max: 5 },
        ];
        let mut errors = vec![
            GrainError::StaleEpoch(stale),
            GrainError::MinorityPartition,
            GrainError::LeaseExpired,
            GrainError::ReentrantStateConflict {
                start_rev: 1,
                current_rev: 2,
            },
            GrainError::NewerSchema { stored: 4, code: 3 },
            GrainError::MissingUpcast {
                from_schema: 1,
                target_schema: 2,
            },
            GrainError::MissingJournalUpcast {
                from_schema: 2,
                target_schema: u32::MAX,
            },
            GrainError::MissingMergeHandler,
            GrainError::CorruptSnapshot(String::new()),
            GrainError::ActivationQueueFull,
            GrainError::GrainNotFound,
            GrainError::ReminderNotFound(ReminderId(u128::MAX)),
            GrainError::HandoffFailed("timed out".into()),
            GrainError::CallTimedOut,
            GrainError::NestedInEffect,
            GrainError::InvalidKey("k".into()),
            GrainError::ReconcileRefused(ReconcileRefusal::OwnTurn),
            GrainError::ReconcileRefused(ReconcileRefusal::MainCopyNotLocal),
            GrainError::ReplayDiverged { turn_seq: 7 },
        ];
        errors.extend(storage.into_iter().map(GrainError::Storage));
        for err in errors {
            assert_eq!(effect_outcome(&effect_record(Err(err.clone()))), Err(err));
        }
        let value = encode_grain_bytes(&0_u8).expect("encode");
        assert_eq!(
            effect_outcome(&effect_record(Ok(value.clone()))),
            Ok(value.as_slice())
        );
    }

    #[test]
    fn a_truncated_error_record_is_corrupt() {
        let mut record = effect_record(Err(GrainError::HandoffFailed("boom".into())));
        record.pop();
        assert!(matches!(
            effect_outcome(&record),
            Err(GrainError::CorruptSnapshot(_))
        ));
    }
}

/// An empty reply slot whose wait has run out is a typed call timeout.
#[test]
fn an_expired_reply_wait_is_a_call_timeout() {
    let slot: SyncReplySlot = Arc::new((Mutex::new(None), Condvar::new()));
    assert_eq!(
        wait_sync_reply(&slot, Duration::ZERO),
        Err(GrainError::CallTimedOut)
    );
}

#[cfg(test)]
mod rewrite_lock_tests {
    use std::sync::mpsc;
    use std::sync::{Arc, OnceLock};
    use std::time::Duration;

    use dreamvm_core_actor::grain::{
        DurabilityMode, GrainError, GrainOptions, GrainStorageAdapter, InMemoryGrainStore,
        SnapshotPayloadKind, SnapshotRecord,
    };
    use dreamvm_core_word::AtomTable;

    use super::NoMessage;
    use super::{GrainHost, SyncGrainCtx, SyncGrainSpec, encode_grain_bytes};

    static HOST: OnceLock<Arc<GrainHost>> = OnceLock::new();

    struct Upcasting;

    impl SyncGrainSpec for Upcasting {
        const GRAIN_TYPE: &'static str = "rewrite_lock_upcasting";
        const OPTIONS: GrainOptions = GrainOptions::single()
            .durability(DurabilityMode::Snapshot)
            .schema(2);

        type Key = String;
        type State = i64;
        type Call = i64;
        type Reply = i64;
        type Cast = NoMessage;

        fn initial_state(_key: &String) -> i64 {
            0
        }

        fn handle_call(_req: i64, ctx: &SyncGrainCtx<Self>) -> Result<i64, GrainError> {
            Ok(ctx.state(|s| *s))
        }

        fn upcast(_from_schema: u32, raw_bytes: &[u8]) -> Result<Vec<u8>, GrainError> {
            // An upcast may ask its host anything, including the registered types.
            let host = HOST.get().expect("host set");
            assert_eq!(host.info().registered_types, 1);
            Ok(raw_bytes.to_vec())
        }
    }

    /// A rewrite's upcasts run with no type registry lock held, so one that calls back into
    /// its host does not deadlock.
    #[test]
    fn a_rewrite_upcast_can_call_its_host() {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let host = GrainHost::get_or_init_for_atoms(&atoms);
        let _ = HOST.set(Arc::clone(&host));
        let store = Arc::new(InMemoryGrainStore::new());
        host.register_sync_grain::<Upcasting>(store.clone())
            .expect("register");
        let key = host
            .sync_grain::<Upcasting>("k")
            .expect("ref")
            .key()
            .clone();
        let epoch = store.fence_bump_and_load(&key, 1).expect("fence").epoch;
        let snap = SnapshotRecord {
            epoch,
            last_turn_seq: 0,
            schema: 1,
            payload_kind: SnapshotPayloadKind::PortableEtf,
            bytes: encode_grain_bytes(&5_i64).expect("encode"),
            dedup_entries: Vec::new(),
        };
        store.put_snapshot(&key, epoch, &snap, 0).expect("seed");

        let (done, finished) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = done.send(host.rewrite_grain_type(Upcasting::GRAIN_TYPE));
        });
        let rewritten = finished
            .recv_timeout(Duration::from_secs(10))
            .expect("the rewrite finished instead of deadlocking on the type registry");
        assert_eq!(rewritten, Ok(1));
    }
}

#[cfg(all(test, feature = "tokio"))]
mod sync_dispatch_tests {
    use std::sync::{Arc, Mutex};
    use std::thread::ThreadId;

    use dreamvm_core_actor::grain::{GrainError, GrainOptions, InMemoryGrainStore};
    use dreamvm_core_word::AtomTable;

    use super::NoMessage;
    use super::{GrainHost, SyncGrainCtx, SyncGrainSpec};

    static HANDLER_THREAD: Mutex<Option<ThreadId>> = Mutex::new(None);

    struct Echo;

    impl SyncGrainSpec for Echo {
        const GRAIN_TYPE: &'static str = "sync_dispatch_echo";
        const OPTIONS: GrainOptions = GrainOptions::single();

        type Key = String;
        type State = ();
        type Call = i64;
        type Reply = i64;
        type Cast = NoMessage;

        fn initial_state(_key: &String) {}

        fn handle_call(req: i64, _ctx: &SyncGrainCtx<Self>) -> Result<i64, GrainError> {
            *HANDLER_THREAD.lock().expect("lock") = Some(std::thread::current().id());
            Ok(req)
        }
    }

    /// An async call to a synchronous grain runs its turn off the task's polling thread.
    #[tokio::test(flavor = "current_thread")]
    async fn an_async_call_runs_a_sync_grain_on_a_blocking_thread() {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let host = GrainHost::get_or_init_for_atoms(&atoms);
        host.register_sync_grain::<Echo>(Arc::new(InMemoryGrainStore::new()))
            .expect("register");

        let reply: i64 = host
            .call_dynamic_grain::<String, i64, i64>(Echo::GRAIN_TYPE, "k", &7)
            .await
            .expect("call");
        assert_eq!(reply, 7);
        let handler = HANDLER_THREAD.lock().expect("lock").expect("handler ran");
        assert_ne!(
            handler,
            std::thread::current().id(),
            "the handler ran on the thread polling the call"
        );
    }
}

#[cfg(all(test, feature = "beam-core", feature = "cluster", feature = "tokio"))]
mod beam_handoff_tests {
    use std::time::Duration;

    use dreamvm_core_actor::grain::{GrainError, GrainKey};

    use super::{ChainId, GrainEnvelope, GrainHost, ReplyResponder, wait_sync_reply};

    const PROBE: &str = r#"
-module(handoff_probe).
-export([activate/2, handle_call/3, handle_cast/2, run/0]).

activate(_Id, _Restored) -> {ok, 0}.
handle_call(get, _From, S) -> {reply, S}.
handle_cast(inc, S) -> {noreply, S + 1}.

run() ->
    ok = dreamvm_grain:register_type(handoff_probe, #{durability => none}),
    0 = dreamvm_grain:call({handoff_probe, <<"k">>}, get),
    ok.
"#;

    /// ETF for the atoms `get` and `inc`.
    const GET: [u8; 6] = [131, 119, 3, b'g', b'e', b't'];
    const INC: [u8; 6] = [131, 119, 3, b'i', b'n', b'c'];

    /// ETF for a small non-negative integer.
    fn etf_int(n: u8) -> Vec<u8> {
        vec![131, 97, n]
    }

    fn call(reply_to: ReplyResponder) -> GrainEnvelope {
        GrainEnvelope::Call {
            chain_id: ChainId(1),
            request_id: None,
            payload: GET.to_vec(),
            reply: reply_to,
        }
    }

    fn cast() -> GrainEnvelope {
        GrainEnvelope::Cast {
            chain_id: None,
            payload: INC.to_vec(),
        }
    }

    /// A call sent after a cast to a grain that is not running yet sees the cast's effect.
    #[test]
    fn a_call_after_a_cast_to_a_cold_grain_does_not_overtake_it() {
        let vm = crate::grain_beam::test_vm::boot_probe("handoff_probe", PROBE);

        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("runtime");
        let _in_rt = rt.enter();
        let host = GrainHost::get_or_init_for_atoms(vm.atoms());
        for n in 0..200 {
            let key = GrainKey::from_static("handoff_probe", format!("cold{n}"));
            host.dispatch_polyglot_cast(&key, None, INC.to_vec())
                .expect("the cast is accepted");
            let count =
                rt.block_on(host.dispatch_polyglot_async_call(&key, None, None, GET.to_vec()));
            assert_eq!(
                count,
                Ok(etf_int(1)),
                "the call overtook the cast to cold{n}"
            );
        }
    }

    /// A BEAM activation frozen for a handoff keeps its grain until the handoff ends: no
    /// second activation starts meanwhile, the mail that reaches it waits and then goes to
    /// the grain's next activation, and afterwards calls are refused as never accepted while
    /// casts are dispatched again.
    #[test]
    fn a_handoff_keeps_its_grain_and_mail_until_it_ends() {
        let vm = crate::grain_beam::test_vm::boot_probe("handoff_probe", PROBE);

        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("runtime");
        let _in_rt = rt.enter();
        let host = GrainHost::get_or_init_for_atoms(vm.atoms());
        let key = GrainKey::from_static("handoff_probe", "k");
        let actor = host
            .resolve_or_activate_beam(&key)
            .expect("the grain is resident");
        let frozen = host
            .start_beam_handoff_freeze(&actor)
            .expect("freeze starts");
        rt.block_on(async { tokio::time::timeout(Duration::from_secs(10), frozen).await })
            .expect("the grain froze in time")
            .expect("the freeze answered")
            .expect("the grain froze");

        // Its process exits once frozen, yet until the handoff ends the activation still
        // holds the grain and its mail.
        host.beam
            .wait_for_actor_exit(&actor, std::time::Instant::now() + Duration::from_secs(10))
            .expect("the frozen process exits");
        let resolved = host.resolve_or_activate_beam(&key).expect("resolve");
        assert_eq!(
            resolved.init_token, actor.init_token,
            "a second activation started during the handoff"
        );
        let (first_reply, first) = ReplyResponder::new_sync();
        let (second_reply, second) = ReplyResponder::new_sync();
        host.enqueue_envelope_to_beam_actor(&actor, cast());
        host.enqueue_envelope_to_beam_actor(&actor, call(first_reply));
        host.enqueue_envelope_to_beam_actor(&actor, cast());
        host.enqueue_envelope_to_beam_actor(&actor, call(second_reply));

        // A failed handoff: the held mail goes, in order, to the grain's next activation here.
        host.end_beam_handoff(&actor);
        assert_eq!(
            wait_sync_reply(&first, Duration::from_secs(10)),
            Ok(etf_int(1))
        );
        assert_eq!(
            wait_sync_reply(&second, Duration::from_secs(10)),
            Ok(etf_int(2))
        );

        // Afterwards a call to the stopped activation is refused as never accepted, and a
        // cast goes on to the grain's current activation.
        let (late_reply, late) = ReplyResponder::new_sync();
        host.enqueue_envelope_to_beam_actor(&actor, call(late_reply));
        assert_eq!(
            wait_sync_reply(&late, Duration::from_secs(5)),
            Err(GrainError::GrainNotFound)
        );
        host.enqueue_envelope_to_beam_actor(&actor, cast());
        let count = rt.block_on(host.dispatch_polyglot_async_call(&key, None, None, GET.to_vec()));
        assert_eq!(count, Ok(etf_int(3)));
    }
}

#[cfg(test)]
mod eviction_overlap_tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::{Duration, Instant};

    use dreamvm_core_actor::grain::{GrainError, GrainOptions, InMemoryGrainStore};
    use dreamvm_core_word::AtomTable;

    use super::NoMessage;
    use super::{GrainHost, SyncGrainCtx, SyncGrainSpec};

    static HOLDING: AtomicBool = AtomicBool::new(false);
    static OVERLAPPED: AtomicBool = AtomicBool::new(false);
    static RELEASE: Mutex<Option<mpsc::Receiver<()>>> = Mutex::new(None);

    struct Held;

    impl SyncGrainSpec for Held {
        const GRAIN_TYPE: &'static str = "eviction_overlap_held";
        const OPTIONS: GrainOptions = GrainOptions::single();

        type Key = String;
        type State = ();
        type Call = bool;
        type Reply = ();
        type Cast = NoMessage;

        fn initial_state(_key: &String) {}

        fn on_activate(_ctx: &SyncGrainCtx<Self>, _restored: bool) -> Result<(), GrainError> {
            if HOLDING.load(Ordering::Acquire) {
                OVERLAPPED.store(true, Ordering::Release);
            }
            Ok(())
        }

        fn handle_call(hold: bool, _ctx: &SyncGrainCtx<Self>) -> Result<(), GrainError> {
            if hold {
                HOLDING.store(true, Ordering::Release);
                let release = RELEASE.lock().expect("lock").take().expect("one hold");
                let _ = release.recv_timeout(Duration::from_secs(10));
                HOLDING.store(false, Ordering::Release);
            }
            Ok(())
        }
    }

    /// While an evicted activation still runs a turn, a call to its grain waits for it to
    /// stop instead of starting a second activation beside it.
    #[test]
    fn eviction_admits_no_second_activation_while_the_first_serves() {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let host = GrainHost::get_or_init_for_atoms(&atoms);
        host.register_sync_grain::<Held>(Arc::new(InMemoryGrainStore::new()))
            .expect("register");
        let grain = host.sync_grain::<Held>("k").expect("ref");
        let key = grain.key().clone();
        let (release, released) = mpsc::channel();
        *RELEASE.lock().expect("lock") = Some(released);

        let holder = {
            let grain = grain.clone();
            std::thread::spawn(move || grain.call_blocking(true, Duration::from_secs(20)))
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        while !HOLDING.load(Ordering::Acquire) {
            assert!(Instant::now() < deadline, "the holding turn never started");
            std::thread::yield_now();
        }
        let evicting = {
            let host = Arc::clone(&host);
            std::thread::spawn(move || {
                host.evict_without_passivate_blocking(&key, Duration::from_secs(20))
            })
        };
        while host.info().active_grains != 0 {
            assert!(
                Instant::now() < deadline,
                "the eviction never removed the grain"
            );
            std::thread::yield_now();
        }
        // A second activation would start at once; give it the chance before the held
        // turn ends.
        let second = {
            let grain = grain.clone();
            std::thread::spawn(move || grain.call_blocking(false, Duration::from_secs(20)))
        };
        std::thread::sleep(Duration::from_millis(200));
        release.send(()).expect("release the held turn");

        holder
            .join()
            .expect("holder")
            .expect("the held turn finished");
        evicting
            .join()
            .expect("evicting")
            .expect("the eviction finished");
        second.join().expect("second").expect("the second call");
        assert!(
            !OVERLAPPED.load(Ordering::Acquire),
            "a second activation started while the evicted one still ran a turn"
        );
    }
}

#[cfg(all(test, feature = "cluster", feature = "tokio"))]
mod heal_merge_tests {
    use super::{GrainError, GrainKey, HEAL_MERGE_ATTEMPTS, HEAL_MERGES_IN_FLIGHT, HealMerges};

    fn key(i: usize) -> GrainKey {
        GrainKey::from_type_str("counter", format!("k{i}").as_bytes()).expect("key")
    }

    #[test]
    fn a_key_merges_once_at_a_time_and_again_after_a_new_branch_write() {
        let mut heal = HealMerges::default();
        heal.note_branch(&key(1));
        heal.note_branch(&key(1));
        assert_eq!(heal.start_batch(), vec![key(1)]);
        assert!(heal.start_batch().is_empty(), "already merging");

        // A branch written while the merge runs is merged by a later one.
        heal.note_branch(&key(1));
        assert!(heal.start_batch().is_empty(), "still merging");
        heal.finish(&key(1), &Ok(Vec::new()));
        assert_eq!(heal.start_batch(), vec![key(1)]);
        heal.finish(&key(1), &Ok(Vec::new()));
        assert!(heal.start_batch().is_empty(), "merged");
    }

    #[test]
    fn merges_in_flight_are_bounded() {
        let mut heal = HealMerges::default();
        for i in 0..HEAL_MERGES_IN_FLIGHT + 5 {
            heal.note_branch(&key(i));
        }
        let first = heal.start_batch();
        assert_eq!(first.len(), HEAL_MERGES_IN_FLIGHT);
        assert!(
            heal.start_batch().is_empty(),
            "no room until a merge finishes"
        );
        heal.finish(&first[0], &Ok(Vec::new()));
        assert_eq!(heal.start_batch().len(), 1);
    }

    #[test]
    fn unreachable_main_copies_retry_and_other_outcomes_end_the_merge() {
        let mut heal = HealMerges::default();
        // No main copy runs: its next activation merges the branches.
        heal.note_branch(&key(1));
        assert_eq!(heal.start_batch(), vec![key(1)]);
        heal.finish(&key(1), &Err(GrainError::GrainNotFound));
        assert!(heal.start_batch().is_empty());

        // The merge itself refused: it stays stored for the next activation.
        heal.note_branch(&key(2));
        assert_eq!(heal.start_batch(), vec![key(2)]);
        heal.finish(&key(2), &Err(GrainError::MissingMergeHandler));
        assert!(heal.start_batch().is_empty());

        // A merge that could not reach the main copy runs again, a bounded number of times.
        heal.note_branch(&key(3));
        for _ in 0..HEAL_MERGE_ATTEMPTS {
            assert_eq!(heal.start_batch(), vec![key(3)]);
            heal.finish(
                &key(3),
                &Err(GrainError::HandoffFailed("rpc timed out".into())),
            );
        }
        assert!(heal.start_batch().is_empty(), "gave up");

        // Forgetting a purged key drops its pending merge.
        heal.note_branch(&key(4));
        heal.forget(&key(4));
        assert!(heal.start_batch().is_empty());
    }
}

#[cfg(all(test, feature = "beam-core", feature = "tokio"))]
mod beam_resident_merge_tests {
    use std::time::{Duration, Instant};

    use dreamvm_core_actor::grain::GrainKey;
    use erly_etf::Term;

    use super::GrainHost;
    use crate::core_vm::{ExecOutcome, VmIsolate};

    const PROBE: &str = r#"
-module(idle_merge_probe).
-export([activate/2, handle_call/3, passivate/1, merge/3]).
-export([run/0, sleep/0, passivating/0, release/0]).

activate(_Id, _Restored) -> {ok, 0}.
handle_call(get, _From, S) -> {reply, S};
handle_call(sleep, _From, S) ->
    ok = dreamvm_grain:passivate(),
    {reply, ok, S}.
passivate(S) ->
    register(passivating_probe, self()),
    receive go -> ok after 5000 -> ok end,
    {ok, S}.
merge(Main, Branch, _Meta) -> {ok, Main + Branch}.

run() ->
    ok = dreamvm_grain:register_type(idle_merge_probe, #{
        durability => snapshot,
        partition => availability
    }),
    0 = dreamvm_grain:call({idle_merge_probe, <<"k">>}, get),
    ok.
sleep() -> dreamvm_grain:call({idle_merge_probe, <<"k">>}, sleep).
passivating() -> whereis(passivating_probe) =/= undefined.
release() -> passivating_probe ! go, ok.
"#;

    fn run(vm: &mut VmIsolate, fun: &str) -> Term {
        match vm.run_scheduled_etf("idle_merge_probe", fun, &[]) {
            Ok(ExecOutcome::Value(term)) => term,
            other => panic!("idle_merge_probe:{fun}/0 returned {other:?}"),
        }
    }

    fn is_atom(term: &Term, name: &str) -> bool {
        matches!(term, Term::Atom(a) if a.as_str() == name)
    }

    /// A merge that may not activate the grain, as a heal sends, reaches a grain while it
    /// passivates: the grain passivates without starting again, and the merge goes back to
    /// routing with nothing to merge into.
    #[test]
    fn a_resident_only_merge_never_wakes_a_passivating_grain() {
        let mut vm = crate::grain_beam::test_vm::boot_probe("idle_merge_probe", PROBE);
        let host = GrainHost::get_or_init_for_atoms(vm.atoms());
        let key = GrainKey::from_static("idle_merge_probe", "k");
        let rt = tokio::runtime::Runtime::new().expect("tokio runtime");

        assert!(is_atom(&run(&mut vm, "sleep"), "ok"));
        let deadline = Instant::now() + Duration::from_secs(5);
        while !is_atom(&run(&mut vm, "passivating"), "true") {
            assert!(Instant::now() < deadline, "passivate/1 never ran");
            std::thread::sleep(Duration::from_millis(5));
        }
        let activations = host.info().total_activations;
        let merge = {
            let host = std::sync::Arc::clone(&host);
            let key = key.clone();
            rt.spawn(async move { host.merge_on_this_node(&key, false).await })
        };
        // The merge waits in the frozen grain's buffer while `passivate/1` runs.
        std::thread::sleep(Duration::from_millis(200));
        assert!(is_atom(&run(&mut vm, "release"), "ok"));

        let merged = rt
            .block_on(async { tokio::time::timeout(Duration::from_secs(10), merge).await })
            .expect("the merge was answered")
            .expect("join");
        assert_eq!(merged, Ok(None));
        let deadline = Instant::now() + Duration::from_secs(5);
        while host.info().active_grains > 0 {
            assert!(Instant::now() < deadline, "the grain never passivated");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(host.info().total_activations, activations);
    }
}

#[cfg(test)]
mod type_kind_tests {
    use std::sync::Arc;

    use dreamvm_core_word::AtomTable;

    use super::{Atom, GrainHost, GrainKind};

    /// A kind claim holds off every other registration until its type is registered, so two
    /// kinds never both pass the check for one name.
    #[test]
    fn a_kind_claim_holds_registration_until_its_type_registers() {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let host = GrainHost::get_or_init_for_atoms(&atoms);
        let name = Atom::from_static("claimed_grain_type");
        let claim = host
            .claim_type_kind(&name, GrainKind::Sync)
            .expect("an unregistered name is free");
        assert!(host.registering.try_lock().is_err(), "a second claim waits");
        drop(claim);
        assert!(host.registering.try_lock().is_ok());
    }
}

#[cfg(all(test, feature = "beam-core"))]
mod wide_token_tests {
    use std::sync::atomic::Ordering;

    use erly_etf::Term;

    use super::slot_table::ResidentHandle;
    use super::{GrainHost, GrainKey};
    use crate::core_vm::{ExecOutcome, VmIsolate};

    const PROBE: &str = r#"
-module(wide_token_probe).
-export([activate/2, handle_call/3, run/0, turns/0, claim/1]).

activate(_Id, _Restored) -> {ok, 0}.

handle_call({add, N}, _From, S) -> {reply, S + N, S + N};
%% Waits for another grain, and for the storage write of an effect.
handle_call(relay, _From, S) ->
    3 = dreamvm_grain:call({wide_token_probe, <<"b">>}, {add, 3}),
    7 = dreamvm_grain:effect(seven, fun() -> 7 end),
    ok = dreamvm_grain:persist(S + 7),
    {reply, dreamvm_grain:state()}.

run() ->
    dreamvm_grain:register_type(wide_token_probe, #{
        durability => journal, partition => {consistency, 9000}, lease_ttl => 1234
    }).

turns() ->
    7 = dreamvm_grain:call({wide_token_probe, <<"a">>}, relay),
    %% Gives up at once, which cancels the call by its token.
    _ = dreamvm_grain:call({wide_token_probe, <<"b">>}, {add, 0}, 0),
    ok.

claim(<<Token:64>>) ->
    {error, not_owner} = '__dreamvm_host':'__actor_claim_boot__'(Token),
    ok.
"#;

    fn run_ok(vm: &mut VmIsolate, function: &str, args: &[Term]) {
        match vm.run_scheduled_etf("wide_token_probe", function, args) {
            Ok(ExecOutcome::Value(Term::Atom(ref a))) if a.as_str() == "ok" => {}
            other => panic!("{function} returned {other:?}"),
        }
    }

    /// Activation, turn and I/O tokens use all 64 bits, and only a grain's own process can
    /// claim its boot.
    #[test]
    fn tokens_above_59_bits_reach_their_grain() {
        let mut vm = crate::grain_beam::test_vm::boot_probe("wide_token_probe", PROBE);
        let host = GrainHost::get_or_init_for_atoms(vm.atoms());
        host.seq_counter.store(u64::MAX - 1_000, Ordering::Relaxed);
        run_ok(&mut vm, "turns", &[]);

        let key = GrainKey::from_static("wide_token_probe", "a");
        let Some((_, ResidentHandle::Beam(actor))) = host.slots.lookup_resident(&key) else {
            panic!("the grain is resident");
        };
        assert!(actor.init_token > u64::MAX - 1_001);
        let token = Term::Binary(actor.init_token.to_be_bytes().to_vec());
        run_ok(&mut vm, "claim", &[token]);
    }

    /// `lease_ttl` sets the lease whichever of the two options comes first in the map.
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    #[test]
    fn lease_ttl_overrides_the_partition_option() {
        let vm = crate::grain_beam::test_vm::boot_probe("wide_token_probe", PROBE);
        let host = GrainHost::get_or_init_for_atoms(vm.atoms());
        assert_eq!(
            host.beam.min_lease_ttl(),
            Some(std::time::Duration::from_millis(1234))
        );
    }
}

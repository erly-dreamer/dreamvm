//! Substrate-agnostic [`GrainKernel`] invariants shared across Sync Rust, Async Rust, and
//! BEAM grains:
//!
//! - Reminder occurrence deduplication (`DedupKey::Reminder(reminder_occurrence_id(..))`)
//! - Automatic journal compaction (`GrainOptions::max_journal_entries_before_snapshot`)
//! - Rollback-safe pre-turn state capture for Rust primary and minority-branch turns
//! - Zero-copy local Rust payload transport (`LocalPayload`)

use std::any::Any;
use std::sync::Arc;

use dreamvm_core_actor::grain::{
    DedupKey, DurabilityMode, GrainError, GrainOptions, ReminderId, RequestDedupRing, RequestId,
    reminder_occurrence_id,
};

/// Payload carried inside local Rust grain `Call`/`Cast` envelopes.
///
/// When `durability != DurabilityMode::Journal` and `request_id.is_none()`, in-process typed
/// Rust calls pass `Typed(Box<dyn Any + Send>)` directly to the local activation without any
/// ETF serialization or deserialization hop.
pub(crate) enum LocalPayload {
    /// Canonical ETF v131 bytes (used for journaled turns, `RequestId` dedup, polyglot BEAM
    /// calls, and distributed cluster RPCs).
    Bytes(Vec<u8>),
    /// Zero-copy typed Rust value for unjournaled local calls/casts.
    Typed(Box<dyn Any + Send>),
}

impl core::fmt::Debug for LocalPayload {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Bytes(b) => write!(f, "LocalPayload::Bytes({} B)", b.len()),
            Self::Typed(_) => f.write_str("LocalPayload::Typed(..)"),
        }
    }
}

impl LocalPayload {
    pub(crate) fn into_bytes(self) -> Option<Vec<u8>> {
        match self {
            Self::Bytes(b) => Some(b),
            Self::Typed(_) => None,
        }
    }
}

/// Reply payload delivered locally for zero-copy Rust calls.
pub(crate) enum LocalReply {
    Bytes(Vec<u8>),
    Typed(Box<dyn Any + Send>),
}

impl LocalReply {
    pub(crate) fn into_typed<T: 'static>(self) -> Result<T, GrainError> {
        match self {
            Self::Typed(boxed) => boxed
                .downcast::<T>()
                .map(|b| *b)
                .map_err(|_| GrainError::CorruptSnapshot("typed grain reply type mismatch".into())),
            Self::Bytes(_) => Err(GrainError::CorruptSnapshot(
                "expected typed local grain reply, received raw bytes".into(),
            )),
        }
    }
}

/// Shared reminder occurrence key helper ensuring Sync Rust, Async Rust, and BEAM grains use
/// the exact same `(reminder_id, due_epoch_ms)` deduplication key space.
#[inline]
pub(crate) fn reminder_dedup_key(reminder_id: ReminderId, due_epoch_ms: u64) -> (RequestId, DedupKey) {
    let occ_id = reminder_occurrence_id(reminder_id, due_epoch_ms);
    (occ_id, DedupKey::Reminder(occ_id))
}

/// Returns `true` if `occ_key` was already committed in `ring` (meaning a reminder redelivery
/// should skip `on_reminder` and immediately acknowledge storage).
#[inline]
pub(crate) fn reminder_already_committed(ring: &mut RequestDedupRing, occ_key: DedupKey) -> bool {
    ring.lookup(occ_key).is_some()
}

/// Record a committed reminder occurrence in `ring`.
#[inline]
pub(crate) fn record_reminder_committed(ring: &mut RequestDedupRing, occ_key: DedupKey) {
    ring.record(occ_key, Arc::from(&[][..]));
}

/// Returns `true` when a `DurabilityMode::Journal` grain has accumulated enough journal
/// records since its last snapshot to trigger automatic snapshot compaction on commit.
#[inline]
pub(crate) fn should_auto_compact_journal(
    options: GrainOptions,
    journal_records_since_snapshot: usize,
) -> bool {
    matches!(options.durability, DurabilityMode::Journal)
        && options.max_journal_entries_before_snapshot > 0
        && journal_records_since_snapshot >= options.max_journal_entries_before_snapshot
}

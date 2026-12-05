//! Deterministic `EffectCompletion` journal replay and schema-upcast recovery.

use std::collections::VecDeque;
use std::sync::Arc;

use super::dedup::{DedupKey, RequestDedupRing};
use super::storage::{
    GrainStorageAdapter, JournalRecord, JournalTurnKind, LoadedGrainRecord, SnapshotPayloadKind,
    SnapshotRecord,
};
use super::types::{
    DurabilityMode, GrainEpoch, GrainError, GrainKey, JournalFilter, RequestId, StorageError,
};

/// Returns `true` when `kind` must be appended to the WAL under `(durability, filter)`.
#[must_use]
pub const fn filter_should_journal(
    durability: DurabilityMode,
    filter: JournalFilter,
    kind: JournalTurnKind,
) -> bool {
    match durability {
        DurabilityMode::None | DurabilityMode::Snapshot => false,
        DurabilityMode::Journal => match filter {
            JournalFilter::All => true,
            JournalFilter::CallsAndRemindersOnly => {
                matches!(kind, JournalTurnKind::Call | JournalTurnKind::Reminder)
            }
        },
    }
}

/// One recorded external effect completion inside a journaled turn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordedEffect {
    pub effect_idx: u32,
    pub result_bytes: Vec<u8>,
}

/// One reconstructed turn from trailing WAL records.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayTurn {
    pub turn_seq: u64,
    pub schema: u32,
    pub request_id: Option<RequestId>,
    pub kind: JournalTurnKind,
    pub payload: Vec<u8>,
    pub effects: Vec<RecordedEffect>,
    pub committed_reply: Option<Vec<u8>>,
}

/// Active turn state inside [`JournalReplayCursor`].
#[derive(Clone, Debug)]
struct ActiveReplayTurn {
    turn_seq: u64,
    committed: bool,
    /// The turn's records go to the journal: its `TurnStart` was written.
    journaled: bool,
    remaining_effects: VecDeque<RecordedEffect>,
    next_effect_idx: u32,
}

/// Deterministic crash-replay cursor for `DurabilityMode::Journal`.
///
/// Reconstructs committed and incomplete trailing turns from `LoadedGrainRecord`,
/// serves logged `EffectCompletion` results without re-executing side effects,
/// and flips `is_replaying()` to `false` right after the final logged step `k`
/// of an interrupted tail turn so step `k + 1` resumes live seamlessly.
#[derive(Clone, Debug)]
pub struct JournalReplayCursor {
    last_turn_seq: u64,
    pending_turns: VecDeque<ReplayTurn>,
    active: Option<ActiveReplayTurn>,
}

impl JournalReplayCursor {
    /// Construct a replay cursor and hydrated [`RequestDedupRing`] from `loaded`.
    pub fn from_loaded(
        loaded: &LoadedGrainRecord,
        dedup_capacity: usize,
    ) -> Result<(Self, RequestDedupRing), GrainError> {
        Self::from_snapshot_and_journal(loaded.snapshot.as_ref(), &loaded.journal, dedup_capacity)
    }

    /// [`Self::from_loaded`] over a snapshot and journal held elsewhere, such as a branch's.
    pub fn from_snapshot_and_journal(
        snapshot: Option<&SnapshotRecord>,
        journal: &[JournalRecord],
        dedup_capacity: usize,
    ) -> Result<(Self, RequestDedupRing), GrainError> {
        let mut dedup_ring = match snapshot {
            Some(snap) => {
                RequestDedupRing::from_snapshot_entries(dedup_capacity, &snap.dedup_entries)
            }
            None => RequestDedupRing::new(dedup_capacity),
        };
        let snapshot_frontier = snapshot.map_or(0, |s| s.last_turn_seq);
        let mut last_turn_seq = snapshot_frontier;
        let mut turns: VecDeque<ReplayTurn> = VecDeque::new();

        for rec in journal {
            if rec.turn_seq() <= snapshot_frontier {
                continue;
            }
            match rec {
                JournalRecord::TurnStart {
                    turn_seq,
                    schema,
                    request_id,
                    kind,
                    payload,
                } => {
                    if *turn_seq <= last_turn_seq
                        || turns
                            .back()
                            .is_some_and(|prior| prior.committed_reply.is_none())
                    {
                        return Err(StorageError::CorruptData(format!(
                            "unexpected TurnStart for turn {turn_seq}"
                        ))
                        .into());
                    }
                    last_turn_seq = *turn_seq;
                    turns.push_back(ReplayTurn {
                        turn_seq: *turn_seq,
                        schema: *schema,
                        request_id: *request_id,
                        kind: *kind,
                        payload: payload.clone(),
                        effects: Vec::new(),
                        committed_reply: None,
                    });
                }
                JournalRecord::EffectCompletion {
                    turn_seq,
                    effect_idx,
                    result_bytes,
                } => {
                    let current = turns
                        .back_mut()
                        .filter(|turn| turn.turn_seq == *turn_seq && turn.committed_reply.is_none())
                        .ok_or_else(|| {
                            StorageError::CorruptData(format!(
                                "unexpected EffectCompletion for turn {turn_seq}"
                            ))
                        })?;
                    if *effect_idx as usize != current.effects.len() {
                        return Err(StorageError::CorruptData(format!(
                            "non-sequential EffectCompletion replay: expected effect_idx {}, found {effect_idx}",
                            current.effects.len()
                        )).into());
                    }
                    current.effects.push(RecordedEffect {
                        effect_idx: *effect_idx,
                        result_bytes: result_bytes.clone(),
                    });
                }
                JournalRecord::TurnCommit {
                    turn_seq,
                    reply_bytes,
                } => {
                    let current = turns
                        .back_mut()
                        .filter(|turn| turn.turn_seq == *turn_seq && turn.committed_reply.is_none())
                        .ok_or_else(|| {
                            StorageError::CorruptData(format!(
                                "unexpected TurnCommit for turn {turn_seq}"
                            ))
                        })?;
                    current.committed_reply = Some(reply_bytes.clone());
                    if let Some(key) = current
                        .request_id
                        .and_then(|id| DedupKey::for_turn(current.kind, id))
                    {
                        dedup_ring.record(key, Arc::from(reply_bytes.as_slice()));
                    }
                }
                JournalRecord::TurnAbort {
                    turn_seq,
                    reply_bytes,
                } => {
                    // An aborted turn is not replayed; only its cached reply remains.
                    let aborted = turns
                        .pop_back()
                        .filter(|turn| turn.turn_seq == *turn_seq && turn.committed_reply.is_none())
                        .ok_or_else(|| {
                            StorageError::CorruptData(format!(
                                "unexpected TurnAbort for turn {turn_seq}"
                            ))
                        })?;
                    if let (Some(key), Some(reply)) = (
                        aborted
                            .request_id
                            .and_then(|id| DedupKey::for_turn(aborted.kind, id)),
                        reply_bytes,
                    ) {
                        dedup_ring.record(key, Arc::from(reply.as_slice()));
                    }
                }
            }
        }

        Ok((
            Self {
                last_turn_seq,
                pending_turns: turns,
                active: None,
            },
            dedup_ring,
        ))
    }

    /// Upcast every pending journal turn payload up to `code_schema` via `upcast_entry`.
    pub fn upcast_pending_entries<F>(
        &mut self,
        code_schema: u32,
        mut upcast_entry: F,
    ) -> Result<(), GrainError>
    where
        F: FnMut(u32, &[u8]) -> Result<Vec<u8>, GrainError>,
    {
        for turn in &mut self.pending_turns {
            if turn.schema > code_schema {
                return Err(GrainError::NewerSchema {
                    stored: turn.schema,
                    code: code_schema,
                });
            }
            while turn.schema < code_schema {
                turn.payload = upcast_entry(turn.schema, &turn.payload)?;
                turn.schema += 1;
            }
        }
        Ok(())
    }

    /// Number of queued replay turns remaining.
    #[must_use]
    pub fn remaining_turns(&self) -> usize {
        self.pending_turns.len()
    }

    /// The queued replay turns, oldest first.
    pub fn pending_turns(&self) -> impl Iterator<Item = &ReplayTurn> {
        self.pending_turns.iter()
    }

    /// Last observed `turn_seq` (from snapshot or journal).
    #[must_use]
    pub const fn last_turn_seq(&self) -> u64 {
        self.last_turn_seq
    }

    /// Returns `true` during committed replay or while an interrupted turn has
    /// recorded effects to consume.
    #[must_use]
    pub fn is_replaying(&self) -> bool {
        if let Some(active) = &self.active {
            active.committed || !active.remaining_effects.is_empty()
        } else {
            !self.pending_turns.is_empty()
        }
    }

    /// Pop the next trailing journal turn to replay (or finish if uncommitted).
    pub fn begin_next_replay_turn(&mut self) -> Option<ReplayTurn> {
        let turn = self.pending_turns.pop_front()?;
        let remaining_effects: VecDeque<RecordedEffect> = turn.effects.iter().cloned().collect();
        self.active = Some(ActiveReplayTurn {
            turn_seq: turn.turn_seq,
            committed: turn.committed_reply.is_some(),
            journaled: true,
            remaining_effects,
            next_effect_idx: 0,
        });
        Some(turn)
    }

    /// Take the active turn's remaining recorded effects for a caller that replays them
    /// itself. An interrupted turn's later effects then run live at the following ordinals.
    pub fn take_recorded_effects(&mut self) -> Vec<Vec<u8>> {
        let Some(active) = self.active.as_mut() else {
            return Vec::new();
        };
        let taken: Vec<Vec<u8>> = active
            .remaining_effects
            .drain(..)
            .map(|effect| effect.result_bytes)
            .collect();
        active.next_effect_idx += taken.len() as u32;
        taken
    }

    /// Allocate the next `turn_seq` for a live turn, discarding any prior active
    /// turn. Retry any recoverable effects or commit before starting another turn.
    /// `journaled` says whether the turn's `TurnStart` goes to the journal; the turn's
    /// effects, commit, and abort are journaled only with it.
    pub fn begin_live_turn(&mut self, journaled: bool) -> u64 {
        self.last_turn_seq = self.last_turn_seq.saturating_add(1);
        self.active = Some(ActiveReplayTurn {
            turn_seq: self.last_turn_seq,
            committed: false,
            journaled,
            remaining_effects: VecDeque::new(),
            next_effect_idx: 0,
        });
        self.last_turn_seq
    }

    /// Sequence of the active turn, if any.
    #[must_use]
    pub fn active_turn_seq(&self) -> Option<u64> {
        self.active.as_ref().map(|a| a.turn_seq)
    }

    /// Execute or replay an external effect (`call_grain`, `effect`, `persist`, `schedule_reminder`, `now_ms`).
    ///
    /// During replay, returns the recorded `result_bytes` without running `run_live`.
    /// When an incomplete tail turn exhausts recorded effects (`0..=k`), step `k + 1` flips
    /// `is_replaying()` to `false`, runs `run_live()`, and persists `EffectCompletion` to `store`.
    /// A journaled live effect checks the store's fence first, so a fenced activation does
    /// not run it. Callback and append errors leave the ordinal unchanged. Retrying runs
    /// the callback again, so the caller owns any external side effects of retries.
    pub fn run_or_replay_effect<F>(
        &mut self,
        key: &GrainKey,
        epoch: GrainEpoch,
        durability: DurabilityMode,
        store: &dyn GrainStorageAdapter,
        run_live: F,
    ) -> Result<Vec<u8>, GrainError>
    where
        F: FnOnce() -> Result<Vec<u8>, GrainError>,
    {
        let active = self.active.as_mut().ok_or_else(|| {
            GrainError::Storage(StorageError::CorruptData(
                "run_or_replay_effect called with no active turn".into(),
            ))
        })?;
        let effect_idx = active.next_effect_idx;

        if let Some(recorded) = active.remaining_effects.pop_front() {
            debug_assert_eq!(recorded.effect_idx, effect_idx);
            active.next_effect_idx += 1;
            return Ok(recorded.result_bytes);
        }

        if active.committed {
            return Err(GrainError::Storage(StorageError::CorruptData(format!(
                "unexpected effect {effect_idx} during replay of committed turn {}",
                active.turn_seq
            ))));
        }
        let journaled = durability == DurabilityMode::Journal && active.journaled;
        if journaled {
            // An empty append checks the fence without writing anything.
            store.append_journal(key, epoch.as_u64(), &[])?;
        }
        let result_bytes = run_live()?;
        if journaled {
            store.append_journal(
                key,
                epoch.as_u64(),
                &[JournalRecord::EffectCompletion {
                    turn_seq: active.turn_seq,
                    effect_idx,
                    result_bytes: result_bytes.clone(),
                }],
            )?;
        }
        active.next_effect_idx += 1;
        Ok(result_bytes)
    }

    /// Finish the current turn, appending `TurnCommit` for live/resumed turns if needed.
    pub fn finish_turn(
        &mut self,
        key: &GrainKey,
        epoch: GrainEpoch,
        durability: DurabilityMode,
        store: &dyn GrainStorageAdapter,
        reply_bytes: &[u8],
    ) -> Result<u64, GrainError> {
        let active = self.active.as_ref().ok_or_else(|| {
            GrainError::Storage(StorageError::CorruptData(
                "finish_turn called with no active turn".into(),
            ))
        })?;
        if !active.remaining_effects.is_empty() {
            return Err(GrainError::Storage(StorageError::CorruptData(format!(
                "unconsumed effects during replay of turn {}",
                active.turn_seq
            ))));
        }
        if !active.committed && durability == DurabilityMode::Journal && active.journaled {
            store.append_journal(
                key,
                epoch.as_u64(),
                &[JournalRecord::TurnCommit {
                    turn_seq: active.turn_seq,
                    reply_bytes: reply_bytes.to_vec(),
                }],
            )?;
        }
        let turn_seq = active.turn_seq;
        self.active = None;
        Ok(turn_seq)
    }

    /// Finish the current turn after its handler failed, appending `TurnAbort` for a
    /// live or resumed turn that was journaled. Replay skips an aborted turn, and a retry of
    /// its request gets `reply_bytes` when it is `Some`. When the append fails the turn
    /// stays active: the activation must stop so the next one resumes the turn.
    pub fn abort_turn(
        &mut self,
        key: &GrainKey,
        epoch: GrainEpoch,
        durability: DurabilityMode,
        store: &dyn GrainStorageAdapter,
        reply_bytes: Option<&[u8]>,
    ) -> Result<u64, GrainError> {
        let active = self.active.as_ref().ok_or_else(|| {
            GrainError::Storage(StorageError::CorruptData(
                "abort_turn called with no active turn".into(),
            ))
        })?;
        if active.committed {
            return Err(GrainError::Storage(StorageError::CorruptData(format!(
                "committed turn {} cannot abort",
                active.turn_seq
            ))));
        }
        if durability == DurabilityMode::Journal && active.journaled {
            store.append_journal(
                key,
                epoch.as_u64(),
                &[JournalRecord::TurnAbort {
                    turn_seq: active.turn_seq,
                    reply_bytes: reply_bytes.map(<[u8]>::to_vec),
                }],
            )?;
        }
        let turn_seq = active.turn_seq;
        self.active = None;
        Ok(turn_seq)
    }
}

/// Output of [`wake_with_schema_upcast`].
#[derive(Debug)]
pub struct RehydratedGrain<S> {
    pub state: S,
    pub schema: u32,
    pub cursor: JournalReplayCursor,
    pub dedup_ring: RequestDedupRing,
}

/// Upcast snapshot bytes and validate and upcast pending turn payloads before
/// invoking `activate` with the optional snapshot. Recorded effect results and
/// cached replies retain their original bytes. The application owns compatibility
/// for those values across schema changes.
pub fn wake_with_schema_upcast<S, FUpcast, FActivate, FUpcastEntry>(
    loaded: &LoadedGrainRecord,
    code_schema: u32,
    dedup_capacity: usize,
    mut upcast_state: FUpcast,
    activate: FActivate,
    upcast_entry: FUpcastEntry,
) -> Result<RehydratedGrain<S>, GrainError>
where
    FUpcast: FnMut(u32, &[u8]) -> Result<Vec<u8>, GrainError>,
    FActivate: FnOnce(Option<(Vec<u8>, SnapshotPayloadKind)>) -> Result<S, GrainError>,
    FUpcastEntry: FnMut(u32, &[u8]) -> Result<Vec<u8>, GrainError>,
{
    let snapshot_input = match &loaded.snapshot {
        Some(snap) => {
            if snap.schema > code_schema {
                return Err(GrainError::NewerSchema {
                    stored: snap.schema,
                    code: code_schema,
                });
            }
            let mut s = snap.schema;
            let mut bytes = snap.bytes.clone();
            while s < code_schema {
                bytes = upcast_state(s, &bytes)?;
                s += 1;
            }
            Some((bytes, snap.payload_kind))
        }
        None => None,
    };

    let (mut cursor, dedup_ring) = JournalReplayCursor::from_loaded(loaded, dedup_capacity)?;
    cursor.upcast_pending_entries(code_schema, upcast_entry)?;
    let state = activate(snapshot_input)?;

    Ok(RehydratedGrain {
        state,
        schema: code_schema,
        cursor,
        dedup_ring,
    })
}

/// Helper to build a [`SnapshotRecord`] embedding the current [`RequestDedupRing`].
#[must_use]
pub fn build_snapshot_record(
    epoch: GrainEpoch,
    last_turn_seq: u64,
    schema: u32,
    payload_kind: SnapshotPayloadKind,
    bytes: Vec<u8>,
    dedup_ring: &RequestDedupRing,
) -> SnapshotRecord {
    SnapshotRecord {
        epoch: epoch.as_u64(),
        last_turn_seq,
        schema,
        payload_kind,
        bytes,
        dedup_entries: dedup_ring.snapshot_entries(),
    }
}

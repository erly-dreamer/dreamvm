//! Deterministic `EffectCompletion` journal replay and schema-upcast recovery.

use std::collections::VecDeque;
use std::sync::Arc;

use super::dedup::{DedupKey, RequestDedupRing};
use super::storage::{
    GrainStorageAdapter, JournalRecord, JournalTurnKind, LoadedGrainRecord, SnapshotPayloadKind,
    SnapshotRecord, checked_effect_ordinal,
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
    /// Ordinal of the live effect that has started but not committed.
    live_effect_in_flight: Option<u32>,
    /// Effect callbacks running now: the outermost one and those nested inside it.
    active_effect_depth: u32,
}

impl ActiveReplayTurn {
    fn new(
        turn_seq: u64,
        committed: bool,
        journaled: bool,
        remaining_effects: VecDeque<RecordedEffect>,
    ) -> Self {
        Self {
            turn_seq,
            committed,
            journaled,
            remaining_effects,
            next_effect_idx: 0,
            live_effect_in_flight: None,
            active_effect_depth: 0,
        }
    }

    fn release_live_effect(&mut self) {
        self.live_effect_in_flight = None;
        self.active_effect_depth = 0;
    }

    fn check_no_live_effect(&self) -> Result<(), GrainError> {
        match self.live_effect_in_flight {
            None => Ok(()),
            Some(idx) => Err(corrupt(format!(
                "effect {idx} of turn {} is still in flight",
                self.turn_seq
            ))),
        }
    }

    fn check_can_begin_effect(&self) -> Result<(), GrainError> {
        if self.active_effect_depth > 0 {
            return Ok(());
        }
        self.check_no_live_effect()?;
        if !self.remaining_effects.is_empty() {
            return Ok(());
        }
        if self.committed {
            return Err(corrupt(format!(
                "unexpected effect {} during replay of committed turn {}",
                self.next_effect_idx, self.turn_seq
            )));
        }
        checked_effect_ordinal(self.next_effect_idx)?;
        Ok(())
    }
}

fn corrupt(msg: impl Into<String>) -> GrainError {
    GrainError::Storage(StorageError::CorruptData(msg.into()))
}

fn no_active_turn() -> GrainError {
    corrupt("effect started with no active turn")
}

/// What [`JournalReplayCursor::begin_effect_step`] decided.
#[derive(Debug, PartialEq, Eq)]
pub enum EffectStep {
    /// The journal holds this effect's result; do not run the callback.
    Replayed(Vec<u8>),
    /// Started inside another effect's callback: run it as part of that effect, then call
    /// [`JournalReplayCursor::exit_effect_callback`]. It has no ordinal and is not recorded.
    Nested,
    /// Run the callback and record its result.
    Live(LiveEffect),
}

/// A live effect claimed by [`JournalReplayCursor::begin_effect_step`]. Hand it back to
/// finish, cancel or poison it; until then the turn cannot end.
#[derive(Debug, PartialEq, Eq)]
#[must_use = "the turn cannot end until its live effect is finished, cancelled or poisoned"]
pub struct LiveEffect {
    turn_seq: u64,
    effect_idx: u32,
    journaled: bool,
}

impl LiveEffect {
    /// Whether the effect needs a fence check first and its result journaled.
    #[must_use]
    pub const fn journaled(&self) -> bool {
        self.journaled
    }

    /// The effect's turn and its ordinal there. A journaled effect that runs again after a
    /// crash has the same position.
    #[must_use]
    pub const fn position(&self) -> (u64, u32) {
        (self.turn_seq, self.effect_idx)
    }

    /// The record to journal for `result_bytes`, or `None` for an effect not journaled.
    #[must_use]
    pub fn completion(&self, result_bytes: &[u8]) -> Option<JournalRecord> {
        self.journaled.then(|| JournalRecord::EffectCompletion {
            turn_seq: self.turn_seq,
            effect_idx: self.effect_idx,
            result_bytes: result_bytes.to_vec(),
        })
    }
}

/// Closes a borrowed effect step on every exit, unwinding included: an unfinished live
/// effect is cancelled, or poisons the cursor if its result may be stored, and a nested one
/// leaves its enclosing callback.
struct EffectScope<'a> {
    cursor: &'a mut JournalReplayCursor,
    /// `None` for a nested step, and once a live effect finishes.
    effect: Option<LiveEffect>,
    /// The journal may hold the effect's result, though no append reported storing it.
    maybe_stored: bool,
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
    /// Set by [`Self::poison_abandoned_write`] for the rest of the activation.
    abandoned_write_poisoned: bool,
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
                abandoned_write_poisoned: false,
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

    /// Pop the next trailing journal turn to replay (or finish if uncommitted), or `None`
    /// when none is left.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::CorruptData`], leaving the queue and the active turn as they
    /// were, while a live effect is in flight or once an abandoned write poisoned this cursor.
    pub fn begin_next_replay_turn(&mut self) -> Result<Option<ReplayTurn>, GrainError> {
        self.check_can_start_turn()?;
        let Some(turn) = self.pending_turns.pop_front() else {
            return Ok(None);
        };
        let remaining_effects: VecDeque<RecordedEffect> = turn.effects.iter().cloned().collect();
        self.active = Some(ActiveReplayTurn::new(
            turn.turn_seq,
            turn.committed_reply.is_some(),
            true,
            remaining_effects,
        ));
        Ok(Some(turn))
    }

    /// Take the active turn's remaining recorded effects for a caller that replays them
    /// itself. An interrupted turn's later effects then run live at the following ordinals.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::CorruptData`], taking nothing, when the recorded effects use
    /// more ordinals than a turn has.
    pub fn take_recorded_effects(&mut self) -> Result<Vec<Vec<u8>>, StorageError> {
        let Some(active) = self.active.as_mut() else {
            return Ok(Vec::new());
        };
        if let Some(last) = active.remaining_effects.len().checked_sub(1) {
            let last = checked_effect_ordinal(active.next_effect_idx as usize + last)?;
            active.next_effect_idx = last + 1;
        }
        Ok(active
            .remaining_effects
            .drain(..)
            .map(|effect| effect.result_bytes)
            .collect())
    }

    /// Allocate the next `turn_seq` for a live turn, discarding any prior active
    /// turn. Retry any recoverable effects or commit before starting another turn.
    /// `journaled` says whether the turn's `TurnStart` goes to the journal; the turn's
    /// effects, commit, and abort are journaled only with it.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::CorruptData`], leaving the sequence and the active turn as
    /// they were, while a live effect is in flight or once an abandoned write poisoned this
    /// cursor.
    pub fn begin_live_turn(&mut self, journaled: bool) -> Result<u64, GrainError> {
        self.check_can_start_turn()?;
        self.last_turn_seq = self.last_turn_seq.saturating_add(1);
        self.active = Some(ActiveReplayTurn::new(
            self.last_turn_seq,
            false,
            journaled,
            VecDeque::new(),
        ));
        Ok(self.last_turn_seq)
    }

    /// Sequence of the active turn, if any.
    #[must_use]
    pub fn active_turn_seq(&self) -> Option<u64> {
        self.active.as_ref().map(|a| a.turn_seq)
    }

    /// Start an external effect (`call_grain`, `effect`, `persist`, `schedule_reminder`,
    /// `now_ms`) of the active turn. A recorded effect is returned at once. A live one is
    /// claimed, not run, so the caller can unlock the cursor for the rest:
    ///
    /// 1. If [`LiveEffect::journaled`], check the fence with an empty journal append.
    /// 2. Run the callback, then call [`Self::exit_effect_callback`].
    /// 3. If journaled, append [`LiveEffect::completion`].
    /// 4. Call [`Self::finish_live_effect`].
    ///
    /// Call [`Self::cancel_live_effect`] instead when a step fails or is dropped before the
    /// append starts, or the append fails having stored nothing. Call
    /// [`Self::poison_abandoned_write`] when an append that did start may have stored the
    /// result and nobody will use it.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::CorruptData`] when there is no active turn, the turn already
    /// committed, its ordinals are exhausted, another live effect is being written, or an
    /// abandoned write poisoned this cursor.
    pub fn begin_effect_step(
        &mut self,
        durability: DurabilityMode,
    ) -> Result<EffectStep, GrainError> {
        self.check_not_poisoned()?;
        let active = self.active.as_mut().ok_or_else(no_active_turn)?;
        active.check_can_begin_effect()?;
        if active.active_effect_depth > 0 {
            active.active_effect_depth += 1;
            return Ok(EffectStep::Nested);
        }
        let effect_idx = active.next_effect_idx;
        if let Some(recorded) = active.remaining_effects.pop_front() {
            debug_assert_eq!(recorded.effect_idx, effect_idx);
            active.next_effect_idx += 1;
            return Ok(EffectStep::Replayed(recorded.result_bytes));
        }
        active.live_effect_in_flight = Some(effect_idx);
        active.active_effect_depth = 1;
        Ok(EffectStep::Live(LiveEffect {
            turn_seq: active.turn_seq,
            effect_idx,
            journaled: durability == DurabilityMode::Journal && active.journaled,
        }))
    }

    /// Check that [`Self::begin_effect_step`] would succeed, without starting an effect. An
    /// async caller that records its effect only once the result is in asks this before
    /// doing the work, so it does none that the turn could not record.
    ///
    /// # Errors
    ///
    /// Returns the error [`Self::begin_effect_step`] would.
    pub fn check_can_begin_effect(&self) -> Result<(), GrainError> {
        self.check_not_poisoned()?;
        self.active
            .as_ref()
            .ok_or_else(no_active_turn)?
            .check_can_begin_effect()
    }

    /// Leave the callback of a [`EffectStep::Live`] or [`EffectStep::Nested`] step, whether
    /// it returned or unwound. Effects started after the outermost callback are no longer
    /// part of it.
    pub fn exit_effect_callback(&mut self) {
        if let Some(active) = self.active.as_mut() {
            active.active_effect_depth = active.active_effect_depth.saturating_sub(1);
        }
    }

    /// Commit the ordinal of a live effect whose result is stored, or needs no storing.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::CorruptData`] when `effect` is not the one in flight or an
    /// abandoned write poisoned this cursor.
    pub fn finish_live_effect(&mut self, effect: LiveEffect) -> Result<(), GrainError> {
        self.check_not_poisoned()?;
        let active = self.active_for(&effect).ok_or_else(|| {
            corrupt(format!(
                "effect {} of turn {} is not in flight",
                effect.effect_idx, effect.turn_seq
            ))
        })?;
        // `begin_effect_step` checked the ordinal, so the next one is representable.
        active.next_effect_idx = effect.effect_idx + 1;
        active.release_live_effect();
        Ok(())
    }

    /// Give up a live effect whose result was not journaled, leaving its ordinal free. A
    /// retry runs the callback again.
    pub fn cancel_live_effect(&mut self, effect: LiveEffect) {
        if let Some(active) = self.active_for(&effect) {
            active.release_live_effect();
        }
    }

    /// Give up a live effect whose journal append started but whose caller is gone, or whose
    /// append failed without saying whether it was stored. The journal may now hold an
    /// effect the running turn never saw, so this cursor starts no more effects or turns and
    /// ends no turn: the activation must stop, and the next one resumes from the journal.
    pub fn poison_abandoned_write(&mut self, effect: LiveEffect) {
        self.abandoned_write_poisoned = true;
        self.cancel_live_effect(effect);
    }

    /// The active turn, if `effect` is its live effect in flight.
    fn active_for(&mut self, effect: &LiveEffect) -> Option<&mut ActiveReplayTurn> {
        self.active.as_mut().filter(|active| {
            active.turn_seq == effect.turn_seq
                && active.live_effect_in_flight == Some(effect.effect_idx)
        })
    }

    fn check_not_poisoned(&self) -> Result<(), GrainError> {
        if self.abandoned_write_poisoned {
            return Err(corrupt(
                "an effect write with an unknown outcome left the turn open",
            ));
        }
        Ok(())
    }

    fn check_can_start_turn(&self) -> Result<(), GrainError> {
        self.check_not_poisoned()?;
        self.active
            .as_ref()
            .map_or(Ok(()), ActiveReplayTurn::check_no_live_effect)
    }

    /// Execute or replay an external effect (`call_grain`, `effect`, `persist`, `schedule_reminder`, `now_ms`).
    ///
    /// During replay, returns the recorded `result_bytes` without running `run_live`.
    /// When an incomplete tail turn exhausts recorded effects (`0..=k`), step `k + 1` flips
    /// `is_replaying()` to `false`, runs `run_live()`, and persists `EffectCompletion` to `store`.
    /// A journaled live effect checks the store's fence first, so a fenced activation does
    /// not run it. An error before the result is written leaves the ordinal free, as does
    /// an append refused with [`StorageError::StaleEpoch`] or
    /// [`StorageError::RecordTooLarge`]. Retrying then runs the callback again, so the
    /// caller owns any external side effects of retries. After any other append error the
    /// result may be stored, so the cursor is poisoned as by
    /// [`Self::poison_abandoned_write`].
    ///
    /// The cursor stays borrowed throughout; [`Self::begin_effect_step`] releases it.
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
        let effect = match self.begin_effect_step(durability)? {
            EffectStep::Replayed(result_bytes) => return Ok(result_bytes),
            EffectStep::Nested => None,
            EffectStep::Live(effect) => Some(effect),
        };
        let mut scope = EffectScope {
            cursor: self,
            effect,
            maybe_stored: false,
        };
        if scope.effect.as_ref().is_some_and(|e| e.journaled) {
            // An empty append checks the fence without writing anything.
            store.append_journal(key, epoch.as_u64(), &[])?;
        }
        let result_bytes = run_live()?;
        if let Some(record) = scope
            .effect
            .as_ref()
            .and_then(|e| e.completion(&result_bytes))
        {
            scope.maybe_stored = true;
            let appended = store.append_journal(key, epoch.as_u64(), &[record]);
            // These two refusals promise that nothing was written.
            scope.maybe_stored = !matches!(
                appended,
                Err(StorageError::StaleEpoch(_) | StorageError::RecordTooLarge { .. })
            );
            appended?;
        }
        if let Some(effect) = scope.effect.take() {
            scope.cursor.finish_live_effect(effect)?;
        }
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
        self.check_not_poisoned()?;
        let active = self
            .active
            .as_ref()
            .ok_or_else(|| corrupt("finish_turn called with no active turn"))?;
        active.check_no_live_effect()?;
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
        self.check_not_poisoned()?;
        let active = self
            .active
            .as_ref()
            .ok_or_else(|| corrupt("abort_turn called with no active turn"))?;
        active.check_no_live_effect()?;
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

impl Drop for EffectScope<'_> {
    fn drop(&mut self) {
        match self.effect.take() {
            Some(effect) if self.maybe_stored => self.cursor.poison_abandoned_write(effect),
            Some(effect) => self.cursor.cancel_live_effect(effect),
            None => self.cursor.exit_effect_callback(),
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effect_ordinals_stop_before_the_reserved_positions() {
        let loaded = LoadedGrainRecord {
            epoch: 1,
            snapshot: None,
            journal: Vec::new(),
            reminders: Vec::new(),
        };
        let (mut cursor, _) = JournalReplayCursor::from_loaded(&loaded, 0).unwrap();
        cursor.begin_live_turn(true).unwrap();
        let set_next = |cursor: &mut JournalReplayCursor, idx| {
            cursor.active.as_mut().unwrap().next_effect_idx = idx;
        };
        let exhausted = StorageError::CorruptData("journal effect ordinal exhausted".into());

        set_next(&mut cursor, u32::MAX - 2);
        let Ok(EffectStep::Live(last)) = cursor.begin_effect_step(DurabilityMode::Journal) else {
            panic!("the last ordinal is usable");
        };
        cursor.finish_live_effect(last).unwrap();
        assert_eq!(
            cursor.begin_effect_step(DurabilityMode::Journal),
            Err(GrainError::Storage(exhausted.clone()))
        );

        let recorded = RecordedEffect {
            effect_idx: 0,
            result_bytes: vec![1],
        };
        let active = cursor.active.as_mut().unwrap();
        active.remaining_effects = VecDeque::from([recorded.clone(), recorded]);
        set_next(&mut cursor, u32::MAX - 3);
        assert_eq!(
            cursor.take_recorded_effects(),
            Ok(vec![vec![1], vec![1]]),
            "effects up to the last ordinal"
        );
        let active = cursor.active.as_mut().unwrap();
        assert_eq!(active.next_effect_idx, u32::MAX - 1);
        active.remaining_effects = VecDeque::from([RecordedEffect {
            effect_idx: u32::MAX - 1,
            result_bytes: vec![2],
        }]);
        assert_eq!(cursor.take_recorded_effects(), Err(exhausted.clone()));

        assert_eq!(checked_effect_ordinal(7_usize), Ok(7));
        assert_eq!(checked_effect_ordinal(1_u64 << 32), Err(exhausted));
    }
}

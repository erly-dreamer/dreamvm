//! [`GrainCtx`] and the turn lifecycle of async Rust grains.
//!
//! Every storage call goes through [`StorageExecutor::run_async`], so a blocking store never
//! holds up the runtime thread that polls the grain, and no lock a handler can reach is held
//! while one runs.
//!
//! [`StorageExecutor::run_async`]: super::storage_exec::StorageExecutor::run_async

use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use dreamvm_core_actor::grain::{EffectStep, LiveEffect};
use dreamvm_nif::BeamEncode;

use super::turn::{
    EffectScope, OwnedLiveEffectGuard, ReminderIds, TurnRecord, append_is_ambiguous, borrow_state,
    is_too_large, lock, snapshot_with_receipt,
};
use super::{
    AdmittedTurn, BranchId, BranchState, ChainId, DedupKey, DurabilityMode, GrainCall, GrainCodec,
    GrainEpoch, GrainError, GrainHost, GrainId, GrainKey, GrainOptions, GrainSpec,
    GrainStorageAdapter, JournalRecord, JournalReplayCursor, JournalTurnKind, LocalPayload,
    LocalReply, LocalTurnMode, ReentrancyPolicy, RehydratedGrain, ReminderDelivery, ReminderId,
    ReminderRecord, ReminderSchedule, RequestDedupRing, RequestId, SnapshotPayloadKind,
    SnapshotRecord, StorageError, SuspendCallbacks, SuspendGuard, TurnCompletion, TurnUndoState,
    activation_turn_mode, branch_loaded, checked_effect_ordinal, current_epoch_ms,
    decode_grain_bytes, defer_failed_snapshot, effect_outcome, effect_record, encode_grain_bytes,
    hydrate_and_replay_isolated_async, is_fence_error, merge_branches_into, merged_snapshot,
    mint_128_token, reminder_already_committed, reminder_dedup_key, should_auto_compact_journal,
    tightest_deadline, within_call_deadline,
};

/// Tells an async activation to stop, and why. The first reason is kept.
#[derive(Clone)]
pub(super) struct StopSignal {
    stopped: Arc<AtomicBool>,
    error: Arc<Mutex<Option<GrainError>>>,
    wake: Arc<tokio::sync::Notify>,
}

impl StopSignal {
    fn new(wake: Arc<tokio::sync::Notify>) -> Self {
        Self {
            stopped: Arc::new(AtomicBool::new(false)),
            error: Arc::new(Mutex::new(None)),
            wake,
        }
    }

    /// Stop the activation. Its loop wakes even when no turn of it makes progress.
    fn stop(&self, err: GrainError) {
        lock(&self.error).get_or_insert(err);
        self.stopped.store(true, Ordering::Release);
        self.wake.notify_one();
    }

    pub(super) fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }

    pub(super) fn reason(&self) -> Option<GrainError> {
        self.is_stopped().then(|| {
            lock(&self.error)
                .clone()
                .unwrap_or(GrainError::GrainNotFound)
        })
    }
}

/// A state cell and the revision its writes advance.
struct StateCell<S> {
    state: Arc<Mutex<S>>,
    rev: Arc<AtomicU64>,
}

impl<S> Clone for StateCell<S> {
    fn clone(&self) -> Self {
        Self {
            state: Arc::clone(&self.state),
            rev: Arc::clone(&self.rev),
        }
    }
}

impl<S> StateCell<S> {
    fn new(state: S) -> Self {
        Self {
            state: Arc::new(Mutex::new(state)),
            rev: Arc::new(AtomicU64::new(0)),
        }
    }
}

/// What every turn of one async activation shares.
pub(super) struct AsyncActivation<G: GrainSpec + ?Sized> {
    pub(super) host: Arc<GrainHost>,
    pub(super) store: Arc<dyn GrainStorageAdapter>,
    pub(super) key: GrainKey,
    typed_key: G::Key,
    pub(super) epoch: GrainEpoch,
    pub(super) options: GrainOptions,
    pub(super) config: Option<Arc<dyn std::any::Any + Send + Sync>>,
    /// The branch this activation started on in a minority partition.
    branch: Option<BranchId>,
    main: StateCell<G::State>,
    /// The branch state a main copy's branch turns share while its node is in the minority.
    branch_side: Mutex<Option<(BranchId, StateCell<G::State>)>>,
    pub(super) cursor: Arc<Mutex<JournalReplayCursor>>,
    pub(super) dedup_ring: Mutex<RequestDedupRing>,
    /// A committed turn, or the journal's length, asked for a snapshot not yet written.
    snapshot_requested: AtomicBool,
    /// Main-copy turns ran at the same time since the last snapshot. Replay runs them one
    /// after another in commit order, so the next quiet point stores their joint state.
    overlapped: AtomicBool,
    pub(super) deactivate_requested: AtomicBool,
    pub(super) stop: StopSignal,
    suspend_cb: Arc<SuspendCallbacks>,
    /// Orders commits and state snapshots: assigning a turn's sequence, writing its records
    /// and advancing the cursor is one step. The write of a `persist` a handler may drop owns
    /// the lock itself, so nothing overtakes it.
    commit_serializer: Arc<tokio::sync::Mutex<()>>,
    /// Branch turns run one at a time, so a failed one never shares its writes.
    branch_turns: Arc<tokio::sync::Mutex<()>>,
    journal_records: AtomicUsize,
    live_turns: Arc<AtomicU64>,
}

/// One main-copy turn counted as live until it is released or dropped.
struct LiveTurn {
    counter: Arc<AtomicU64>,
    released: bool,
}

impl LiveTurn {
    /// Stop counting this turn and return how many others are live.
    fn release(&mut self) -> u64 {
        if self.released {
            return self.counter.load(Ordering::Acquire);
        }
        self.released = true;
        self.counter.fetch_sub(1, Ordering::AcqRel) - 1
    }
}

impl Drop for LiveTurn {
    fn drop(&mut self) {
        self.release();
    }
}

/// An admitted turn's context and what it holds until it ends.
struct EnteredTurn<G: GrainSpec + ?Sized> {
    ctx: GrainCtx<G>,
    live: Option<LiveTurn>,
    branch_turn: Option<tokio::sync::OwnedMutexGuard<()>>,
}

impl<G: GrainSpec> AsyncActivation<G> {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        host: Arc<GrainHost>,
        store: Arc<dyn GrainStorageAdapter>,
        key: GrainKey,
        typed_key: G::Key,
        epoch: GrainEpoch,
        config: Option<Arc<dyn std::any::Any + Send + Sync>>,
        branch: Option<BranchId>,
        rehydrated: RehydratedGrain<G::State>,
        journal_records: usize,
        suspend_cb: Arc<SuspendCallbacks>,
        wake: Arc<tokio::sync::Notify>,
    ) -> Arc<Self> {
        Arc::new(Self {
            host,
            store,
            key,
            typed_key,
            epoch,
            options: G::options(),
            config,
            branch,
            main: StateCell::new(rehydrated.state),
            branch_side: Mutex::new(None),
            cursor: Arc::new(Mutex::new(rehydrated.cursor)),
            dedup_ring: Mutex::new(rehydrated.dedup_ring),
            snapshot_requested: AtomicBool::new(false),
            overlapped: AtomicBool::new(false),
            deactivate_requested: AtomicBool::new(false),
            stop: StopSignal::new(wake),
            suspend_cb,
            commit_serializer: Arc::default(),
            branch_turns: Arc::new(tokio::sync::Mutex::new(())),
            journal_records: AtomicUsize::new(journal_records),
            live_turns: Arc::new(AtomicU64::new(0)),
        })
    }

    fn ctx(
        self: &Arc<Self>,
        chain_id: ChainId,
        cell: StateCell<G::State>,
        journal: TurnJournalMode,
        explicit_suspend_depth: Arc<AtomicU64>,
    ) -> GrainCtx<G> {
        GrainCtx {
            act: Arc::clone(self),
            chain_id,
            deadline: None,
            cell,
            turn_undo: Arc::default(),
            abandoned_write: Mutex::new(None),
            reminder_ids: Mutex::default(),
            journal,
            explicit_suspend_depth,
        }
    }

    /// A context on the main state for work between turns, such as replay and activation.
    pub(super) fn lifecycle_ctx(self: &Arc<Self>, purpose: u64) -> GrainCtx<G> {
        let chain_id = ChainId(mint_128_token(
            self.key.stable_hash(),
            self.epoch.as_u64(),
            purpose,
        ));
        self.ctx(
            chain_id,
            self.main.clone(),
            TurnJournalMode::Cursor,
            Arc::default(),
        )
    }

    /// The context `on_passivate` runs with.
    pub(super) fn passivation_ctx(self: &Arc<Self>, purpose: u64) -> GrainCtx<G> {
        let mut ctx = self.lifecycle_ctx(purpose);
        if let Some(branch_id) = self.branch {
            ctx.journal = TurnJournalMode::MinorityBranch {
                branch_id,
                effects: TurnEffects::default(),
            };
        }
        ctx
    }

    pub(super) fn main_state_bytes(&self) -> Result<Vec<u8>, GrainError> {
        encode_grain_bytes(&*lock(&self.main.state))
    }

    /// The branch state for a main copy's branch turn: the one already in use, else the
    /// stored branch `branch_id`, else `initial_state`.
    async fn branch_cell(
        self: &Arc<Self>,
        branch_id: BranchId,
    ) -> Result<StateCell<G::State>, GrainError> {
        if let Some((id, cell)) = lock(&self.branch_side).as_ref()
            && *id == branch_id
        {
            return Ok(cell.clone());
        }
        let stored = self
            .storage(|act| Ok(act.store.list_branches(&act.key)?))
            .await?
            .into_iter()
            .find(|b| b.branch_id == branch_id);
        let state = match stored {
            Some(b) => decode_grain_bytes(
                &hydrate_and_replay_isolated_async::<G>(
                    &self.host,
                    &self.key,
                    &branch_loaded(&b),
                    &self.config,
                )
                .await?,
            )?,
            None => {
                let init_ctx = super::GrainInitContext {
                    config: &self.config,
                    extensions: &self.host.extensions,
                };
                G::initial_state_with(&self.typed_key, &init_ctx)
            }
        };
        let cell = StateCell::new(state);
        *lock(&self.branch_side) = Some((branch_id, cell.clone()));
        Ok(cell)
    }

    /// Admit a turn on the side of a partition its node is on now. An activation that may
    /// not run the turn stops.
    async fn enter_turn(
        self: &Arc<Self>,
        chain_id: ChainId,
        explicit_suspend_depth: Arc<AtomicU64>,
    ) -> Result<EnteredTurn<G>, GrainError> {
        let entered = async {
            let options = self.options;
            let mode = self
                .host
                .check_local_turn_mode_async(
                    &self.store,
                    &self.key,
                    options.partition,
                    options.schema,
                )
                .await
                .map(|mode| activation_turn_mode(mode, self.branch))?;
            let LocalTurnMode::MinorityBranch(branch_id) = mode else {
                lock(&self.branch_side).take();
                let others = self.live_turns.fetch_add(1, Ordering::AcqRel);
                let live = LiveTurn {
                    counter: Arc::clone(&self.live_turns),
                    released: false,
                };
                let journal = if options.reentrancy == ReentrancyPolicy::None {
                    TurnJournalMode::Cursor
                } else {
                    if others > 0 && options.durability == DurabilityMode::Journal {
                        self.overlapped.store(true, Ordering::Release);
                    }
                    TurnJournalMode::ConcurrentLive(TurnEffects::default())
                };
                return Ok(EnteredTurn {
                    ctx: self.ctx(chain_id, self.main.clone(), journal, explicit_suspend_depth),
                    live: Some(live),
                    branch_turn: None,
                });
            };
            let branch_turn = Arc::clone(&self.branch_turns).lock_owned().await;
            // A main copy whose node falls into the minority keeps its main state aside: its
            // branch turns run on the stored branch state (or `initial_state`), so the branch
            // holds only what happened while the node was cut off.
            let cell = match self.branch {
                Some(_) => self.main.clone(),
                None => self.branch_cell(branch_id).await?,
            };
            let journal = TurnJournalMode::MinorityBranch {
                branch_id,
                effects: TurnEffects::default(),
            };
            Ok(EnteredTurn {
                ctx: self.ctx(chain_id, cell, journal, explicit_suspend_depth),
                live: None,
                branch_turn: Some(branch_turn),
            })
        }
        .await;
        entered.inspect_err(|err| self.stop_fenced(err))
    }

    /// Run `handle` as `turn` and commit it. `handle` returns the turn's value and the reply
    /// bytes its commit records.
    async fn run_turn<R: Send>(
        self: &Arc<Self>,
        ctx: &GrainCtx<G>,
        live: &mut Option<LiveTurn>,
        turn: &TurnRecord,
        handle: impl Future<Output = Result<(R, Vec<u8>), GrainError>> + Send,
    ) -> Result<(R, Vec<u8>), GrainError> {
        let outcome = async {
            let journaled_seq = match ctx.journal {
                TurnJournalMode::Cursor => self.start_cursor_turn(turn).await?,
                _ => None,
            };
            *lock(&ctx.reminder_ids) = ReminderIds::for_turn(turn.request_id, journaled_seq);
            let (value, reply_bytes) = match handle.await {
                Ok(handled) => handled,
                Err(err) => {
                    // A `persist` the handler dropped settles first: the state it stored stays.
                    drop(self.commit_serializer.lock().await);
                    return Err(self.fail_turn(ctx, err).await);
                }
            };
            match &ctx.journal {
                TurnJournalMode::MinorityBranch { branch_id, effects } => {
                    self.commit_branch_turn(ctx, *branch_id, effects, turn, &reply_bytes)
                        .await?;
                }
                TurnJournalMode::Cursor | TurnJournalMode::ConcurrentLive(_) => {
                    self.commit_main_turn(ctx, live.as_mut(), turn, &reply_bytes)
                        .await?;
                }
            }
            Ok((value, reply_bytes))
        }
        .await;
        if outcome.is_err()
            && matches!(ctx.journal, TurnJournalMode::ConcurrentLive(_))
            && let Some(live) = live.as_mut().filter(|live| !live.released)
        {
            // The turns that committed while this one ran may be waiting for a snapshot that
            // only the last live turn writes.
            let _commit = self.commit_serializer.lock().await;
            let turn_seq = lock(&self.cursor).last_turn_seq();
            let _ = self.compact_if_last(live, turn_seq, (None, &[])).await;
        }
        outcome
    }

    /// Undo a turn that did not commit because of `err`, and close it. Returns the turn's
    /// error, as [`Self::abort_cursor_turn`] does.
    async fn fail_turn(self: &Arc<Self>, ctx: &GrainCtx<G>, err: GrainError) -> GrainError {
        ctx.undo_failed_turn();
        match ctx.journal {
            TurnJournalMode::Cursor => self.abort_cursor_turn(err, None).await,
            _ => err,
        }
    }

    /// Refuse to commit a turn whose activation was told to stop, or which dropped a storage
    /// write: its handler may have ignored the error. Called with the commit serializer held.
    /// The journal of a stopped activation is left to the next one.
    async fn check_can_commit(self: &Arc<Self>, ctx: &GrainCtx<G>) -> Result<(), GrainError> {
        if let Some(err) = self.stop.reason() {
            ctx.undo_failed_turn();
            return Err(err);
        }
        match ctx.ensure_live() {
            Ok(()) => Ok(()),
            Err(err) => Err(self.fail_turn(ctx, err).await),
        }
    }

    /// Start a serial turn, journaling its start, and return the sequence it is journaled at.
    /// After a write with an unknown outcome the activation stops, and the next one resumes
    /// the turn if it was stored.
    async fn start_cursor_turn(
        self: &Arc<Self>,
        turn: &TurnRecord,
    ) -> Result<Option<u64>, GrainError> {
        // A journaled turn left open must not be followed by another one.
        let turn_seq = lock(&self.cursor)
            .begin_live_turn(turn.journaled)
            .inspect_err(|err| self.stop.stop(err.clone()))?;
        if !turn.journaled {
            return Ok(None);
        }
        let start = turn.start(turn_seq, self.options.schema);
        let started = self.storage(move |act| act.append(&[start])).await;
        match &started {
            Ok(()) => {}
            Err(err) if append_is_ambiguous(err) => self.stop.stop(err.clone()),
            // Nothing was written, so nothing is left to close in the journal.
            Err(err) => {
                let _ = lock(&self.cursor).abort_turn(
                    &self.key,
                    self.epoch,
                    DurabilityMode::None,
                    self.store.as_ref(),
                    None,
                );
                self.note_main_copy_error(err);
            }
        }
        started.map(|()| Some(turn_seq))
    }

    /// Close a serial turn that failed with `err`, journaling the abort so recovery skips
    /// it, with the `receipt` a retry of it gets. Returns the turn's error, or the storage
    /// error when the abort cannot be written; the activation then stops.
    async fn abort_cursor_turn(
        self: &Arc<Self>,
        err: GrainError,
        receipt: Option<(DedupKey, Vec<u8>)>,
    ) -> GrainError {
        let reply = receipt.as_ref().map(|(_, bytes)| bytes.clone());
        let aborted = self
            .storage(move |act| {
                lock(&act.cursor).abort_turn(
                    &act.key,
                    act.epoch,
                    act.options.durability,
                    act.store.as_ref(),
                    reply.as_deref(),
                )
            })
            .await;
        match aborted {
            Ok(_) => {
                self.record_receipt(receipt);
                err
            }
            Err(write_err) => {
                self.note_main_copy_error(&write_err);
                self.stop.stop(write_err.clone());
                write_err
            }
        }
    }

    fn record_receipt(&self, receipt: Option<(DedupKey, Vec<u8>)>) {
        if let Some((key, bytes)) = receipt {
            lock(&self.dedup_ring).record(key, Arc::from(bytes));
        }
    }

    /// Commit a main-copy turn: its journal records, then any snapshot that is due, then its
    /// receipt. A failure before the turn is durable undoes its state changes; after it, a
    /// fence stops the activation before its ring holds the receipt, and recovery replays
    /// both the turn and the receipt.
    async fn commit_main_turn(
        self: &Arc<Self>,
        ctx: &GrainCtx<G>,
        live: Option<&mut LiveTurn>,
        turn: &TurnRecord,
        reply_bytes: &[u8],
    ) -> Result<(), GrainError> {
        let _commit = self.commit_serializer.lock().await;
        self.check_can_commit(ctx).await?;
        let committed = match &ctx.journal {
            TurnJournalMode::ConcurrentLive(effects) => {
                self.write_concurrent_turn(ctx, effects, turn, reply_bytes)
                    .await
            }
            _ => self.finish_cursor_turn(ctx, turn, reply_bytes).await,
        };
        let turn_seq = committed.inspect_err(|err| {
            ctx.undo_failed_turn();
            self.note_main_copy_error(err);
        })?;
        if turn.journaled {
            let count = self.journal_records.fetch_add(1, Ordering::AcqRel) + 1;
            if should_auto_compact_journal(self.options, count) {
                self.snapshot_requested.store(true, Ordering::Release);
            }
        }
        if let Some(live) = live {
            self.compact_if_last(live, turn_seq, (turn.dedup_key(), reply_bytes))
                .await?;
        }
        self.record_receipt(turn.dedup_key().map(|key| (key, reply_bytes.to_vec())));
        Ok(())
    }

    async fn finish_cursor_turn(
        self: &Arc<Self>,
        ctx: &GrainCtx<G>,
        turn: &TurnRecord,
        reply_bytes: &[u8],
    ) -> Result<u64, GrainError> {
        let finish = |act: &Self, reply_bytes: &[u8]| {
            lock(&act.cursor).finish_turn(
                &act.key,
                act.epoch,
                act.options.durability,
                act.store.as_ref(),
                reply_bytes,
            )
        };
        let finished = if turn.journaled {
            let reply_bytes = reply_bytes.to_vec();
            self.storage(move |act| finish(act, &reply_bytes)).await
        } else {
            finish(self, reply_bytes)
        };
        match finished {
            // A reply too large to journal fails the turn instead of leaving it open, which
            // would make every reactivation resume it and fail the same way.
            Err(err) if is_too_large(&err) => {
                ctx.undo_failed_turn();
                let receipt = too_large_receipt(turn, &err);
                Err(self.abort_cursor_turn(err, receipt).await)
            }
            finished => finished.inspect_err(|err| self.stop.stop(err.clone())),
        }
    }

    /// Write a reentrant turn's records as one batch and advance the cursor past it. Called
    /// with the commit serializer held.
    async fn write_concurrent_turn(
        self: &Arc<Self>,
        ctx: &GrainCtx<G>,
        effects: &TurnEffects,
        turn: &TurnRecord,
        reply_bytes: &[u8],
    ) -> Result<u64, GrainError> {
        if turn.journaled {
            let turn_seq = lock(&self.cursor).last_turn_seq().saturating_add(1);
            let effects = effects.take()?;
            let mut records = Vec::with_capacity(2 + effects.len());
            records.push(turn.start(turn_seq, self.options.schema));
            for (idx, result_bytes) in effects.into_iter().enumerate() {
                records.push(JournalRecord::EffectCompletion {
                    turn_seq,
                    effect_idx: checked_effect_ordinal(idx)?,
                    result_bytes,
                });
            }
            records.push(JournalRecord::TurnCommit {
                turn_seq,
                reply_bytes: reply_bytes.to_vec(),
            });
            match self.storage(move |act| act.append(&records)).await {
                Ok(()) => {}
                Err(err) if is_too_large(&err) && turn.kind == JournalTurnKind::Call => {
                    ctx.undo_failed_turn();
                    let receipt = too_large_receipt(turn, &err);
                    let abort = [
                        turn.start(turn_seq, self.options.schema),
                        JournalRecord::TurnAbort {
                            turn_seq,
                            reply_bytes: receipt.as_ref().map(|(_, bytes)| bytes.clone()),
                        },
                    ];
                    self.storage(move |act| act.append(&abort))
                        .await
                        .inspect_err(|write_err| self.stop.stop(write_err.clone()))?;
                    self.advance_cursor()?;
                    self.record_receipt(receipt);
                    return Err(err);
                }
                Err(err) => {
                    // The batch may be stored, so nothing may follow it here: the next
                    // activation finds out.
                    if append_is_ambiguous(&err) {
                        self.stop.stop(err.clone());
                    }
                    return Err(err);
                }
            }
        }
        self.advance_cursor()
    }

    /// Count a turn whose records, if any, are already written.
    fn advance_cursor(&self) -> Result<u64, GrainError> {
        let mut cursor = lock(&self.cursor);
        cursor
            .begin_live_turn(false)
            .inspect_err(|err| self.stop.stop(err.clone()))?;
        cursor.finish_turn(
            &self.key,
            self.epoch,
            DurabilityMode::None,
            self.store.as_ref(),
            &[],
        )
    }

    /// Release `live` and, when it was the last live turn, write the snapshot that is due
    /// through `turn_seq`, with the `receipt` of the turn it covers. Called with the commit
    /// serializer held. The state is captured before any other turn can start.
    async fn compact_if_last(
        self: &Arc<Self>,
        live: &mut LiveTurn,
        turn_seq: u64,
        receipt: (Option<DedupKey>, &[u8]),
    ) -> Result<(), GrainError> {
        if live.release() > 0 || self.stop.is_stopped() {
            return Ok(());
        }
        // A failed write puts the request back, so the next commit retries it.
        let requested = self.snapshot_requested.swap(false, Ordering::AcqRel);
        if !self.overlapped.swap(false, Ordering::AcqRel) && !requested {
            return Ok(());
        }
        self.write_snapshot(turn_seq, receipt)
            .await
            .inspect_err(|err| self.note_main_copy_error(err))
    }

    async fn write_snapshot(
        self: &Arc<Self>,
        turn_seq: u64,
        receipt: (Option<DedupKey>, &[u8]),
    ) -> Result<(), GrainError> {
        let written = match self.main_state_bytes() {
            Ok(bytes) => {
                let snap = snapshot_with_receipt(
                    self.epoch,
                    turn_seq,
                    self.options.schema,
                    (SnapshotPayloadKind::PortableEtf, bytes),
                    &self.dedup_ring,
                    receipt,
                );
                self.storage(move |act| act.put_snapshot(&snap)).await
            }
            Err(err) => Err(err),
        };
        if written.is_ok() {
            self.journal_records.store(0, Ordering::Release);
        }
        defer_failed_snapshot(&self.key, written, &self.snapshot_requested)
    }

    async fn commit_branch_turn(
        self: &Arc<Self>,
        ctx: &GrainCtx<G>,
        branch_id: BranchId,
        effects: &TurnEffects,
        turn: &TurnRecord,
        reply_bytes: &[u8],
    ) -> Result<(), GrainError> {
        let _commit = self.commit_serializer.lock().await;
        self.check_can_commit(ctx).await?;
        let prepared = effects
            .take()
            .and_then(|effects| Ok((effects, ctx.state_bytes()?)));
        let (effects, state_bytes) = prepared.inspect_err(|_| ctx.undo_failed_turn())?;
        let dedup_entries =
            lock(&self.dedup_ring).snapshot_entries_with(turn.dedup_key(), reply_bytes);
        let journal_turn = turn.journaled.then(|| {
            (
                turn.kind,
                turn.request_id,
                turn.payload.clone(),
                effects,
                reply_bytes.to_vec(),
            )
        });
        let committed = self
            .storage(move |act| {
                act.host.commit_minority_branch_turn(
                    act.store.as_ref(),
                    &act.key,
                    branch_id,
                    act.options.schema,
                    state_bytes,
                    dedup_entries,
                    journal_turn,
                    current_epoch_ms(),
                )
            })
            .await;
        if let Err(err) = &committed {
            ctx.undo_failed_turn();
            // Drop the failed turn's branch state: the next branch turn starts again from the
            // stored branch. A branch activation stops, and its queued turns fail instead of
            // building on the failed one.
            if self.branch.is_some() {
                self.stop.stop(err.clone());
            } else {
                lock(&self.branch_side).take();
            }
            return committed;
        }
        self.record_receipt(turn.dedup_key().map(|key| (key, reply_bytes.to_vec())));
        Ok(())
    }

    async fn run_reminder(
        self: &Arc<Self>,
        ctx: &GrainCtx<G>,
        live: &mut Option<LiveTurn>,
        delivery: ReminderDelivery,
    ) -> Result<(), GrainError> {
        // Reminders belong to the main copy: its next dispatch on the majority side runs it.
        ctx.refuse_branch_reminder_write()?;
        let dispatch = delivery.dispatch();
        let (occ_id, occ_key) = reminder_dedup_key(delivery.reminder_id, delivery.due_epoch_ms);
        let already_ran = reminder_already_committed(&mut lock(&self.dedup_ring), occ_key);
        if !already_ran {
            let turn = TurnRecord::new(
                self.options,
                JournalTurnKind::Reminder,
                Some(occ_id),
                || delivery.encode_journal_payload(),
            )?;
            self.run_turn(ctx, live, &turn, async {
                G::on_reminder(delivery, ctx).await?;
                Ok(((), Vec::new()))
            })
            .await?;
        }
        self.storage(move |act| {
            let store = act.store.as_ref();
            act.host
                .ack_reminder(store, &act.key, act.options, act.epoch, dispatch)
        })
        .await
        .inspect_err(|err| self.note_main_copy_error(err))
    }

    /// Run an admitted turn to its completion.
    pub(super) async fn run_admitted(
        self: Arc<Self>,
        admitted: AdmittedTurn,
        chain_id: ChainId,
        explicit_suspend_depth: Arc<AtomicU64>,
    ) -> TurnCompletion {
        let entered = self.enter_turn(chain_id, explicit_suspend_depth).await;
        let (mut ctx, mut live, _branch_turn) = match entered {
            Ok(entered) => (entered.ctx, entered.live, entered.branch_turn),
            Err(err) => return TurnCompletion::failed(admitted, err),
        };
        match admitted {
            AdmittedTurn::Call {
                deadline,
                request_id,
                payload,
                primary_reply,
                ..
            } => {
                ctx.deadline = deadline;
                let outcome = async {
                    let kind = JournalTurnKind::Call;
                    let turn =
                        TurnRecord::new(self.options, kind, request_id, || Ok(payload.clone()))?;
                    self.run_turn(&ctx, &mut live, &turn, async {
                        let req: G::Call = decode_grain_bytes(&payload)?;
                        let reply = G::handle_call(req, &ctx).await?;
                        Ok(((), encode_grain_bytes(&reply)?))
                    })
                    .await
                }
                .await;
                TurnCompletion::new(request_id, primary_reply, outcome.map(|((), bytes)| bytes))
            }
            AdmittedTurn::LocalCall { payload, reply, .. } => {
                ctx.deadline = reply.deadline;
                let turn = TurnRecord::local(JournalTurnKind::Call);
                let outcome = self
                    .run_turn(&ctx, &mut live, &turn, async {
                        let LocalPayload::Typed(boxed) = payload;
                        let req = *boxed.downcast::<G::Call>().map_err(|_| {
                            GrainError::CorruptSnapshot("local call type mismatch".into())
                        })?;
                        Ok((G::handle_call(req, &ctx).await?, Vec::new()))
                    })
                    .await;
                TurnCompletion::local(
                    reply,
                    outcome.map(|(reply, _)| LocalReply::Typed(Box::new(reply))),
                )
            }
            AdmittedTurn::Cast { payload, .. } => {
                let outcome = async {
                    let turn = TurnRecord::new(self.options, JournalTurnKind::Cast, None, || {
                        Ok(payload.clone())
                    })?;
                    self.run_turn(&ctx, &mut live, &turn, async {
                        let msg: G::Cast = decode_grain_bytes(&payload)?;
                        G::handle_cast(msg, &ctx).await?;
                        Ok(((), Vec::new()))
                    })
                    .await
                }
                .await;
                TurnCompletion::new(None, None, outcome.map(|((), bytes)| bytes))
            }
            AdmittedTurn::Reminder { delivery, ack_tx } => {
                let outcome = self.run_reminder(&ctx, &mut live, delivery).await;
                TurnCompletion::new(None, ack_tx, outcome.map(|()| Vec::new()))
            }
        }
    }

    /// Replay every turn the journal still holds, committed and interrupted.
    pub(super) async fn replay(self: &Arc<Self>, ctx: &GrainCtx<G>) -> Result<(), GrainError> {
        loop {
            let next_turn = lock(&self.cursor).begin_next_replay_turn()?;
            let Some(replayed) = next_turn else {
                return Ok(());
            };
            ctx.reset_turn_undo();
            *lock(&ctx.reminder_ids) =
                ReminderIds::for_turn(replayed.request_id, Some(replayed.turn_seq));
            let handled = async {
                match replayed.kind {
                    JournalTurnKind::Call => {
                        let req: G::Call = decode_grain_bytes(&replayed.payload)?;
                        let rep = G::handle_call(req, ctx).await?;
                        encode_grain_bytes(&rep)
                    }
                    JournalTurnKind::Cast => {
                        let msg: G::Cast = decode_grain_bytes(&replayed.payload)?;
                        G::handle_cast(msg, ctx).await?;
                        Ok(Vec::new())
                    }
                    JournalTurnKind::Reminder => {
                        let delivery = ReminderDelivery::decode_journal_payload(
                            replayed.request_id,
                            &replayed.payload,
                        )?;
                        G::on_reminder(delivery, ctx).await?;
                        Ok(Vec::new())
                    }
                }
            }
            .await;
            // As for a live turn, whose handler may have ignored the error that stopped the
            // activation. The turn is left open for the next activation to resume.
            let _commit = self.commit_serializer.lock().await;
            if let Some(err) = self.stop.reason() {
                ctx.undo_failed_turn();
                return Err(err);
            }
            let resumed = replayed.committed_reply.is_none();
            // A committed turn writes nothing again; its receipt came with its commit.
            let turn = TurnRecord {
                kind: replayed.kind,
                request_id: replayed.request_id.filter(|_| resumed),
                payload: Vec::new(),
                journaled: resumed,
            };
            let reply_bytes = match handled {
                Ok(bytes) => bytes,
                // The interrupted last turn failed when it resumed: it aborts like a live
                // turn. A committed turn that fails on replay fails the activation.
                Err(err) if resumed => {
                    ctx.undo_failed_turn();
                    self.abort_cursor_turn(err, None).await;
                    self.stop.reason().map_or(Ok(()), Err)?;
                    continue;
                }
                Err(err) => return Err(err),
            };
            let turn_seq = match self.finish_cursor_turn(ctx, &turn, &reply_bytes).await {
                Ok(seq) => seq,
                // A resumed call whose reply is too large to journal fails like a live one.
                Err(err) if resumed && is_too_large(&err) && !self.stop.is_stopped() => continue,
                Err(err) => return Err(err),
            };
            // The replayed turns are committed, so a failed snapshot is retried after the
            // next committed turn instead of failing the activation.
            if lock(&self.cursor).remaining_turns() == 0
                && self.snapshot_requested.swap(false, Ordering::AcqRel)
            {
                self.write_snapshot(turn_seq, (turn.dedup_key(), &reply_bytes))
                    .await?;
            }
            self.record_receipt(turn.dedup_key().map(|key| (key, reply_bytes)));
        }
    }

    /// Fold `branches` into the main copy and commit the result, between turns.
    pub(super) async fn merge_branches(
        self: &Arc<Self>,
        branches: Vec<BranchState>,
    ) -> Result<Vec<u8>, GrainError> {
        if self.branch.is_some() {
            return Err(GrainError::MinorityPartition);
        }
        let commit = self.lock_commits().await;
        let merged = self
            .storage(move |act| {
                let _commit = commit;
                merge_branches_into(
                    &act.host,
                    act.store.as_ref(),
                    &act.key,
                    G::merge_fn(),
                    &act.main.state,
                    branches,
                    |merged| {
                        merged_snapshot(
                            act.options,
                            act.epoch,
                            &act.cursor,
                            &act.dedup_ring,
                            merged,
                        )
                    },
                )
            })
            .await?;
        self.main.rev.fetch_add(1, Ordering::AcqRel);
        // The merged branch is consumed; a later partition starts a new one.
        lock(&self.branch_side).take();
        Ok(merged)
    }

    pub(super) async fn stored_branches(
        self: &Arc<Self>,
    ) -> Result<Vec<super::BranchRecord>, GrainError> {
        let mut branches = self
            .storage(|act| Ok(act.store.list_branches(&act.key)?))
            .await?;
        branches.sort_by_key(|b| b.branch_id);
        Ok(branches)
    }

    /// Run `on_passivate` and save the state it leaves.
    pub(super) async fn passivate(self: &Arc<Self>) -> Result<(), GrainError> {
        G::on_passivate(&self.passivation_ctx(99)).await?;
        if self.options.durability == DurabilityMode::None {
            return Ok(());
        }
        let commit = self.lock_commits().await;
        let state_bytes = self.main_state_bytes()?;
        self.write_state(commit, self.branch, state_bytes, |_| ())
            .await
    }
}

/// The error a retried call gets when its reply was too large to journal.
fn too_large_receipt(turn: &TurnRecord, err: &GrainError) -> Option<(DedupKey, Vec<u8>)> {
    turn.dedup_key()
        .filter(|_| turn.kind == JournalTurnKind::Call)
        .map(|key| (key, effect_record(Err(err.clone()))))
}

impl<G: GrainSpec + ?Sized> AsyncActivation<G> {
    /// Run `op` where this activation's storage may block.
    async fn storage<T, F>(self: &Arc<Self>, op: F) -> Result<T, GrainError>
    where
        T: Send + 'static,
        F: FnOnce(&Self) -> Result<T, GrainError> + Send + 'static,
    {
        let act = Arc::clone(self);
        self.host
            .storage_exec
            .run_async(&self.store, move |_| op(&act))
            .await
    }

    /// The commit serializer, for a storage job to own until its write has settled.
    async fn lock_commits(&self) -> tokio::sync::OwnedMutexGuard<()> {
        Arc::clone(&self.commit_serializer).lock_owned().await
    }

    /// Note an error from one of this activation's own main-copy writes: a fence error stops
    /// the activation.
    fn note_main_copy_error(&self, err: &GrainError) {
        if is_fence_error(err) {
            self.stop_fenced(err);
        }
    }

    fn stop_fenced(&self, err: &GrainError) {
        self.stop.stop(err.clone());
        self.host.record_stale_epoch_kill(&self.key, self.epoch);
    }

    /// Take over `effect`, which the cursor just started, stopping this activation if it is
    /// dropped while the journal may hold its result.
    fn own_live_effect(&self, effect: LiveEffect) -> OwnedLiveEffectGuard {
        let stop = self.stop.clone();
        OwnedLiveEffectGuard::new(
            Arc::clone(&self.cursor),
            effect,
            Some(Box::new(move || {
                stop.stop(GrainError::HandoffFailed(
                    "a grain turn dropped an effect while its result was being written".into(),
                ));
            })),
        )
    }

    /// Journal `record` as the result of `live`, and hand both back for the turn to finish.
    fn write_effect(
        &self,
        mut live: OwnedLiveEffectGuard,
        record: Vec<u8>,
    ) -> Result<(OwnedLiveEffectGuard, Vec<u8>), GrainError> {
        live.write(self.store.as_ref(), &self.key, self.epoch, &record)
            .inspect_err(|err| {
                if append_is_ambiguous(err) {
                    self.stop.stop(err.clone());
                }
                self.note_main_copy_error(err);
            })?;
        Ok((live, record))
    }

    fn append(&self, records: &[JournalRecord]) -> Result<(), GrainError> {
        Ok(self
            .store
            .append_journal(&self.key, self.epoch.as_u64(), records)?)
    }

    /// Check that this activation still owns the grain, writing nothing.
    fn check_fence(&self) -> Result<(), GrainError> {
        self.append(&[])
    }

    fn put_snapshot(&self, snap: &SnapshotRecord) -> Result<(), GrainError> {
        Ok(self
            .store
            .put_snapshot(&self.key, self.epoch.as_u64(), snap, snap.last_turn_seq)?)
    }

    /// Store `state_bytes` in `branch`, or as the main copy's snapshot through its last
    /// committed turn, and pass them to `stored` once they are written. The storage job owns
    /// `commit`, so the write settles before any other even when this future is dropped.
    async fn write_state(
        self: &Arc<Self>,
        commit: tokio::sync::OwnedMutexGuard<()>,
        branch: Option<BranchId>,
        state_bytes: Vec<u8>,
        stored: impl FnOnce(&[u8]) + Send + 'static,
    ) -> Result<(), GrainError> {
        let last_seq = lock(&self.cursor).last_turn_seq();
        let dedup_entries = lock(&self.dedup_ring).snapshot_entries();
        self.storage(move |act| {
            let _commit = commit;
            if let Some(branch_id) = branch {
                act.host.persist_minority_branch_snapshot(
                    act.store.as_ref(),
                    &act.key,
                    branch_id,
                    act.options.schema,
                    state_bytes.clone(),
                    dedup_entries,
                    current_epoch_ms(),
                )?;
                stored(&state_bytes);
                return Ok(());
            }
            let snap = SnapshotRecord {
                epoch: act.epoch.as_u64(),
                last_turn_seq: last_seq,
                schema: act.options.schema,
                payload_kind: SnapshotPayloadKind::PortableEtf,
                bytes: state_bytes,
                dedup_entries,
            };
            act.put_snapshot(&snap)
                .inspect(|()| stored(&snap.bytes))
                .inspect_err(|err| act.note_main_copy_error(err))
        })
        .await
    }
}

/// The effects of a turn that journals them with its commit, in the order they ran.
#[derive(Default)]
pub(super) struct TurnEffects {
    in_flight: AtomicBool,
    recorded: Mutex<Vec<Vec<u8>>>,
}

/// Marks a [`TurnEffects`] effect as in flight until dropped.
struct TurnEffectInFlight<'a>(&'a TurnEffects);

impl Drop for TurnEffectInFlight<'_> {
    fn drop(&mut self) {
        self.0.in_flight.store(false, Ordering::Release);
    }
}

impl TurnEffects {
    /// Start an effect. Replay runs a turn's effects one after another, so a second one at
    /// the same time has no defined place in the record and is refused.
    fn begin(&self) -> Result<TurnEffectInFlight<'_>, GrainError> {
        if self.in_flight.swap(true, Ordering::AcqRel) {
            return Err(StorageError::CorruptData(
                "a journaled turn's effect is still in flight".into(),
            )
            .into());
        }
        Ok(TurnEffectInFlight(self))
    }

    fn take(&self) -> Result<Vec<Vec<u8>>, GrainError> {
        let _last = self.begin()?;
        Ok(core::mem::take(&mut *lock(&self.recorded)))
    }
}

/// A turn's storage write until its result is in.
struct UnsettledWrite<'a, G: GrainSpec + ?Sized>(Option<&'a GrainCtx<G>>);

impl<G: GrainSpec + ?Sized> Drop for UnsettledWrite<'_, G> {
    fn drop(&mut self) {
        let Some(ctx) = self.0.take() else {
            return;
        };
        let err = GrainError::HandoffFailed(
            "a grain turn dropped a storage write that may still happen".into(),
        );
        if ctx.act.options.durability == DurabilityMode::Journal {
            ctx.act.stop.stop(err);
        } else {
            lock(&ctx.abandoned_write).get_or_insert(err);
        }
    }
}

enum TurnJournalMode {
    /// Crash-recovery replay or sequential (`ReentrancyPolicy::None`) live execution.
    Cursor,
    /// Reentrant (`CallChain` | `Interleave`) turn whose records are one batch at its commit.
    ConcurrentLive(TurnEffects),
    /// Minority-partition `Availability` turn buffered into an isolated `BranchRecord`.
    MinorityBranch {
        branch_id: BranchId,
        effects: TurnEffects,
    },
}

/// Borrow-safe execution context passed to [`GrainSpec`] callbacks.
///
/// Holds the actor's state in an interior cell and exposes synchronous borrow-bounded
/// [`Self::state`] and [`Self::update`] closures so `&State` and `&mut State` never cross `.await`
/// points, making `ReentrancyPolicy::CallChain` (`A -> B -> A`) and `ReentrancyPolicy::Interleave`
/// 100% sound in `#![forbid(unsafe_code)]` Rust.
///
/// Methods that may reach storage are `async`: a store that blocks is called on a blocking
/// thread, so the runtime keeps running other tasks meanwhile. Under
/// [`ReentrancyPolicy::Interleave`] other turns of the grain can run then too.
///
/// In [`DurabilityMode::Journal`], await a turn's effects and outbound calls one at a time:
/// replay returns their recorded outcomes in order, so a second one started while the first
/// is pending fails. To run work concurrently, do it inside one [`Self::effect_async`].
pub struct GrainCtx<G: GrainSpec + ?Sized> {
    act: Arc<AsyncActivation<G>>,
    chain_id: ChainId,
    deadline: Option<Instant>,
    /// The state this turn runs on: the main copy's, or its branch's.
    cell: StateCell<G::State>,
    turn_undo: Arc<Mutex<TurnUndoState>>,
    /// Set when this turn dropped a storage write that may still happen: it cannot commit.
    abandoned_write: Mutex<Option<GrainError>>,
    reminder_ids: Mutex<ReminderIds>,
    journal: TurnJournalMode,
    explicit_suspend_depth: Arc<AtomicU64>,
}

impl<G: GrainSpec + ?Sized> GrainCtx<G> {
    /// Canonical untyped [`GrainKey`] (`{GrainType, GrainId}`).
    #[must_use]
    pub fn key(&self) -> &GrainKey {
        &self.act.key
    }

    /// Decoded typed key (`G::Key`).
    #[must_use]
    pub fn id(&self) -> &G::Key {
        &self.act.typed_key
    }

    /// Monotonic incarnation [`GrainEpoch`] fencing this activation.
    #[must_use]
    pub fn epoch(&self) -> GrainEpoch {
        self.act.epoch
    }

    /// Active causal [`ChainId`] propagated across outbound [`Self::grain`] calls.
    #[must_use]
    pub const fn chain_id(&self) -> ChainId {
        self.chain_id
    }

    /// Monotonic state revision incremented on every [`Self::update`] call.
    #[must_use]
    pub fn state_rev(&self) -> u64 {
        self.cell.rev.load(Ordering::Acquire)
    }

    /// Returns `true` while replaying logged journal entries during crash recovery.
    #[must_use]
    pub fn is_replaying(&self) -> bool {
        match &self.journal {
            TurnJournalMode::Cursor => lock(&self.act.cursor).is_replaying(),
            TurnJournalMode::ConcurrentLive(_) | TurnJournalMode::MinorityBranch { .. } => false,
        }
    }

    /// Borrow `&G::State` synchronously without holding any borrow across `.await`.
    ///
    /// # Panics
    ///
    /// Panics when called from inside a `state` or `update` closure of the same grain.
    pub fn state<R>(&self, f: impl FnOnce(&G::State) -> R) -> R {
        let (guard, _borrow) = borrow_state(&self.cell.state);
        f(&*guard)
    }

    /// Mutably borrow `&mut G::State` synchronously without holding any borrow across `.await`.
    ///
    /// Other turns of the grain see the change at once. If this turn then fails, the state
    /// goes back to what it was before the turn, unless another turn changed it since: that
    /// newer state stays.
    ///
    /// # Panics
    ///
    /// Panics when called from inside a `state` or `update` closure of the same grain.
    pub fn update<R>(&self, f: impl FnOnce(&mut G::State) -> R) -> R {
        let (mut guard, _borrow) = borrow_state(&self.cell.state);
        let prev_rev = self.cell.rev.fetch_add(1, Ordering::AcqRel);
        {
            let mut undo = lock(&self.turn_undo);
            if undo.own_writes == 0 {
                undo.undo_bytes = encode_grain_bytes(&*guard).ok();
                undo.undo_rev = prev_rev;
            }
            undo.own_writes = undo.own_writes.saturating_add(1);
        }
        f(&mut *guard)
    }

    fn state_bytes(&self) -> Result<Vec<u8>, GrainError> {
        let (state, _borrow) = borrow_state(&self.cell.state);
        encode_grain_bytes(&*state)
    }

    fn reset_turn_undo(&self) {
        *lock(&self.turn_undo) = TurnUndoState::default();
    }

    /// Put back the state from before this turn's first write, unless another turn wrote
    /// since.
    fn undo_failed_turn(&self) {
        let mut guard = lock(&self.cell.state);
        let undo = core::mem::take(&mut *lock(&self.turn_undo));
        let cur_rev = self.cell.rev.load(Ordering::Acquire);
        if undo.own_writes > 0
            && cur_rev == undo.undo_rev.saturating_add(undo.own_writes)
            && let Some(bytes) = undo.undo_bytes
            && let Ok(restored) = decode_grain_bytes::<G::State>(&bytes)
        {
            *guard = restored;
            self.cell.rev.fetch_add(1, Ordering::AcqRel);
        }
    }

    /// Retrieve per-registration typed configuration set via
    /// [`GrainHost::register_grain_with`] or [`crate::Node::register_grain_with`].
    #[must_use]
    pub fn config<C: Send + Sync + 'static>(&self) -> Option<&C> {
        self.act.config.as_ref().and_then(|c| c.downcast_ref::<C>())
    }

    /// Look up a VM-scoped typed capability registered on this VM's [`GrainHost`] via
    /// [`GrainHost::insert_extension`] or [`crate::Node::insert_grain_extension`].
    #[must_use]
    pub fn extension<T: Send + Sync + 'static>(&self) -> Option<Arc<T>> {
        self.act.host.extension::<T>()
    }

    /// Note an error from one of this activation's own main-copy writes: a fence error
    /// stops the activation. A branch turn never writes the fenced main copy, and an error
    /// from elsewhere, such as another grain, is only the turn's result.
    fn note_local_error(&self, err: &GrainError) {
        if !matches!(self.journal, TurnJournalMode::MinorityBranch { .. }) {
            self.act.note_main_copy_error(err);
        }
    }

    /// Refuse new work once this activation has been told to stop, or this turn dropped a
    /// storage write.
    fn ensure_live(&self) -> Result<(), GrainError> {
        let ended = self.act.stop.reason();
        ended
            .or_else(|| lock(&self.abandoned_write).clone())
            .map_or(Ok(()), Err)
    }

    /// A [`RequestId`] unique to one outbound call from this activation.
    fn mint_call_id(&self, dest_key: &GrainKey) -> RequestId {
        RequestId(mint_128_token(
            self.act.key.stable_hash() ^ self.act.epoch.as_u64(),
            dest_key.stable_hash(),
            self.act.host.bump_seq(),
        ))
    }

    /// Read current epoch milliseconds, journaled as an `EffectCompletion` in `Journal` mode
    /// so crash replay is deterministic.
    ///
    /// # Errors
    ///
    /// Returns [`GrainError`] on `StaleEpoch` or storage failure.
    pub async fn now_ms(&self) -> Result<u64, GrainError> {
        self.effect(|| Ok(current_epoch_ms())).await
    }

    /// Execute synchronous external side-effect `op_fn` once when live and record its
    /// outcome, value or error, in `EffectCompletion`; during crash replay, returns the
    /// recorded outcome without re-running `op_fn`. In `DurabilityMode::Journal` a live
    /// effect first checks that this activation still owns the grain. `op_fn` still runs
    /// before its outcome is journaled, so its work can happen even when the journal write
    /// then fails.
    ///
    /// `op_fn` runs on the thread polling the grain. Use [`Self::effect_async`] for work that
    /// waits.
    ///
    /// # Errors
    ///
    /// Returns the error of `op_fn`, live or replayed, or of fenced journal storage.
    pub async fn effect<T, F>(&self, op_fn: F) -> Result<T, GrainError>
    where
        T: GrainCodec,
        F: FnOnce() -> Result<T, GrainError> + Send,
    {
        self.effect_async(|| async move { op_fn() }).await
    }

    /// [`Self::effect`] for an async operation: `op_fn`'s future runs once when live, and
    /// replay returns its recorded outcome without calling `op_fn`.
    ///
    /// Effects and calls the operation makes on this context are part of it and are not
    /// recorded separately, so they may run concurrently. In [`DurabilityMode::Journal`],
    /// [`Self::persist`], [`Self::schedule_reminder`] and [`Self::cancel_reminder`] fail there
    /// with [`GrainError::NestedInEffect`]. Put a timeout inside the operation:
    /// dropping this future while its result is being written leaves the journal in doubt
    /// and stops the activation.
    ///
    /// ```no_run
    /// # use dreamvm_host_runtime::grain_host::{GrainCtx, GrainError, GrainSpec};
    /// # async fn fetch_rate() -> Result<u64, GrainError> { Ok(7) }
    /// # async fn turn<G: GrainSpec>(ctx: &GrainCtx<G>) -> Result<(), GrainError> {
    /// let rate: u64 = ctx.effect_async(|| async { fetch_rate().await }).await?;
    /// # let _ = rate;
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// Returns the error of the operation, live or replayed, or of fenced journal storage.
    pub async fn effect_async<T, F, Fut>(&self, op_fn: F) -> Result<T, GrainError>
    where
        T: GrainCodec,
        F: FnOnce() -> Fut + Send,
        Fut: Future<Output = Result<T, GrainError>> + Send,
    {
        if EffectScope::is_running(EffectScope::of(self)) {
            return op_fn().await;
        }
        let record = self
            .run_effect(async move { encode_grain_bytes(&op_fn().await?) })
            .await?;
        decode_grain_bytes(effect_outcome(&record)?)
    }

    /// Poll `op` with its effects counted as part of the one that runs it.
    async fn in_effect_scope<T>(&self, op: impl Future<Output = T> + Send) -> T {
        let scope = EffectScope::of(self);
        let mut op = core::pin::pin!(op);
        core::future::poll_fn(|cx| {
            let _running = EffectScope::enter(scope);
            op.as_mut().poll(cx)
        })
        .await
    }

    /// Run or replay an outermost effect and return its record. Errors are the journal's;
    /// the operation's own error is in the record.
    async fn run_effect(
        &self,
        op: impl Future<Output = Result<Vec<u8>, GrainError>> + Send,
    ) -> Result<Vec<u8>, GrainError> {
        let recorded = async {
            let journaled = self.act.options.durability == DurabilityMode::Journal;
            match &self.journal {
                TurnJournalMode::Cursor => self.run_cursor_effect(op).await,
                TurnJournalMode::ConcurrentLive(effects)
                | TurnJournalMode::MinorityBranch { effects, .. }
                    if journaled =>
                {
                    let _in_flight = effects.begin()?;
                    if matches!(self.journal, TurnJournalMode::ConcurrentLive(_)) {
                        // The turn's effects are journaled when it commits; an empty append
                        // checks the fence before the effect runs.
                        self.act.storage(|act| act.check_fence()).await?;
                    }
                    let record = effect_record(self.in_effect_scope(op).await);
                    lock(&effects.recorded).push(record.clone());
                    Ok(record)
                }
                TurnJournalMode::ConcurrentLive(_) | TurnJournalMode::MinorityBranch { .. } => {
                    Ok(effect_record(op.await))
                }
            }
        }
        .await;
        recorded.inspect_err(|err| self.note_local_error(err))
    }

    async fn run_cursor_effect(
        &self,
        op: impl Future<Output = Result<Vec<u8>, GrainError>> + Send,
    ) -> Result<Vec<u8>, GrainError> {
        let act = &self.act;
        let step = lock(&act.cursor).begin_effect_step(act.options.durability)?;
        let effect = match step {
            EffectStep::Replayed(record) => return Ok(record),
            EffectStep::Nested => return Ok(effect_record(op.await)),
            EffectStep::Live(effect) => effect,
        };
        let live = act.own_live_effect(effect);
        if !live.journaled() {
            // Nothing to record, so effects of this turn may overlap.
            live.finish()?;
            return Ok(effect_record(self.in_effect_scope(op).await));
        }
        act.storage(|act| act.check_fence()).await?;
        let record = effect_record(self.in_effect_scope(op).await);
        // The worker owns the effect during the write and hands it back with the result.
        let (live, record) = act
            .storage(move |act| act.write_effect(live, record))
            .await?;
        live.finish()?;
        Ok(record)
    }

    /// Run `op`, an effect that is itself one storage write, or replay its result. In a serial
    /// turn `op` gets the live effect, and may write its result itself.
    ///
    /// One storage job does the write and journals its result, so a caller dropped in between
    /// cannot separate them. Dropping it ends the turn: see [`Self::storage_write`].
    async fn storage_effect<T, F>(&self, op: F) -> Result<T, GrainError>
    where
        T: GrainCodec + Send + 'static,
        F: FnOnce(&AsyncActivation<G>, Option<&mut OwnedLiveEffectGuard>) -> Result<T, GrainError>
            + Send
            + 'static,
    {
        let act = &self.act;
        if !self.is_replaying() {
            self.ensure_live()?;
        }
        let op = move |act: &AsyncActivation<G>, live: Option<&mut OwnedLiveEffectGuard>| {
            op(act, live).inspect_err(|err| act.note_main_copy_error(err))
        };
        let record = match &self.journal {
            TurnJournalMode::Cursor => {
                let step = lock(&act.cursor).begin_effect_step(act.options.durability)?;
                let mut live = match step {
                    EffectStep::Replayed(record) => {
                        return decode_grain_bytes(effect_outcome(&record)?);
                    }
                    EffectStep::Nested => {
                        return self.storage_write(move |act| op(act, None)).await;
                    }
                    EffectStep::Live(effect) => act.own_live_effect(effect),
                };
                if !live.journaled() {
                    live.finish()?;
                    return self.storage_write(move |act| op(act, None)).await;
                }
                let (live, record) = self
                    .storage_write(move |act| {
                        live.begin_storage_operation();
                        let done = op(act, Some(&mut live)).and_then(|v| encode_grain_bytes(&v));
                        act.write_effect(live, effect_record(done))
                    })
                    .await?;
                live.finish()?;
                record
            }
            TurnJournalMode::ConcurrentLive(effects)
            | TurnJournalMode::MinorityBranch { effects, .. }
                if act.options.durability == DurabilityMode::Journal =>
            {
                let _in_flight = effects.begin()?;
                let done = self
                    .storage_write(move |act| encode_grain_bytes(&op(act, None)?))
                    .await;
                let record = effect_record(done);
                lock(&effects.recorded).push(record.clone());
                record
            }
            TurnJournalMode::ConcurrentLive(_) | TurnJournalMode::MinorityBranch { .. } => {
                return self.storage_write(move |act| op(act, None)).await;
            }
        };
        decode_grain_bytes(effect_outcome(&record)?)
    }

    /// Run the storage write `op`. Once started it happens even if this future is dropped,
    /// and then nobody learns its result. A journaled activation stops, and the next one
    /// resumes from the journal; any other grain only fails the turn.
    async fn storage_write<T, F>(&self, op: F) -> Result<T, GrainError>
    where
        T: Send + 'static,
        F: FnOnce(&AsyncActivation<G>) -> Result<T, GrainError> + Send + 'static,
    {
        let mut unsettled = UnsettledWrite(Some(self));
        let written = self.act.storage(op).await;
        unsettled.0 = None;
        written
    }

    /// Make one outbound call with `dispatch` and record its outcome, success or failure, so
    /// replay returns it without contacting the target. A call that fails before it is sent
    /// is recorded like any other.
    async fn outbound_call<F, Fut>(
        &self,
        prepared: Result<(GrainKey, Vec<u8>), GrainError>,
        request_id: Option<RequestId>,
        dispatch: F,
    ) -> Result<Vec<u8>, GrainError>
    where
        F: FnOnce(GrainKey, RequestId, Vec<u8>) -> Fut + Send,
        Fut: Future<Output = Result<Vec<u8>, GrainError>> + Send,
    {
        if !self.is_replaying() {
            self.ensure_live()?;
        }
        let call = async {
            let (dest_key, req_bytes) = prepared?;
            let req_id = request_id.unwrap_or_else(|| self.mint_call_id(&dest_key));
            let _suspended = SuspendGuard::enter(
                &self.act.suspend_cb,
                &self.explicit_suspend_depth,
                self.chain_id,
            );
            dispatch(dest_key, req_id, req_bytes).await
        };
        if EffectScope::is_running(EffectScope::of(self)) {
            return call.await;
        }
        // A target's error is only this call's result: it does not fence this activation.
        let record = self.run_effect(call).await?;
        effect_outcome(&record)?;
        Ok(record)
    }

    /// Borrow a typed target for calls and casts from this turn.
    ///
    /// The reference carries the current turn's causal chain. Calls inherit
    /// its deadline and replay recorded outcomes in journal mode.
    #[must_use]
    pub fn grain<'a, Target: GrainSpec>(
        &'a self,
        id: &'a <Target::Key as GrainId>::Ref<'a>,
    ) -> ScopedGrainRef<'a, Target> {
        ScopedGrainRef { turn: self, id }
    }

    /// Invoke a dynamically-typed or BEAM-implemented (`dreamvm_grain` / `DreamVM.Grain`) grain
    /// while propagating this turn's causal [`ChainId`] and [`ReentrancyPolicy::CallChain`]
    /// suspension, with a [`RequestId`] unique to this call. In `DurabilityMode::Journal`
    /// the reply or error is recorded in `EffectCompletion`, and replay returns it without
    /// calling the target again.
    ///
    /// # Errors
    ///
    /// Returns [`GrainError`] on invalid key, codec error, target failure (live or
    /// replayed), or once this activation has been fenced. A target's error does not fence
    /// this activation. After a journal write with an unknown outcome, every later call in
    /// the turn fails without contacting its target.
    pub async fn call_dynamic_grain<K, Req, Resp>(
        &self,
        grain_type: &str,
        id: &K::Ref<'_>,
        req: &Req,
    ) -> Result<Resp, GrainError>
    where
        K: GrainId,
        Req: GrainCodec,
        Resp: GrainCodec,
    {
        let prepared = GrainKey::from_type_str(grain_type, K::from_lookup(id).encode_grain_id())
            .map_err(|e| GrainError::InvalidKey(e.to_string()))
            .and_then(|dest_key| Ok((dest_key, encode_grain_bytes(req)?)));
        let reply_bytes = self
            .outbound_call(prepared, None, |dest_key, req_id, req_bytes| async move {
                let host = &self.act.host;
                within_call_deadline(
                    host,
                    self.deadline,
                    host.dispatch_async_call(
                        &dest_key,
                        Some(self.chain_id),
                        Some(req_id),
                        req_bytes,
                        self.deadline,
                    ),
                )
                .await
            })
            .await?;
        decode_grain_bytes(&reply_bytes)
    }

    /// Send a fire-and-forget cast to a dynamically-typed or BEAM-implemented grain while
    /// propagating this turn's [`ChainId`].
    ///
    /// # Errors
    ///
    /// Returns [`GrainError`] on invalid key or codec error, or once this activation has
    /// been fenced.
    pub fn cast_dynamic_grain<K, Msg>(
        &self,
        grain_type: &str,
        id: &K::Ref<'_>,
        msg: &Msg,
    ) -> Result<(), GrainError>
    where
        K: GrainId,
        Msg: GrainCodec,
    {
        self.ensure_live()?;
        let owned_id = K::from_lookup(id);
        let dest_key = GrainKey::from_type_str(grain_type, owned_id.encode_grain_id())
            .map_err(|e| GrainError::InvalidKey(e.to_string()))?;
        let payload = encode_grain_bytes(msg)?;
        self.act
            .host
            .dispatch_polyglot_cast(&dest_key, Some(self.chain_id), payload)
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
    pub async fn persist(&self) -> Result<(), GrainError> {
        self.refuse_in_effect()?;
        if let TurnJournalMode::MinorityBranch { branch_id, .. } = &self.journal {
            self.write_current_state(Some(*branch_id)).await?;
            // The branch's replay runs this call as an effect.
            return self.effect(|| Ok(())).await;
        }
        match self.act.options.durability {
            DurabilityMode::None => Ok(()),
            DurabilityMode::Snapshot => self.write_current_state(None).await,
            DurabilityMode::Journal => {
                self.effect(|| Ok(())).await?;
                self.act.snapshot_requested.store(true, Ordering::Release);
                Ok(())
            }
        }
    }

    /// Store this turn's state now, in `branch` or the main copy. Once stored it stays, even
    /// if the turn then fails.
    async fn write_current_state(&self, branch: Option<BranchId>) -> Result<(), GrainError> {
        // Held from the capture on, so an older state never replaces a newer one.
        let commit = self.act.lock_commits().await;
        self.ensure_live()?;
        let (state_bytes, rev, own_writes) = {
            let (state, _borrow) = borrow_state(&self.cell.state);
            let own_writes = lock(&self.turn_undo).own_writes;
            let rev = self.cell.rev.load(Ordering::Acquire);
            (encode_grain_bytes(&*state)?, rev, own_writes)
        };
        let undo = Arc::clone(&self.turn_undo);
        self.act
            .write_state(commit, branch, state_bytes, move |stored| {
                lock(&undo).keep_stored(stored, rev, own_writes);
            })
            .await
    }

    /// Schedule a durable [`ReminderId`] persisted in fenced storage.
    ///
    /// Await it to the end: a started write happens even if this future is dropped, as by a
    /// timeout. The turn then fails, and a [`DurabilityMode::Journal`] activation stops, so
    /// the next one resumes from the journal.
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
    pub async fn schedule_reminder(
        &self,
        name: impl Into<String>,
        schedule: ReminderSchedule,
        payload: Vec<u8>,
    ) -> Result<ReminderId, GrainError> {
        self.refuse_in_effect()?;
        self.refuse_branch_reminder_write()?;
        let name = name.into();
        let id = lock(&self.reminder_ids).next(&self.act.host, &self.act.key);
        let raw_id = self
            .storage_effect(move |act, _| {
                act.host.register_reminder(
                    act.store.as_ref(),
                    act.key.clone(),
                    act.options,
                    act.epoch,
                    ReminderRecord {
                        reminder_id: id,
                        name,
                        schedule,
                        payload,
                    },
                )?;
                Ok(id.as_u128())
            })
            .await?;
        Ok(ReminderId(raw_id))
    }

    /// Cancel an existing durable [`ReminderId`]. Returns whether there was one.
    ///
    /// Await it to the end, as [`Self::schedule_reminder`] describes. A serial journaled turn
    /// resumed after a crash gets the result its first run got. Any other turn that is
    /// retried runs from the start, and gets `false` for a reminder its first run cancelled.
    ///
    /// # Errors
    ///
    /// Fails as [`Self::schedule_reminder`] does.
    pub async fn cancel_reminder(&self, id: ReminderId) -> Result<bool, GrainError> {
        self.refuse_in_effect()?;
        self.refuse_branch_reminder_write()?;
        let replayed = self.is_replaying();
        let cancelled = self
            .storage_effect(move |act, live| {
                let store = act.store.as_ref();
                act.host
                    .cancel_reminder_effect(store, &act.key, act.options, act.epoch, id, live)
            })
            .await;
        if replayed && cancelled == Ok(true) {
            let act = &self.act;
            act.host.forget_cancelled_reminder(&act.key, act.epoch, id);
        }
        cancelled
    }

    /// Cooperatively passivate this grain once the current turn ends, whether it commits or
    /// fails, and its queue is empty.
    pub fn deactivate_on_idle(&self) {
        self.act.deactivate_requested.store(true, Ordering::Release);
    }

    fn refuse_in_effect(&self) -> Result<(), GrainError> {
        EffectScope::refuse_nested(self.act.options, EffectScope::of(self))
    }

    const fn refuse_branch_reminder_write(&self) -> Result<(), GrainError> {
        match self.journal {
            TurnJournalMode::MinorityBranch { .. } => Err(GrainError::MinorityPartition),
            TurnJournalMode::Cursor | TurnJournalMode::ConcurrentLive(_) => Ok(()),
        }
    }
}

/// A typed reference borrowed from an asynchronous grain turn.
pub struct ScopedGrainRef<'a, Target: GrainSpec> {
    turn: &'a dyn GrainOutbound,
    id: &'a <Target::Key as GrainId>::Ref<'a>,
}

impl<Target: GrainSpec> ScopedGrainRef<'_, Target> {
    fn prepare(&self, value: &impl BeamEncode) -> Result<(GrainKey, Vec<u8>), GrainError> {
        let id = Target::Key::from_lookup(self.id);
        let key = GrainKey::from_type_str(Target::GRAIN_TYPE, id.encode_grain_id())
            .map_err(|error| GrainError::InvalidKey(error.to_string()))?;
        Ok((key, encode_grain_bytes(value)?))
    }

    /// Call the target using the time left in this turn's deadline.
    ///
    /// # Errors
    ///
    /// Returns a routing, timeout, handler, or journal error.
    pub async fn call<Req: GrainCall<Target>>(&self, req: Req) -> Result<Req::Reply, GrainError> {
        self.call_inner(req, None, None).await
    }

    /// Call the target with a shorter deadline if `timeout` is smaller than the time left.
    ///
    /// # Errors
    ///
    /// Same as [`Self::call`].
    pub async fn call_with_timeout<Req: GrainCall<Target>>(
        &self,
        req: Req,
        timeout: Duration,
    ) -> Result<Req::Reply, GrainError> {
        self.call_inner(req, None, Some(timeout)).await
    }

    /// Call the target with a stable request ID to deduplicate retries.
    ///
    /// # Errors
    ///
    /// Same as [`Self::call`].
    pub async fn call_with_id<Req: GrainCall<Target>>(
        &self,
        id: RequestId,
        req: Req,
    ) -> Result<Req::Reply, GrainError> {
        self.call_inner(req, Some(id), None).await
    }

    async fn call_inner<Req: GrainCall<Target>>(
        &self,
        req: Req,
        id: Option<RequestId>,
        timeout: Option<Duration>,
    ) -> Result<Req::Reply, GrainError> {
        let prepared = self.prepare(&req.into_grain_call());
        let reply = self
            .turn
            .send(prepared, ScopedOp::Call { id, timeout })
            .await?;
        Req::from_grain_reply(decode_grain_bytes(&reply)?)
    }

    /// Submit a cast and record the submission outcome in a journaled turn.
    ///
    /// # Errors
    ///
    /// Returns a codec, delivery, or journal error.
    pub async fn cast(&self, cast: Target::Cast) -> Result<(), GrainError> {
        self.turn
            .send(self.prepare(&cast), ScopedOp::Cast)
            .await
            .map(drop)
    }
}

enum ScopedOp {
    Call {
        id: Option<RequestId>,
        timeout: Option<Duration>,
    },
    Cast,
}

type OutboundFuture<'a> = Pin<Box<dyn Future<Output = Result<Vec<u8>, GrainError>> + Send + 'a>>;

trait GrainOutbound: Sync {
    fn send(
        &self,
        prepared: Result<(GrainKey, Vec<u8>), GrainError>,
        op: ScopedOp,
    ) -> OutboundFuture<'_>;
}

impl<G: GrainSpec + ?Sized> GrainOutbound for GrainCtx<G> {
    fn send(
        &self,
        prepared: Result<(GrainKey, Vec<u8>), GrainError>,
        op: ScopedOp,
    ) -> OutboundFuture<'_> {
        Box::pin(async move {
            let host = &self.act.host;
            match op {
                ScopedOp::Call { id, timeout } => {
                    let deadline = tightest_deadline(self.deadline, timeout);
                    self.outbound_call(prepared, id, |key, id, payload| async move {
                        within_call_deadline(
                            host,
                            deadline,
                            host.dispatch_async_call(
                                &key,
                                Some(self.chain_id),
                                Some(id),
                                payload,
                                deadline,
                            ),
                        )
                        .await
                    })
                    .await
                }
                ScopedOp::Cast => {
                    if !self.is_replaying() {
                        self.ensure_live()?;
                    }
                    let cast = async {
                        let (key, payload) = prepared?;
                        host.dispatch_async_cast(&key, Some(self.chain_id), payload)?;
                        Ok(Vec::new())
                    };
                    if EffectScope::is_running(EffectScope::of(self)) {
                        return cast.await;
                    }
                    let recorded = self.run_effect(cast).await?;
                    effect_outcome(&recorded)?;
                    Ok(Vec::new())
                }
            }
        })
    }
}

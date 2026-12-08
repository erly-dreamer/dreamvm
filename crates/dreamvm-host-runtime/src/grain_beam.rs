#![forbid(unsafe_code)]

//! BEAM `-behaviour(dreamvm_grain)` & Elixir `DreamVM.Grain` host runtime (`0` `tokio` required).
//!
//! Coordinates real BEAM `Actor` processes (`Pid`, links, monitors, `process_info`, reductions,
//! and `OriginAlloc` memory accounting) through the VM's shared [`crate::grain_host::GrainHost`],
//! providing:
//! - `state_rev: u64` lost-update protection across `call_chain` and `interleave` reentrancy,
//! - `DREAM_GRAIN_SNAP_V1` (direct `[RawWord]` fast-lane slice with a portable ETF fallback),
//! - deterministic `EffectCompletion` journal replay (`effect/2` and outbound `call/2,3`),
//! - `PartitionPolicy::Consistency` lease fencing and `PartitionPolicy::Availability` `merge/3`,
//! - rolling `v1 -> v2` `upcast/2` + `upcast_entry/2` + background `rewrite/1`,
//! - polyglot `Rust <-> Erlang/Elixir` grain calls locally and across multi-node clusters.

use std::collections::{BTreeMap, HashMap};
use std::fs;
#[cfg(feature = "tokio")]
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex, PoisonError, RwLock, Weak};
use std::time::Duration;

use dreamvm_bif_macro::bif;
use dreamvm_core_actor::grain::{
    ActivationMode, BranchId, BranchRecord, ChainId, DEFAULT_DRAIN_WINDOW, DEFAULT_LEASE_TTL,
    DEFAULT_MAX_CONCURRENT_ACTIVATIONS, DedupAdmission, DedupKey, DurabilityMode, ForwardingBuffer,
    FsWalGrainStore, GrainEpoch, GrainError, GrainKey, GrainOptions, GrainResidence,
    GrainStorageAdapter, InFlightDedup, JournalFilter, JournalRecord, JournalReplayCursor,
    JournalTurnKind, LoadedGrainRecord, OwnedActivationPermit, PartitionPolicy, ReconcileRefusal,
    ReentrancyPolicy, ReminderId, ReminderRecord, ReminderSchedule, ReplayTurn, RequestDedupRing,
    RequestId, SnapshotPayloadKind, SnapshotRecord, StorageError, build_snapshot_record,
    checked_effect_ordinal, filter_should_journal,
};
use dreamvm_core_actor::grain::{CancelReceipt, DedupEntry, EffectStep, RewriteLoadOutcome};
use dreamvm_core_actor::{
    AsyncFunOutcome, DetachedTerm, PendingSpawn, PidSlotDirectory, SignalEnvelope, SpawnMemOpts,
    SpawnTarget, instant_after,
};
use dreamvm_core_bif::nif_rustler_bridge::DetachedTermSlab;
use dreamvm_core_bif::registry::CoreBifEnv;
use dreamvm_core_bif::yielding::trap_to;
use dreamvm_core_bif::{
    BIF_RAW, BifErr, BifRet, BifVal, CoreBifContinuation, CoreBifParksCaller, CoreBifRegistration,
    ReentrantBifEntry, ReentrantBifSchedule, ReentrantStartErr, ReentrantStartOutcome,
    VmExtensions,
};
use dreamvm_core_code::CodeServer;
use dreamvm_core_exec::CodeServerView;
use dreamvm_core_heap::bigint::{from_u64, from_u128};
use dreamvm_core_heap::etf_wire::{
    EtfDecodeOpts, EtfEncodeOpts, VmIdentity, decode_etf_v131_to_heap, encode_etf_v131,
};
use dreamvm_core_heap::grain_snap::{
    DREAM_GRAIN_SNAP_MAGIC, GrainSnapError, GrainSnapPackMode, SnapLane, pack_grain_snapshot_v1,
    restore_grain_snapshot_v1,
};
use dreamvm_core_heap::region::{HeapMut, RegionOwner, TurnRead};
use dreamvm_core_word::{AtomTable, NodeIdentityTable, RawWord};
use erly_symbols::Atom;
#[cfg(all(feature = "cluster", feature = "tokio"))]
use erly_symbols::NodeName;
use sha2::{Digest as _, Sha256};

use crate::grain_host::kernel::should_auto_compact_journal;
#[cfg(feature = "tokio")]
use crate::grain_host::mailbox::StartingCasts;
#[cfg(feature = "tokio")]
use crate::grain_host::slot_table::CastProbe;
#[cfg(all(feature = "cluster", feature = "tokio"))]
use crate::grain_host::slot_table::MoveQueue;
use crate::grain_host::slot_table::{
    CachePadded, ResidentHandle, RewriteSlotGuard, SLOT_SHARDS, SlotActivationClaim, SlotProbe,
    SlotWaiter,
};
use crate::grain_host::turn::{OwnedLiveEffectGuard, ReminderIds, snapshot_with_receipt};
use crate::grain_host::{
    GrainEnvelope, GrainHost, GrainKind, HotGrainSnapshot, LocalTurnMode, PassivationOutcome,
    ProvisionedActivation, ReminderDelivery, ReminderDispatch, ReplyResponder, WorkerPools,
    abort_envelope, activation_turn_mode, current_epoch_ms, current_monotonic_ms,
    defer_failed_snapshot, encode_grain_bytes, eviction_outcome, is_fence_error, is_idle, lock,
    mint_128_token, read_lock, wait_sync_reply_for, wait_sync_slot, write_lock,
};
use crate::oneshot::{self, OneshotReceiver, OneshotSender};
use crate::reentrant_bif::{box_async_task, unreachable_reentrant_bif_stub};

/// The first bytes of a grain ID that holds the ETF encoding of an Erlang ID: a zero tag
/// followed by the ETF version byte. A non-binary ID is stored this way, and so is a binary
/// ID that starts with these bytes, so a stored ID decodes back to the term it came from.
const ENCODED_ID_PREFIX: [u8; 2] = [0x00, 131];
const DEFAULT_CALL_TIMEOUT_MS: u64 = 5_000;
/// `ok`: the reply of a call whose handler returned `noreply`, and the recorded result of a
/// successful `persist`.
const REPLY_OK_ETF: &[u8] = b"\x83w\x02ok";
/// `{ok, false}` and `{ok, true}`: the recorded results of cancelling an absent and a stored
/// reminder.
const CANCEL_RESULTS_ETF: [&[u8]; 2] =
    [b"\x83h\x02w\x02okw\x05false", b"\x83h\x02w\x02okw\x04true"];
/// `{error, reply_too_large}`: the reply of a call whose own reply, or error reply, is too
/// large to store.
const REPLY_TOO_LARGE_ETF: &[u8] = b"\x83h\x02w\x05errorw\x0freply_too_large";
const DREAMVM_GRAIN_HOST_MODULE_BEAM: &[u8] =
    include_bytes!("../fixtures/__dreamvm_grain_host.beam");

// ============================================================================
// Per-VM BEAM Attachment Registry (`AtomTable` -> `(PidSlotDirectory, CodeServerView)`)
// ============================================================================

#[derive(Clone)]
pub(crate) struct BeamVmAttachment {
    pub atoms: Weak<AtomTable>,
    pub dir: Weak<PidSlotDirectory>,
    pub code_view: CodeServerView,
    pub nodes: Weak<NodeIdentityTable>,
    pub extensions: Weak<VmExtensions>,
    pub exit_watch: Arc<GrainExitWatch>,
    pub grain_host_load_mu: Arc<Mutex<Option<Weak<CodeServer>>>>,
}

impl BeamVmAttachment {
    fn is_live(&self) -> bool {
        self.atoms.strong_count() > 0
            && self.dir.strong_count() > 0
            && self.nodes.strong_count() > 0
    }
}

/// The grain host that a VM's process exits report to.
///
/// `live` counts grain processes, pending storage calls and caller cancellation tokens. While it is 0,
/// `on_process_exit` returns after one relaxed atomic load without touching any lock (zero
/// exit-path tax on non-grain workloads). Uses `RwLock`
/// so recreating a `GrainHost` on the same `AtomTable` re-attaches cleanly.
#[derive(Default)]
pub(crate) struct GrainExitWatch {
    live: AtomicUsize,
    host: RwLock<Weak<GrainHost>>,
}

impl GrainExitWatch {
    pub(crate) fn attach_host(&self, host: &Arc<GrainHost>) {
        *self.host.write().unwrap_or_else(PoisonError::into_inner) = Arc::downgrade(host);
    }

    pub(crate) fn inc_live(&self) {
        self.live.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn dec_live(&self) {
        let _ = self
            .live
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |cur| {
                Some(cur.saturating_sub(1))
            });
    }

    /// The VM's process `pid` has exited: retire the grain activation it ran, if any, so
    /// the mail it never ran is answered now, and free a storage call it never started.
    pub(crate) fn on_process_exit(&self, pid: RawWord) {
        if self.live.load(Ordering::Relaxed) == 0 {
            return;
        }
        let host = read_lock(&self.host).upgrade();
        if let Some(host) = host {
            if let Some(actor) = host.beam.actor_for_pid(pid) {
                host.retire_exited_beam_actor(&actor);
            }
            drop(host.beam.take_pending_io(pid, None));
            host.beam.cancel_tokens_for_caller(&host, pid.0);
        }
    }
}

fn exit_watch_for_atoms(atoms: &AtomTable) -> Option<Arc<GrainExitWatch>> {
    let key = core::ptr::from_ref(atoms) as usize;
    BEAM_VM_ATTACHMENTS
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&key)
        .map(|entry| Arc::clone(&entry.exit_watch))
}

static BEAM_VM_ATTACHMENTS: LazyLock<RwLock<HashMap<usize, BeamVmAttachment>>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));

/// Register a VM for its grain host to find, and return the watch its process exits report
/// to.
pub(crate) fn register_beam_vm_attachment(
    atoms: &Arc<AtomTable>,
    dir: &Arc<PidSlotDirectory>,
    code_view: CodeServerView,
    nodes: &Arc<NodeIdentityTable>,
    extensions: &Arc<VmExtensions>,
) -> Arc<GrainExitWatch> {
    let exit_watch = Arc::new(GrainExitWatch::default());
    let key = core::ptr::from_ref(atoms.as_ref()) as usize;
    prune_dead_vm_attachments();
    let replaced = BEAM_VM_ATTACHMENTS
        .write()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(
            key,
            BeamVmAttachment {
                atoms: Arc::downgrade(atoms),
                dir: Arc::downgrade(dir),
                code_view,
                nodes: Arc::downgrade(nodes),
                extensions: Arc::downgrade(extensions),
                exit_watch: Arc::clone(&exit_watch),
                grain_host_load_mu: Arc::new(Mutex::new(None)),
            },
        );
    drop(replaced);
    exit_watch
}

/// Forgets the attachment of a VM that is shutting down. The attachment holds the VM's
/// code server strongly, so leaving it would keep every table the code server owns (the
/// shared resource table, literals, ETS, persistent terms) alive after the VM stops.
pub(crate) fn unregister_beam_vm_attachment(atoms: &AtomTable) {
    let key = core::ptr::from_ref(atoms) as usize;
    let removed = BEAM_VM_ATTACHMENTS
        .write()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(&key);
    drop(removed);
}

pub(crate) fn isolate_grain_attachment(
    atoms: &AtomTable,
) -> Option<(Arc<AtomTable>, Arc<VmExtensions>)> {
    let key = core::ptr::from_ref(atoms) as usize;
    let attachments = read_lock(&BEAM_VM_ATTACHMENTS);
    let entry = attachments.get(&key)?;
    Some((entry.atoms.upgrade()?, entry.extensions.upgrade()?))
}

pub(crate) type BeamVmHandles = (
    Arc<AtomTable>,
    Arc<PidSlotDirectory>,
    CodeServerView,
    Arc<NodeIdentityTable>,
);

pub(crate) fn lookup_beam_vm_attachment(atoms: &AtomTable) -> Option<BeamVmHandles> {
    let key = core::ptr::from_ref(atoms) as usize;
    let map = BEAM_VM_ATTACHMENTS
        .read()
        .unwrap_or_else(PoisonError::into_inner);
    let entry = map.get(&key)?;
    if let (Some(atoms), Some(dir), Some(nodes)) = (
        entry.atoms.upgrade(),
        entry.dir.upgrade(),
        entry.nodes.upgrade(),
    ) {
        return Some((atoms, dir, entry.code_view.clone(), nodes));
    }
    drop(map);
    prune_dead_vm_attachments();
    None
}

/// Forget every VM that is gone. Its attachment still holds its code server.
fn prune_dead_vm_attachments() {
    let dead: Vec<BeamVmAttachment> = BEAM_VM_ATTACHMENTS
        .write()
        .unwrap_or_else(PoisonError::into_inner)
        .extract_if(|_, entry| !entry.is_live())
        .map(|(_, entry)| entry)
        .collect();
    // Freed unlocked: a code server's tables may run destructors.
    drop(dead);
}

/// Atomically ensure `__dreamvm_grain_host` is loaded (or enqueued once on the active
/// `CodeServer`) for the VM owning `atoms`. Returns `Some(true)` when already active,
/// `Some(false)` when staged and waiting for the coordinator to commit it, or `None` if no
/// VM attachment exists for `atoms`.
fn ensure_grain_host_loaded_for_atoms(atoms: &AtomTable) -> Option<bool> {
    let key = core::ptr::from_ref(atoms) as usize;
    let (code_view, load_mu) = {
        let map = BEAM_VM_ATTACHMENTS
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        let entry = map.get(&key)?;
        (
            entry.code_view.clone(),
            Arc::clone(&entry.grain_host_load_mu),
        )
    };
    let mod_atom = atoms.intern("__dreamvm_grain_host");
    if code_view.current().get_active(mod_atom).is_some() {
        return Some(true);
    }
    let mut guard = load_mu.lock().unwrap_or_else(PoisonError::into_inner);
    let cs = code_view.current();
    if cs.get_active(mod_atom).is_some() {
        *guard = None;
        return Some(true);
    }
    let already_enqueued = guard
        .as_ref()
        .and_then(Weak::upgrade)
        .is_some_and(|prev| Arc::ptr_eq(&prev, &cs));
    if !already_enqueued {
        cs.enqueue_binary_load(mod_atom, DREAMVM_GRAIN_HOST_MODULE_BEAM.to_vec());
        *guard = Some(Arc::downgrade(&cs));
    }
    Some(false)
}

// ============================================================================
// BEAM Grain Types, Resident Actor State, & `state_rev` Turn Stack
// ============================================================================

#[derive(Clone)]
pub(crate) struct BeamGrainType {
    pub module_name: String,
    pub options: GrainOptions,
    pub store: Arc<dyn GrainStorageAdapter>,
    /// Tells this registration of the type apart from any later one.
    pub registration: u64,
    /// What activations of this type run as. Registering the type again unchanged keeps it;
    /// any other registration replaces it, which retires the activations.
    pub runs_as: u64,
}

/// The wait of a BEAM process for one reply. Once [`Self::cancel`] returns, the reply is
/// either in the process's mailbox already or never sent.
#[derive(Default)]
struct CallerWait {
    settled: Arc<AtomicBool>,
    delivering: Mutex<()>,
}

impl CallerWait {
    fn is_cancelled(&self) -> bool {
        self.settled.load(Ordering::Acquire)
    }

    fn cancel(&self) {
        let _sending = lock(&self.delivering);
        self.settled.store(true, Ordering::Release);
    }

    fn cancelled_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.settled)
    }

    /// Keep cancellation behind a reply already being submitted to the mailbox.
    fn deliver(&self, send: impl FnOnce()) {
        let _sending = lock(&self.delivering);
        if !self.settled.swap(true, Ordering::AcqRel) {
            send();
        }
    }
}

enum PendingCaller {
    Beam {
        caller_pid: RawWord,
        reply_ref: Arc<DetachedTermSlab>,
        wait: Arc<CallerWait>,
        cancel_token: u64,
    },
    Host(ReplyResponder),
}

impl PendingCaller {
    /// Whether the caller stopped waiting, so nobody would read the reply.
    fn is_cancelled(&self) -> bool {
        match self {
            Self::Beam { wait, .. } => wait.is_cancelled(),
            Self::Host(reply) => reply.is_cancelled(),
        }
    }

    fn resolve_bytes(
        self,
        host: &GrainHost,
        atoms: &AtomTable,
        dir: &PidSlotDirectory,
        nodes: &NodeIdentityTable,
        res: Result<Vec<u8>, GrainError>,
    ) {
        match self {
            Self::Host(resp) => resp.resolve(res),
            Self::Beam {
                caller_pid,
                reply_ref,
                wait,
                cancel_token,
            } => {
                wait.deliver(|| {
                    let _ = deliver_reply_to_beam_caller(
                        host, atoms, dir, nodes, caller_pid, &reply_ref, &res,
                    );
                });
                // Until the reply is sent, a caller that gives up has to find its wait.
                host.beam.remove_cancel_token(cancel_token);
            }
        }
    }
}

struct PendingCallCancel {
    wait: Arc<CallerWait>,
    caller_pid: u64,
    /// The reply a worker thread waits for on the caller's behalf, answered when the caller
    /// stops waiting or the host shuts down.
    awaited: Option<ReplyResponder>,
    passivation: Option<(GrainKey, u64)>,
    #[cfg(feature = "tokio")]
    abort_handle: Option<tokio::task::AbortHandle>,
}

#[derive(Default)]
struct PendingCancelTable {
    by_token: HashMap<u64, PendingCallCancel>,
    by_caller: HashMap<u64, Vec<u64>>,
}

impl PendingCancelTable {
    fn remove(&mut self, token: u64) -> Option<PendingCallCancel> {
        let entry = self.by_token.remove(&token)?;
        if let Some(tokens) = self.by_caller.get_mut(&entry.caller_pid) {
            tokens.retain(|&id| id != token);
            if tokens.is_empty() {
                self.by_caller.remove(&entry.caller_pid);
            }
        }
        Some(entry)
    }
}

struct CancelTokenGuard {
    host: Arc<GrainHost>,
    token: u64,
}

impl Drop for CancelTokenGuard {
    fn drop(&mut self) {
        self.host.beam.remove_cancel_token(self.token);
    }
}

/// A BEAM caller that a worker thread answers. Dropped unanswered, as when no worker takes
/// the job, it answers with an error.
struct WorkerCaller {
    host: Arc<GrainHost>,
    caller: Option<PendingCaller>,
}

impl WorkerCaller {
    fn resolve(&mut self, res: Result<Vec<u8>, GrainError>) {
        if let Some(caller) = self.caller.take()
            && let Some((atoms, dir, _, nodes)) = self.host.beam.vm_handles()
        {
            caller.resolve_bytes(&self.host, &atoms, &dir, &nodes, res);
        }
    }
}

impl Drop for WorkerCaller {
    fn drop(&mut self) {
        self.resolve(Err(worker_failed()));
    }
}

/// Runs a job when dropped: on the worker that takes it, or at once where none does.
struct OnDrop(Option<Box<dyn FnOnce() + Send>>);

impl Drop for OnDrop {
    fn drop(&mut self) {
        if let Some(job) = self.0.take() {
            job();
        }
    }
}

fn worker_failed() -> GrainError {
    GrainError::HandoffFailed("grain storage worker failed".into())
}

enum BeamInboundKind {
    Call {
        chain_id: ChainId,
        request_id: Option<RequestId>,
        from_pid: Option<RawWord>,
        payload_etf: Vec<u8>,
        caller: Option<PendingCaller>,
    },
    Cast {
        chain_id: ChainId,
        payload_etf: Vec<u8>,
    },
    Reminder {
        chain_id: ChainId,
        delivery: ReminderDelivery,
        ack: Option<ReplyResponder>,
    },
    /// Merge the stored branches into the running main copy between turns. `activate`
    /// says whether the request may wake the grain if this activation hands it on, and
    /// `attempt` counts the merges that started over because a branch changed while it was
    /// folded.
    Merge {
        chain_id: ChainId,
        done: ReplyResponder,
        activate: bool,
        attempt: usize,
    },
}

/// How many times a merge starts over when a branch changes while it is folded.
const MERGE_ATTEMPTS: usize = 3;

/// A merge into the running main copy, from `__actor_begin_merge__` until
/// `__actor_finish_merge__` answers it.
struct LiveMerge {
    env_id: u64,
    chain_id: ChainId,
    done: ReplyResponder,
    activate: bool,
    attempt: usize,
    /// The main copy's state before the merge, restored if it fails.
    main_state: Option<Arc<DetachedTermSlab>>,
    /// The main copy's revision once the merge has finished.
    merged_rev: u64,
}

enum BeamTurnJournalMode {
    None,
    Cursor,
    ConcurrentLive {
        payload_etf: Vec<u8>,
        effects: Vec<Vec<u8>>,
    },
    MinorityBranch {
        branch_id: BranchId,
        payload_etf: Option<Vec<u8>>,
        effects: Vec<Vec<u8>>,
    },
}

struct BeamTurnFrame {
    env_id: u64,
    chain_id: ChainId,
    kind: JournalTurnKind,
    should_journal: bool,
    journal_req_id: Option<RequestId>,
    reminder_ids: ReminderIds,
    dedup_key: Option<DedupKey>,
    caller: Option<PendingCaller>,
    reminder_ack: Option<(ReminderDispatch, Option<ReplyResponder>)>,
    journal_mode: BeamTurnJournalMode,
    observed_rev: u64,
    snapshot_on_commit: bool,
    replay: TurnReplay,
    /// The state this turn restores if it fails, and the state revision it was taken at.
    undo_state: Option<Arc<DetachedTermSlab>>,
    undo_rev: u64,
    /// State writes this turn made since `undo_rev`.
    own_writes: u64,
    /// How many `effect/2` funs of this turn are running. The outermost effect is one journal
    /// boundary: the effects its fun performs run live and are neither journaled nor
    /// replayed. A turn nested in a fun that waits for a call records its own effects.
    effect_depth: u32,
}

/// How a turn frame runs its effects.
#[derive(Clone, Copy, PartialEq, Eq)]
enum TurnReplay {
    /// A live turn: every effect runs.
    Live,
    /// A committed journal turn: every effect returns its recorded result, and none runs.
    Committed,
    /// The interrupted last journal turn: recorded effects return their results, later
    /// effects run live and are journaled, and the turn commits when it finishes.
    Resumed,
}

/// The next effect of a turn that may be replaying recorded effects.
enum ReplayStep {
    Recorded(Vec<u8>),
    Live,
    /// A committed turn asked for more effects than it recorded.
    Diverged,
}

impl BeamActorCell {
    fn replay_step(&mut self) -> ReplayStep {
        // Once a replayed turn diverged, none of its later effects runs live, even when its
        // callback carries on past the divergence result it got.
        if self.replay_diverged.is_some() {
            return ReplayStep::Diverged;
        }
        let replay = match self.turn_stack.last() {
            _ if self.in_branch_replay => TurnReplay::Committed,
            Some(top) if top.effect_depth == 0 => top.replay,
            _ => TurnReplay::Live,
        };
        if replay == TurnReplay::Live {
            return ReplayStep::Live;
        }
        if let Some(bytes) = self.replay_effects.get(self.replay_idx) {
            self.replay_idx += 1;
            return ReplayStep::Recorded(bytes.clone());
        }
        if replay == TurnReplay::Committed {
            self.replay_diverged = Some(self.replay_turn_seq);
            return ReplayStep::Diverged;
        }
        ReplayStep::Live
    }

    /// Put a main copy's own state back in place of its branch state. When it fails the
    /// activation must stop.
    fn restore_main_state(&mut self) -> Result<(), GrainError> {
        if self.main_aside.is_some() {
            self.state_rev = self.next_state_rev()?;
            self.state = self.main_aside.take().and_then(|(_, main)| main);
        }
        Ok(())
    }

    /// The revision the next state write gets. Revisions never repeat, so a turn that read
    /// an older state always notices the write. An activation that runs out of them stops.
    fn next_state_rev(&self) -> Result<u64, GrainError> {
        self.state_rev
            .checked_add(1)
            .ok_or_else(|| GrainError::CorruptSnapshot("grain state revisions ran out".into()))
    }

    /// Replace the state from inside the running turn (`put_state/1`, `persist/1`).
    fn write_turn_state(&mut self, slab: Arc<DetachedTermSlab>) -> Result<(), GrainError> {
        let rev = self.next_state_rev()?;
        self.state = Some(slab);
        self.state_rev = rev;
        if let Some(top) = self.turn_stack.last_mut() {
            top.observed_rev = rev;
            top.own_writes += 1;
        }
        Ok(())
    }

    /// Install the state a finished turn returned.
    fn install_returned_state(
        &mut self,
        frame: &mut BeamTurnFrame,
        slab: Arc<DetachedTermSlab>,
    ) -> Result<(), GrainError> {
        self.state_rev = self.next_state_rev()?;
        self.state = Some(slab);
        frame.own_writes += 1;
        Ok(())
    }

    /// The running turn's state is stored from here on, so a later failure keeps it.
    fn keep_turn_state(&mut self) {
        let (state, rev) = (self.state.clone(), self.state_rev);
        if let Some(top) = self.turn_stack.last_mut() {
            top.undo_state = state;
            top.undo_rev = rev;
            top.own_writes = 0;
        }
    }

    /// Drop the state changes of a failed turn. When another turn has written the state
    /// since, the changes cannot be told apart and stay. When it fails the activation must
    /// stop.
    fn undo_failed_turn(&mut self, frame: &BeamTurnFrame) -> Result<(), GrainError> {
        if frame.own_writes > 0
            && frame.undo_rev.checked_add(frame.own_writes) == Some(self.state_rev)
        {
            self.state_rev = self.next_state_rev()?;
            self.state = frame.undo_state.clone();
        }
        Ok(())
    }

    /// A recorded effect result that no longer decodes cannot be returned to the replayed
    /// turn, so the turn diverged, even if its callback catches the error it then gets.
    fn mark_unreadable_recorded(&mut self) {
        self.replay_diverged.get_or_insert(self.replay_turn_seq);
    }

    /// A replayed turn that finishes with recorded effects unused diverged too.
    fn check_replay_effects_used(&mut self) {
        if self.replay_idx < self.replay_effects.len() && self.replay_diverged.is_none() {
            self.replay_diverged = Some(self.replay_turn_seq);
        }
    }
}

impl BeamActorCell {
    /// Whoever waits for the passivation request `done_token` or an earlier parked one.
    fn take_passivation_waiters(&mut self, done_token: u64) -> Vec<ReplyResponder> {
        let mut waiters = core::mem::take(&mut self.pending_force_passivate);
        waiters.extend(self.freeze_done_tokens.remove(&done_token));
        waiters
    }

    /// Whoever waits for any passivation of this activation, which is stopping.
    fn take_all_passivation_waiters(&mut self) -> Vec<ReplyResponder> {
        let mut waiters = core::mem::take(&mut self.pending_force_passivate);
        waiters.extend(core::mem::take(&mut self.freeze_done_tokens).into_values());
        waiters
    }
}

fn resolve_all(waiters: impl IntoIterator<Item = ReplyResponder>, res: &Result<(), GrainError>) {
    for waiter in waiters {
        waiter.resolve(res.clone().map(|()| Vec::new()));
    }
}

struct BeamActorCell {
    state: Option<Arc<DetachedTermSlab>>,
    state_rev: u64,
    /// A main copy's state while its node is in the minority, with the branch whose state
    /// its turns run on in `state`.
    main_aside: Option<(BranchId, Option<Arc<DetachedTermSlab>>)>,
    turn_stack: Vec<BeamTurnFrame>,
    /// Who waits for the turn that storage is starting or committing, which `turn_stack`
    /// does not hold. The process is suspended meanwhile, so there is at most one.
    storing: TurnWaiters,
    replay_effects: Vec<Vec<u8>>,
    replay_idx: usize,
    in_branch_replay: bool,
    /// Journal sequence of the turn that is replaying.
    replay_turn_seq: u64,
    /// The first replayed turn whose effects differ from the ones it recorded.
    replay_diverged: Option<u64>,
    boot_claimed: bool,
    ready: bool,
    /// Set once this activation stops serving: its boot failed, it was fenced or evicted,
    /// or it handed its grain to another node. Mail that reaches it afterwards gets this
    /// error instead of a turn.
    stopped_with: Option<GrainError>,
    boot_loaded: Option<LoadedGrainRecord>,
    /// The stored branches the running merge folds, as loaded, so its commit can check
    /// each is still stored as folded: the boot merge's, then each live merge's.
    merging: Vec<BranchRecord>,
    /// The live merge running now, if any.
    live_merge: Option<LiveMerge>,
    /// Admitted mail by envelope ID. IDs rise with admission, so iteration follows the
    /// order the mail was admitted in.
    envelopes: BTreeMap<u64, BeamInboundKind>,
    pre_ready_env_ids: Vec<(ChainId, u64)>,
    forwarding: ForwardingBuffer<GrainEnvelope>,
    freeze_done_tokens: HashMap<u64, ReplyResponder>,
    /// Forced passivation requests that found a turn running. They are answered once a
    /// passivation finishes or the activation stops.
    pending_force_passivate: Vec<ReplyResponder>,
    /// How much admitted mail waits with a live handoff. It still counts as queued here.
    handoff_mail: usize,
    /// Where a live handoff of this activation's grain stands.
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    handoff: HandoffStage,
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    handoff_tokens:
        HashMap<u64, tokio::sync::oneshot::Sender<Result<BeamFrozenHandoff, GrainError>>>,
}

/// Where a live handoff of an activation's grain to another node stands.
#[cfg(all(feature = "cluster", feature = "tokio"))]
#[derive(Clone, Copy, PartialEq, Eq)]
enum HandoffStage {
    None,
    /// Frozen until the target installs the grain or the handoff fails: the activation
    /// still owns its grain, though its process may have exited, and the mail that reaches
    /// it waits in its buffer for the outcome.
    InFlight,
    /// The handoff ended and the activation stopped. Calls that reach it are refused as
    /// never accepted, and casts are dispatched again.
    Ended,
}

#[cfg(all(feature = "cluster", feature = "tokio"))]
pub(crate) struct BeamFrozenHandoff {
    pub from_epoch: GrainEpoch,
    pub schema: u32,
    pub payload_kind: SnapshotPayloadKind,
    pub code_blake3_hash: [u8; 32],
    pub state_bytes: Vec<u8>,
    pub dedup_entries: Vec<DedupEntry>,
    pub last_turn_seq: u64,
    pub drained_envelopes: Vec<GrainEnvelope>,
}

pub(crate) struct BeamGrainActor {
    pub init_token: u64,
    pub pid: RawWord,
    pub key: GrainKey,
    pub epoch: GrainEpoch,
    pub module_name: String,
    pub options: GrainOptions,
    pub store: Arc<dyn GrainStorageAdapter>,
    pub is_stateless_worker: bool,
    /// The branch this activation started on in a minority partition.
    pub branch: Option<BranchId>,
    cell: Mutex<BeamActorCell>,
    cursor: Arc<Mutex<JournalReplayCursor>>,
    dedup_ring: Mutex<RequestDedupRing>,
    in_flight_dedup: Mutex<InFlightDedup<PendingCaller>>,
    deactivate_requested: AtomicBool,
    /// Set when a healed branch retires: every committed turn asks to passivate until one
    /// finds no accepted work left.
    retiring: AtomicBool,
    /// The next turn to end with no other running stores a snapshot: a turn asked for one,
    /// turns overlapped, the journal grew past its limit, or an earlier snapshot failed.
    snapshot_requested: AtomicBool,
    journal_records_since_snapshot: AtomicUsize,
    zombie_killed: AtomicBool,
    /// A storage call of the running turn was refused. See [`Self::take_refused_io`].
    refused_io: AtomicBool,
    turns_completed: AtomicU64,
    last_active_mono_ms: AtomicU64,
    /// [`BeamGrainType::runs_as`] of the type this activation started from.
    pub(crate) runs_as: u64,
    /// Set while a passivation request of the idle sweep waits for this activation.
    sweeping: AtomicBool,
    /// Counts this wake until the activation is ready or stops.
    boot_permit: Mutex<Option<OwnedActivationPermit>>,
    /// Tells the handoff that moved this grain here whether it started.
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    booted: Mutex<Option<BootSignal>>,
}

/// Reports whether a grain that moved here got ready to take mail.
#[cfg(all(feature = "cluster", feature = "tokio"))]
type BootSignal = tokio::sync::oneshot::Sender<Result<(), GrainError>>;

impl BeamGrainActor {
    pub(crate) fn is_idle_at(&self, now_mono_ms: u64) -> bool {
        let cell = self.cell.lock().unwrap_or_else(PoisonError::into_inner);
        let busy = !cell.turn_stack.is_empty()
            || cell.storing.caller.is_some()
            || cell.storing.ack.is_some();
        drop(cell);
        !busy
            && crate::grain_host::is_idle(
                self.options,
                self.last_active_mono_ms.load(Ordering::Acquire),
                now_mono_ms,
            )
    }

    /// Whether `cell` holds as many queued requests as this grain may have.
    fn is_full(&self, cell: &BeamActorCell) -> bool {
        cell.envelopes.len() + cell.forwarding.buffered_len() + cell.handoff_mail
            >= self.options.max_queued_requests.max(1)
    }

    /// Release what this activation holds while it starts, now that it is ready or stopped.
    fn end_boot(&self, outcome: &Result<(), GrainError>) {
        let permit = lock(&self.boot_permit).take();
        drop(permit);
        #[cfg(all(feature = "cluster", feature = "tokio"))]
        {
            let booted = lock(&self.booted).take();
            if let Some(booted) = booted {
                let _ = booted.send(outcome.clone());
            }
        }
        #[cfg(not(all(feature = "cluster", feature = "tokio")))]
        let _ = outcome;
    }

    /// Whether this activation still owns its grain, rather than having stopped or passed
    /// its mail on to a later activation. A passivation freeze still owns it: it buffers
    /// mail and then either resumes or hands the mail on.
    pub(crate) fn owns_grain(&self) -> bool {
        if self.zombie_killed.load(Ordering::Acquire) {
            return false;
        }
        let cell = self.cell.lock().unwrap_or_else(PoisonError::into_inner);
        cell.stopped_with.is_none() && cell.forwarding.stub_reply().is_none()
    }

    /// What a turn fails with when the VM refused to suspend its process for a storage
    /// call, as at the limit on nested native calls. The call raised and wrote nothing, so a
    /// handler that caught the exception must not commit as if it had.
    fn take_refused_io(&self, beam: &BeamGrainState) -> Option<GrainError> {
        let unstarted = beam.take_pending_io(self.pid, None).is_some();
        let refused = self.refused_io.swap(false, Ordering::AcqRel) || unstarted;
        refused
            .then(|| GrainError::HandoffFailed("the VM refused a storage call of the turn".into()))
    }

    /// Whether a handoff has asked the activation to freeze.
    #[cfg(all(test, feature = "cluster", feature = "tokio"))]
    pub(crate) fn is_freezing(&self) -> bool {
        lock(&self.cell).handoff == HandoffStage::InFlight
    }

    /// Whether a live handoff of this activation's grain is in flight: the activation keeps
    /// the grain, and its mail, until the handoff's outcome, even after its process exits.
    pub(crate) fn hands_off_now(&self) -> bool {
        #[cfg(all(feature = "cluster", feature = "tokio"))]
        {
            let cell = self.cell.lock().unwrap_or_else(PoisonError::into_inner);
            !self.zombie_killed.load(Ordering::Acquire)
                && cell.stopped_with.is_none()
                && cell.handoff == HandoffStage::InFlight
        }
        #[cfg(not(all(feature = "cluster", feature = "tokio")))]
        {
            false
        }
    }
}

/// A reserved PID whose process has not started, released if it never does.
struct ReservedPid {
    dir: Arc<PidSlotDirectory>,
    reserved: Option<(u16, RawWord, u32)>,
}

impl ReservedPid {
    fn new(dir: &Arc<PidSlotDirectory>) -> Result<Self, GrainError> {
        let reserved = dir
            .try_reserve_pid_round_robin()
            .ok_or_else(|| GrainError::HandoffFailed("process limit reached".into()))?;
        Ok(Self {
            dir: Arc::clone(dir),
            reserved: Some(reserved),
        })
    }
}

impl Drop for ReservedPid {
    fn drop(&mut self) {
        if let Some((_, pid, _)) = self.reserved {
            self.dir.release_pid(pid);
        }
    }
}

/// What a BEAM activation starts with besides its key and type.
struct BeamBoot {
    epoch: GrainEpoch,
    loaded: Option<LoadedGrainRecord>,
    /// Stored branches to merge before the activation is ready.
    merging: Vec<BranchRecord>,
    /// The branch to run on in a minority partition.
    branch: Option<BranchId>,
    permit: Option<OwnedActivationPermit>,
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    booted: Option<BootSignal>,
}

impl BeamBoot {
    const fn at(epoch: GrainEpoch) -> Self {
        Self {
            epoch,
            loaded: None,
            merging: Vec::new(),
            branch: None,
            permit: None,
            #[cfg(all(feature = "cluster", feature = "tokio"))]
            booted: None,
        }
    }
}

/// A registered BEAM activation whose process has not started. Dropped before
/// [`Self::start`], it is unregistered and frees its PID and permit.
pub(crate) struct PendingBeamActor<'a> {
    host: &'a GrainHost,
    actor: Arc<BeamGrainActor>,
    pid: ReservedPid,
}

impl Drop for PendingBeamActor<'_> {
    fn drop(&mut self) {
        if self.pid.reserved.is_some() {
            self.host.beam.unregister_actor(
                self.host,
                &self.actor,
                Ok(PassivationOutcome::Evicted {
                    epoch: self.actor.epoch,
                }),
            );
        }
    }
}

type BeamActorPidShard = CachePadded<Mutex<HashMap<u64, Arc<BeamGrainActor>>>>;

#[inline]
fn pid_shard_idx(pid_raw: u64) -> usize {
    ((pid_raw.wrapping_mul(0x9E37_79B9_7F4A_7C15)) >> 58) as usize & (SLOT_SHARDS - 1)
}

pub(crate) struct BeamGrainState {
    atoms_weak: Mutex<Option<Weak<AtomTable>>>,
    exit_watch: Mutex<Option<Arc<GrainExitWatch>>>,
    pub(crate) types: RwLock<HashMap<Atom, BeamGrainType>>,
    /// Read while a rewrite checks its type's registration and stores a grain, and written
    /// while a type is registered, so no registration lands between the two. Taken before
    /// `GrainHost::registering` and `types`.
    rewrite_commits: RwLock<()>,
    filesystem_stores: Mutex<HashMap<PathBuf, Weak<FsWalGrainStore>>>,
    worker_pools: WorkerPools<Arc<BeamGrainActor>>,
    #[cfg(feature = "tokio")]
    starting_casts: StartingCasts,
    actors_by_pid: Box<[BeamActorPidShard; SLOT_SHARDS]>,
    live_beam_grain_pids: AtomicUsize,
    actors_by_token: Mutex<HashMap<u64, Arc<BeamGrainActor>>>,
    pending_call_cancels: Mutex<PendingCancelTable>,
    /// Storage calls whose process has yet to suspend, by its PID. See [`suspend_for_io`].
    pending_io: Mutex<HashMap<u64, PendingIo>>,
}

impl BeamGrainState {
    pub(crate) fn new() -> Self {
        let shards: Vec<BeamActorPidShard> = (0..SLOT_SHARDS)
            .map(|_| CachePadded(Mutex::new(HashMap::new())))
            .collect();
        let actors_by_pid: Box<[BeamActorPidShard; SLOT_SHARDS]> = shards
            .into_boxed_slice()
            .try_into()
            .unwrap_or_else(|_| unreachable!("SLOT_SHARDS matches exact length"));
        Self {
            atoms_weak: Mutex::new(None),
            exit_watch: Mutex::new(None),
            types: RwLock::new(HashMap::new()),
            rewrite_commits: RwLock::new(()),
            filesystem_stores: Mutex::new(HashMap::new()),
            worker_pools: WorkerPools::default(),
            #[cfg(feature = "tokio")]
            starting_casts: StartingCasts::default(),
            actors_by_pid,
            live_beam_grain_pids: AtomicUsize::new(0),
            actors_by_token: Mutex::new(HashMap::new()),
            pending_call_cancels: Mutex::default(),
            pending_io: Mutex::new(HashMap::new()),
        }
    }

    fn with_exit_watch(&self, note: impl FnOnce(&GrainExitWatch)) {
        if let Some(watch) = lock(&self.exit_watch).as_ref() {
            note(watch);
        }
    }

    /// Keep `io` until process `pid` starts it, and return one it left unstarted.
    fn put_pending_io(&self, pid: RawWord, io: PendingIo) -> Option<PendingIo> {
        let unstarted = lock(&self.pending_io).insert(pid.0, io);
        if unstarted.is_none() {
            self.with_exit_watch(GrainExitWatch::inc_live);
        }
        unstarted
    }

    fn has_pending_io(&self, pid: RawWord, id: u64) -> bool {
        lock(&self.pending_io)
            .get(&pid.0)
            .is_some_and(|io| io.id == id)
    }

    /// Take the storage call process `pid` has not started: the one with `id`, or any. The
    /// caller drops it unlocked, as that may answer a grain's callers.
    fn take_pending_io(&self, pid: RawWord, id: Option<u64>) -> Option<PendingIo> {
        let taken = {
            let mut pending = lock(&self.pending_io);
            if id.is_some_and(|id| pending.get(&pid.0).is_none_or(|io| io.id != id)) {
                return None;
            }
            pending.remove(&pid.0)
        };
        if taken.is_some() {
            self.with_exit_watch(GrainExitWatch::dec_live);
        }
        taken
    }

    pub(crate) fn bind_atoms(&self, atoms: &Arc<AtomTable>) {
        *self
            .atoms_weak
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(Arc::downgrade(atoms));
        if let Some(watch) = exit_watch_for_atoms(atoms) {
            *self
                .exit_watch
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = Some(watch);
        }
    }

    fn attach_exit_watch(&self, host: &Arc<GrainHost>, atoms: &AtomTable) {
        if let Some(watch) = exit_watch_for_atoms(atoms) {
            watch.attach_host(host);
            *self
                .exit_watch
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = Some(watch);
        }
    }

    fn insert_actor_pid(&self, pid: RawWord, actor: Arc<BeamGrainActor>) {
        let shard = &self.actors_by_pid[pid_shard_idx(pid.0)].0;
        let was_absent = shard
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(pid.0, actor)
            .is_none();
        if was_absent {
            self.live_beam_grain_pids.fetch_add(1, Ordering::Relaxed);
            self.with_exit_watch(GrainExitWatch::inc_live);
        }
    }

    fn remove_actor_pid(&self, pid: RawWord) -> Option<Arc<BeamGrainActor>> {
        let shard = &self.actors_by_pid[pid_shard_idx(pid.0)].0;
        let removed = shard
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&pid.0);
        if removed.is_some() {
            let _ =
                self.live_beam_grain_pids
                    .try_update(Ordering::Relaxed, Ordering::Relaxed, |c| {
                        Some(c.saturating_sub(1))
                    });
            self.with_exit_watch(GrainExitWatch::dec_live);
        }
        removed
    }

    /// Stop every activation, answer its work with [`GrainError::GrainNotFound`] and return
    /// the PIDs. Each stays registered until it is stopped, so a process that exits first
    /// still has its work answered.
    fn stop_all_actors(&self, host: &GrainHost) -> Vec<RawWord> {
        // A worker is among the registered actors until it stops.
        drop(self.worker_pools.close_all());
        // Answering a caller may register or look up an activation, so nothing is locked.
        let actors = core::mem::take(&mut *lock(&self.actors_by_token));
        let vm = self.vm_handles();
        for actor in actors.values() {
            match &vm {
                Some((atoms, dir, _, nodes)) => {
                    let stopped = GrainError::GrainNotFound;
                    abort_beam_actor_as_zombie(host, actor, atoms, dir, nodes, &stopped);
                }
                None => self.unregister_actor(host, actor, Ok(PassivationOutcome::Shutdown)),
            }
        }
        actors.values().map(|actor| actor.pid).collect()
    }

    fn register_cancel_token(&self, token: u64, caller_pid: u64, mut entry: PendingCallCancel) {
        entry.caller_pid = caller_pid;
        let mut table = lock(&self.pending_call_cancels);
        self.with_exit_watch(GrainExitWatch::inc_live);
        let replaced = table.by_token.insert(token, entry);
        debug_assert!(replaced.is_none());
        if caller_pid != 0 {
            table.by_caller.entry(caller_pid).or_default().push(token);
        }
        drop(table);
        drop(replaced);
    }

    fn cancel_call_token(&self, host: &GrainHost, token: u64) {
        if let Some(entry) = self.take_cancel_token(token) {
            Self::cancel_pending_call(host, entry);
        }
    }

    fn cancel_pending_call(host: &GrainHost, entry: PendingCallCancel) {
        entry.wait.cancel();
        if let Some((key, id)) = entry.passivation {
            host.slots.unregister_passivation_waiter(&key, id);
        }
        if let Some(reply) = entry.awaited {
            reply.resolve(Err(GrainError::CallTimedOut));
        }
        #[cfg(feature = "tokio")]
        if let Some(handle) = entry.abort_handle {
            handle.abort();
        }
    }

    /// Answer every call a worker thread still waits on, as the host shuts down.
    pub(crate) fn release_awaited_calls(&self) {
        let awaited: Vec<_> = lock(&self.pending_call_cancels)
            .by_token
            .values_mut()
            .filter_map(|entry| entry.awaited.take())
            .collect();
        for reply in awaited {
            reply.resolve(Err(GrainError::GrainNotFound));
        }
    }

    fn take_cancel_token(&self, token: u64) -> Option<PendingCallCancel> {
        let entry = lock(&self.pending_call_cancels).remove(token);
        if entry.is_some() {
            self.with_exit_watch(GrainExitWatch::dec_live);
        }
        entry
    }

    fn remove_cancel_token(&self, token: u64) {
        if token != 0 {
            drop(self.take_cancel_token(token));
        }
    }

    fn cancel_tokens_for_caller(&self, host: &GrainHost, caller_pid: u64) {
        let entries = {
            let mut table = lock(&self.pending_call_cancels);
            table
                .by_caller
                .remove(&caller_pid)
                .unwrap_or_default()
                .into_iter()
                .filter_map(|token| table.by_token.remove(&token))
                .collect::<Vec<_>>()
        };
        for entry in entries {
            self.with_exit_watch(GrainExitWatch::dec_live);
            Self::cancel_pending_call(host, entry);
        }
    }

    pub(crate) fn vm_handles(&self) -> Option<BeamVmHandles> {
        let weak = self
            .atoms_weak
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()?;
        let atoms = weak.upgrade()?;
        lookup_beam_vm_attachment(&atoms)
    }

    /// Wait until `actor`'s process has exited, or fail at `deadline`. A callback the
    /// process is still running, as in a selective `receive`, keeps it alive past the
    /// eviction that unregistered it.
    pub(crate) fn wait_for_actor_exit(
        &self,
        actor: &BeamGrainActor,
        deadline: std::time::Instant,
    ) -> Result<(), GrainError> {
        let Some((_, dir, _, _)) = self.vm_handles() else {
            return Ok(());
        };
        while dir.is_alive(actor.pid) {
            if std::time::Instant::now() >= deadline {
                return Err(GrainError::CallTimedOut);
            }
            std::thread::sleep(Duration::from_micros(250));
        }
        Ok(())
    }

    /// Best-effort passivates each resident BEAM grain before `deadline` (a
    /// passivation error does not stop shutdown) and sends `evict_zombie` to its
    /// actor processes. An actor still alive after one shared `50 ms` window, or
    /// at `deadline` if that comes first, is killed.
    pub(crate) fn shutdown_all_actors(
        &self,
        host: &Arc<GrainHost>,
        core: &crate::core_host::homes::CoreNode,
        graceful: bool,
        deadline: std::time::Instant,
    ) {
        if graceful {
            let resident_keys: Vec<GrainKey> = host
                .slots
                .snapshot_residents()
                .into_iter()
                .filter_map(|(k, _, h)| match h {
                    ResidentHandle::Beam(_) => Some(k),
                    _ => None,
                })
                .collect();
            for key in resident_keys {
                if std::time::Instant::now() < deadline {
                    let attempt = deadline.min(instant_after(Duration::from_millis(500)));
                    let _ = host.passivate_grain_by(&key, attempt);
                }
            }
        }
        let pids = self.stop_all_actors(host);
        let grace = deadline.min(instant_after(Duration::from_millis(50)));
        for pid in &pids {
            while core.is_alive_raw(*pid) && std::time::Instant::now() < grace {
                std::thread::sleep(Duration::from_micros(250));
            }
            if core.is_alive_raw(*pid) {
                let _ = core.exit_raw(*pid, "kill");
            }
        }
    }

    pub(crate) fn clear_all_registrations(&self, host: &GrainHost) {
        self.stop_all_actors(host);
        let types = core::mem::take(&mut *write_lock(&self.types));
        drop(types);
        // Each holds the host.
        let unstarted: Vec<u64> = lock(&self.pending_io).keys().copied().collect();
        for pid in unstarted {
            drop(self.take_pending_io(RawWord(pid), None));
        }
        self.filesystem_stores
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }

    /// Wait until no activation is being published.
    pub(crate) fn wait_for_publications(&self) {
        drop(write_lock(&self.types));
    }

    pub(crate) fn get_type(&self, grain_type: &Atom) -> Option<BeamGrainType> {
        read_lock(&self.types).get(grain_type).cloned()
    }

    fn open_filesystem_store(&self, dir: &Path) -> Result<Arc<FsWalGrainStore>, StorageError> {
        fs::create_dir_all(dir).map_err(|err| StorageError::Io(err.to_string()))?;
        let dir = fs::canonicalize(dir).map_err(|err| StorageError::Io(err.to_string()))?;
        let mut stores = self
            .filesystem_stores
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(store) = stores.get(&dir).and_then(Weak::upgrade) {
            return Ok(store);
        }
        stores.retain(|_, store| store.strong_count() > 0);
        let store = Arc::new(FsWalGrainStore::open(&dir)?);
        stores.insert(dir, Arc::downgrade(&store));
        Ok(store)
    }

    pub(crate) fn types_len(&self) -> usize {
        read_lock(&self.types).len()
    }

    #[cfg(all(feature = "cluster", feature = "tokio"))]
    pub(crate) fn registered_type_stores(&self) -> Vec<(Atom, Arc<dyn GrainStorageAdapter>)> {
        read_lock(&self.types)
            .iter()
            .map(|(gt, t)| (gt.clone(), Arc::clone(&t.store)))
            .collect()
    }

    #[cfg(all(feature = "cluster", feature = "tokio"))]
    pub(crate) fn min_lease_ttl(&self) -> Option<Duration> {
        let map = read_lock(&self.types);
        let mut out: Option<Duration> = None;
        for t in map.values() {
            if let PartitionPolicy::Consistency { lease_ttl } = t.options.partition {
                out = Some(out.map_or(lease_ttl, |cur| cur.min(lease_ttl)));
            }
        }
        out
    }

    fn actor_for_pid(&self, pid: RawWord) -> Option<Arc<BeamGrainActor>> {
        if self.live_beam_grain_pids.load(Ordering::Relaxed) == 0 {
            return None;
        }
        self.actors_by_pid[pid_shard_idx(pid.0)]
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&pid.0)
            .cloned()
    }

    fn actor_for_token(&self, token: u64) -> Option<Arc<BeamGrainActor>> {
        self.actors_by_token
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&token)
            .cloned()
    }

    fn unregister_actor(
        &self,
        host: &GrainHost,
        actor: &BeamGrainActor,
        settlement: crate::grain_host::slot_table::PassivationResult,
    ) {
        actor.end_boot(&Err(GrainError::GrainNotFound));
        let _ = self.remove_actor_pid(actor.pid);
        self.actors_by_token
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&actor.init_token);
        let _ = host.slots.remove_resident_if(
            &actor.key,
            |_, h| match h {
                ResidentHandle::Beam(cur) => cur.init_token == actor.init_token,
                _ => false,
            },
            |_| settlement,
        );
    }

    pub(crate) fn push_hot_grain_snapshot(
        &self,
        actor: &BeamGrainActor,
        dir_opt: Option<&PidSlotDirectory>,
        out: &mut Vec<HotGrainSnapshot>,
    ) {
        let (mbox, execution_us, mem) = if let Some(dir) = dir_opt
            && let Some(slot) = dir.slot_for_pid(actor.pid)
        {
            let m = u64::from(
                slot.msg_queue_len
                    .load(Ordering::Acquire)
                    .saturating_add(slot.pending_signal_len()),
            );
            let execution_us = slot.wait_profile_snapshot(0).executing_ns / 1_000;
            let mem_b = slot
                .total_heap_words
                .load(Ordering::Acquire)
                .saturating_mul(8);
            (m, execution_us, mem_b)
        } else {
            (0, 0, 0)
        };
        out.push(HotGrainSnapshot {
            key: actor.key.clone(),
            kind: "beam",
            pid: Some(actor.pid),
            epoch: actor.epoch.as_u64(),
            mailbox_len: mbox,
            turns: actor.turns_completed.load(Ordering::Acquire),
            execution_us,
            // A process does not keep its reductions where another thread can read them.
            reductions: None,
            memory_bytes: mem,
        });
    }
}

// ============================================================================
// Canonical Key, ETF, & `DREAM_GRAIN_SNAP_V1` Helpers
// ============================================================================

fn module_code_hash(
    code_view: &CodeServerView,
    atoms: &AtomTable,
    mod_name: &str,
    schema: u32,
) -> [u8; 32] {
    let cs = code_view.current();
    let mut hasher = Sha256::new();
    hasher.update(b"DREAM_BEAM_GRAIN_CODE_V1:");
    hasher.update(mod_name.as_bytes());
    hasher.update(b":");
    hasher.update(schema.to_le_bytes());
    if let Some(ma) = atoms.lookup(mod_name)
        && let Some(m) = cs.get_active(ma)
    {
        hasher.update(m.md5);
        hasher.update((m.insns.len() as u64).to_le_bytes());
    }
    hasher.finalize().into()
}

fn encode_word_to_etf(
    env: &CoreBifEnv<'_, '_, '_>,
    nodes: &NodeIdentityTable,
    node_name: &str,
    creation: u32,
    word: RawWord,
) -> Result<Vec<u8>, BifErr> {
    let slab = DetachedTermSlab::from_heap(&env.ctx.heap, word).map_err(|_| BifErr::SystemLimit)?;
    encode_slab_to_etf(&slab, env.meta.atoms, nodes, node_name, creation)
        .map_err(|_| BifErr::BadArg)
}

fn encode_slab_to_etf(
    slab: &DetachedTermSlab,
    atoms: &AtomTable,
    nodes: &NodeIdentityTable,
    node_name: &str,
    creation: u32,
) -> Result<Vec<u8>, GrainError> {
    // The slab is self-contained (`SPACE_DETACHED` words plus its binary
    // table), so encode it in place instead of copying it back into a fresh
    // heap.
    let local_id = VmIdentity::new(atoms, node_name, creation);
    slab.with_turn_read(&[], |read, root| {
        encode_etf_v131(
            read,
            root.raw(),
            atoms,
            nodes,
            &local_id,
            EtfEncodeOpts::default(),
        )
    })
    .map_err(|e| GrainError::CorruptSnapshot(format!("ETF encode failed: {e:?}")))
}

fn decode_etf_into_bif<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    nodes: &NodeIdentityTable,
    node_name: &str,
    creation: u32,
    etf_bytes: &[u8],
) -> Result<RawWord, GrainError> {
    let local_id = VmIdentity::new(env.meta.atoms, node_name, creation);
    decode_etf_v131_to_heap(
        etf_bytes,
        &mut env.ctx.heap,
        env.meta.atoms,
        nodes,
        &local_id,
        None,
        EtfDecodeOpts::default(),
    )
    .map(|d| d.root)
    .map_err(|e| GrainError::CorruptSnapshot(format!("ETF decode failed: {e:?}")))
}

fn decode_etf_to_slab(
    etf_bytes: &[u8],
    atoms: &AtomTable,
    nodes: &NodeIdentityTable,
    node_name: &str,
    creation: u32,
) -> Result<DetachedTermSlab, GrainError> {
    let mut owner = RegionOwner::with_capacity(etf_bytes.len().max(64), 0);
    let local_id = VmIdentity::new(atoms, node_name, creation);
    let (dec_res, overflow) = owner
        .with_heap_mut(|heap| {
            decode_etf_v131_to_heap(
                etf_bytes,
                heap,
                atoms,
                nodes,
                &local_id,
                None,
                EtfDecodeOpts::default(),
            )
        })
        .ok_or_else(|| GrainError::CorruptSnapshot("ETF owner decode failed".into()))?;
    let mut root = dec_res
        .map_err(|e| GrainError::CorruptSnapshot(format!("ETF decode failed: {e:?}")))?
        .root;
    if overflow.is_some() {
        owner.collect_minor(core::slice::from_mut(&mut root), overflow.as_ref());
    }
    let (slab_res, _) = owner
        .with_heap_mut(|heap| DetachedTermSlab::from_heap(heap, root))
        .ok_or_else(|| GrainError::CorruptSnapshot("ETF slab detach failed".into()))?;
    slab_res.map_err(|_| GrainError::CorruptSnapshot("ETF slab copy failed".into()))
}

#[allow(clippy::too_many_arguments)]
fn pack_slab_snapshot_v1(
    slab: &DetachedTermSlab,
    schema: u32,
    code_hash: [u8; 32],
    mode: GrainSnapPackMode,
    atoms: &AtomTable,
    nodes: &NodeIdentityTable,
    node_name: &str,
    creation: u32,
) -> Result<(SnapshotPayloadKind, Vec<u8>), GrainError> {
    let mut owner = RegionOwner::with_capacity(slab.words.len().saturating_add(16), 0);
    let (copy_res, overflow) = owner
        .with_heap_mut(|heap| slab.copy_into_heap(heap))
        .ok_or_else(|| GrainError::CorruptSnapshot("snapshot owner materialize failed".into()))?;
    let mut root =
        copy_res.map_err(|_| GrainError::CorruptSnapshot("snapshot slab copy failed".into()))?;
    if overflow.is_some() {
        owner.collect_minor(core::slice::from_mut(&mut root), overflow.as_ref());
    }
    let local_id = VmIdentity::new(atoms, node_name, creation);
    let (bytes, has_fast) = pack_grain_snapshot_v1(
        &owner, None, root, schema, code_hash, mode, atoms, nodes, &local_id,
    )
    .map_err(|e| GrainError::CorruptSnapshot(e.to_string()))?;
    let kind = if has_fast {
        SnapshotPayloadKind::FastLaneAndEtf
    } else {
        SnapshotPayloadKind::PortableEtf
    };
    Ok((kind, bytes))
}

fn restore_snapshot_to_slab(
    host: &GrainHost,
    snap: &SnapshotRecord,
    expected_code_hash: [u8; 32],
    atoms: &AtomTable,
    nodes: &NodeIdentityTable,
    node_name: &str,
    creation: u32,
) -> Result<(u32, DetachedTermSlab), GrainError> {
    let uses_v1_container = snap.payload_kind == SnapshotPayloadKind::FastLaneAndEtf
        || snap.bytes.starts_with(&DREAM_GRAIN_SNAP_MAGIC);

    if uses_v1_container {
        let mut owner = RegionOwner::with_capacity((snap.bytes.len() / 4).max(64), 0);
        let local_id = VmIdentity::new(atoms, node_name, creation);
        let restored = restore_grain_snapshot_v1(
            &snap.bytes,
            &mut owner,
            expected_code_hash,
            atoms,
            nodes,
            &local_id,
            EtfDecodeOpts::default(),
        )
        .map_err(|e| match e {
            GrainSnapError::CorruptSnapshot(r) => GrainError::CorruptSnapshot(r.to_owned()),
            error @ GrainSnapError::EtfDecode(_) => GrainError::StateDecode {
                schema_version: snap.schema,
                detail: error.to_string(),
            },
            other => GrainError::CorruptSnapshot(other.to_string()),
        })?;
        let (slab_res, _) = owner
            .with_heap_mut(|heap| DetachedTermSlab::from_heap(heap, restored.root))
            .ok_or_else(|| GrainError::CorruptSnapshot("restored slab detach failed".into()))?;
        let slab = slab_res
            .map_err(|_| GrainError::CorruptSnapshot("restored slab copy failed".into()))?;
        match restored.lane {
            SnapLane::FastLane => host.record_fast_lane_restore(),
            SnapLane::PortableEtf => host.record_etf_fallback_restore(),
        }
        return Ok((restored.schema, slab));
    }

    let slab =
        decode_etf_to_slab(&snap.bytes, atoms, nodes, node_name, creation).map_err(|error| {
            GrainError::StateDecode {
                schema_version: snap.schema,
                detail: error.to_string(),
            }
        })?;
    host.record_etf_fallback_restore();
    Ok((snap.schema, slab))
}

#[inline]
fn read_bin_vec(env: &mut CoreBifEnv<'_, '_, '_>, raw: RawWord) -> Option<Vec<u8>> {
    env.as_aligned_bytes(raw).map(|b| b.to_vec())
}

#[inline]
fn tuple2(env: &CoreBifEnv<'_, '_, '_>, raw: RawWord) -> Option<[RawWord; 2]> {
    let &[a, b] = env.tuple_elements(raw)? else {
        return None;
    };
    Some([a, b])
}

#[inline]
fn tuple3(env: &CoreBifEnv<'_, '_, '_>, raw: RawWord) -> Option<[RawWord; 3]> {
    let &[a, b, c] = env.tuple_elements(raw)? else {
        return None;
    };
    Some([a, b, c])
}

fn collect_raw_list(env: &mut CoreBifEnv<'_, '_, '_>, list: RawWord) -> Option<Vec<RawWord>> {
    if list.is_nil() {
        return Some(Vec::new());
    }
    env.try_fold_list(list, Vec::new(), |mut acc, item| {
        acc.push(item);
        Ok::<_, ()>(acc)
    })
    .ok()
    .flatten()
}

pub(crate) fn encode_beam_grain_key(
    env: &mut CoreBifEnv<'_, '_, '_>,
    nodes: &NodeIdentityTable,
    node_name: &str,
    creation: u32,
    target_raw: RawWord,
) -> Result<GrainKey, BifErr> {
    let Some([type_w, id_w]) = tuple2(env, target_raw) else {
        return Err(BifErr::BadArg);
    };
    let Some(type_str) = env.atom_str(type_w) else {
        return Err(BifErr::BadArg);
    };
    let type_atom = Atom::from_utf8(type_str.as_bytes()).map_err(|_| BifErr::BadArg)?;
    if let Some(bin_bytes) = read_bin_vec(env, id_w)
        && !bin_bytes.starts_with(&ENCODED_ID_PREFIX)
    {
        return Ok(GrainKey::new(type_atom, bin_bytes));
    }
    let etf = encode_word_to_etf(env, nodes, node_name, creation, id_w)?;
    let mut prefixed = Vec::with_capacity(1 + etf.len());
    prefixed.push(0x00);
    prefixed.extend_from_slice(&etf);
    Ok(GrainKey::new(type_atom, prefixed))
}

pub(crate) fn decode_grain_id_to_bif<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    nodes: &NodeIdentityTable,
    node_name: &str,
    creation: u32,
    id_bytes: &[u8],
) -> Result<RawWord, BifErr> {
    if id_bytes.starts_with(&ENCODED_ID_PREFIX) {
        return decode_etf_into_bif(env, nodes, node_name, creation, &id_bytes[1..])
            .map_err(|_| BifErr::BadArg);
    }
    env.alloc_bytes(id_bytes)
}

fn alloc_u128_on_bif<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    val: u128,
) -> Result<RawWord, BifErr> {
    let (lo, hi) = (val as u64, (val >> 64) as u64);
    if hi == 0 {
        return Ok(env.alloc_u64(lo));
    }
    env.alloc_bigint_from_limbs(false, &[lo, hi])
}

fn parse_u128_from_bif(env: &mut CoreBifEnv<'_, '_, '_>, raw: RawWord) -> Option<u128> {
    if let Some(n) = env.as_u64(raw) {
        return Some(u128::from(n));
    }
    if let Some(b) = env.as_aligned_bytes(raw)
        && let Ok(arr) = <[u8; 16]>::try_from(&*b)
    {
        return Some(u128::from_be_bytes(arr));
    }
    match env.as_integer_sign_magnitude(raw)? {
        (false, limbs) if limbs.len() <= 2 => Some(
            limbs
                .iter()
                .rev()
                .fold(0, |acc, &limb| (acc << 64) | u128::from(limb)),
        ),
        _ => None,
    }
}

pub(crate) fn alloc_grain_error_term<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    err: &GrainError,
) -> Result<RawWord, BifErr> {
    let err_atom = env.intern_atom("error")?;
    let reason = match err {
        GrainError::UnregisteredGrainType { grain_type } => {
            let tag = env.intern_atom("unregistered_grain_type")?;
            let grain_type = env.intern_atom(grain_type.as_str())?;
            env.alloc_tuple(&[tag, grain_type])?
        }
        GrainError::RegistrationKindMismatch {
            grain_type,
            registered,
            requested,
        } => {
            let tag = env.intern_atom("registration_kind_mismatch")?;
            let grain_type = env.intern_atom(grain_type.as_str())?;
            let registered = env.alloc_bytes(registered.as_bytes())?;
            let requested = env.alloc_bytes(requested.as_bytes())?;
            env.alloc_tuple(&[tag, grain_type, registered, requested])?
        }
        GrainError::StateDecode {
            schema_version,
            detail,
        } => {
            let tag = env.intern_atom("state_decode")?;
            let schema = env.alloc_u64(u64::from(*schema_version));
            let detail = env.alloc_bytes(detail.as_bytes())?;
            env.alloc_tuple(&[tag, schema, detail])?
        }
        GrainError::GrainNotFound => env.intern_atom("grain_not_found")?,
        GrainError::MinorityPartition => env.intern_atom("minority_partition")?,
        GrainError::NestedInEffect => env.intern_atom("nested_in_effect")?,
        GrainError::LeaseExpired => env.intern_atom("lease_expired")?,
        GrainError::MissingMergeHandler => env.intern_atom("missing_merge_handler")?,
        GrainError::ActivationQueueFull => env.intern_atom("activation_queue_full")?,
        GrainError::StaleEpoch(s) => {
            let tag = env.intern_atom("stale_epoch")?;
            let a = env.alloc_u64(s.attempted_epoch);
            let c = env.alloc_u64(s.current_epoch);
            env.alloc_tuple(&[tag, a, c])?
        }
        GrainError::ReentrantStateConflict {
            start_rev,
            current_rev,
        } => {
            let tag = env.intern_atom("reentrant_state_conflict")?;
            let s = env.alloc_u64(*start_rev);
            let c = env.alloc_u64(*current_rev);
            env.alloc_tuple(&[tag, s, c])?
        }
        GrainError::NewerSchema { stored, code } => {
            let tag = env.intern_atom("newer_schema")?;
            let s = env.alloc_i64(i64::from(*stored));
            let c = env.alloc_i64(i64::from(*code));
            env.alloc_tuple(&[tag, s, c])?
        }
        GrainError::MissingUpcast {
            from_schema,
            target_schema,
        } => {
            let tag = env.intern_atom("missing_upcast")?;
            let f = env.alloc_i64(i64::from(*from_schema));
            let t = env.alloc_i64(i64::from(*target_schema));
            env.alloc_tuple(&[tag, f, t])?
        }
        GrainError::MissingJournalUpcast {
            from_schema,
            target_schema,
        } => {
            let tag = env.intern_atom("missing_journal_upcast")?;
            let f = env.alloc_i64(i64::from(*from_schema));
            let t = env.alloc_i64(i64::from(*target_schema));
            env.alloc_tuple(&[tag, f, t])?
        }
        GrainError::CorruptSnapshot(detail) => {
            let tag = env.intern_atom("corrupt_snapshot")?;
            let msg = env.alloc_bytes(detail.as_bytes())?;
            env.alloc_tuple(&[tag, msg])?
        }
        GrainError::Storage(se) => {
            let tag = env.intern_atom("storage_error")?;
            let msg = env.alloc_bytes(se.to_string().as_bytes())?;
            env.alloc_tuple(&[tag, msg])?
        }
        GrainError::ReminderNotFound(id) => {
            let tag = env.intern_atom("reminder_not_found")?;
            let id_w = alloc_u128_on_bif(env, id.as_u128())?;
            env.alloc_tuple(&[tag, id_w])?
        }
        GrainError::CallTimedOut => env.intern_atom("timeout")?,
        GrainError::PassivationRefused => env.intern_atom("passivation_refused")?,
        GrainError::HandoffFailed(msg) => {
            let tag = env.intern_atom("handoff_failed")?;
            let bin = env.alloc_bytes(msg.as_bytes())?;
            env.alloc_tuple(&[tag, bin])?
        }
        GrainError::InvalidKey(msg) => {
            let tag = env.intern_atom("invalid_key")?;
            let bin = env.alloc_bytes(msg.as_bytes())?;
            env.alloc_tuple(&[tag, bin])?
        }
        GrainError::ReconcileRefused(why) => {
            let tag = env.intern_atom("reconcile_refused")?;
            let why = env.intern_atom(reconcile_refusal_atom(*why))?;
            env.alloc_tuple(&[tag, why])?
        }
        GrainError::ReplayDiverged { turn_seq } => {
            let tag = env.intern_atom("replay_diverged")?;
            let seq = env.alloc_u64(*turn_seq);
            env.alloc_tuple(&[tag, seq])?
        }
        GrainError::StoreMismatch { grain_type, node } => {
            let tag = env.intern_atom("store_mismatch")?;
            let grain_type = env.intern_atom(grain_type.as_str())?;
            let node = env.intern_atom(node.as_str())?;
            env.alloc_tuple(&[tag, grain_type, node])?
        }
    };
    env.alloc_tuple(&[err_atom, reason])
}

/// Send `payload` to `pid`; `false` when the process no longer exists.
fn deliver_detached_to_pid(dir: &PidSlotDirectory, pid: RawWord, payload: DetachedTerm) -> bool {
    dir.send_signal(
        pid,
        SignalEnvelope::Message {
            from: RawWord::nil(),
            payload,
        },
    )
}

/// Tell the actor at `pid` that envelope `env_id` waits for it; `false` when its process
/// no longer exists.
fn deliver_env_signal_to_actor(
    atoms: &AtomTable,
    dir: &PidSlotDirectory,
    pid: RawWord,
    chain_id: ChainId,
    env_id: u64,
) -> bool {
    let signal = build_detached(32, |heap| {
        let tag = RawWord::atom(atoms.intern("$dreamvm_grain_env"));
        let cid_w =
            dreamvm_core_heap::binary::alloc_binary_raw(heap, &chain_id.as_u128().to_le_bytes());
        let eid_w = from_u64(heap, env_id);
        heap.alloc_tuple(&[tag, cid_w, eid_w])
    });
    deliver_detached_to_pid(dir, pid, signal)
}

/// Build a message or argument term outside any process.
fn build_detached(words: usize, build: impl FnOnce(&mut HeapMut<'_>) -> RawWord) -> DetachedTerm {
    let mut owner = RegionOwner::with_capacity(words, 0);
    let root = build_on_owner(&mut owner, build);
    DetachedTerm::from_owner(&mut owner, root)
}

fn build_on_owner(
    owner: &mut RegionOwner,
    build: impl FnOnce(&mut HeapMut<'_>) -> RawWord,
) -> RawWord {
    let (mut root, overflow) = owner
        .with_heap_mut(build)
        .expect("a detached region keeps its old space consistent");
    if overflow.is_some() {
        owner.collect_minor(core::slice::from_mut(&mut root), overflow.as_ref());
    }
    root
}

/// Storage work that a process starts once the VM has suspended it.
struct PendingIo {
    id: u64,
    start: Box<dyn FnOnce() -> OneshotReceiver<DetachedTerm> + Send>,
}

macro_rules! suspending_bifs {
    ($($function:literal / $arity:literal),* $(,)?) => {$(
        inventory::submit! {
            CoreBifParksCaller {
                module: "__dreamvm_host",
                function: $function,
                arity: $arity,
            }
        }
    )*};
}

// Every function that calls `suspend_for_io` or `refuse_unrecordable`: only the synchronized
// call path knows whether the process can suspend.
suspending_bifs! {
    "__bif_pre_outbound_call__" / 0,
    "__bif_dispatch_cast__" / 2,
    "__bif_persist__" / 1,
    "__bif_try_replay_effect__" / 1,
    "__bif_record_effect__" / 1,
    "__bif_schedule_reminder__" / 3,
    "__bif_cancel_reminder__" / 1,
    "__bif_rewrite_page__" / 2,
    "__bif_rewrite_commit_item__" / 3,
    "__actor_finish_merge__" / 2,
    "__actor_finish_replay_turn__" / 4,
    "__actor_begin_turn__" / 2,
    "__actor_commit_turn__" / 5,
    "__actor_finalize_passivate__" / 4,
}

/// Suspend the calling process until `job`, run off the scheduler, answers its [`IoReply`].
/// The BIF's caller gets the answer as the BIF's result.
///
/// A process nested too deep to suspend gets `system_limit`, and the job is dropped. Otherwise
/// the host keeps the job for that process alone. Should the VM still refuse the suspension,
/// the job is dropped with the process, at its next storage call, or when its turn ends.
fn suspend_for_io<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    host: &Arc<GrainHost>,
    job: impl FnOnce(IoReply) + Send + 'static,
) -> BifRet<'call> {
    suspend_for_io_on(env, host, job, |host, job| host.spawn_blocking_io(job))
}

/// [`suspend_for_io`] with the job started by `spawn`.
fn suspend_for_io_on<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    host: &Arc<GrainHost>,
    job: impl FnOnce(IoReply) + Send + 'static,
    spawn: fn(&GrainHost, Box<dyn FnOnce() + Send>),
) -> BifRet<'call> {
    let caller_pid = env.meta.self_pid;
    let note_refused = || {
        if let Some(actor) = host.beam.actor_for_pid(caller_pid) {
            actor.refused_io.store(true, Ordering::Release);
        }
    };
    if !env.can_suspend_reentrant() {
        note_refused();
        return BifRet::err(BifErr::SystemLimit);
    }
    let id = host.next_seq();
    let host_start = Arc::clone(host);
    let start = Box::new(move || {
        let (answer, answered) = oneshot::channel();
        let io = IoReply {
            host: Arc::clone(&host_start),
            caller_pid,
            answer: Some(answer),
        };
        spawn(&host_start, Box::new(move || job(io)));
        answered
    });
    // The exit of this process frees the job even if no grain process ever started here.
    host.beam.attach_exit_watch(host, env.meta.atoms);
    let unstarted = host
        .beam
        .put_pending_io(caller_pid, PendingIo { id, start });
    if unstarted.is_some() {
        note_refused();
    }
    drop(unstarted);
    let id = env.alloc_u64(id);
    trap_to("__dreamvm_host", "__await_io__", &[id])
}

/// Refuse to run a live effect of `actor`'s turn whose result its process, nested too deep to
/// suspend, could not journal afterwards.
fn refuse_unrecordable<'call>(
    env: &CoreBifEnv<'_, 'call, '_>,
    actor: &BeamGrainActor,
) -> Option<BifRet<'call>> {
    if env.can_suspend_reentrant() || !record_live_effect_needs_io(actor) {
        return None;
    }
    actor.refused_io.store(true, Ordering::Release);
    Some(BifRet::err(BifErr::SystemLimit))
}

/// `'__dreamvm_host':'__await_io__'(Id)`: start the storage call `Id` that [`suspend_for_io`]
/// left for this process, and return its answer. Any other ID or process gets `badarg`.
///
/// stability: internal
fn start_await_io<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
    caller: RawWord,
    _dylib_gen: u32,
    _dev_entry_id: u64,
) -> Result<ReentrantStartOutcome, ReentrantStartErr> {
    let host = GrainHost::for_atoms(env.meta.atoms);
    let pending = args
        .first()
        .and_then(|id| env.as_u64(id.raw(BIF_RAW)))
        .zip(host)
        .filter(|(id, host)| host.beam.has_pending_io(caller, *id));
    let (id, host) = pending.ok_or(ReentrantStartErr::Fast(BifErr::BadArg))?;
    // The VM can still refuse the suspension, so the job stays with the host until it runs.
    let task = box_async_task(move |_| {
        let answered = host
            .beam
            .take_pending_io(caller, Some(id))
            .map(|io| (io.start)());
        Box::pin(async move {
            if let Some(answered) = answered
                && let Ok(answer) = answered.await
            {
                return AsyncFunOutcome::Returned(answer);
            }
            // Unanswered only once the host or the VM has stopped, and this process with it.
            core::future::pending().await
        })
    });
    Ok(ReentrantStartOutcome::Parked(task))
}

inventory::submit! {
    CoreBifContinuation {
        module: "__dreamvm_host",
        function: "__await_io__",
        arity: 1,
    }
}

inventory::submit! {
    CoreBifRegistration {
        module: "__dreamvm_host",
        function: "__await_io__",
        arity: 1,
        base_cost: 1,
        capability: None,
        is_public: true,
        wants_process: true,
        func: unreachable_reentrant_bif_stub,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: module_path!(),
        reentrant: Some(ReentrantBifEntry {
            schedule: ReentrantBifSchedule::Async,
            start: start_await_io,
            error_info_module: None,
            dev_entry_id: 0,
        }),
    }
}

/// The answer a process suspended by [`suspend_for_io`] waits for.
///
/// Dropping it unanswered means the worker failed or refused the job, so the outcome of its
/// write is unknown: a grain activation stops, and any other process gets an error. An
/// answer to a process that has exited is discarded.
struct IoReply {
    host: Arc<GrainHost>,
    caller_pid: RawWord,
    answer: Option<OneshotSender<DetachedTerm>>,
}

impl IoReply {
    /// Answer with the result `build` makes, or its error as `{error, Reason}`.
    fn deliver(
        self,
        atoms: &AtomTable,
        build: impl FnOnce(&mut HeapMut<'_>) -> Result<RawWord, GrainError>,
    ) {
        let mut owner = RegionOwner::with_capacity(64, 0);
        let result = build_on_owner(&mut owner, |heap| {
            build(heap).unwrap_or_else(|err| alloc_error_on_heap_mut(heap, atoms, &err))
        });
        self.deliver_owned(owner, result);
    }

    /// Answer with `result`, which `owner` holds.
    fn deliver_owned(mut self, mut owner: RegionOwner, result: RawWord) {
        let result = DetachedTerm::from_owner(&mut owner, result);
        if let Some(answer) = self.answer.take() {
            let _ = answer.send(result);
        }
    }

    fn deliver_atom(self, atoms: &AtomTable, result: &str) {
        self.deliver(atoms, |_| Ok(RawWord::atom(atoms.intern(result))));
    }

    fn deliver_zombie_killed(self, atoms: &AtomTable, err: &GrainError) {
        self.deliver(atoms, |heap| {
            let z = RawWord::atom(atoms.intern("zombie_killed"));
            let e = alloc_error_on_heap_mut(heap, atoms, err);
            Ok(heap.alloc_tuple(&[z, e]))
        });
    }
}

impl Drop for IoReply {
    fn drop(&mut self) {
        let Some(answer) = self.answer.take() else {
            return;
        };
        let Some((atoms, dir, _, nodes)) = self.host.beam.vm_handles() else {
            return;
        };
        let reply = Self {
            host: Arc::clone(&self.host),
            caller_pid: self.caller_pid,
            answer: Some(answer),
        };
        let err = worker_failed();
        match self.host.beam.actor_for_pid(self.caller_pid) {
            Some(actor) => {
                abort_beam_actor_as_zombie(&self.host, &actor, &atoms, &dir, &nodes, &err);
                reply.deliver_zombie_killed(&atoms, &err);
            }
            None => reply.deliver(&atoms, |_| Err(err)),
        }
    }
}

fn record_live_effect_needs_io(actor: &BeamGrainActor) -> bool {
    actor.store.is_blocking_io() && journals_effects_now(actor)
}

/// Whether the running turn writes each effect to the journal as it completes, rather than
/// with its commit or not at all.
fn journals_effects_now(actor: &BeamGrainActor) -> bool {
    if actor.options.durability != DurabilityMode::Journal {
        return false;
    }
    let cell = actor.cell.lock().unwrap_or_else(PoisonError::into_inner);
    cell.turn_stack.last().is_some_and(|top| {
        top.effect_depth == 0
            && top.should_journal
            && matches!(top.journal_mode, BeamTurnJournalMode::Cursor)
    })
}

fn encode_owner_word_to_etf(
    owner: &RegionOwner,
    word: RawWord,
    atoms: &AtomTable,
    nodes: &NodeIdentityTable,
    node_name: &str,
    creation: u32,
) -> Result<Vec<u8>, GrainError> {
    let vm = VmIdentity::new(atoms, node_name, creation);
    let read = TurnRead::new(
        [
            &owner.young[..owner.young_top],
            &owner.old[..owner.old_top],
            &owner.lit,
            &[],
        ],
        &owner.bins,
    );
    encode_etf_v131(&read, word, atoms, nodes, &vm, EtfEncodeOpts::default())
        .map_err(|e| GrainError::CorruptSnapshot(format!("ETF encode failed: {e:?}")))
}

/// Signal admitted envelope `env_id` to `actor`, whose cell lock the caller has released.
/// When its process has exited, the envelope never runs: it is taken back and answered
/// with [`GrainError::GrainNotFound`] at once, so its caller routes it again. This covers
/// an envelope admitted after the process exited but before its exit retired the
/// activation.
fn signal_or_withdraw(
    host: &GrainHost,
    atoms: &AtomTable,
    dir: &PidSlotDirectory,
    nodes: &NodeIdentityTable,
    actor: &BeamGrainActor,
    chain_id: ChainId,
    env_id: u64,
) {
    if deliver_env_signal_to_actor(atoms, dir, actor.pid, chain_id, env_id) {
        return;
    }
    let withdrawn = actor
        .cell
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .envelopes
        .remove(&env_id);
    if let Some(inbound) = withdrawn {
        fail_inbound(host, atoms, dir, nodes, inbound, GrainError::GrainNotFound);
    }
}

/// Signal admitted envelope `env_id` to the actor. A merge gets its own message, which
/// only the actor's top-level receive takes, so it runs between turns and never inside a
/// turn that waits on an outbound call.
fn signal_admitted(
    atoms: &AtomTable,
    dir: &PidSlotDirectory,
    pid: RawWord,
    cell: &BeamActorCell,
    chain_id: ChainId,
    env_id: u64,
) {
    if !matches!(
        cell.envelopes.get(&env_id),
        Some(BeamInboundKind::Merge { .. })
    ) {
        deliver_env_signal_to_actor(atoms, dir, pid, chain_id, env_id);
        return;
    }
    let signal = build_detached(8, |heap| {
        let tag = RawWord::atom(atoms.intern("$dreamvm_grain_merge"));
        let eid_w = from_u64(heap, env_id);
        heap.alloc_tuple(&[tag, eid_w])
    });
    deliver_detached_to_pid(dir, pid, signal);
}

/// Send a control message to the actor at `pid`; `false` when its process no longer exists.
fn send_ctrl_to_actor(
    atoms: &AtomTable,
    dir: &PidSlotDirectory,
    pid: RawWord,
    ctrl_det: DetachedTerm,
) -> bool {
    let mut owner = RegionOwner::with_capacity(32, 0);
    let ctrl_w = ctrl_det.materialize_into(&mut owner);
    let tag = RawWord::atom(atoms.intern("$dreamvm_grain_ctrl"));
    owner.reserve_young(4);
    let tup = owner
        .try_alloc_tuple(&[tag, ctrl_w])
        .expect("ctrl tuple fits");
    let det = DetachedTerm::from_owner(&mut owner, tup);
    deliver_detached_to_pid(dir, pid, det)
}

fn deliver_reply_to_beam_caller(
    host: &GrainHost,
    atoms: &AtomTable,
    dir: &PidSlotDirectory,
    nodes: &NodeIdentityTable,
    caller_pid: RawWord,
    reply_ref: &DetachedTermSlab,
    outcome: &Result<Vec<u8>, GrainError>,
) -> Result<(), GrainError> {
    deliver_reply_to_beam_caller_with_node(
        &host.node_name_str(),
        host.local_creation(),
        atoms,
        dir,
        nodes,
        caller_pid,
        reply_ref,
        outcome,
    )
}

#[allow(clippy::too_many_arguments)]
fn deliver_reply_to_beam_caller_with_node(
    node_name: &str,
    creation: u32,
    atoms: &AtomTable,
    dir: &PidSlotDirectory,
    nodes: &NodeIdentityTable,
    caller_pid: RawWord,
    reply_ref: &DetachedTermSlab,
    outcome: &Result<Vec<u8>, GrainError>,
) -> Result<(), GrainError> {
    let approx = outcome.as_ref().map_or(32, |b| b.len().saturating_add(32));
    let mut owner = RegionOwner::with_capacity(approx + reply_ref.words.len() + 32, 0);
    let local_id = VmIdentity::new(atoms, node_name, creation);

    let (msg_res, overflow) = owner
        .with_heap_mut(|heap| -> Result<RawWord, GrainError> {
            let ref_w = reply_ref
                .copy_into_heap(heap)
                .map_err(|_| GrainError::HandoffFailed("reply_ref copy failed".into()))?;
            let val_w = match outcome {
                Ok(bytes) => {
                    decode_etf_v131_to_heap(
                        bytes,
                        heap,
                        atoms,
                        nodes,
                        &local_id,
                        None,
                        EtfDecodeOpts::default(),
                    )
                    .map_err(|e| GrainError::CorruptSnapshot(format!("reply ETF decode: {e:?}")))?
                    .root
                }
                Err(err) => alloc_error_on_heap_mut(heap, atoms, err),
            };
            let tag = RawWord::atom(atoms.intern("$dreamvm_grain_reply"));
            Ok(heap.alloc_tuple(&[tag, ref_w, val_w]))
        })
        .ok_or_else(|| GrainError::HandoffFailed("reply owner failed".into()))?;
    let mut msg_w = msg_res?;
    if overflow.is_some() {
        owner.collect_minor(core::slice::from_mut(&mut msg_w), overflow.as_ref());
    }
    let det = DetachedTerm::from_owner(&mut owner, msg_w);
    deliver_detached_to_pid(dir, caller_pid, det);
    Ok(())
}

fn alloc_error_on_heap_mut(heap: &mut HeapMut<'_>, atoms: &AtomTable, err: &GrainError) -> RawWord {
    let err_atom = RawWord::atom(atoms.intern("error"));
    let reason = match err {
        GrainError::UnregisteredGrainType { grain_type } => {
            let tag = RawWord::atom(atoms.intern("unregistered_grain_type"));
            let grain_type = RawWord::atom(atoms.intern(grain_type.as_str()));
            heap.alloc_tuple(&[tag, grain_type])
        }
        GrainError::RegistrationKindMismatch {
            grain_type,
            registered,
            requested,
        } => {
            let tag = RawWord::atom(atoms.intern("registration_kind_mismatch"));
            let grain_type = RawWord::atom(atoms.intern(grain_type.as_str()));
            let registered =
                dreamvm_core_heap::binary::alloc_binary_raw(heap, registered.as_bytes());
            let requested = dreamvm_core_heap::binary::alloc_binary_raw(heap, requested.as_bytes());
            heap.alloc_tuple(&[tag, grain_type, registered, requested])
        }
        GrainError::StateDecode {
            schema_version,
            detail,
        } => {
            let tag = RawWord::atom(atoms.intern("state_decode"));
            let schema = RawWord::small(i64::from(*schema_version));
            let detail = dreamvm_core_heap::binary::alloc_binary_raw(heap, detail.as_bytes());
            heap.alloc_tuple(&[tag, schema, detail])
        }
        GrainError::GrainNotFound => RawWord::atom(atoms.intern("grain_not_found")),
        GrainError::MinorityPartition => RawWord::atom(atoms.intern("minority_partition")),
        GrainError::NestedInEffect => RawWord::atom(atoms.intern("nested_in_effect")),
        GrainError::LeaseExpired => RawWord::atom(atoms.intern("lease_expired")),
        GrainError::MissingMergeHandler => RawWord::atom(atoms.intern("missing_merge_handler")),
        GrainError::ActivationQueueFull => RawWord::atom(atoms.intern("activation_queue_full")),
        GrainError::StaleEpoch(s) => {
            let t = RawWord::atom(atoms.intern("stale_epoch"));
            let a = from_u64(heap, s.attempted_epoch);
            let c = from_u64(heap, s.current_epoch);
            heap.alloc_tuple(&[t, a, c])
        }
        GrainError::ReentrantStateConflict {
            start_rev,
            current_rev,
        } => {
            let t = RawWord::atom(atoms.intern("reentrant_state_conflict"));
            let s = from_u64(heap, *start_rev);
            let c = from_u64(heap, *current_rev);
            heap.alloc_tuple(&[t, s, c])
        }
        GrainError::NewerSchema { stored, code } => {
            let t = RawWord::atom(atoms.intern("newer_schema"));
            let s = RawWord::small(i64::from(*stored));
            let c = RawWord::small(i64::from(*code));
            heap.alloc_tuple(&[t, s, c])
        }
        GrainError::MissingUpcast {
            from_schema,
            target_schema,
        } => {
            let t = RawWord::atom(atoms.intern("missing_upcast"));
            let f = RawWord::small(i64::from(*from_schema));
            let tg = RawWord::small(i64::from(*target_schema));
            heap.alloc_tuple(&[t, f, tg])
        }
        GrainError::MissingJournalUpcast {
            from_schema,
            target_schema,
        } => {
            let t = RawWord::atom(atoms.intern("missing_journal_upcast"));
            let f = RawWord::small(i64::from(*from_schema));
            let tg = RawWord::small(i64::from(*target_schema));
            heap.alloc_tuple(&[t, f, tg])
        }
        GrainError::CorruptSnapshot(d) => {
            let t = RawWord::atom(atoms.intern("corrupt_snapshot"));
            let b = dreamvm_core_heap::binary::alloc_binary_raw(heap, d.as_bytes());
            heap.alloc_tuple(&[t, b])
        }
        GrainError::Storage(se) => {
            let t = RawWord::atom(atoms.intern("storage_error"));
            let b = dreamvm_core_heap::binary::alloc_binary_raw(heap, se.to_string().as_bytes());
            heap.alloc_tuple(&[t, b])
        }
        GrainError::ReminderNotFound(id) => {
            let t = RawWord::atom(atoms.intern("reminder_not_found"));
            let n = from_u128(heap, id.as_u128());
            heap.alloc_tuple(&[t, n])
        }
        GrainError::CallTimedOut => RawWord::atom(atoms.intern("timeout")),
        GrainError::PassivationRefused => RawWord::atom(atoms.intern("passivation_refused")),
        GrainError::HandoffFailed(msg) => {
            let t = RawWord::atom(atoms.intern("handoff_failed"));
            let b = dreamvm_core_heap::binary::alloc_binary_raw(heap, msg.as_bytes());
            heap.alloc_tuple(&[t, b])
        }
        GrainError::InvalidKey(msg) => {
            let t = RawWord::atom(atoms.intern("invalid_key"));
            let b = dreamvm_core_heap::binary::alloc_binary_raw(heap, msg.as_bytes());
            heap.alloc_tuple(&[t, b])
        }
        GrainError::ReconcileRefused(why) => {
            let t = RawWord::atom(atoms.intern("reconcile_refused"));
            let w = RawWord::atom(atoms.intern(reconcile_refusal_atom(*why)));
            heap.alloc_tuple(&[t, w])
        }
        GrainError::ReplayDiverged { turn_seq } => {
            let t = RawWord::atom(atoms.intern("replay_diverged"));
            let seq = from_u64(heap, *turn_seq);
            heap.alloc_tuple(&[t, seq])
        }
        GrainError::StoreMismatch { grain_type, node } => {
            let t = RawWord::atom(atoms.intern("store_mismatch"));
            let grain_type = RawWord::atom(atoms.intern(grain_type.as_str()));
            let node = RawWord::atom(atoms.intern(node.as_str()));
            heap.alloc_tuple(&[t, grain_type, node])
        }
    };
    heap.alloc_tuple(&[err_atom, reason])
}

// ============================================================================
// Spawning & Dispatching BEAM Grain Actors on `GrainHost`
// ============================================================================

/// Register a BEAM activation of `key` on the reserved `pid`, for its caller to publish and
/// then start.
fn prepare_beam_actor<'a>(
    host: &'a Arc<GrainHost>,
    atoms: &AtomTable,
    key: GrainKey,
    beam_type: &BeamGrainType,
    pid: ReservedPid,
    boot: BeamBoot,
) -> Result<PendingBeamActor<'a>, GrainError> {
    let BeamBoot {
        epoch,
        loaded,
        merging,
        branch,
        permit,
        #[cfg(all(feature = "cluster", feature = "tokio"))]
        booted,
    } = boot;
    let Some((_, actor_pid, _)) = pid.reserved else {
        return Err(GrainError::GrainNotFound);
    };
    let empty_loaded = LoadedGrainRecord {
        epoch: epoch.as_u64(),
        snapshot: None,
        journal: Vec::new(),
        reminders: Vec::new(),
    };
    let (cursor, dedup_ring) = JournalReplayCursor::from_loaded(
        loaded.as_ref().unwrap_or(&empty_loaded),
        beam_type.options.dedup_capacity.max(1),
    )?;

    let init_token = host.next_seq();
    let is_stateless = matches!(
        beam_type.options.activation,
        ActivationMode::StatelessWorker { .. }
    );
    let initial_journal_len = loaded.as_ref().map_or(0, |l| l.journal.len());

    let actor = Arc::new(BeamGrainActor {
        init_token,
        pid: actor_pid,
        key,
        epoch,
        module_name: beam_type.module_name.clone(),
        options: beam_type.options,
        store: Arc::clone(&beam_type.store),
        is_stateless_worker: is_stateless,
        branch,
        cell: Mutex::new(BeamActorCell {
            state: None,
            state_rev: 0,
            main_aside: None,
            turn_stack: Vec::new(),
            storing: TurnWaiters::default(),
            replay_effects: Vec::new(),
            replay_idx: 0,
            in_branch_replay: false,
            replay_turn_seq: 0,
            replay_diverged: None,
            boot_claimed: false,
            ready: false,
            stopped_with: None,
            boot_loaded: loaded,
            merging,
            live_merge: None,
            envelopes: BTreeMap::new(),
            pre_ready_env_ids: Vec::new(),
            forwarding: ForwardingBuffer::new(),
            freeze_done_tokens: HashMap::new(),
            pending_force_passivate: Vec::new(),
            #[cfg(all(feature = "cluster", feature = "tokio"))]
            handoff: HandoffStage::None,
            #[cfg(all(feature = "cluster", feature = "tokio"))]
            handoff_tokens: HashMap::new(),
            handoff_mail: 0,
        }),
        cursor: Arc::new(Mutex::new(cursor)),
        dedup_ring: Mutex::new(dedup_ring),
        in_flight_dedup: Mutex::new(InFlightDedup::new()),
        deactivate_requested: AtomicBool::new(false),
        retiring: AtomicBool::new(false),
        snapshot_requested: AtomicBool::new(false),
        journal_records_since_snapshot: AtomicUsize::new(initial_journal_len),
        zombie_killed: AtomicBool::new(false),
        refused_io: AtomicBool::new(false),
        turns_completed: AtomicU64::new(0),
        last_active_mono_ms: AtomicU64::new(current_monotonic_ms()),
        runs_as: beam_type.runs_as,
        sweeping: AtomicBool::new(false),
        boot_permit: Mutex::new(permit),
        #[cfg(all(feature = "cluster", feature = "tokio"))]
        booted: Mutex::new(booted),
    });

    let _ = ensure_grain_host_loaded_for_atoms(atoms);
    host.beam.attach_exit_watch(host, atoms);
    host.beam.insert_actor_pid(actor_pid, Arc::clone(&actor));
    host.beam
        .actors_by_token
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(init_token, Arc::clone(&actor));

    Ok(PendingBeamActor { host, actor, pid })
}

impl PendingBeamActor<'_> {
    /// Start the activation's process.
    fn start(mut self, atoms: &AtomTable) -> Arc<BeamGrainActor> {
        let actor = Arc::clone(&self.actor);
        if let Some(reserved) = self.pid.reserved.take() {
            start_beam_process(atoms, &self.pid.dir, reserved, actor.init_token);
        }
        actor
    }
}

fn start_beam_process(
    atoms: &AtomTable,
    dir: &PidSlotDirectory,
    (sched_id, pid, slot_idx): (u16, RawWord, u32),
    init_token: u64,
) {
    let mod_atom = atoms.intern("__dreamvm_grain_host");
    let fun_atom = atoms.intern("__actor_boot__");
    if let Some(slot) = dir.slot_for_pid(pid) {
        slot.set_initial_call(mod_atom, fun_atom, 1);
    }

    let det_args = build_detached(8, |heap| {
        let tok_w = from_u64(heap, init_token);
        heap.alloc_cons(tok_w, RawWord::nil())
    });

    dir.shards[sched_id as usize].enqueue_spawn(PendingSpawn {
        pid,
        slot_idx,
        target: SpawnTarget::BeamMfa {
            mod_atom,
            fun_atom,
            args: det_args,
            arity: 1,
        },
        initial_link: None,
        initial_remote_link: None,
        initial_monitor: None,
        young_cap: 256,
        old_cap: 0,
        mem_opts: SpawnMemOpts::default(),
        group_leader: None,
        dictionary: Vec::new(),
        trace: Vec::new(),
        seq_token: None,
        spawn_reply: None,
    });
}

impl GrainHost {
    /// Whether `actor` can still take mail: its process runs, or a live handoff keeps its
    /// grain and mail past the process's exit.
    pub(crate) fn beam_actor_runs(&self, actor: &BeamGrainActor) -> bool {
        actor.hands_off_now()
            || self
                .beam
                .vm_handles()
                .is_some_and(|(_, dir, _, _)| dir.is_alive(actor.pid))
    }

    /// Retire `actor` if its process exited while it still owned its grain, as when another
    /// process killed it: it leaves every registry, a turn it was running fails with
    /// [`GrainError::HandoffFailed`] and is not retried, and mail it never ran gets
    /// [`GrainError::GrainNotFound`]: that mail never ran, so a caller can safely send it
    /// again, which activates the grain anew.
    pub(crate) fn retire_exited_beam_actor(&self, actor: &BeamGrainActor) {
        if self.beam_actor_runs(actor) {
            return;
        }
        let Some((atoms, dir, _, nodes)) = self.beam.vm_handles() else {
            return;
        };
        self.directory()
            .invalidate_if_epoch_at_most(&actor.key, actor.epoch);
        if actor.owns_grain() && !actor.zombie_killed.swap(true, Ordering::AcqRel) {
            settle_stopped_beam_actor(
                self,
                actor,
                &atoms,
                &dir,
                &nodes,
                (
                    &GrainError::HandoffFailed(
                        "the BEAM grain activation exited during the turn".into(),
                    ),
                    &GrainError::GrainNotFound,
                ),
                Ok(PassivationOutcome::Evicted { epoch: actor.epoch }),
            );
        } else {
            self.beam.unregister_actor(
                self,
                actor,
                Ok(PassivationOutcome::Evicted { epoch: actor.epoch }),
            );
        }
        if actor.is_stateless_worker {
            self.beam
                .worker_pools
                .discard(&actor.key, actor.runs_as, |w| {
                    w.init_token == actor.init_token
                });
        }
    }

    /// Retires a minority-branch BEAM activation whose node is back in the majority: new
    /// work goes to the main copy, while the activation finishes the turns it accepted and
    /// then passivates.
    pub(crate) fn retire_healed_beam_branch(self: &Arc<Self>, branch: &Arc<BeamGrainActor>) {
        let _ = self.slots.remove_resident_if(
            &branch.key,
            |_, h| match h {
                ResidentHandle::Beam(cur) => cur.init_token == branch.init_token,
                _ => false,
            },
            |epoch| Ok(PassivationOutcome::Passivated { epoch }),
        );
        if let Some(branch_id) = branch.branch {
            self.clear_local_branch_pub(&branch.key, branch_id);
        }
        // An idle branch passivates now; a busy one after its last accepted turn commits.
        branch.retiring.store(true, Ordering::Release);
        self.enqueue_envelope_to_beam_actor(
            branch,
            GrainEnvelope::PassivateIfIdle {
                force: true,
                now_mono_ms: current_monotonic_ms(),
                expected_epoch: None,
                done: None,
            },
        );
    }

    /// The type of the BEAM grain `key`, or a worker if its type is stateless. A new worker
    /// counts against the node's wake limit until it is ready. Over the limit, a worker that
    /// already runs takes the work, if there is one. Nothing here waits for storage.
    fn beam_type_or_worker(
        self: &Arc<Self>,
        key: &GrainKey,
    ) -> Result<Result<Arc<BeamGrainActor>, BeamGrainType>, GrainError> {
        loop {
            let (beam_type, pool) =
                self.factory_and_pool(&self.beam.types, &self.beam.worker_pools, key, |t| {
                    (t.options.activation, t.runs_as)
                })?;
            let Some(pool) = pool else {
                return Ok(Err(beam_type));
            };
            let (atoms, dir, _, _) = self
                .beam
                .vm_handles()
                .ok_or_else(|| GrainError::HandoffFailed("BEAM VM handles unavailable".into()))?;
            let runs = |w: &Arc<BeamGrainActor>| {
                dir.is_alive(w.pid) && !w.zombie_killed.load(Ordering::Acquire)
            };
            let mut started = None;
            let worker = pool.select_or_spawn(runs, |place| {
                let permit = self
                    .semaphore()
                    .try_acquire_for(&key.grain_type, beam_type.options.activation)?;
                let worker = prepare_beam_actor(
                    self,
                    &atoms,
                    key.clone(),
                    &beam_type,
                    ReservedPid::new(&dir)?,
                    BeamBoot {
                        permit: Some(permit),
                        ..BeamBoot::at(GrainEpoch(place as u64))
                    },
                )?
                .start(&atoms);
                started = Some(Arc::clone(&worker));
                Ok(worker)
            });
            if worker.is_err() && pool.is_closed() {
                // The pool closed while this worker started, so nobody else has it.
                if let Some(worker) = started {
                    self.force_beam_passivation(&worker);
                }
                continue;
            }
            return match worker {
                Err(GrainError::ActivationQueueFull) => pool
                    .snapshot_workers()
                    .into_iter()
                    .find(runs)
                    .ok_or(GrainError::ActivationQueueFull),
                worker => worker,
            }
            .map(Ok);
        }
    }

    /// Send a cast to the BEAM grain `key` without waiting for a cold grain to start.
    ///
    /// # Errors
    ///
    /// Returns [`GrainError::ActivationQueueFull`] if the grain's queue is full. While the
    /// grain starts, the casts already on their way to it fill that queue. An accepted cast
    /// is lost if the grain then fails to start.
    #[cfg(feature = "tokio")]
    pub(crate) fn cast_to_beam_grain(
        self: &Arc<Self>,
        key: &GrainKey,
        chain_id: Option<ChainId>,
        payload: Vec<u8>,
    ) -> Result<(), GrainError> {
        let beam_type = match self.beam_type_or_worker(key)? {
            Ok(worker) => return self.cast_to_beam_actor(&worker, chain_id, payload, false),
            Err(beam_type) => beam_type,
        };
        let options = beam_type.options;
        let running = || match self.slots.lookup_resident(key) {
            Some((_, ResidentHandle::Beam(actor)))
                if actor.owns_grain()
                    && self.beam_actor_runs(&actor)
                    && !actor
                        .branch
                        .is_some_and(|id| self.branch_outdated(key, options, id)) =>
            {
                Some(actor)
            }
            _ => None,
        };
        if let Some(actor) = running() {
            return self.cast_to_beam_actor(&actor, chain_id, payload, false);
        }
        let payload =
            match self
                .slots
                .cast_or_claim(key, chain_id, payload, options.max_queued_requests)
            {
                CastProbe::Queued => return Ok(()),
                CastProbe::Full => return Err(GrainError::ActivationQueueFull),
                CastProbe::Claimed(claim) => {
                    self.start_claimed_beam_cast(key, beam_type, claim);
                    return Ok(());
                }
                CastProbe::Elsewhere(payload) => payload,
            };
        // Another activation owns the slot, and the cast starts or finds the grain after it.
        let place = self
            .beam
            .starting_casts
            .take_place(key, options.max_queued_requests)?;
        // A cast that freed the place is in the queue of a grain that has started since.
        if let Some(actor) = running() {
            return self.cast_to_beam_actor(&actor, chain_id, payload, false);
        }
        let host = Arc::clone(self);
        let key = key.clone();
        self.spawn_blocking_io(move || {
            if let Ok(actor) = host.resolve_or_activate_beam(&key) {
                let _ = host.cast_to_beam_actor(&actor, chain_id, payload, true);
            }
            drop(place);
        });
        Ok(())
    }

    /// Start the activation that `claim` holds, whose cast is its first mail, off the
    /// caller's thread. Should the job never run or be refused, the claim is released and
    /// whoever waits for it hears, though the job stays queued where the executor keeps it.
    #[cfg(feature = "tokio")]
    fn start_claimed_beam_cast(
        self: &Arc<Self>,
        key: &GrainKey,
        beam_type: BeamGrainType,
        claim: SlotActivationClaim,
    ) {
        let held = Arc::new(Mutex::new(Some(claim)));
        let host = Arc::clone(self);
        let job_key = key.clone();
        let job_held = Arc::clone(&held);
        let submitted = catch_unwind(AssertUnwindSafe(|| {
            self.spawn_blocking_io(move || {
                let claim = lock(&job_held).take();
                if let Some(claim) = claim {
                    let _ =
                        host.activate_claimed_beam(&job_key, &beam_type, claim, &mut Vec::new());
                }
            });
        }));
        if let Err(refusal) = submitted {
            // Dropped unlocked: it wakes the waiters.
            let claim = lock(&held).take();
            drop(claim);
            resume_unwind(refusal);
        }
    }

    pub(crate) fn resolve_or_activate_beam(
        self: &Arc<Self>,
        key: &GrainKey,
    ) -> Result<Arc<BeamGrainActor>, GrainError> {
        let (_, dir, _, _) = self
            .beam
            .vm_handles()
            .ok_or_else(|| GrainError::HandoffFailed("BEAM VM handles unavailable".into()))?;

        let (beam_type, claim) = loop {
            let beam_type = match self.beam_type_or_worker(key)? {
                Ok(worker) => return Ok(worker),
                Err(beam_type) => beam_type,
            };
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
                SlotProbe::Resident(ResidentHandle::Beam(existing)) => {
                    if existing
                        .branch
                        .is_some_and(|id| self.branch_outdated(key, beam_type.options, id))
                    {
                        self.retire_healed_beam_branch(&existing);
                        continue;
                    }
                    if existing.hands_off_now() {
                        return Ok(existing);
                    }
                    if !dir.is_alive(existing.pid) {
                        self.retire_exited_beam_actor(&existing);
                        continue;
                    }
                    if existing.owns_grain() {
                        return Ok(existing);
                    }
                    let _ = self.slots.remove_resident_if(
                        key,
                        |_, h| match h {
                            ResidentHandle::Beam(cur) => cur.init_token == existing.init_token,
                            _ => false,
                        },
                        |epoch| Ok(PassivationOutcome::Passivated { epoch }),
                    );
                    self.directory()
                        .invalidate_if_epoch_at_most(key, existing.epoch);
                    continue;
                }
                SlotProbe::Resident(_) => return Err(GrainError::GrainNotFound),
                SlotProbe::Claimed(claim) => break (beam_type, claim),
                SlotProbe::Waiting => {
                    if let Some(pair) = wait_pair {
                        wait_sync_slot(&pair);
                    }
                }
                #[cfg(all(feature = "cluster", feature = "tokio"))]
                SlotProbe::MigratingOut => return Err(GrainError::GrainNotFound),
            }
        };

        self.activate_claimed_beam(key, &beam_type, claim, &mut Vec::new())
    }

    /// Start the activation of `key` that `claim` is for. It takes `backlog` ahead of all
    /// other mail; a start refused before that leaves `backlog` as it was.
    fn activate_claimed_beam(
        self: &Arc<Self>,
        key: &GrainKey,
        beam_type: &BeamGrainType,
        claim: SlotActivationClaim,
        backlog: &mut Vec<GrainEnvelope>,
    ) -> Result<Arc<BeamGrainActor>, GrainError> {
        let (atoms, dir, _, _) = self
            .beam
            .vm_handles()
            .ok_or_else(|| GrainError::HandoffFailed("BEAM VM handles unavailable".into()))?;
        let options = beam_type.options;
        let ProvisionedActivation {
            claim,
            permit,
            pid,
            epoch,
            loaded,
            branch,
        } = self.provision_activation(key, options, beam_type.store.as_ref(), claim, || {
            ReservedPid::new(&dir)
        })?;
        // The main copy merges the branches stored by now as it starts.
        let mut merging = Vec::new();
        if options.partition == PartitionPolicy::Availability
            && branch.is_none()
            && self.quorum().has_quorum()
        {
            merging = beam_type.store.list_branches(key)?;
            merging.sort_by_key(|b| b.branch_id);
        }
        let reminders = match (&loaded, branch) {
            (Some(loaded), None) => loaded.reminders.clone(),
            _ => Vec::new(),
        };
        let pending = prepare_beam_actor(
            self,
            &atoms,
            key.clone(),
            beam_type,
            pid,
            BeamBoot {
                loaded,
                merging,
                branch,
                permit: Some(permit),
                ..BeamBoot::at(epoch)
            },
        )?;
        let (node_slot, creation) = self.local_slot_and_creation();
        let residence = branch.is_none().then(|| GrainResidence {
            pid: pending.actor.pid,
            node_slot,
            creation,
            epoch,
            schema: options.schema,
        });
        // Ahead of all other mail, the backlog and then the casts that reached the slot while
        // the grain started.
        let queue = |mail: Vec<GrainEnvelope>| {
            let actor = &pending.actor;
            let mut cell = lock(&actor.cell);
            for env in mail {
                let queued = self.insert_beam_envelope(actor, &mut cell, env);
                cell.pre_ready_env_ids.push(queued);
            }
        };
        self.try_publish_activation_with_casts(
            &self.beam.types,
            |current| current.runs_as == beam_type.runs_as,
            key,
            claim,
            (
                epoch,
                residence,
                ResidentHandle::Beam(Arc::clone(&pending.actor)),
            ),
            || queue(core::mem::take(backlog)),
            &queue,
        )?;
        for rem in reminders {
            self.schedule_reminder_local(key.clone(), epoch, rem);
        }
        Ok(pending.start(&atoms))
    }

    /// Give `mail`, left by an activation of `key` that stopped, to its `successor` ahead of
    /// any other mail. Without one, it goes to whichever activation runs next. When that
    /// fails to start, the mail gets its error.
    pub(crate) fn hand_on_beam(
        self: &Arc<Self>,
        key: &GrainKey,
        successor: Option<SlotActivationClaim>,
        mut mail: Vec<GrainEnvelope>,
    ) {
        if let Some(claim) = successor
            && let Some(beam_type) = self.beam.get_type(&key.grain_type)
            && matches!(beam_type.options.activation, ActivationMode::Single { .. })
        {
            let started = self.activate_claimed_beam(key, &beam_type, claim, &mut mail);
            let current = self.beam.get_type(&key.grain_type).map(|t| t.runs_as);
            // A type registered again meanwhile refused only this start.
            if let Err(err) = started
                && (self.is_stopped() || current == Some(beam_type.runs_as))
            {
                for env in mail {
                    abort_envelope(env, &err);
                }
                return;
            }
        }
        if mail.is_empty() {
            return;
        }
        match self.resolve_or_activate_beam(key) {
            Ok(next) => {
                for env in mail {
                    self.route_to_beam_actor(&next, env, true);
                }
            }
            Err(err) => {
                for env in mail {
                    abort_envelope(env, &err);
                }
            }
        }
    }

    /// Passivate `actor` once its running turn finishes. Its queued mail goes to the next
    /// activation.
    fn force_beam_passivation(self: &Arc<Self>, actor: &Arc<BeamGrainActor>) {
        self.enqueue_envelope_to_beam_actor(
            actor,
            GrainEnvelope::PassivateIfIdle {
                force: true,
                now_mono_ms: current_monotonic_ms(),
                expected_epoch: None,
                done: Some(ReplyResponder::detached()),
            },
        );
    }

    /// Ask `actor` to passivate if it is idle as of `now_mono_ms`, or if its type was
    /// registered again since it started. `skip_asked` passes it over while such a request
    /// still waits.
    pub(crate) fn sweep_beam_actor(
        self: &Arc<Self>,
        actor: &Arc<BeamGrainActor>,
        now_mono_ms: u64,
        skip_asked: bool,
    ) {
        let superseded = read_lock(&self.beam.types)
            .get(&actor.key.grain_type)
            .is_some_and(|current| current.runs_as != actor.runs_as);
        let last_active = actor.last_active_mono_ms.load(Ordering::Acquire);
        if !superseded && !is_idle(actor.options, last_active, now_mono_ms) {
            return;
        }
        if actor.sweeping.swap(true, Ordering::AcqRel) && skip_asked {
            return;
        }
        if superseded {
            self.force_beam_passivation(actor);
            return;
        }
        self.enqueue_envelope_to_beam_actor(
            actor,
            GrainEnvelope::PassivateIfIdle {
                force: false,
                now_mono_ms,
                expected_epoch: None,
                done: None,
            },
        );
    }

    /// Retire the stateless workers an earlier registration of `grain_type` started.
    pub(crate) fn retire_beam_workers(self: &Arc<Self>, grain_type: &Atom) {
        let current = self.beam.get_type(grain_type).map(|t| t.runs_as);
        let retired = self.beam.worker_pools.close_superseded(grain_type, current);
        for worker in retired {
            self.force_beam_passivation(&worker);
        }
    }

    /// Send `env` to `actor`, or to the activation that replaced it. A grain whose queue is
    /// full refuses a request with [`GrainError::ActivationQueueFull`] and drops a cast.
    pub(crate) fn enqueue_envelope_to_beam_actor(
        self: &Arc<Self>,
        actor: &Arc<BeamGrainActor>,
        env: GrainEnvelope,
    ) {
        self.route_to_beam_actor(actor, env, false);
    }

    /// [`Self::enqueue_envelope_to_beam_actor`]. Mail this grain has `accepted` before is
    /// never refused.
    pub(crate) fn route_to_beam_actor(
        self: &Arc<Self>,
        actor: &Arc<BeamGrainActor>,
        env: GrainEnvelope,
        accepted: bool,
    ) {
        let Some((atoms, dir, _, nodes)) = self.beam.vm_handles() else {
            // Every activation is gone with its VM, so an eviction is done.
            match env {
                GrainEnvelope::EvictWithoutPassivate {
                    done: Some(done), ..
                } => done.resolve(Ok(Vec::new())),
                env => abort_envelope(env, &GrainError::GrainNotFound),
            }
            return;
        };
        match env {
            GrainEnvelope::Call {
                chain_id,
                request_id,
                payload,
                reply,
            } => {
                let mut cell = actor.cell.lock().unwrap_or_else(PoisonError::into_inner);
                if let Some(stop_err) = cell.stopped_with.clone() {
                    drop(cell);
                    reply.resolve(Err(stop_err));
                    return;
                }
                if cell.forwarding.stub_reply().is_some() {
                    drop(cell);
                    match self.next_beam_activation(actor) {
                        Ok(next_actor) => self.route_to_beam_actor(
                            &next_actor,
                            GrainEnvelope::Call {
                                chain_id,
                                request_id,
                                payload,
                                reply,
                            },
                            accepted,
                        ),
                        Err(err) => reply.resolve(Err(err)),
                    }
                    return;
                }
                if !accepted && actor.is_full(&cell) {
                    drop(cell);
                    reply.resolve(Err(GrainError::ActivationQueueFull));
                    return;
                }
                let Err(admitted) = cell.forwarding.route_incoming(GrainEnvelope::Call {
                    chain_id,
                    request_id,
                    payload,
                    reply,
                }) else {
                    return;
                };
                let (chain_id, env_id) = self.insert_beam_envelope(actor, &mut cell, admitted);
                if cell.ready {
                    drop(cell);
                    signal_or_withdraw(self, &atoms, &dir, &nodes, actor, chain_id, env_id);
                } else {
                    cell.pre_ready_env_ids.push((chain_id, env_id));
                }
            }
            GrainEnvelope::Cast { chain_id, payload } => {
                let _ = self.cast_to_beam_actor(actor, chain_id, payload, accepted);
            }
            GrainEnvelope::Reminder { delivery, ack_tx } => {
                let mut cell = actor.cell.lock().unwrap_or_else(PoisonError::into_inner);
                if let Some(stop_err) = cell.stopped_with.clone() {
                    drop(cell);
                    if let Some(ack) = ack_tx {
                        ack.resolve(Err(stop_err));
                    }
                    return;
                }
                if cell.forwarding.stub_reply().is_some() {
                    drop(cell);
                    match self.next_beam_activation(actor) {
                        Ok(next_actor) => self.route_to_beam_actor(
                            &next_actor,
                            GrainEnvelope::Reminder { delivery, ack_tx },
                            accepted,
                        ),
                        Err(err) => {
                            if let Some(ack) = ack_tx {
                                ack.resolve(Err(err));
                            }
                        }
                    }
                    return;
                }
                if !accepted && actor.is_full(&cell) {
                    drop(cell);
                    if let Some(ack) = ack_tx {
                        ack.resolve(Err(GrainError::ActivationQueueFull));
                    }
                    return;
                }
                let Err(admitted) = cell
                    .forwarding
                    .route_incoming(GrainEnvelope::Reminder { delivery, ack_tx })
                else {
                    return;
                };
                let (cid, env_id) = self.insert_beam_envelope(actor, &mut cell, admitted);
                if cell.ready {
                    drop(cell);
                    signal_or_withdraw(self, &atoms, &dir, &nodes, actor, cid, env_id);
                } else {
                    cell.pre_ready_env_ids.push((cid, env_id));
                }
            }
            GrainEnvelope::PassivateIfIdle {
                force,
                now_mono_ms,
                expected_epoch,
                done,
            } => {
                if expected_epoch.is_some_and(|e| e != actor.epoch) {
                    if let Some(d) = done {
                        d.resolve(Ok(Vec::new()));
                    }
                    return;
                }
                let done_token = if let Some(done) = done {
                    let mut cell = lock(&actor.cell);
                    // A stopped activation reads no request: it has passivated, or cannot.
                    let stopped = if cell.forwarding.stub_reply().is_some() {
                        Some(Ok(Vec::new()))
                    } else {
                        cell.stopped_with.clone().map(Err)
                    };
                    if let Some(stopped) = stopped {
                        drop(cell);
                        done.resolve(stopped);
                        return;
                    }
                    let token = self.next_seq();
                    cell.freeze_done_tokens.insert(token, done);
                    token
                } else {
                    0
                };
                let det = build_detached(16, |heap| {
                    let p_atom = RawWord::atom(atoms.intern("passivate"));
                    let f_atom = RawWord::atom(atoms.intern(if force { "true" } else { "false" }));
                    let now_w = from_u64(heap, now_mono_ms);
                    let tok_w = from_u64(heap, done_token);
                    heap.alloc_tuple(&[p_atom, f_atom, now_w, tok_w])
                });
                if !send_ctrl_to_actor(&atoms, &dir, actor.pid, det) {
                    let done = lock(&actor.cell).freeze_done_tokens.remove(&done_token);
                    if let Some(done) = done {
                        done.resolve(Err(GrainError::GrainNotFound));
                    }
                }
            }
            GrainEnvelope::EvictWithoutPassivate { reason, done } => {
                abort_beam_actor_as_zombie(self, actor, &atoms, &dir, &nodes, &reason);
                if let Some(d) = done {
                    d.resolve(Ok(Vec::new()));
                }
            }
            // A merge is admitted like a call and runs between turns, after the activation has
            // started (which merges the branches stored by then).
            GrainEnvelope::MergeBranches { done, activate, .. } => {
                let runs = self.beam_actor_runs(actor);
                let mut cell = actor.cell.lock().unwrap_or_else(PoisonError::into_inner);
                if let Some(stop_err) = cell.stopped_with.clone() {
                    drop(cell);
                    done.resolve(Err(stop_err));
                    return;
                }
                if cell.forwarding.stub_reply().is_some() {
                    drop(cell);
                    // Only a merge that may activate the grain wakes it; any other goes back
                    // to routing.
                    if !activate {
                        done.resolve(Err(GrainError::GrainNotFound));
                        return;
                    }
                    match self.next_beam_activation(actor) {
                        Ok(next_actor) => self.route_to_beam_actor(
                            &next_actor,
                            GrainEnvelope::MergeBranches {
                                branches: Vec::new(),
                                done,
                                activate,
                            },
                            accepted,
                        ),
                        Err(err) => done.resolve(Err(err)),
                    }
                    return;
                }
                // A process that has exited never runs the merge: it goes back to routing.
                if !runs {
                    drop(cell);
                    done.resolve(Err(GrainError::GrainNotFound));
                    return;
                }
                let Err(admitted) = cell
                    .forwarding
                    .route_incoming(GrainEnvelope::MergeBranches {
                        branches: Vec::new(),
                        done,
                        activate,
                    })
                else {
                    return;
                };
                let (cid, env_id) = self.insert_beam_envelope(actor, &mut cell, admitted);
                if cell.ready {
                    signal_admitted(&atoms, &dir, actor.pid, &cell, cid, env_id);
                } else {
                    cell.pre_ready_env_ids.push((cid, env_id));
                }
            }
            #[cfg(feature = "tokio")]
            GrainEnvelope::LocalCall { reply, .. } => {
                reply.resolve(Err(GrainError::GrainNotFound));
            }
            #[cfg(all(feature = "cluster", feature = "tokio"))]
            GrainEnvelope::FreezeForHandoff { .. } => {}
        }
    }

    /// Send a cast to `actor`, or to the activation that replaced it. A grain whose queue is
    /// full refuses it with [`GrainError::ActivationQueueFull`], unless the grain has
    /// `accepted` it before.
    pub(crate) fn cast_to_beam_actor(
        self: &Arc<Self>,
        actor: &Arc<BeamGrainActor>,
        chain_id: Option<ChainId>,
        payload: Vec<u8>,
        accepted: bool,
    ) -> Result<(), GrainError> {
        let Some((atoms, dir, _, _)) = self.beam.vm_handles() else {
            return Err(GrainError::GrainNotFound);
        };
        let key = &actor.key;
        let cid = chain_id.unwrap_or_else(|| {
            ChainId(mint_128_token(
                key.stable_hash(),
                current_epoch_ms(),
                self.next_seq(),
            ))
        });
        let first = Some(Arc::clone(actor));
        deliver_beam_cast_with_retry(self, &atoms, &dir, key, first, cid, payload, accepted)
    }

    /// The activation that replaces `stub`, which passivated and now only forwards. A
    /// failed activation keeps its own error; resolving `stub` itself again means no
    /// replacement exists.
    fn next_beam_activation(
        self: &Arc<Self>,
        stub: &BeamGrainActor,
    ) -> Result<Arc<BeamGrainActor>, GrainError> {
        let next = self.resolve_or_activate_beam(&stub.key)?;
        if next.init_token == stub.init_token {
            return Err(GrainError::GrainNotFound);
        }
        Ok(next)
    }

    /// Store an admitted call, cast, reminder or merge in `cell` and return the chain and
    /// envelope IDs that its mailbox signal carries.
    fn insert_beam_envelope(
        &self,
        actor: &BeamGrainActor,
        cell: &mut BeamActorCell,
        env: GrainEnvelope,
    ) -> (ChainId, u64) {
        let inbound = match env {
            GrainEnvelope::Call {
                chain_id,
                request_id,
                payload,
                reply,
            } => {
                #[cfg(feature = "tokio")]
                reply.note_ran_in(None, || self.beam_main_copy(actor));
                BeamInboundKind::Call {
                    chain_id,
                    request_id,
                    from_pid: None,
                    payload_etf: payload,
                    caller: Some(PendingCaller::Host(reply)),
                }
            }
            GrainEnvelope::Cast { chain_id, payload } => BeamInboundKind::Cast {
                chain_id: chain_id.unwrap_or_else(|| {
                    ChainId(mint_128_token(
                        actor.key.stable_hash(),
                        current_epoch_ms(),
                        self.next_seq(),
                    ))
                }),
                payload_etf: payload,
            },
            GrainEnvelope::Reminder { delivery, ack_tx } => BeamInboundKind::Reminder {
                chain_id: ChainId(mint_128_token(
                    actor.key.stable_hash(),
                    delivery.reminder_id.as_u128() as u64,
                    self.next_seq(),
                )),
                delivery,
                ack: ack_tx,
            },
            GrainEnvelope::MergeBranches { done, activate, .. } => BeamInboundKind::Merge {
                chain_id: ChainId(mint_128_token(
                    actor.key.stable_hash(),
                    current_epoch_ms(),
                    self.next_seq(),
                )),
                done,
                activate,
                attempt: 1,
            },
            other => unreachable!("only turn envelopes are admitted: {other:?}"),
        };
        let chain_id = match &inbound {
            BeamInboundKind::Call { chain_id, .. }
            | BeamInboundKind::Cast { chain_id, .. }
            | BeamInboundKind::Reminder { chain_id, .. }
            | BeamInboundKind::Merge { chain_id, .. } => *chain_id,
        };
        actor
            .last_active_mono_ms
            .store(current_monotonic_ms(), Ordering::Release);
        let env_id = self.next_seq();
        cell.envelopes.insert(env_id, inbound);
        (chain_id, env_id)
    }

    #[cfg(all(feature = "cluster", feature = "tokio"))]
    pub(crate) fn start_beam_handoff_freeze(
        self: &Arc<Self>,
        actor: &Arc<BeamGrainActor>,
    ) -> Result<tokio::sync::oneshot::Receiver<Result<BeamFrozenHandoff, GrainError>>, GrainError>
    {
        let (atoms, dir, _, _) = self
            .beam
            .vm_handles()
            .ok_or_else(|| GrainError::HandoffFailed("BEAM VM handles unavailable".into()))?;
        if !dir.is_alive(actor.pid) {
            return Err(GrainError::HandoffFailed("BEAM grain actor exited".into()));
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        let h_tok = self.next_seq();
        {
            let mut cell = actor.cell.lock().unwrap_or_else(PoisonError::into_inner);
            cell.forwarding.begin_freeze();
            cell.handoff = HandoffStage::InFlight;
            cell.handoff_tokens.insert(h_tok, tx);
        }
        let det = build_detached(8, |heap| {
            let tag = RawWord::atom(atoms.intern("freeze_handoff"));
            let tok_w = from_u64(heap, h_tok);
            heap.alloc_tuple(&[tag, tok_w])
        });
        send_ctrl_to_actor(&atoms, &dir, actor.pid, det);
        Ok(rx)
    }

    /// Stop `actor` after its handoff freeze was abandoned, failing its pending work with
    /// `err`.
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    pub(crate) fn abandon_beam_handoff(&self, actor: &BeamGrainActor, err: &GrainError) {
        if let Some((atoms, dir, _, nodes)) = self.beam.vm_handles() {
            abort_beam_actor_as_zombie(self, actor, &atoms, &dir, &nodes, err);
        }
    }

    /// End the live handoff of `actor`'s grain: the activation stops. Returns the mail that
    /// reached it during the handoff, in arrival order, and who waits for it to passivate.
    /// After a move, the slot holds later mail in `moved`, behind the returned mail;
    /// otherwise it is freed, unless a successor has claimed it.
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    pub(crate) fn finish_beam_handoff(
        &self,
        actor: &BeamGrainActor,
        moved: Option<(MoveQueue, Option<erly_symbols::NodeName>)>,
    ) -> (Vec<GrainEnvelope>, Vec<ReplyResponder>) {
        // First, so that no caller finds the slot free once the activation refuses mail.
        let replaced = moved.and_then(|(queue, dest)| {
            self.slots.start_moving_out(&actor.key, queue, dest, |resident| {
                matches!(resident, ResidentHandle::Beam(cur) if cur.init_token == actor.init_token)
            })
        });
        let ended = {
            let mut cell = actor.cell.lock().unwrap_or_else(PoisonError::into_inner);
            cell.handoff = HandoffStage::Ended;
            cell.stopped_with.get_or_insert(GrainError::GrainNotFound);
            (
                cell.forwarding.drain_stub_queue(),
                cell.take_all_passivation_waiters(),
            )
        };
        self.beam.unregister_actor(
            self,
            actor,
            Ok(PassivationOutcome::Evicted { epoch: actor.epoch }),
        );
        drop(replaced);
        ended
    }

    /// [`Self::finish_beam_handoff`] of a grain that did not move: the mail that reached the
    /// activation goes, in arrival order, to a new one.
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    pub(crate) fn end_beam_handoff(self: &Arc<Self>, actor: &BeamGrainActor) {
        let (held, passivations) = self.finish_beam_handoff(actor, None);
        let moving = GrainError::HandoffFailed("the grain was moving".into());
        resolve_all(passivations, &Err(moving));
        self.dispatch_mail_again(&actor.key, held);
    }

    /// Whether `actor` may queue another request.
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    pub(crate) fn beam_actor_has_room(actor: &BeamGrainActor) -> bool {
        !actor.is_full(&lock(&actor.cell))
    }

    /// Queue `env` on `actor`, whose grain has accepted it before. Never waits, and hands
    /// `env` back if the activation stopped or its process exited.
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    pub(crate) fn admit_to_beam_actor(
        &self,
        actor: &BeamGrainActor,
        env: GrainEnvelope,
    ) -> Result<(), GrainEnvelope> {
        let Some((atoms, dir, _, _)) = self.beam.vm_handles() else {
            return Err(env);
        };
        let mut cell = lock(&actor.cell);
        if cell.stopped_with.is_some() || cell.forwarding.stub_reply().is_some() {
            return Err(env);
        }
        let Err(admitted) = cell.forwarding.route_incoming(env) else {
            return Ok(());
        };
        let (chain_id, env_id) = self.insert_beam_envelope(actor, &mut cell, admitted);
        if !cell.ready {
            cell.pre_ready_env_ids.push((chain_id, env_id));
            return Ok(());
        }
        signal_admitted(&atoms, &dir, actor.pid, &cell, chain_id, env_id);
        if dir.is_alive(actor.pid) {
            return Ok(());
        }
        let withdrawn = cell.envelopes.remove(&env_id);
        drop(cell);
        withdrawn.map_or(Ok(()), |inbound| {
            Err(convert_beam_env_to_grain_env(self, inbound))
        })
    }

    /// Start a grain that moved here at `epoch` from `loaded`, as `beam_type`. Its slot does
    /// not name it yet; `booted` gets the outcome of the start.
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    pub(crate) fn start_moved_beam_grain(
        self: &Arc<Self>,
        key: GrainKey,
        beam_type: &BeamGrainType,
        epoch: GrainEpoch,
        loaded: LoadedGrainRecord,
        booted: BootSignal,
    ) -> Result<Arc<BeamGrainActor>, GrainError> {
        let (atoms, dir, _, _) = self
            .beam
            .vm_handles()
            .ok_or_else(|| GrainError::HandoffFailed("BEAM VM handles unavailable".into()))?;
        let reminders = loaded.reminders.clone();
        let pending = prepare_beam_actor(
            self,
            &atoms,
            key.clone(),
            beam_type,
            ReservedPid::new(&dir)?,
            BeamBoot {
                loaded: Some(loaded),
                booted: Some(booted),
                ..BeamBoot::at(epoch)
            },
        )?;
        for reminder in reminders {
            self.schedule_reminder_local(key.clone(), epoch, reminder);
        }
        Ok(pending.start(&atoms))
    }
}

fn abort_beam_actor_as_zombie(
    host: &GrainHost,
    actor: &BeamGrainActor,
    atoms: &AtomTable,
    dir: &PidSlotDirectory,
    nodes: &NodeIdentityTable,
    err: &GrainError,
) {
    if !actor.zombie_killed.swap(true, Ordering::AcqRel) && is_fence_error(err) {
        host.record_stale_epoch_kill_pub(&actor.key, actor.epoch);
    }
    let settlement = if host.is_stopped() {
        Ok(PassivationOutcome::Shutdown)
    } else {
        eviction_outcome(actor.epoch, err)
    };
    settle_stopped_beam_actor(host, actor, atoms, dir, nodes, (err, err), settlement);
    let evict = DetachedTerm::immediate(RawWord::atom(atoms.intern("evict_zombie")));
    send_ctrl_to_actor(atoms, dir, actor.pid, evict);
}

/// Unregister the stopped activation `actor` and answer its work: the turns it started, and
/// the callers coalesced on them, fail with `turn_err`; the caller of a turn that storage is
/// still writing learns that its outcome is unknown; the mail it never ran, its merge, and
/// later mail that reaches it fail with `queued_err`.
fn settle_stopped_beam_actor(
    host: &GrainHost,
    actor: &BeamGrainActor,
    atoms: &AtomTable,
    dir: &PidSlotDirectory,
    nodes: &NodeIdentityTable,
    (turn_err, queued_err): (&GrainError, &GrainError),
    settlement: crate::grain_host::slot_table::PassivationResult,
) {
    actor.end_boot(&Err(queued_err.clone()));

    let (storing, drained_frames, drained_envs, drained_forwarding, live_merge, passivations) = {
        let mut cell = actor.cell.lock().unwrap_or_else(PoisonError::into_inner);
        cell.state = None;
        if cell.stopped_with.is_none() {
            cell.stopped_with = Some(queued_err.clone());
        }
        let storing = core::mem::take(&mut cell.storing);
        let frames = core::mem::take(&mut cell.turn_stack);
        let envs: Vec<BeamInboundKind> =
            core::mem::take(&mut cell.envelopes).into_values().collect();
        cell.forwarding.begin_freeze();
        let fwd = cell.forwarding.drain_stub_queue();
        let passivations = cell.take_all_passivation_waiters();
        (
            storing,
            frames,
            envs,
            fwd,
            cell.live_merge.take(),
            passivations,
        )
    };
    host.directory()
        .invalidate_if_epoch_at_most(&actor.key, actor.epoch);
    host.beam.unregister_actor(host, actor, settlement);
    // Answered here, not on a worker: the write may hold up every one.
    storing.fail_unknown(host, atoms, dir, nodes);
    resolve_all(passivations, &Err(queued_err.clone()));
    if let Some(merge) = live_merge {
        merge.done.resolve(Err(queued_err.clone()));
    }
    let inf_waiters = actor
        .in_flight_dedup
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .drain_all();

    let total_waiters =
        drained_frames.len() + drained_envs.len() + inf_waiters.len() + drained_forwarding.len();
    // A stopping host answers them here: its worker threads may stop first.
    if total_waiters > 4
        && !host.is_stopped()
        && let Some(host_arc) = exit_watch_for_atoms(atoms).and_then(|w| {
            w.host
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .upgrade()
        })
        && let Some((at_arc, dir_arc, _, nodes_arc)) = host_arc.beam.vm_handles()
    {
        let turn_err = turn_err.clone();
        let queued_err = queued_err.clone();
        let host_bg = Arc::clone(&host_arc);
        let answer_all = OnDrop(Some(Box::new(move || {
            for frame in drained_frames {
                if let Some(caller) = frame.caller {
                    caller.resolve_bytes(
                        &host_bg,
                        &at_arc,
                        &dir_arc,
                        &nodes_arc,
                        Err(turn_err.clone()),
                    );
                }
                fail_reminder_ack(frame.reminder_ack, &turn_err);
            }
            for inbound in drained_envs {
                fail_inbound(
                    &host_bg,
                    &at_arc,
                    &dir_arc,
                    &nodes_arc,
                    inbound,
                    queued_err.clone(),
                );
            }
            for (_, waiters) in inf_waiters {
                for w in waiters {
                    w.resolve_bytes(
                        &host_bg,
                        &at_arc,
                        &dir_arc,
                        &nodes_arc,
                        Err(turn_err.clone()),
                    );
                }
            }
            for fenv in drained_forwarding {
                abort_envelope(fenv, &queued_err);
            }
        })));
        host_arc.spawn_blocking_io(move || drop(answer_all));
        return;
    }

    for frame in drained_frames {
        if let Some(caller) = frame.caller {
            caller.resolve_bytes(host, atoms, dir, nodes, Err(turn_err.clone()));
        }
        fail_reminder_ack(frame.reminder_ack, turn_err);
    }
    for inbound in drained_envs {
        fail_inbound(host, atoms, dir, nodes, inbound, queued_err.clone());
    }
    for (_, waiters) in inf_waiters {
        for w in waiters {
            w.resolve_bytes(host, atoms, dir, nodes, Err(turn_err.clone()));
        }
    }
    for fenv in drained_forwarding {
        abort_envelope(fenv, queued_err);
    }
}

/// The BEAM atom naming a [`ReconcileRefusal`].
const fn reconcile_refusal_atom(why: ReconcileRefusal) -> &'static str {
    match why {
        ReconcileRefusal::OwnTurn => "own_turn",
        ReconcileRefusal::MainCopyNotLocal => "main_copy_not_local",
    }
}

fn convert_beam_env_to_grain_env(host: &GrainHost, kind: BeamInboundKind) -> GrainEnvelope {
    match kind {
        BeamInboundKind::Call {
            chain_id,
            request_id,
            payload_etf,
            caller,
            ..
        } => {
            let resp = create_forwarding_responder(host, caller);
            GrainEnvelope::Call {
                chain_id,
                request_id,
                payload: payload_etf,
                reply: resp,
            }
        }
        BeamInboundKind::Cast {
            chain_id,
            payload_etf,
        } => GrainEnvelope::Cast {
            chain_id: Some(chain_id),
            payload: payload_etf,
        },
        BeamInboundKind::Reminder { delivery, ack, .. } => GrainEnvelope::Reminder {
            delivery,
            ack_tx: ack,
        },
        BeamInboundKind::Merge { done, activate, .. } => GrainEnvelope::MergeBranches {
            branches: Vec::new(),
            done,
            activate,
        },
    }
}

fn create_forwarding_responder(host: &GrainHost, caller: Option<PendingCaller>) -> ReplyResponder {
    match caller {
        Some(PendingCaller::Host(r)) => r,
        Some(PendingCaller::Beam {
            caller_pid,
            reply_ref,
            wait,
            cancel_token,
        }) => {
            let host_name = host.node_name_str();
            let creation = host.local_creation();
            let atoms_w = host
                .beam
                .atoms_weak
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            let watch_opt = host
                .beam
                .exit_watch
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            let cancelled = wait.cancelled_flag();
            ReplyResponder::from_cancellable_callback(
                move |res| {
                    if let Some(aw) = atoms_w
                        && let Some(at) = aw.upgrade()
                        && let Some((_, d, _, n)) = lookup_beam_vm_attachment(&at)
                    {
                        wait.deliver(|| {
                            let _ = deliver_reply_to_beam_caller_with_node(
                                &host_name, creation, &at, &d, &n, caller_pid, &reply_ref, &res,
                            );
                        });
                    }
                    if let Some(host_arc) = watch_opt.as_ref().and_then(|w| {
                        w.host
                            .read()
                            .unwrap_or_else(PoisonError::into_inner)
                            .upgrade()
                    }) {
                        host_arc.beam.remove_cancel_token(cancel_token);
                    }
                },
                cancelled,
            )
        }
        None => ReplyResponder::detached(),
    }
}

// ============================================================================
// Options Parsing for `dreamvm_grain:register_type/2`
// ============================================================================

fn parse_u32(env: &CoreBifEnv<'_, '_, '_>, raw: RawWord) -> Result<u32, BifErr> {
    env.as_u64(raw)
        .and_then(|n| u32::try_from(n).ok())
        .ok_or(BifErr::BadArg)
}

fn parse_positive_u32(env: &CoreBifEnv<'_, '_, '_>, raw: RawWord) -> Result<u32, BifErr> {
    match parse_u32(env, raw)? {
        0 => Err(BifErr::BadArg),
        n => Ok(n),
    }
}

fn parse_beam_grain_options(
    env: &mut CoreBifEnv<'_, '_, '_>,
    opts_raw: RawWord,
) -> Result<(GrainOptions, Option<String>), BifErr> {
    let pairs = env.collect_map_pairs(opts_raw).ok_or(BifErr::BadArg)?;
    let mut opts = GrainOptions::single();
    let mut custom_max_act = DEFAULT_MAX_CONCURRENT_ACTIVATIONS;
    let mut is_stateless: Option<u32> = None;
    // `lease_ttl` sets the lease of a `consistency` grain wherever it comes in the map.
    let mut lease_ttl: Option<Duration> = None;
    let mut storage_dir: Option<String> = None;

    for (k, v) in pairs {
        let key_name = env.atom_str(k).ok_or(BifErr::BadArg)?;
        match key_name.as_str() {
            "module" => {
                if env.atom_str(v).is_none() {
                    return Err(BifErr::BadArg);
                }
            }
            "mode" => {
                if let Some(a) = env.atom_str(v) {
                    match a.as_str() {
                        "single" => is_stateless = None,
                        "stateless_worker" => {
                            is_stateless = Some((env.meta.schedulers.max(1)) as u32);
                        }
                        _ => return Err(BifErr::BadArg),
                    }
                } else if let Some([tag, n_w]) = tuple2(env, v)
                    && env.atom_str(tag).as_deref() == Some("stateless_worker")
                {
                    is_stateless = Some(parse_positive_u32(env, n_w)?);
                } else {
                    return Err(BifErr::BadArg);
                }
            }
            "max_concurrent_activations" => {
                custom_max_act = parse_positive_u32(env, v)?;
            }
            "durability" => match env.atom_str(v).as_deref() {
                Some("none") => opts.durability = DurabilityMode::None,
                Some("snapshot") => opts.durability = DurabilityMode::Snapshot,
                Some("journal") => opts.durability = DurabilityMode::Journal,
                _ => return Err(BifErr::BadArg),
            },
            "journal_filter" => match env.atom_str(v).as_deref() {
                Some("all") => opts.journal_filter = JournalFilter::All,
                Some("calls_and_reminders_only") => {
                    opts.journal_filter = JournalFilter::CallsAndRemindersOnly;
                }
                _ => return Err(BifErr::BadArg),
            },
            "partition" => {
                if let Some(a) = env.atom_str(v) {
                    match a.as_str() {
                        "consistency" => {
                            opts.partition = PartitionPolicy::Consistency {
                                lease_ttl: DEFAULT_LEASE_TTL,
                            };
                        }
                        "availability" => opts.partition = PartitionPolicy::Availability,
                        _ => return Err(BifErr::BadArg),
                    }
                } else if let Some([tag, ttl_w]) = tuple2(env, v)
                    && env.atom_str(tag).as_deref() == Some("consistency")
                    && let Some(ms) = env.as_i64(ttl_w)
                    && ms > 0
                {
                    opts.partition = PartitionPolicy::Consistency {
                        lease_ttl: Duration::from_millis(ms as u64),
                    };
                } else {
                    return Err(BifErr::BadArg);
                }
            }
            "lease_ttl" => {
                let ms = env.as_i64(v).ok_or(BifErr::BadArg)?;
                if ms <= 0 {
                    return Err(BifErr::BadArg);
                }
                lease_ttl = Some(Duration::from_millis(ms as u64));
            }
            "reentrancy" => match env.atom_str(v).as_deref() {
                Some("none") => opts.reentrancy = ReentrancyPolicy::None,
                Some("call_chain") => opts.reentrancy = ReentrancyPolicy::CallChain,
                Some("interleave") => opts.reentrancy = ReentrancyPolicy::Interleave,
                _ => return Err(BifErr::BadArg),
            },
            "idle_timeout" => {
                if let Some(a) = env.atom_str(v) {
                    match a.as_str() {
                        "none" | "infinity" | "nil" => opts.idle_timeout = None,
                        _ => return Err(BifErr::BadArg),
                    }
                } else if let Some(ms) = env.as_i64(v)
                    && ms >= 0
                {
                    opts.idle_timeout = Some(Duration::from_millis(ms as u64));
                } else {
                    return Err(BifErr::BadArg);
                }
            }
            "drain_window" => {
                let ms = env.as_i64(v).ok_or(BifErr::BadArg)?;
                if ms < 0 {
                    return Err(BifErr::BadArg);
                }
                opts.drain_window = Duration::from_millis(ms as u64);
            }
            "schema" => {
                opts.schema = parse_positive_u32(env, v)?;
            }
            "dedup_capacity" => {
                opts.dedup_capacity = parse_positive_u32(env, v)? as usize;
            }
            "max_journal_entries_before_snapshot" => {
                opts.max_journal_entries_before_snapshot = parse_u32(env, v)? as usize;
            }
            "max_queued_requests" => {
                opts.max_queued_requests = parse_positive_u32(env, v)? as usize;
            }
            "storage_dir" => {
                let bytes = read_bin_vec(env, v).ok_or(BifErr::BadArg)?;
                let path_s = String::from_utf8(bytes).map_err(|_| BifErr::BadArg)?;
                storage_dir = Some(path_s);
            }
            // The options merge a module's `__grain_options__/0` defaults with the caller's
            // map, so a key this host does not use is ignored rather than refused.
            _ => {}
        }
    }

    if let (Some(ttl), PartitionPolicy::Consistency { lease_ttl }) =
        (lease_ttl, &mut opts.partition)
    {
        *lease_ttl = ttl;
    }
    opts.activation = match is_stateless {
        Some(w) => ActivationMode::StatelessWorker {
            max_local_workers: w,
        },
        None => ActivationMode::Single {
            max_concurrent_activations: custom_max_act,
        },
    };
    if opts.drain_window == Duration::ZERO {
        opts.drain_window = DEFAULT_DRAIN_WINDOW;
    }

    Ok((opts, storage_dir))
}

// ============================================================================
// `#[bif]` Implementations (`dreamvm_grain`)
// ============================================================================

type HostAndBeamVmHandles = (
    Arc<GrainHost>,
    Arc<AtomTable>,
    Arc<PidSlotDirectory>,
    CodeServerView,
    Arc<NodeIdentityTable>,
);

fn host_and_vm_for_bif(env: &CoreBifEnv<'_, '_, '_>) -> Option<HostAndBeamVmHandles> {
    let host = GrainHost::for_atoms(env.meta.atoms)?;
    let (atoms, dir, cs_view, nodes) = lookup_beam_vm_attachment(env.meta.atoms)?;
    host.beam.bind_atoms(&atoms);
    host.beam.attach_exit_watch(&host, &atoms);
    Some((host, atoms, dir, cs_view, nodes))
}

/// Register `beam_type` once the rewrite commits in progress are stored, and return the type
/// it replaces, which the caller drops after the locks are released.
fn publish_beam_type(
    host: &GrainHost,
    grain_type: Atom,
    mut beam_type: BeamGrainType,
) -> Result<Option<BeamGrainType>, GrainError> {
    let _no_commits = host
        .beam
        .rewrite_commits
        .write()
        .unwrap_or_else(PoisonError::into_inner);
    let _registering = host.claim_type_kind(&grain_type, GrainKind::Beam)?;
    let mut types = write_lock(&host.beam.types);
    if let Some(old) = types.get(&grain_type)
        && old.module_name == beam_type.module_name
        && old.options == beam_type.options
        && Arc::ptr_eq(&old.store, &beam_type.store)
    {
        beam_type.runs_as = old.runs_as;
    }
    Ok(types.insert(grain_type, beam_type))
}

/// Register a BEAM grain type on the VM's [`GrainHost`].
///
/// stability: internal
#[bif(
    raw,
    module = "__dreamvm_host",
    name = "__bif_register_type__",
    arity = 3
)]
fn impl_bif_register_type<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(gt_raw), Some(mod_raw), Some(opts_raw)) = (
        args.first().map(|v| v.raw(BIF_RAW)),
        args.get(1).map(|v| v.raw(BIF_RAW)),
        args.get(2).map(|v| v.raw(BIF_RAW)),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    let (Some(gt_str), Some(mod_str)) = (env.atom_str(gt_raw), env.atom_str(mod_raw)) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Ok(gt_atom) = Atom::from_utf8(gt_str.as_bytes()) else {
        return BifRet::err(BifErr::BadArg);
    };
    let (options, storage_dir) = match parse_beam_grain_options(env, opts_raw) {
        Ok(v) => v,
        Err(e) => return BifRet::err(e),
    };
    let Some((host, _, _, _, _)) = host_and_vm_for_bif(env) else {
        return env.ret_error_atom("notsup");
    };
    // The store may call back into this host, so it is opened and read before the kind is
    // claimed, and the replaced type is dropped after the claim ends.
    let store: Arc<dyn GrainStorageAdapter> = if let Some(dir_path) = storage_dir {
        match host.beam.open_filesystem_store(Path::new(&dir_path)) {
            Ok(fs_store) => fs_store,
            Err(se) => {
                let ge = GrainError::Storage(se);
                return match alloc_grain_error_term(env, &ge) {
                    Ok(w) => env.ret_raw(w),
                    Err(e) => BifRet::err(e),
                };
            }
        }
    } else {
        host.default_store()
    };

    let reminders = match GrainHost::stored_reminders(&gt_atom, store.as_ref()) {
        Ok(reminders) => reminders,
        Err(err) => {
            return match alloc_grain_error_term(env, &err) {
                Ok(w) => env.ret_raw(w),
                Err(e) => BifRet::err(e),
            };
        }
    };

    let registration = host.next_seq();
    let beam_type = BeamGrainType {
        module_name: mod_str,
        options,
        store,
        registration,
        runs_as: registration,
    };
    let replaced = match publish_beam_type(&host, gt_atom.clone(), beam_type) {
        Ok(replaced) => replaced,
        Err(err) => {
            return match alloc_grain_error_term(env, &err) {
                Ok(w) => env.ret_raw(w),
                Err(e) => BifRet::err(e),
            };
        }
    };
    let current = host.beam.get_type(&gt_atom).map(|current| current.runs_as);
    if replaced
        .as_ref()
        .is_some_and(|old| Some(old.runs_as) != current)
    {
        host.retire_superseded(&gt_atom);
    }
    drop(replaced);
    host.schedule_stored_reminders(reminders);
    host.sync_cluster_lease_ttl();
    env.ret_atom_str("ok")
}

/// Check whether the current outbound `dreamvm_grain:call/2,3` has a recorded replay completion.
///
/// stability: internal
#[bif(
    raw,
    module = "__dreamvm_host",
    name = "__bif_pre_outbound_call__",
    arity = 0
)]
fn impl_bif_pre_outbound_call<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some((host, _, _, _, nodes)) = host_and_vm_for_bif(env) else {
        return env.ret_atom_str("not_replaying");
    };
    let Some(actor) = host.beam.actor_for_pid(env.meta.self_pid) else {
        return env.ret_atom_str("not_replaying");
    };

    let step = actor
        .cell
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .replay_step();
    let bytes = match step {
        ReplayStep::Recorded(bytes) => bytes,
        ReplayStep::Live => {
            return refuse_unrecordable(env, &actor)
                .unwrap_or_else(|| env.ret_atom_str("not_replaying"));
        }
        ReplayStep::Diverged => return ret_replayed_divergence(env),
    };

    let Some(val) = decode_recorded(env, &host, &nodes, &actor, &bytes) else {
        return ret_replayed_divergence(env);
    };
    let res = env
        .intern_atom("replayed")
        .and_then(|tag| env.alloc_tuple(&[tag, val]));
    match res {
        Ok(w) => env.ret_raw(w),
        Err(e) => BifRet::err(e),
    }
}

fn parse_call_opts(
    env: &mut CoreBifEnv<'_, '_, '_>,
    raw: RawWord,
) -> Result<(Option<u64>, Option<RequestId>), BifErr> {
    if env.atom_str(raw).as_deref() == Some("infinity") {
        return Ok((None, None));
    }
    if let Some(ms) = env.as_i64(raw) {
        if ms < 0 {
            return Err(BifErr::BadArg);
        }
        return Ok((Some(ms as u64), None));
    }
    if env.is_map(raw) {
        let pairs = env.collect_map_pairs(raw).ok_or(BifErr::BadArg)?;
        let mut timeout_ms = Some(DEFAULT_CALL_TIMEOUT_MS);
        let mut req_id = None;
        for (k, v) in pairs {
            let key_s = env.atom_str(k).ok_or(BifErr::BadArg)?;
            match key_s.as_str() {
                "timeout" => {
                    if env.atom_str(v).as_deref() == Some("infinity") {
                        timeout_ms = None;
                    } else if let Some(ms) = env.as_i64(v)
                        && ms >= 0
                    {
                        timeout_ms = Some(ms as u64);
                    } else {
                        return Err(BifErr::BadArg);
                    }
                }
                "request_id" => {
                    let parsed = parse_u128_from_bif(env, v).ok_or(BifErr::BadArg)?;
                    req_id = Some(RequestId(parsed));
                }
                // Like `register_type/2` options, a key this host does not use is ignored.
                _ => {}
            }
        }
        return Ok((timeout_ms, req_id));
    }
    Err(BifErr::BadArg)
}

fn build_wait_ctx_word<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    caller_actor: Option<&Arc<BeamGrainActor>>,
) -> Result<(Option<ChainId>, bool, RawWord), BifErr> {
    let Some(actor) = caller_actor else {
        return Ok((None, false, env.intern_atom("none")?));
    };
    let (chain_opt, record_effect, chain_keys) = {
        let cell = actor.cell.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(top) = cell.turn_stack.last() else {
            return Ok((None, false, env.intern_atom("none")?));
        };
        let rec = top.replay != TurnReplay::Committed
            && top.should_journal
            && actor.options.durability == DurabilityMode::Journal;
        let keys: Vec<ChainId> = cell.turn_stack.iter().map(|f| f.chain_id).collect();
        (Some(top.chain_id), rec, keys)
    };

    let t_true = env.intern_atom("true")?;
    let mut map_pairs = Vec::with_capacity(chain_keys.len());
    for ck in chain_keys {
        map_pairs.push((env.alloc_bytes(&ck.as_u128().to_le_bytes())?, t_true));
    }
    let chains_map = env.alloc_map_from_pairs(&map_pairs)?;
    let reent_str = match actor.options.reentrancy {
        ReentrancyPolicy::None => "none",
        ReentrancyPolicy::CallChain => "call_chain",
        ReentrancyPolicy::Interleave => "interleave",
    };
    let tok_w = env.alloc_u64(actor.init_token);
    let mod_w = env.intern_atom(&actor.module_name)?;
    let reent_w = env.intern_atom(reent_str)?;
    let ctx_tup = env.alloc_tuple(&[tok_w, mod_w, reent_w, chains_map])?;
    Ok((chain_opt, record_effect, ctx_tup))
}

/// Atomically ensure the internal `__dreamvm_grain_host` BEAM module is loaded into this
/// VM's `CodeServer`, enqueuing it at most once per code-server generation.
///
/// stability: internal
#[bif(
    raw,
    module = "__dreamvm_host",
    name = "__bif_ensure_grain_host_loaded__",
    arity = 0
)]
fn impl_bif_ensure_grain_host_loaded<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    match ensure_grain_host_loaded_for_atoms(env.meta.atoms) {
        Some(true) | None => env.ret_atom_str("ok"),
        Some(false) => env.ret_atom_str("pending"),
    }
}

/// Cancel a pending outbound grain call after timeout so late replies are suppressed
/// and spawned async dispatch tasks abort cleanly.
///
/// stability: internal
#[bif(
    raw,
    module = "__dreamvm_host",
    name = "__bif_cancel_reply__",
    arity = 1
)]
fn impl_bif_cancel_reply<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(token) = args.first().and_then(|v| env.as_u64(v.raw(BIF_RAW))) else {
        return env.ret_atom_str("ok");
    };
    if let Some((host, _, _, _, _)) = host_and_vm_for_bif(env) {
        host.beam.cancel_call_token(&host, token);
    }
    env.ret_atom_str("ok")
}

/// Dispatch an outbound `dreamvm_grain:call/2,3` to a local or remote BEAM/Rust grain.
///
/// stability: internal
#[bif(
    raw,
    module = "__dreamvm_host",
    name = "__bif_dispatch_call__",
    arity = 4
)]
fn impl_bif_dispatch_call<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(target_raw), Some(req_raw), Some(opts_raw), Some(ref_raw)) = (
        args.first().map(|v| v.raw(BIF_RAW)),
        args.get(1).map(|v| v.raw(BIF_RAW)),
        args.get(2).map(|v| v.raw(BIF_RAW)),
        args.get(3).map(|v| v.raw(BIF_RAW)),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some((host, atoms, dir, _, nodes)) = host_and_vm_for_bif(env) else {
        return env.ret_error_atom("notsup");
    };
    let node_name = host.node_name_str();
    let creation = host.local_creation();

    let key = match encode_beam_grain_key(env, &nodes, &node_name, creation, target_raw) {
        Ok(k) => k,
        Err(e) => return BifRet::err(e),
    };
    let (timeout_opt, request_id) = match parse_call_opts(env, opts_raw) {
        Ok(v) => v,
        Err(e) => return BifRet::err(e),
    };
    let req_etf = match encode_word_to_etf(env, &nodes, &node_name, creation, req_raw) {
        Ok(b) => b,
        Err(e) => return BifRet::err(e),
    };
    let Ok(reply_ref_slab) = DetachedTermSlab::from_heap(&env.ctx.heap, ref_raw) else {
        return BifRet::err(BifErr::SystemLimit);
    };
    let reply_ref_arc = Arc::new(reply_ref_slab);

    let caller_actor = host.beam.actor_for_pid(env.meta.self_pid);
    // A grain passivating calls its own key from `passivate/1`: the call would wait in its
    // own freeze buffer while the freeze waits for the callback. Refuse it, as `gen_server`
    // refuses a call to itself.
    if caller_actor.as_ref().is_some_and(|own| {
        own.key == key
            && !own
                .cell
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .forwarding
                .is_active()
    }) {
        let refused = (|| -> Result<RawWord, BifErr> {
            let imm = env.intern_atom("immediate")?;
            let no_record = env.intern_atom("false")?;
            let error = env.intern_atom("error")?;
            let reason = env.intern_atom("calling_self")?;
            let outcome = env.alloc_tuple(&[error, reason])?;
            env.alloc_tuple(&[imm, no_record, outcome])
        })();
        return match refused {
            Ok(w) => env.ret_raw(w),
            Err(e) => BifRet::err(e),
        };
    }
    let (inherited_chain, record_eff, wait_ctx_w) =
        match build_wait_ctx_word(env, caller_actor.as_ref()) {
            Ok(v) => v,
            Err(e) => return BifRet::err(e),
        };
    let cid = inherited_chain.unwrap_or_else(|| {
        ChainId(mint_128_token(
            key.stable_hash(),
            current_epoch_ms(),
            host.next_seq(),
        ))
    });

    let rec_atom = match env.intern_atom(if record_eff { "true" } else { "false" }) {
        Ok(a) => a,
        Err(e) => return BifRet::err(e),
    };
    let timeout_w = match timeout_opt {
        Some(ms) => env.alloc_u64(ms),
        None => match env.intern_atom("infinity") {
            Ok(a) => a,
            Err(e) => return BifRet::err(e),
        },
    };
    let cancel_token = host.next_seq();
    let cancel_tok_w = env.alloc_u64(cancel_token);
    let wait = Arc::new(CallerWait::default());
    let caller_pid = env.meta.self_pid;
    let caller = PendingCaller::Beam {
        caller_pid,
        reply_ref: reply_ref_arc,
        wait: Arc::clone(&wait),
        cancel_token,
    };

    // 1. Synchronous Rust `SyncGrainSpec` path: offload onto `StorageExecutor` so a BEAM
    //    scheduler OS thread NEVER blocks on synchronous Rust handlers or `FsWalGrainStore`!
    if host.has_sync_type(&key.grain_type) && !host.is_cluster_active() {
        let (reply, slot) = ReplyResponder::new_sync();
        host.beam.register_cancel_token(
            cancel_token,
            caller_pid.0,
            PendingCallCancel {
                wait,
                caller_pid: caller_pid.0,
                awaited: Some(reply.clone()),
                passivation: None,
                #[cfg(feature = "tokio")]
                abort_handle: None,
            },
        );
        let host_spawn = Arc::clone(&host);
        let key_spawn = key.clone();
        let mut caller = WorkerCaller {
            host: Arc::clone(&host),
            caller: Some(caller),
        };
        host.spawn_blocking_io(move || {
            let _guard = CancelTokenGuard {
                host: Arc::clone(&host_spawn),
                token: cancel_token,
            };
            // A shutdown that began before the token was registered did not answer it.
            if host_spawn.is_stopped() {
                reply.resolve(Err(GrainError::GrainNotFound));
            }
            let timeout = timeout_opt.map(Duration::from_millis);
            let res = host_spawn
                .send_sync_call(&key_spawn, Some(cid), request_id, req_etf, reply)
                .and_then(|()| wait_sync_reply_for(&slot, timeout));
            caller.resolve(res);
        });
        let wait_res = (|| -> Result<RawWord, BifErr> {
            let wait_a = env.intern_atom("wait")?;
            env.alloc_tuple(&[
                wait_a,
                ref_raw,
                cancel_tok_w,
                timeout_w,
                rec_atom,
                wait_ctx_w,
            ])
        })();
        return match wait_res {
            Ok(w) => env.ret_raw(w),
            Err(e) => BifRet::err(e),
        };
    }

    // 2. When cluster routing is active OR target is an async Rust `GrainSpec`, route via async
    //    `GrainHost` task on `tokio_handle` without blocking any BEAM scheduler thread!
    #[cfg(feature = "tokio")]
    if (host.is_cluster_active() || host.has_async_type(&key.grain_type))
        && let Some(th) = host.tokio_handle_opt()
    {
        host.beam.register_cancel_token(
            cancel_token,
            caller_pid.0,
            PendingCallCancel {
                wait,
                caller_pid: caller_pid.0,
                awaited: None,
                passivation: None,
                abort_handle: None,
            },
        );
        let host_spawn = Arc::clone(&host);
        let key_spawn = key.clone();
        let join = th.spawn(async move {
            let _guard = CancelTokenGuard {
                host: Arc::clone(&host_spawn),
                token: cancel_token,
            };
            let fut =
                host_spawn.dispatch_polyglot_async_call(&key_spawn, Some(cid), request_id, req_etf);
            let res = match timeout_opt {
                Some(ms) => match tokio::time::timeout(Duration::from_millis(ms), fut).await {
                    Ok(r) => r,
                    Err(_) => Err(GrainError::CallTimedOut),
                },
                None => fut.await,
            };
            if let Some((at, d, _, n)) = host_spawn.beam.vm_handles() {
                caller.resolve_bytes(&host_spawn, &at, &d, &n, res);
            }
        });
        let mut table = lock(&host.beam.pending_call_cancels);
        if let Some(entry) = table.by_token.get_mut(&cancel_token) {
            entry.abort_handle = Some(join.abort_handle());
        } else {
            join.abort();
        }
        drop(table);
        let wait_res = (|| -> Result<RawWord, BifErr> {
            let wait_a = env.intern_atom("wait")?;
            env.alloc_tuple(&[
                wait_a,
                ref_raw,
                cancel_tok_w,
                timeout_w,
                rec_atom,
                wait_ctx_w,
            ])
        })();
        return match wait_res {
            Ok(w) => env.ret_raw(w),
            Err(e) => BifRet::err(e),
        };
    }

    // 3. Direct local BEAM grain path (`0` `tokio` required — works on `SimCluster` & `MultiSchedulerPool`!).
    //    If the target grain is not already live-resident (cold, `Activating`, or `Purging`),
    //    offload resolution/activation onto `StorageExecutor` so the BEAM scheduler thread never
    //    parks in `wait_sync_slot` or blocks on disk I/O.
    let needs_offload = host
        .beam
        .get_type(&key.grain_type)
        .is_some_and(|_| !host.slots.is_live_resident(&key));
    host.beam.register_cancel_token(
        cancel_token,
        caller_pid.0,
        PendingCallCancel {
            wait,
            caller_pid: caller_pid.0,
            awaited: None,
            passivation: None,
            #[cfg(feature = "tokio")]
            abort_handle: None,
        },
    );
    if needs_offload {
        let host_spawn = Arc::clone(&host);
        let key_spawn = key.clone();
        let mut caller = WorkerCaller {
            host: Arc::clone(&host),
            caller: Some(caller),
        };
        host.spawn_blocking_io(move || {
            let target_actor = match host_spawn.resolve_or_activate_beam(&key_spawn) {
                Ok(a) => a,
                Err(err) => return caller.resolve(Err(err)),
            };
            if let Some((at, d, _, n)) = host_spawn.beam.vm_handles()
                && let Some(caller) = caller.caller.take()
            {
                enqueue_beam_call_to_actor(
                    &host_spawn,
                    &at,
                    &d,
                    &n,
                    &target_actor,
                    caller_pid,
                    cid,
                    request_id,
                    req_etf,
                    caller,
                );
            }
        });
        let wait_res = (|| -> Result<RawWord, BifErr> {
            let wait_a = env.intern_atom("wait")?;
            env.alloc_tuple(&[
                wait_a,
                ref_raw,
                cancel_tok_w,
                timeout_w,
                rec_atom,
                wait_ctx_w,
            ])
        })();
        return match wait_res {
            Ok(w) => env.ret_raw(w),
            Err(e) => BifRet::err(e),
        };
    }

    let target_actor = match host.resolve_or_activate_beam(&key) {
        Ok(a) => a,
        Err(err) => {
            host.beam.remove_cancel_token(cancel_token);
            let res_w = (|| -> Result<RawWord, BifErr> {
                let imm = env.intern_atom("immediate")?;
                let e_w = alloc_grain_error_term(env, &err)?;
                env.alloc_tuple(&[imm, rec_atom, e_w])
            })();
            return match res_w {
                Ok(w) => env.ret_raw(w),
                Err(e) => BifRet::err(e),
            };
        }
    };

    enqueue_beam_call_to_actor(
        &host,
        &atoms,
        &dir,
        &nodes,
        &target_actor,
        caller_pid,
        cid,
        request_id,
        req_etf,
        caller,
    );

    let wait_res = (|| -> Result<RawWord, BifErr> {
        let wait_a = env.intern_atom("wait")?;
        env.alloc_tuple(&[
            wait_a,
            ref_raw,
            cancel_tok_w,
            timeout_w,
            rec_atom,
            wait_ctx_w,
        ])
    })();
    match wait_res {
        Ok(w) => env.ret_raw(w),
        Err(e) => BifRet::err(e),
    }
}

#[allow(clippy::too_many_arguments)]
fn enqueue_beam_call_to_actor(
    host: &Arc<GrainHost>,
    atoms: &AtomTable,
    dir: &PidSlotDirectory,
    nodes: &NodeIdentityTable,
    target_actor: &Arc<BeamGrainActor>,
    caller_pid: RawWord,
    cid: ChainId,
    request_id: Option<RequestId>,
    req_etf: Vec<u8>,
    caller_entry: PendingCaller,
) {
    target_actor
        .last_active_mono_ms
        .store(current_monotonic_ms(), Ordering::Release);
    let mut cell = target_actor
        .cell
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if let Some(stop_err) = cell.stopped_with.clone() {
        drop(cell);
        caller_entry.resolve_bytes(host, atoms, dir, nodes, Err(stop_err));
    } else if cell.forwarding.is_active() && target_actor.is_full(&cell) {
        drop(cell);
        let full = Err(GrainError::ActivationQueueFull);
        caller_entry.resolve_bytes(host, atoms, dir, nodes, full);
    } else if cell.forwarding.is_active() {
        let env_id = host.next_seq();
        cell.envelopes.insert(
            env_id,
            BeamInboundKind::Call {
                chain_id: cid,
                request_id,
                from_pid: Some(caller_pid),
                payload_etf: req_etf,
                caller: Some(caller_entry),
            },
        );
        if cell.ready {
            drop(cell);
            signal_or_withdraw(host, atoms, dir, nodes, target_actor, cid, env_id);
        } else {
            cell.pre_ready_env_ids.push((cid, env_id));
        }
    } else {
        let resp = create_forwarding_responder(host, Some(caller_entry));
        drop(cell);
        host.enqueue_envelope_to_beam_actor(
            target_actor,
            GrainEnvelope::Call {
                chain_id: cid,
                request_id,
                payload: req_etf,
                reply: resp,
            },
        );
    }
}

/// Dispatch a fire-and-forget `dreamvm_grain:cast/2` to a local or remote BEAM/Rust grain.
///
/// stability: internal
#[bif(
    raw,
    module = "__dreamvm_host",
    name = "__bif_dispatch_cast__",
    arity = 2
)]
fn impl_bif_dispatch_cast<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(target_raw), Some(msg_raw)) = (
        args.first().map(|v| v.raw(BIF_RAW)),
        args.get(1).map(|v| v.raw(BIF_RAW)),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some((host, atoms, dir, _, nodes)) = host_and_vm_for_bif(env) else {
        return env.ret_error_atom("notsup");
    };
    let node_name = host.node_name_str();
    let creation = host.local_creation();

    let key = match encode_beam_grain_key(env, &nodes, &node_name, creation, target_raw) {
        Ok(k) => k,
        Err(e) => return BifRet::err(e),
    };
    let msg_etf = match encode_word_to_etf(env, &nodes, &node_name, creation, msg_raw) {
        Ok(b) => b,
        Err(e) => return BifRet::err(e),
    };
    // A cast's outcome is a journaled effect of the sending turn: a replayed turn gets the
    // recorded outcome back and sends nothing.
    let sender = host.beam.actor_for_pid(env.meta.self_pid);
    let (inherited_chain, step, should_record_effect) = match &sender {
        Some(actor) => {
            let mut cell = actor.cell.lock().unwrap_or_else(PoisonError::into_inner);
            let rec = cell.turn_stack.last().is_some_and(|top| {
                top.replay != TurnReplay::Committed
                    && top.should_journal
                    && actor.options.durability == DurabilityMode::Journal
            });
            (
                cell.turn_stack.last().map(|f| f.chain_id),
                cell.replay_step(),
                rec,
            )
        }
        None => (None, ReplayStep::Live, false),
    };
    if let Some(actor) = &sender
        && let Some(replayed) = ret_replayed_outcome(env, &host, &nodes, actor, step)
    {
        return replayed;
    }

    let offload_sync = host.has_sync_type(&key.grain_type) && !host.is_cluster_active();
    let offload_beam_io = host
        .beam
        .get_type(&key.grain_type)
        .is_some_and(|_| !host.slots.is_live_resident(&key));
    let offload_sender_journal = should_record_effect
        && sender
            .as_ref()
            .is_some_and(|a| record_live_effect_needs_io(a));
    if let Some(actor) = &sender
        && let Some(refused) = refuse_unrecordable(env, actor)
    {
        return refused;
    }
    if offload_sync || offload_beam_io {
        let host_spawn = Arc::clone(&host);
        let key_spawn = key.clone();
        return suspend_for_io(env, &host, move |io| {
            let Some((at, d, _, _)) = host_spawn.beam.vm_handles() else {
                return;
            };
            let res = send_grain_cast(&host_spawn, &at, &d, &key_spawn, inherited_chain, msg_etf);
            io.deliver(&at, |heap| {
                let outcome_w = match &res {
                    Ok(()) => RawWord::atom(at.intern("ok")),
                    Err(err) => alloc_error_on_heap_mut(heap, &at, err),
                };
                if should_record_effect {
                    let tag = RawWord::atom(at.intern("record_effect"));
                    Ok(heap.alloc_tuple(&[tag, outcome_w]))
                } else {
                    Ok(outcome_w)
                }
            });
        });
    }

    let outcome = match send_grain_cast(&host, &atoms, &dir, &key, inherited_chain, msg_etf) {
        Ok(()) => env.intern_atom("ok"),
        Err(err) => alloc_grain_error_term(env, &err),
    };
    if offload_sender_journal {
        let res = outcome.and_then(|outcome_w| {
            let tag = env.intern_atom("record_effect")?;
            env.alloc_tuple(&[tag, outcome_w])
        });
        return match res {
            Ok(w) => env.ret_raw(w),
            Err(e) => BifRet::err(e),
        };
    }
    match sender {
        Some(actor) => ret_journaled_outcome(env, &host, &atoms, &dir, &nodes, &actor, outcome),
        None => match outcome {
            Ok(w) => env.ret_raw(w),
            Err(e) => BifRet::err(e),
        },
    }
}

/// Decode the result `actor`'s replayed turn recorded for an effect, or `None` when the
/// bytes no longer decode: the turn then diverged and gets the divergence result.
fn decode_recorded(
    env: &mut CoreBifEnv<'_, '_, '_>,
    host: &GrainHost,
    nodes: &NodeIdentityTable,
    actor: &BeamGrainActor,
    bytes: &[u8],
) -> Option<RawWord> {
    let decoded = decode_etf_into_bif(
        env,
        nodes,
        &host.node_name_str(),
        host.local_creation(),
        bytes,
    );
    if decoded.is_err() {
        actor
            .cell
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .mark_unreadable_recorded();
    }
    decoded.ok()
}

/// The recorded outcome of `actor`'s replayed effect, decoded from its journaled ETF, or
/// `None` when the effect runs live.
fn ret_replayed_outcome<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    host: &GrainHost,
    nodes: &NodeIdentityTable,
    actor: &BeamGrainActor,
    step: ReplayStep,
) -> Option<BifRet<'call>> {
    match step {
        ReplayStep::Live => None,
        ReplayStep::Diverged => Some(ret_replay_diverged(env)),
        ReplayStep::Recorded(bytes) => {
            Some(match decode_recorded(env, host, nodes, actor, &bytes) {
                Some(w) => env.ret_raw(w),
                None => ret_replay_diverged(env),
            })
        }
    }
}

/// Journal a live effect's complete outcome, errors included, so replay returns it as is,
/// then return it. An outcome that cannot be journaled stops the activation.
fn ret_journaled_outcome<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    host: &GrainHost,
    atoms: &AtomTable,
    dir: &PidSlotDirectory,
    nodes: &NodeIdentityTable,
    actor: &BeamGrainActor,
    outcome: Result<RawWord, BifErr>,
) -> BifRet<'call> {
    let outcome = match outcome {
        Ok(w) => w,
        Err(e) => return BifRet::err(e),
    };
    let recorded = encode_word_to_etf(
        env,
        nodes,
        &host.node_name_str(),
        host.local_creation(),
        outcome,
    )
    .map_err(|_| GrainError::CorruptSnapshot("effect outcome encode failed".into()))
    .and_then(|bytes| record_live_effect_bytes(actor, bytes, false));
    if let Err(err) = recorded {
        abort_beam_actor_as_zombie(host, actor, atoms, dir, nodes, &err);
        return return_zombie_killed_tuple(env, &err);
    }
    env.ret_raw(outcome)
}

/// Reliably deliver a BEAM grain cast across passivation, process exit, or live handoff,
/// trying the activation `first` if given. A full queue refuses it unless the grain has
/// `accepted` it before.
#[allow(clippy::too_many_arguments)]
fn deliver_beam_cast_with_retry(
    host: &Arc<GrainHost>,
    atoms: &AtomTable,
    dir: &PidSlotDirectory,
    key: &GrainKey,
    mut first: Option<Arc<BeamGrainActor>>,
    cid: ChainId,
    mut payload: Vec<u8>,
    accepted: bool,
) -> Result<(), GrainError> {
    for _attempt in 0..4 {
        let actor = match first.take() {
            Some(actor) => actor,
            None => host.resolve_or_activate_beam(key)?,
        };
        actor
            .last_active_mono_ms
            .store(current_monotonic_ms(), Ordering::Release);
        let mut cell = actor.cell.lock().unwrap_or_else(PoisonError::into_inner);
        if cell.stopped_with.is_some() {
            #[cfg(all(feature = "cluster", feature = "tokio"))]
            let handoff_ended = cell.handoff == HandoffStage::Ended;
            #[cfg(not(all(feature = "cluster", feature = "tokio")))]
            let handoff_ended = false;
            drop(cell);
            #[cfg(all(feature = "cluster", feature = "tokio"))]
            if handoff_ended {
                return host.dispatch_polyglot_cast(key, Some(cid), payload);
            }
            let _ = handoff_ended;
            host.retire_exited_beam_actor(&actor);
            continue;
        }
        if cell.forwarding.stub_reply().is_some() {
            drop(cell);
            let _ = host.next_beam_activation(&actor)?;
            continue;
        }
        if !accepted && actor.is_full(&cell) {
            return Err(GrainError::ActivationQueueFull);
        }
        if !cell.forwarding.is_active() {
            let Err(admitted) = cell.forwarding.route_incoming(GrainEnvelope::Cast {
                chain_id: Some(cid),
                payload,
            }) else {
                return Ok(());
            };
            payload = match admitted {
                GrainEnvelope::Cast { payload, .. } => payload,
                _ => return Ok(()),
            };
        }
        let env_id = host.next_seq();
        cell.envelopes.insert(
            env_id,
            BeamInboundKind::Cast {
                chain_id: cid,
                payload_etf: payload,
            },
        );
        if !cell.ready {
            cell.pre_ready_env_ids.push((cid, env_id));
            return Ok(());
        }
        drop(cell);
        if deliver_env_signal_to_actor(atoms, dir, actor.pid, cid, env_id) {
            return Ok(());
        }
        let withdrawn = actor
            .cell
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .envelopes
            .remove(&env_id);
        match withdrawn {
            Some(BeamInboundKind::Cast { payload_etf, .. }) => {
                payload = payload_etf;
                host.retire_exited_beam_actor(&actor);
            }
            _ => return Ok(()),
        }
    }
    Err(GrainError::GrainNotFound)
}

fn send_grain_cast(
    host: &Arc<GrainHost>,
    atoms: &AtomTable,
    dir: &PidSlotDirectory,
    key: &GrainKey,
    inherited_chain: Option<ChainId>,
    msg_etf: Vec<u8>,
) -> Result<(), GrainError> {
    if host.has_sync_type(&key.grain_type) && !host.is_cluster_active() {
        return host.dispatch_sync_cast_pub(key, inherited_chain, msg_etf);
    }

    #[cfg(feature = "tokio")]
    if host.is_cluster_active() || host.has_async_type(&key.grain_type) {
        return host.dispatch_polyglot_cast(key, inherited_chain, msg_etf);
    }

    let cid = inherited_chain.unwrap_or_else(|| {
        ChainId(mint_128_token(
            key.stable_hash(),
            current_epoch_ms(),
            host.next_seq(),
        ))
    });
    deliver_beam_cast_with_retry(host, atoms, dir, key, None, cid, msg_etf, false)
}

/// Read the latest in-cell BEAM grain state and refresh `observed_rev = state_rev`.
///
/// stability: internal
#[bif(raw, module = "__dreamvm_host", name = "__bif_state__", arity = 0)]
fn impl_bif_state<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some((host, _, _, _, _)) = host_and_vm_for_bif(env) else {
        return env.ret_atom_str("bad_context");
    };
    let Some(actor) = host.beam.actor_for_pid(env.meta.self_pid) else {
        return env.ret_atom_str("bad_context");
    };
    let (slab_opt, rev) = {
        let cell = actor.cell.lock().unwrap_or_else(PoisonError::into_inner);
        (cell.state.clone(), cell.state_rev)
    };
    let Some(slab) = slab_opt else {
        return env.ret_atom_str("bad_context");
    };
    let res = (|| -> Result<RawWord, BifErr> {
        let s_w = slab
            .copy_into_heap(&mut env.ctx.heap)
            .map_err(|_| BifErr::SystemLimit)?;
        let ok_a = env.intern_atom("ok")?;
        env.alloc_tuple(&[ok_a, s_w])
    })();
    match res {
        Ok(w) => {
            // The turn has read this revision only once it holds the state.
            if let Some(top) = actor
                .cell
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .turn_stack
                .last_mut()
            {
                top.observed_rev = rev;
            }
            env.ret_raw(w)
        }
        Err(e) => BifRet::err(e),
    }
}

/// Update the in-cell BEAM grain state mid-turn and advance `state_rev += 1`.
///
/// stability: internal
#[bif(raw, module = "__dreamvm_host", name = "__bif_put_state__", arity = 1)]
fn impl_bif_put_state<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(new_s) = args.first().map(|v| v.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some((host, atoms, dir, _, nodes)) = host_and_vm_for_bif(env) else {
        return env.ret_atom_str("bad_context");
    };
    let Some(actor) = host.beam.actor_for_pid(env.meta.self_pid) else {
        return env.ret_atom_str("bad_context");
    };
    let Ok(slab) = DetachedTermSlab::from_heap(&env.ctx.heap, new_s) else {
        return BifRet::err(BifErr::SystemLimit);
    };
    let written = {
        let mut cell = actor.cell.lock().unwrap_or_else(PoisonError::into_inner);
        if cell.turn_stack.is_empty() && !cell.in_branch_replay {
            return env.ret_atom_str("bad_context");
        }
        cell.write_turn_state(Arc::new(slab))
    };
    match written {
        Ok(()) => env.ret_atom_str("ok"),
        Err(err) => {
            abort_beam_actor_as_zombie(&host, &actor, &atoms, &dir, &nodes, &err);
            ret_grain_error(env, &err)
        }
    }
}

/// What a live `persist` writes before the running turn takes the persisted state.
enum PersistWrite {
    /// `none` durability: nothing.
    Nothing,
    Snapshot(SnapshotRecord, u64),
    /// `journal` durability: an effect record, with the snapshot left to the turn's commit.
    Effect,
    Branch {
        branch_id: BranchId,
        kind: SnapshotPayloadKind,
        bytes: Vec<u8>,
        dedup_entries: Vec<DedupEntry>,
    },
}

/// A failed `persist`. When `stop` is set the activation cannot go on.
struct PersistFailure {
    err: GrainError,
    stop: bool,
}

/// Persist the BEAM grain state mid-turn: the current state for `none`, or `State` for
/// `{some, State}`, which becomes the turn's state once it is stored. How depends on the
/// grain's durability: `none` stores nothing, `snapshot` writes a fenced snapshot before
/// returning, and `journal` records the call as an effect and writes the snapshot when the
/// turn commits. A minority-branch turn writes its branch snapshot before returning, and a
/// replayed turn returns its recorded result.
///
/// stability: internal
#[bif(raw, module = "__dreamvm_host", name = "__bif_persist__", arity = 1)]
fn impl_bif_persist<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(arg_raw) = args.first().map(|v| v.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    let new_state = match tuple2(env, arg_raw) {
        Some([tag, s_w]) if env.atom_str(tag).as_deref() == Some("some") => {
            match DetachedTermSlab::from_heap(&env.ctx.heap, s_w) {
                Ok(slab) => Some(Arc::new(slab)),
                Err(_) => return BifRet::err(BifErr::SystemLimit),
            }
        }
        None if env.atom_str(arg_raw).as_deref() == Some("none") => None,
        _ => return BifRet::err(BifErr::BadArg),
    };
    let Some((host, atoms, dir, cs_view, nodes)) = host_and_vm_for_bif(env) else {
        return env.ret_atom_str("bad_context");
    };
    let Some(actor) = host.beam.actor_for_pid(env.meta.self_pid) else {
        return env.ret_atom_str("bad_context");
    };

    if let Some(refused) = refuse_in_effect(env, &actor) {
        return refused;
    }
    // A replayed turn takes its recorded result, and the state that went with it.
    let step = {
        let mut cell = actor.cell.lock().unwrap_or_else(PoisonError::into_inner);
        if cell.turn_stack.is_empty() && !cell.in_branch_replay {
            return env.ret_atom_str("bad_context");
        }
        cell.replay_step()
    };
    match step {
        ReplayStep::Live => {}
        ReplayStep::Diverged => return ret_replay_diverged(env),
        ReplayStep::Recorded(bytes) => {
            let Some(recorded) = decode_recorded(env, &host, &nodes, &actor, &bytes) else {
                return ret_replay_diverged(env);
            };
            if env.atom_str(recorded).as_deref() == Some("ok") {
                let mut cell = actor.cell.lock().unwrap_or_else(PoisonError::into_inner);
                if let Some(slab) = new_state
                    && let Err(err) = cell.write_turn_state(slab)
                {
                    drop(cell);
                    abort_beam_actor_as_zombie(&host, &actor, &atoms, &dir, &nodes, &err);
                    return return_zombie_killed_tuple(env, &err);
                }
                // The snapshot this call asked for may not have been written.
                if let Some(top) = cell.turn_stack.last_mut() {
                    top.snapshot_on_commit = true;
                }
            }
            return env.ret_raw(recorded);
        }
    }

    let write = match prepare_persist(
        &host,
        &actor,
        &atoms,
        &nodes,
        &cs_view,
        new_state.as_deref(),
    ) {
        Ok(Some(write)) => write,
        Ok(None) => return env.ret_atom_str("bad_context"),
        Err(PersistFailure { err, stop: true }) => {
            abort_beam_actor_as_zombie(&host, &actor, &atoms, &dir, &nodes, &err);
            return return_zombie_killed_tuple(env, &err);
        }
        Err(PersistFailure { err, stop: false }) => return ret_grain_error(env, &err),
    };
    let offload = match write {
        PersistWrite::Nothing => false,
        PersistWrite::Effect => record_live_effect_needs_io(&actor),
        PersistWrite::Snapshot(..) | PersistWrite::Branch { .. } => actor.store.is_blocking_io(),
    };
    if offload {
        let host_spawn = Arc::clone(&host);
        let actor_spawn = Arc::clone(&actor);
        return suspend_for_io(env, &host, move |io| {
            let Some((at, d, _, n)) = host_spawn.beam.vm_handles() else {
                return;
            };
            match run_persist(&host_spawn, &actor_spawn, &at, &n, write, new_state) {
                Ok(()) => io.deliver_atom(&at, "ok"),
                Err(PersistFailure { err, stop: true }) => {
                    abort_beam_actor_as_zombie(&host_spawn, &actor_spawn, &at, &d, &n, &err);
                    io.deliver_zombie_killed(&at, &err);
                }
                Err(PersistFailure { err, stop: false }) => io.deliver(&at, |_| Err(err)),
            }
        });
    }
    match run_persist(&host, &actor, &atoms, &nodes, write, new_state) {
        Ok(()) => env.ret_atom_str("ok"),
        Err(PersistFailure { err, stop: true }) => {
            abort_beam_actor_as_zombie(&host, &actor, &atoms, &dir, &nodes, &err);
            return_zombie_killed_tuple(env, &err)
        }
        Err(PersistFailure { err, stop: false }) => ret_grain_error(env, &err),
    }
}

/// Work out what persisting `new_state`, or else the current state, writes. `None` outside
/// a turn.
fn prepare_persist(
    host: &GrainHost,
    actor: &BeamGrainActor,
    atoms: &AtomTable,
    nodes: &NodeIdentityTable,
    cs_view: &CodeServerView,
    new_state: Option<&DetachedTermSlab>,
) -> Result<Option<PersistWrite>, PersistFailure> {
    let (branch, current) = {
        let cell = actor.cell.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(top) = cell.turn_stack.last() else {
            return Ok(None);
        };
        if new_state.is_some() {
            cell.next_state_rev()
                .map_err(|err| PersistFailure { err, stop: true })?;
        }
        let branch = match top.journal_mode {
            BeamTurnJournalMode::MinorityBranch { branch_id, .. } => Some(branch_id),
            _ => None,
        };
        (branch, cell.state.clone())
    };
    match actor.options.durability {
        DurabilityMode::None if branch.is_none() => return Ok(Some(PersistWrite::Nothing)),
        DurabilityMode::Journal if branch.is_none() => return Ok(Some(PersistWrite::Effect)),
        _ => {}
    }
    let Some(state) = new_state.or(current.as_deref()) else {
        return Ok(None);
    };
    let (kind, bytes) = pack_slab_snapshot_v1(
        state,
        actor.options.schema,
        module_code_hash(cs_view, atoms, &actor.module_name, actor.options.schema),
        GrainSnapPackMode::DurableDualLane,
        atoms,
        nodes,
        &host.node_name_str(),
        host.local_creation(),
    )
    .map_err(|err| PersistFailure { err, stop: false })?;
    if let Some(branch_id) = branch {
        return Ok(Some(PersistWrite::Branch {
            branch_id,
            kind,
            bytes,
            dedup_entries: actor
                .dedup_ring
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .snapshot_entries(),
        }));
    }
    let last_seq = actor
        .cursor
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .last_turn_seq();
    let snap = snapshot_with_receipt(
        actor.epoch,
        last_seq,
        actor.options.schema,
        (kind, bytes),
        &actor.dedup_ring,
        (None, &[]),
    );
    Ok(Some(PersistWrite::Snapshot(snap, last_seq)))
}

/// Store a prepared `persist`, then give the running turn the state it stored. A failed one
/// leaves the turn's state as it was.
fn run_persist(
    host: &GrainHost,
    actor: &BeamGrainActor,
    atoms: &AtomTable,
    nodes: &NodeIdentityTable,
    write: PersistWrite,
    new_state: Option<Arc<DetachedTermSlab>>,
) -> Result<(), PersistFailure> {
    let keep = |err: GrainError| PersistFailure { err, stop: false };
    let stop = |err: GrainError| PersistFailure { err, stop: true };
    // State a snapshot stored is kept even if the turn then fails. A journaled turn that
    // fails is skipped by recovery, so its state goes with it.
    let mut stored = false;
    match write {
        PersistWrite::Nothing => {}
        PersistWrite::Snapshot(snap, last_seq) => {
            actor
                .store
                .put_snapshot(&actor.key, actor.epoch.as_u64(), &snap, last_seq)
                .map_err(|e| match GrainError::from(e) {
                    err @ GrainError::StaleEpoch(_) => stop(err),
                    err => keep(err),
                })?;
            actor
                .journal_records_since_snapshot
                .store(0, Ordering::Release);
            stored = true;
        }
        PersistWrite::Effect => {
            record_live_effect_bytes(actor, REPLY_OK_ETF.to_vec(), true).map_err(stop)?;
        }
        PersistWrite::Branch {
            branch_id,
            kind,
            bytes,
            dedup_entries,
        } => {
            let written = host.persist_minority_branch_snapshot_with_kind(
                actor.store.as_ref(),
                &actor.key,
                branch_id,
                actor.options.schema,
                kind,
                bytes,
                dedup_entries,
                current_epoch_ms(),
            );
            // Replay hands a turn the result it saw, so a failed persist is recorded too.
            let outcome = match &written {
                Ok(()) => Ok(REPLY_OK_ETF.to_vec()),
                Err(err) => {
                    let mut owner = RegionOwner::with_capacity(64, 0);
                    let term = build_on_owner(&mut owner, |heap| {
                        alloc_error_on_heap_mut(heap, atoms, err)
                    });
                    encode_owner_word_to_etf(
                        &owner,
                        term,
                        atoms,
                        nodes,
                        &host.node_name_str(),
                        host.local_creation(),
                    )
                }
            };
            outcome
                .and_then(|bytes| record_live_effect_bytes(actor, bytes, false))
                .map_err(stop)?;
            written.map_err(keep)?;
            stored = true;
        }
    }
    let mut cell = actor.cell.lock().unwrap_or_else(PoisonError::into_inner);
    // A fence that landed meanwhile took the turn and its state.
    if cell.turn_stack.is_empty() {
        return Ok(());
    }
    if let Some(slab) = new_state {
        cell.write_turn_state(slab).map_err(stop)?;
    }
    if stored {
        cell.keep_turn_state();
    }
    Ok(())
}

/// Return `err` as `{error, Reason}`.
fn ret_grain_error<'call>(env: &mut CoreBifEnv<'_, 'call, '_>, err: &GrainError) -> BifRet<'call> {
    match alloc_grain_error_term(env, err) {
        Ok(w) => env.ret_raw(w),
        Err(e) => BifRet::err(e),
    }
}

/// The result a replayed turn gets for an effect it never recorded, `{error, replay_diverged}`:
/// no effect runs, and the replay fails once the turn finishes.
fn ret_replay_diverged<'call>(env: &mut CoreBifEnv<'_, 'call, '_>) -> BifRet<'call> {
    env.ret_error_atom("replay_diverged")
}

/// [`ret_replay_diverged`] for a BIF whose replayed results are `{replayed, Value}`.
fn ret_replayed_divergence<'call>(env: &mut CoreBifEnv<'_, 'call, '_>) -> BifRet<'call> {
    let res = (|| -> Result<RawWord, BifErr> {
        let error = env.intern_atom("error")?;
        let reason = env.intern_atom("replay_diverged")?;
        let value = env.alloc_tuple(&[error, reason])?;
        let tag = env.intern_atom("replayed")?;
        env.alloc_tuple(&[tag, value])
    })();
    match res {
        Ok(w) => env.ret_raw(w),
        Err(e) => BifRet::err(e),
    }
}

fn return_zombie_killed_tuple<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    err: &GrainError,
) -> BifRet<'call> {
    let res = (|| -> Result<RawWord, BifErr> {
        let zk = env.intern_atom("zombie_killed")?;
        let et = alloc_grain_error_term(env, err)?;
        env.alloc_tuple(&[zk, et])
    })();
    match res {
        Ok(w) => env.ret_raw(w),
        Err(e) => BifRet::err(e),
    }
}

/// Journal a live effect's result in the running turn. A turn whose effect cannot be
/// journaled must not commit, so every caller stops the activation on an error: the next
/// activation resumes the turn from its recorded effects.
fn record_live_effect_bytes(
    actor: &BeamGrainActor,
    bytes: Vec<u8>,
    mark_snapshot: bool,
) -> Result<(), GrainError> {
    // The bytes still to journal through the cursor, once the cell lock is released.
    let cursor_bytes = {
        let mut cell = actor.cell.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(top) = cell.turn_stack.last_mut() else {
            return Ok(());
        };
        // An effect inside an `effect/2` is part of it: only the outer result is journaled.
        let journaled = top.effect_depth == 0
            && top.should_journal
            && actor.options.durability == DurabilityMode::Journal;
        let cursor_bytes = match &mut top.journal_mode {
            BeamTurnJournalMode::Cursor if journaled => Some(bytes),
            BeamTurnJournalMode::ConcurrentLive { effects, .. }
            | BeamTurnJournalMode::MinorityBranch { effects, .. }
                if journaled =>
            {
                effects.push(bytes);
                None
            }
            _ => None,
        };
        if cursor_bytes.is_none() && mark_snapshot {
            top.snapshot_on_commit = true;
        }
        cursor_bytes
    };

    if let Some(bytes) = cursor_bytes {
        let mut cursor = actor.cursor.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = cursor.run_or_replay_effect(
            &actor.key,
            actor.epoch,
            actor.options.durability,
            actor.store.as_ref(),
            || Ok(bytes),
        )?;
        drop(cursor);
        if mark_snapshot
            && let Some(top) = actor
                .cell
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .turn_stack
                .last_mut()
        {
            top.snapshot_on_commit = true;
        }
    }
    Ok(())
}

/// Check whether the current `dreamvm_grain:effect/2` step has a recorded replay result.
///
/// stability: internal
#[bif(
    raw,
    module = "__dreamvm_host",
    name = "__bif_try_replay_effect__",
    arity = 1
)]
fn impl_bif_try_replay_effect<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some((host, _, _, _, nodes)) = host_and_vm_for_bif(env) else {
        return env.ret_atom_str("bad_context");
    };
    let Some(actor) = host.beam.actor_for_pid(env.meta.self_pid) else {
        return env.ret_atom_str("bad_context");
    };

    let step = {
        let mut cell = actor.cell.lock().unwrap_or_else(PoisonError::into_inner);
        if cell.turn_stack.is_empty() && !cell.in_branch_replay {
            return env.ret_atom_str("bad_context");
        }
        cell.replay_step()
    };

    match step {
        ReplayStep::Diverged => ret_replayed_divergence(env),
        ReplayStep::Recorded(bytes) => {
            let Some(val) = decode_recorded(env, &host, &nodes, &actor, &bytes) else {
                return ret_replayed_divergence(env);
            };
            let res = env
                .intern_atom("replayed")
                .and_then(|tag| env.alloc_tuple(&[tag, val]));
            match res {
                Ok(w) => env.ret_raw(w),
                Err(e) => BifRet::err(e),
            }
        }
        ReplayStep::Live => {
            if let Some(refused) = refuse_unrecordable(env, &actor) {
                return refused;
            }
            // The fun runs now; `__bif_leave_effect__/0` closes it.
            if let Some(top) = lock(&actor.cell).turn_stack.last_mut() {
                top.effect_depth += 1;
            }
            env.ret_atom_str("live")
        }
    }
}

/// Close the `effect/2` fun that `__bif_try_replay_effect__/1` let run, whether it returned
/// or raised.
///
/// stability: internal
#[bif(
    raw,
    module = "__dreamvm_host",
    name = "__bif_leave_effect__",
    arity = 0
)]
fn impl_bif_leave_effect<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    if let Some((host, _, _, _, _)) = host_and_vm_for_bif(env)
        && let Some(actor) = host.beam.actor_for_pid(env.meta.self_pid)
    {
        let mut cell = actor.cell.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(top) = cell.turn_stack.last_mut() {
            top.effect_depth = top.effect_depth.saturating_sub(1);
        }
    }
    env.ret_atom_str("ok")
}

/// Record an `EffectCompletion` entry in the durable grain journal.
///
/// stability: internal
#[bif(
    raw,
    module = "__dreamvm_host",
    name = "__bif_record_effect__",
    arity = 1
)]
fn impl_bif_record_effect<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(val_raw) = args.first().map(|v| v.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some((host, atoms, dir, _, nodes)) = host_and_vm_for_bif(env) else {
        return env.ret_atom_str("bad_context");
    };
    let Some(actor) = host.beam.actor_for_pid(env.meta.self_pid) else {
        return env.ret_atom_str("bad_context");
    };
    let bytes = match encode_word_to_etf(
        env,
        &nodes,
        &host.node_name_str(),
        host.local_creation(),
        val_raw,
    ) {
        Ok(b) => b,
        Err(e) => return BifRet::err(e),
    };
    if record_live_effect_needs_io(&actor) {
        let host_spawn = Arc::clone(&host);
        let actor_spawn = Arc::clone(&actor);
        return suspend_for_io(env, &host, move |io| {
            let res = record_live_effect_bytes(&actor_spawn, bytes, false);
            let Some((at, d, _, n)) = host_spawn.beam.vm_handles() else {
                return;
            };
            match res {
                Ok(()) => {
                    io.deliver_atom(&at, "ok");
                }
                Err(err) => {
                    abort_beam_actor_as_zombie(&host_spawn, &actor_spawn, &at, &d, &n, &err);
                    io.deliver_zombie_killed(&at, &err);
                }
            }
        });
    }
    match record_live_effect_bytes(&actor, bytes, false) {
        Ok(()) => env.ret_atom_str("ok"),
        Err(err) => {
            abort_beam_actor_as_zombie(&host, &actor, &atoms, &dir, &nodes, &err);
            return_zombie_killed_tuple(env, &err)
        }
    }
}

fn parse_reminder_schedule(
    env: &CoreBifEnv<'_, '_, '_>,
    raw: RawWord,
    now_ms: u64,
) -> Option<ReminderSchedule> {
    if let Some([tag, a]) = tuple2(env, raw) {
        let t = env.atom_str(tag)?;
        let n = env.as_u64(a)?;
        return match t.as_str() {
            "one_shot" => Some(ReminderSchedule::OneShot { due_epoch_ms: n }),
            "after_ms" => Some(ReminderSchedule::OneShot {
                due_epoch_ms: now_ms.saturating_add(n),
            }),
            "every_ms" if n > 0 => Some(ReminderSchedule::Repeating {
                next_due_epoch_ms: now_ms.saturating_add(n),
                interval_ms: n,
            }),
            _ => None,
        };
    }
    if let Some([tag, a, b]) = tuple3(env, raw) {
        let t = env.atom_str(tag)?;
        let first = env.as_u64(a)?;
        let iv = env.as_u64(b)?;
        if t == "repeating" && iv > 0 {
            return Some(ReminderSchedule::Repeating {
                next_due_epoch_ms: first,
                interval_ms: iv,
            });
        }
    }
    None
}

/// Schedule a durable `ReminderId` from inside a BEAM grain turn.
///
/// stability: internal
#[bif(
    raw,
    module = "__dreamvm_host",
    name = "__bif_schedule_reminder__",
    arity = 3
)]
fn impl_bif_schedule_reminder<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(name_raw), Some(sched_raw), Some(payload_raw)) = (
        args.first().map(|v| v.raw(BIF_RAW)),
        args.get(1).map(|v| v.raw(BIF_RAW)),
        args.get(2).map(|v| v.raw(BIF_RAW)),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some((host, atoms, dir, _, nodes)) = host_and_vm_for_bif(env) else {
        return env.ret_atom_str("bad_context");
    };
    let Some(actor) = host.beam.actor_for_pid(env.meta.self_pid) else {
        return env.ret_atom_str("bad_context");
    };

    let name_str = if let Some(s) = env.atom_str(name_raw) {
        s
    } else if let Some(b) = read_bin_vec(env, name_raw)
        && let Ok(s) = String::from_utf8(b)
    {
        s
    } else {
        return BifRet::err(BifErr::BadArg);
    };
    if let Some(refused) = refuse_in_effect(env, &actor) {
        return refused;
    }

    let (rem_id, step) = {
        let mut cell = actor.cell.lock().unwrap_or_else(PoisonError::into_inner);
        let rem_id = match cell.turn_stack.last_mut() {
            Some(top) => top.reminder_ids.next(&host, &actor.key),
            None => ReminderIds::default().next(&host, &actor.key),
        };
        (rem_id, cell.replay_step())
    };
    if let Some(replayed) = ret_replayed_outcome(env, &host, &nodes, &actor, step) {
        return replayed;
    }

    if let Some(refused) = refuse_branch_reminder_write(env, &host, &atoms, &dir, &nodes, &actor) {
        return refused;
    }
    let now_ms = current_epoch_ms();
    let Some(schedule) = parse_reminder_schedule(env, sched_raw, now_ms) else {
        return BifRet::err(BifErr::BadArg);
    };
    let payload_etf = match encode_word_to_etf(
        env,
        &nodes,
        &host.node_name_str(),
        host.local_creation(),
        payload_raw,
    ) {
        Ok(b) => b,
        Err(e) => return BifRet::err(e),
    };

    let record = ReminderRecord {
        reminder_id: rem_id,
        name: name_str,
        schedule,
        payload: payload_etf,
    };
    if actor.store.is_blocking_io() {
        let host_spawn = Arc::clone(&host);
        let actor_spawn = Arc::clone(&actor);
        return suspend_for_io(env, &host, move |io| {
            let reg_res = host_spawn.register_reminder(
                actor_spawn.store.as_ref(),
                actor_spawn.key.clone(),
                actor_spawn.options,
                actor_spawn.epoch,
                record,
            );
            let Some((at, d, _, n)) = host_spawn.beam.vm_handles() else {
                return;
            };
            if let Err(err @ GrainError::StaleEpoch(_)) = reg_res {
                abort_beam_actor_as_zombie(&host_spawn, &actor_spawn, &at, &d, &n, &err);
                io.deliver_zombie_killed(&at, &err);
                return;
            }
            let mut owner = RegionOwner::with_capacity(64, 0);
            let outcome_w = build_on_owner(&mut owner, |heap| match &reg_res {
                Ok(()) => {
                    let ok_a = RawWord::atom(at.intern("ok"));
                    let id_w = from_u128(heap, rem_id.as_u128());
                    heap.alloc_tuple(&[ok_a, id_w])
                }
                Err(err) => alloc_error_on_heap_mut(heap, &at, err),
            });
            let recorded = encode_owner_word_to_etf(
                &owner,
                outcome_w,
                &at,
                &n,
                &host_spawn.node_name_str(),
                host_spawn.local_creation(),
            )
            .and_then(|bytes| record_live_effect_bytes(&actor_spawn, bytes, false));
            if let Err(err) = recorded {
                abort_beam_actor_as_zombie(&host_spawn, &actor_spawn, &at, &d, &n, &err);
                io.deliver_zombie_killed(&at, &err);
                return;
            }
            io.deliver_owned(owner, outcome_w);
        });
    }
    let reg_res = host.register_reminder(
        actor.store.as_ref(),
        actor.key.clone(),
        actor.options,
        actor.epoch,
        record,
    );
    let outcome = match reg_res {
        Ok(()) => (|| -> Result<RawWord, BifErr> {
            let ok_a = env.intern_atom("ok")?;
            let id_w = alloc_u128_on_bif(env, rem_id.as_u128())?;
            env.alloc_tuple(&[ok_a, id_w])
        })(),
        Err(err @ GrainError::StaleEpoch(_)) => {
            abort_beam_actor_as_zombie(&host, &actor, &atoms, &dir, &nodes, &err);
            return return_zombie_killed_tuple(env, &err);
        }
        Err(err) => alloc_grain_error_term(env, &err),
    };
    ret_journaled_outcome(env, &host, &atoms, &dir, &nodes, &actor, outcome)
}

/// Refuse work that an `effect/2` fun of a journaled grain cannot contain, as Rust grains do:
/// replay skips the fun and would lose it, and a retry of the fun would repeat it.
fn refuse_in_effect<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    actor: &BeamGrainActor,
) -> Option<BifRet<'call>> {
    let in_effect = actor.options.durability == DurabilityMode::Journal
        && actor
            .cell
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .turn_stack
            .last()
            .is_some_and(|top| top.effect_depth > 0);
    in_effect.then(|| ret_grain_error(env, &GrainError::NestedInEffect))
}

/// Reminders belong to the main copy, so a branch turn cannot schedule or cancel one: it
/// gets `{error, minority_partition}`, recorded like any other outcome.
fn refuse_branch_reminder_write<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    host: &GrainHost,
    atoms: &AtomTable,
    dir: &PidSlotDirectory,
    nodes: &NodeIdentityTable,
    actor: &BeamGrainActor,
) -> Option<BifRet<'call>> {
    let in_branch = actor
        .cell
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .turn_stack
        .last()
        .is_some_and(|f| matches!(f.journal_mode, BeamTurnJournalMode::MinorityBranch { .. }));
    in_branch.then(|| {
        let outcome = alloc_grain_error_term(env, &GrainError::MinorityPartition);
        ret_journaled_outcome(env, host, atoms, dir, nodes, actor, outcome)
    })
}

/// Cancel a reminder for the running turn. The flag says whether the outcome is already
/// journaled: a turn that journals each effect stores a successful one with the deletion. An
/// outer error means the activation must stop.
fn cancel_turn_reminder(
    host: &GrainHost,
    actor: &BeamGrainActor,
    id: ReminderId,
) -> Result<(Result<bool, GrainError>, bool), GrainError> {
    let cancel = |receipt: Option<&CancelReceipt<'_>>| {
        host.cancel_reminder(
            actor.store.as_ref(),
            &actor.key,
            actor.options,
            actor.epoch,
            id,
            receipt,
        )
    };
    if !journals_effects_now(actor) {
        return Ok((cancel(None), false));
    }
    let step = actor
        .cursor
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .begin_effect_step(actor.options.durability)?;
    let EffectStep::Live(effect) = step else {
        return Err(GrainError::CorruptSnapshot(
            "a reminder was cancelled inside another journaled effect".into(),
        ));
    };
    let mut live = OwnedLiveEffectGuard::new(Arc::clone(&actor.cursor), effect, None);
    let cancelled = live.cancel_reminder(CANCEL_RESULTS_ETF, cancel);
    if cancelled.is_ok() {
        live.finish()?;
        return Ok((cancelled, true));
    }
    Ok((cancelled, false))
}

/// Cancel a durable `ReminderId` from inside a BEAM grain turn.
///
/// stability: internal
#[bif(
    raw,
    module = "__dreamvm_host",
    name = "__bif_cancel_reminder__",
    arity = 1
)]
fn impl_bif_cancel_reminder<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(id_raw) = args.first().map(|v| v.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some((host, atoms, dir, _, nodes)) = host_and_vm_for_bif(env) else {
        return env.ret_atom_str("bad_context");
    };
    let Some(actor) = host.beam.actor_for_pid(env.meta.self_pid) else {
        return env.ret_atom_str("bad_context");
    };
    let Some(id_u128) = parse_u128_from_bif(env, id_raw) else {
        return BifRet::err(BifErr::BadArg);
    };
    if let Some(refused) = refuse_in_effect(env, &actor) {
        return refused;
    }

    let step = actor
        .cell
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .replay_step();
    if matches!(&step, ReplayStep::Recorded(bytes) if bytes == CANCEL_RESULTS_ETF[1]) {
        host.forget_cancelled_reminder(&actor.key, actor.epoch, ReminderId(id_u128));
    }
    if let Some(replayed) = ret_replayed_outcome(env, &host, &nodes, &actor, step) {
        return replayed;
    }

    if let Some(refused) = refuse_branch_reminder_write(env, &host, &atoms, &dir, &nodes, &actor) {
        return refused;
    }
    if actor.store.is_blocking_io() {
        let host_spawn = Arc::clone(&host);
        let actor_spawn = Arc::clone(&actor);
        return suspend_for_io(env, &host, move |io| {
            let cancelled = cancel_turn_reminder(&host_spawn, &actor_spawn, ReminderId(id_u128));
            let Some((at, d, _, n)) = host_spawn.beam.vm_handles() else {
                return;
            };
            let (cancel_res, journaled) = match cancelled {
                Err(err) | Ok((Err(err @ GrainError::StaleEpoch(_)), _)) => {
                    abort_beam_actor_as_zombie(&host_spawn, &actor_spawn, &at, &d, &n, &err);
                    io.deliver_zombie_killed(&at, &err);
                    return;
                }
                Ok(cancelled) => cancelled,
            };
            let mut owner = RegionOwner::with_capacity(64, 0);
            let outcome_w = build_on_owner(&mut owner, |heap| match &cancel_res {
                Ok(removed) => {
                    let ok_a = RawWord::atom(at.intern("ok"));
                    let rm_a = RawWord::atom(at.intern(if *removed { "true" } else { "false" }));
                    heap.alloc_tuple(&[ok_a, rm_a])
                }
                Err(err) => alloc_error_on_heap_mut(heap, &at, err),
            });
            let recorded = if journaled {
                Ok(())
            } else {
                encode_owner_word_to_etf(
                    &owner,
                    outcome_w,
                    &at,
                    &n,
                    &host_spawn.node_name_str(),
                    host_spawn.local_creation(),
                )
                .and_then(|bytes| record_live_effect_bytes(&actor_spawn, bytes, false))
            };
            if let Err(err) = recorded {
                abort_beam_actor_as_zombie(&host_spawn, &actor_spawn, &at, &d, &n, &err);
                io.deliver_zombie_killed(&at, &err);
                return;
            }
            io.deliver_owned(owner, outcome_w);
        });
    }
    let (cancel_res, journaled) = match cancel_turn_reminder(&host, &actor, ReminderId(id_u128)) {
        Err(err) | Ok((Err(err @ GrainError::StaleEpoch(_)), _)) => {
            abort_beam_actor_as_zombie(&host, &actor, &atoms, &dir, &nodes, &err);
            return return_zombie_killed_tuple(env, &err);
        }
        Ok(cancelled) => cancelled,
    };
    let outcome = match cancel_res {
        Ok(removed) => (|| -> Result<RawWord, BifErr> {
            let ok_a = env.intern_atom("ok")?;
            let rm_a = env.intern_atom(if removed { "true" } else { "false" })?;
            env.alloc_tuple(&[ok_a, rm_a])
        })(),
        Err(err) => alloc_grain_error_term(env, &err),
    };
    match outcome {
        Ok(w) if journaled => env.ret_raw(w),
        outcome => ret_journaled_outcome(env, &host, &atoms, &dir, &nodes, &actor, outcome),
    }
}

/// Request cooperative passivation once the active BEAM grain turn completes.
///
/// stability: internal
#[bif(
    raw,
    module = "__dreamvm_host",
    name = "__bif_request_passivate__",
    arity = 0
)]
fn impl_bif_request_passivate<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some((host, _, _, _, _)) = host_and_vm_for_bif(env) else {
        return env.ret_atom_str("bad_context");
    };
    let Some(actor) = host.beam.actor_for_pid(env.meta.self_pid) else {
        return env.ret_atom_str("bad_context");
    };
    actor.deactivate_requested.store(true, Ordering::Release);
    env.ret_atom_str("ok")
}

/// How long `dreamvm_grain:drain/1` waits for the moves.
#[cfg(all(feature = "cluster", feature = "tokio"))]
const DRAIN_WAIT_MS: i64 = if cfg!(test) { 50 } else { 15_000 };

/// Drain local active grains to `TargetNode` via live cluster teleportation.
///
/// stability: internal
#[bif(raw, module = "__dreamvm_host", name = "__bif_drain__", arity = 2)]
fn impl_bif_drain<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(target_raw), Some(ref_raw)) = (
        args.first().map(|v| v.raw(BIF_RAW)),
        args.get(1).map(|v| v.raw(BIF_RAW)),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    let target_str = if let Some(s) = env.atom_str(target_raw) {
        s
    } else if let Some(b) = read_bin_vec(env, target_raw)
        && let Ok(s) = String::from_utf8(b)
    {
        s
    } else {
        return BifRet::err(BifErr::BadArg);
    };

    #[cfg(all(feature = "cluster", feature = "tokio"))]
    {
        let Some((host, _, _, _, _)) = host_and_vm_for_bif(env) else {
            return env.ret_error_atom("notsup");
        };
        let Ok(target_node) = NodeName::parse(&target_str) else {
            return BifRet::err(BifErr::BadArg);
        };
        if let Some(th) = host.tokio_handle_opt()
            && host.is_cluster_active()
        {
            let Ok(reply_ref_slab) = DetachedTermSlab::from_heap(&env.ctx.heap, ref_raw) else {
                return BifRet::err(BifErr::SystemLimit);
            };
            let wait = Arc::new(CallerWait::default());
            let cancel_token = host.next_seq();
            // Registered first: the drain may answer before this function returns. A caller
            // that stops waiting gets no late answer, and the moves go on.
            host.beam.register_cancel_token(
                cancel_token,
                env.meta.self_pid.0,
                PendingCallCancel {
                    wait: Arc::clone(&wait),
                    caller_pid: env.meta.self_pid.0,
                    awaited: None,
                    passivation: None,
                    abort_handle: None,
                },
            );
            let caller = PendingCaller::Beam {
                caller_pid: env.meta.self_pid,
                reply_ref: Arc::new(reply_ref_slab),
                wait,
                cancel_token,
            };
            let host_spawn = Arc::clone(&host);
            th.spawn(async move {
                let drain_res = host_spawn.drain_local_grains_to(&target_node).await;
                if let Some((at, d, _, n)) = host_spawn.beam.vm_handles() {
                    let encoded = drain_res.and_then(|cnt| {
                        crate::grain_host::encode_grain_bytes(&(Atom::known("ok"), cnt as u64))
                    });
                    caller.resolve_bytes(&host_spawn, &at, &d, &n, encoded);
                }
            });
            let res = (|| -> Result<RawWord, BifErr> {
                let wait_a = env.intern_atom("wait")?;
                let t_w = env.alloc_i64(DRAIN_WAIT_MS);
                let token_w = env.alloc_u64(cancel_token);
                env.alloc_tuple(&[wait_a, ref_raw, t_w, token_w])
            })();
            return match res {
                Ok(w) => env.ret_raw(w),
                Err(e) => BifRet::err(e),
            };
        }
    }

    let _ = (target_str, ref_raw);
    let res = (|| -> Result<RawWord, BifErr> {
        let imm = env.intern_atom("immediate")?;
        let err = alloc_grain_error_term(
            env,
            &GrainError::HandoffFailed("cluster routing is not enabled".into()),
        )?;
        env.alloc_tuple(&[imm, err])
    })();
    match res {
        Ok(w) => env.ret_raw(w),
        Err(e) => BifRet::err(e),
    }
}

fn encode_passivation_outcome(outcome: &PassivationOutcome) -> Result<Vec<u8>, GrainError> {
    match outcome {
        PassivationOutcome::Passivated { epoch } => crate::grain_host::encode_grain_bytes(&(
            Atom::known("ok"),
            (Atom::known("passivated"), epoch.0),
        )),
        PassivationOutcome::AlreadyCold => {
            crate::grain_host::encode_grain_bytes(&(Atom::known("ok"), Atom::known("already_cold")))
        }
        PassivationOutcome::Shutdown => {
            crate::grain_host::encode_grain_bytes(&(Atom::known("error"), Atom::known("shutdown")))
        }
        PassivationOutcome::Fenced(err) => match err {
            GrainError::LeaseExpired => crate::grain_host::encode_grain_bytes(&(
                Atom::known("ok"),
                (Atom::known("fenced"), Atom::known("lease_expired")),
            )),
            GrainError::MinorityPartition => crate::grain_host::encode_grain_bytes(&(
                Atom::known("ok"),
                (Atom::known("fenced"), Atom::known("minority_partition")),
            )),
            GrainError::StaleEpoch(s) => crate::grain_host::encode_grain_bytes(&(
                Atom::known("ok"),
                (
                    Atom::known("fenced"),
                    (
                        Atom::known("stale_epoch"),
                        s.attempted_epoch,
                        s.current_epoch,
                    ),
                ),
            )),
            GrainError::GrainNotFound => crate::grain_host::encode_grain_bytes(&(
                Atom::known("ok"),
                (Atom::known("fenced"), Atom::known("not_found")),
            )),
            other => crate::grain_host::encode_grain_bytes(&(
                Atom::known("ok"),
                (
                    Atom::known("fenced"),
                    (Atom::known("unknown"), format!("{other}")),
                ),
            )),
        },
        PassivationOutcome::Migrated { destination, .. } => {
            let dest_atom = destination
                .as_ref()
                .map_or_else(|| Atom::known("undefined"), |n| n.as_atom().clone());
            crate::grain_host::encode_grain_bytes(&(
                Atom::known("ok"),
                (Atom::known("migrated"), dest_atom),
            ))
        }
        PassivationOutcome::Evicted { .. } => {
            crate::grain_host::encode_grain_bytes(&(Atom::known("ok"), Atom::known("evicted")))
        }
    }
}

/// Force-passivate a specific grain by key and return the barrier outcome.
///
/// stability: internal
#[bif(
    module = "__dreamvm_host",
    name = "__bif_passivate_grain__",
    raw,
    arity = 2
)]
fn impl_bif_passivate_grain<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    bif_passivation_barrier(env, args, true)
}

/// Wait for a grain to passivate without forcing it.
///
/// stability: internal
#[bif(
    module = "__dreamvm_host",
    name = "__bif_await_grain_passivation__",
    raw,
    arity = 2
)]
fn impl_bif_await_grain_passivation<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    bif_passivation_barrier(env, args, false)
}

fn bif_passivation_barrier<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
    force: bool,
) -> BifRet<'call> {
    use crate::grain_host::slot_table::{ObserveOrAttach, PassivationWaiter};

    let (Some(target), Some(reply_ref)) = (
        args.first().map(|v| v.raw(BIF_RAW)),
        args.get(1).map(|v| v.raw(BIF_RAW)),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some((host, _, _, _, nodes)) = host_and_vm_for_bif(env) else {
        return env.ret_error_atom("notsup");
    };
    let key = match encode_beam_grain_key(
        env,
        &nodes,
        &host.node_name_str(),
        host.local_creation(),
        target,
    ) {
        Ok(key) => key,
        Err(err) => return BifRet::err(err),
    };
    let Ok(slab) = DetachedTermSlab::from_heap(&env.ctx.heap, reply_ref) else {
        return BifRet::err(BifErr::SystemLimit);
    };
    let token = host.next_seq();
    let wait_result = (|| {
        let waiting = env.intern_atom("wait")?;
        let token_word = env.alloc_u64(token);
        env.alloc_tuple(&[waiting, reply_ref, token_word])
    })();
    let wait_word = match wait_result {
        Ok(word) => word,
        Err(err) => return BifRet::err(err),
    };
    let wait = Arc::new(CallerWait::default());
    let caller = PendingCaller::Beam {
        caller_pid: env.meta.self_pid,
        reply_ref: Arc::new(slab),
        wait: Arc::clone(&wait),
        cancel_token: token,
    };
    // Put the token in place before the slot can settle and send its reply.
    host.beam.register_cancel_token(
        token,
        env.meta.self_pid.0,
        PendingCallCancel {
            wait,
            caller_pid: env.meta.self_pid.0,
            awaited: None,
            passivation: None,
            #[cfg(feature = "tokio")]
            abort_handle: None,
        },
    );
    let host_cb = Arc::downgrade(&host);
    let waiter = PassivationWaiter::Callback(Box::new(move |result| {
        if let Some(host) = host_cb.upgrade() {
            if let Some((atoms, dir, _, nodes)) = host.beam.vm_handles() {
                caller.resolve_bytes(
                    &host,
                    &atoms,
                    &dir,
                    &nodes,
                    result.and_then(|outcome| encode_passivation_outcome(&outcome)),
                );
            } else {
                host.beam.remove_cancel_token(token);
            }
        }
    }));
    let on_resident = force.then(|| host.force_when_resident(&key, None));
    match host
        .slots
        .observe_or_attach_passivation_waiter(&key, waiter, None, on_resident)
    {
        ObserveOrAttach::AlreadyCold(_) => {
            host.beam.remove_cancel_token(token);
            let result = (|| {
                let ok = env.intern_atom("ok")?;
                let cold = env.intern_atom("already_cold")?;
                env.alloc_tuple(&[ok, cold])
            })();
            match result {
                Ok(word) => env.ret_raw(word),
                Err(err) => BifRet::err(err),
            }
        }
        ObserveOrAttach::QueueFull(_) => {
            host.beam.remove_cancel_token(token);
            env.ret_error_atom("queue_full")
        }
        ObserveOrAttach::Attached {
            waiter_id,
            epoch,
            handle,
        } => {
            {
                let mut table = lock(&host.beam.pending_call_cancels);
                if let Some(entry) = table.by_token.get_mut(&token) {
                    entry.passivation = Some((key.clone(), waiter_id));
                } else {
                    drop(table);
                    host.slots.unregister_passivation_waiter(&key, waiter_id);
                }
            }
            if force && let Some(handle) = handle {
                host.dispatch_force_passivate(&key, epoch, &handle, waiter_id, None);
            }
            env.ret_raw(wait_word)
        }
    }
}

/// The records one `dreamvm_grain:rewrite/1` page item loaded, held as a resource by the
/// rewriting process: the item's commit takes them once, and they are freed with the last
/// term that names them, as when the process exits mid-page. The grain stays cold until
/// then, so a wake waits for its converted records. The commit writes with the store and
/// schema of the registration the page was loaded for, and only while that is current.
struct RewriteCapture {
    key: GrainKey,
    beam_type: BeamGrainType,
    loaded: Mutex<Option<(LoadedGrainRecord, RewriteSlotGuard)>>,
}

/// One grain of a rewrite page, with its stored terms decoded for the upcast callbacks.
struct RewriteItem {
    capture: RewriteCapture,
    snapshot: Option<(u32, DetachedTermSlab)>,
    journal: Vec<(u64, u32, DetachedTermSlab)>,
}

/// Claim and load the cold grains of one page that hold records below the type's schema.
/// Any other grain keeps its epoch. The first error fails the page.
#[allow(clippy::too_many_arguments)]
fn load_rewrite_page(
    host: &GrainHost,
    beam_type: &BeamGrainType,
    grain_type: &Atom,
    cursor: u64,
    code_hash: [u8; 32],
    atoms: &AtomTable,
    nodes: &NodeIdentityTable,
) -> Result<(Vec<RewriteItem>, Option<u64>), GrainError> {
    let target_schema = beam_type.options.schema;
    let node_name = host.node_name_str();
    let creation = host.local_creation();
    let page = beam_type.store.list_keys_by_type(grain_type, cursor, 64)?;
    let mut items = Vec::new();
    for key in page.keys {
        let Some(held) = host.slots.try_claim_cold_for_rewrite(&key) else {
            continue;
        };
        let loaded =
            match beam_type
                .store
                .fence_bump_and_load_if_rewrite_needed(&key, target_schema, 1)?
            {
                RewriteLoadOutcome::UpToDate => continue,
                RewriteLoadOutcome::NewerSchema { found_schema } => {
                    return Err(GrainError::NewerSchema {
                        stored: found_schema,
                        code: target_schema,
                    });
                }
                RewriteLoadOutcome::FencedForRewrite(loaded) => loaded,
            };
        let snapshot = loaded
            .snapshot
            .as_ref()
            .map(|snap| {
                restore_snapshot_to_slab(host, snap, code_hash, atoms, nodes, &node_name, creation)
            })
            .transpose()?;
        let mut journal = Vec::new();
        for record in &loaded.journal {
            let JournalRecord::TurnStart {
                turn_seq,
                schema,
                payload,
                kind,
                ..
            } = record
            else {
                continue;
            };
            // A reminder turn's schema covers its payload, not its envelope.
            let entry = if *kind == JournalTurnKind::Reminder {
                let reminder = JournaledReminder::decode(payload)?;
                decode_etf_to_slab(&reminder.payload_etf, atoms, nodes, &node_name, creation)?
            } else {
                decode_etf_to_slab(payload, atoms, nodes, &node_name, creation)?
            };
            journal.push((*turn_seq, *schema, entry));
        }
        items.push(RewriteItem {
            capture: RewriteCapture {
                key,
                beam_type: beam_type.clone(),
                loaded: Mutex::new(Some((loaded, held))),
            },
            snapshot,
            journal,
        });
    }
    Ok((items, page.next_cursor))
}

/// `{batch, Module, TargetSchema, Items, NextCursor}` for `rewrite/1`'s loop.
fn alloc_rewrite_page(
    heap: &mut HeapMut<'_>,
    atoms: &AtomTable,
    code: &CodeServer,
    beam_type: &BeamGrainType,
    (items, next_cursor): (Vec<RewriteItem>, Option<u64>),
) -> Result<RawWord, GrainError> {
    let copy = |slab: &DetachedTermSlab, heap: &mut HeapMut<'_>| {
        slab.copy_into_heap(heap)
            .map_err(|_| GrainError::CorruptSnapshot("rewrite term does not fit the heap".into()))
    };
    let mut list = RawWord::nil();
    for item in items.into_iter().rev() {
        let snapshot = match &item.snapshot {
            Some((schema, slab)) => {
                let state = copy(slab, heap)?;
                let some = RawWord::atom(atoms.intern("some"));
                heap.alloc_tuple(&[some, RawWord::small(i64::from(*schema)), state])
            }
            None => RawWord::atom(atoms.intern("none")),
        };
        let mut journal = RawWord::nil();
        for (turn_seq, schema, slab) in item.journal.iter().rev() {
            let payload = copy(slab, heap)?;
            let seq = from_u64(heap, *turn_seq);
            let entry = heap.alloc_tuple(&[seq, RawWord::small(i64::from(*schema)), payload]);
            journal = heap.alloc_cons(entry, journal);
        }
        let cold = code.resources.alloc_resource(item.capture);
        let capture = dreamvm_core_heap::cold_resources::alloc_cold_handle_in_heap(heap, &cold);
        let item = heap.alloc_tuple(&[capture, snapshot, journal]);
        list = heap.alloc_cons(item, list);
    }
    let next = alloc_next_cursor(heap, atoms, beam_type.registration, next_cursor);
    let batch = RawWord::atom(atoms.intern("batch"));
    let module = RawWord::atom(atoms.intern(&beam_type.module_name));
    let schema = RawWord::small(i64::from(beam_type.options.schema));
    Ok(heap.alloc_tuple(&[batch, module, schema, list, next]))
}

/// The cursor of a rewrite's next page, `{Registration, Cursor}`, or `none`.
fn alloc_next_cursor(
    heap: &mut HeapMut<'_>,
    atoms: &AtomTable,
    registration: u64,
    next: Option<u64>,
) -> RawWord {
    match next {
        Some(cursor) => {
            let registration = from_u64(heap, registration);
            let cursor = from_u64(heap, cursor);
            heap.alloc_tuple(&[registration, cursor])
        }
        None => RawWord::atom(atoms.intern("none")),
    }
}

/// `{rust_page, Rewritten, NextCursor}`: a page of a Rust grain type, already rewritten.
fn alloc_rust_rewrite_page(
    heap: &mut HeapMut<'_>,
    atoms: &AtomTable,
    (count, next_cursor): (usize, Option<u64>),
) -> RawWord {
    let tag = RawWord::atom(atoms.intern("rust_page"));
    let count = from_u64(heap, count as u64);
    let next = alloc_next_cursor(heap, atoms, RUST_REGISTRATION, next_cursor);
    heap.alloc_tuple(&[tag, count, next])
}

/// Run a rewrite item's commit on a thread of its own. Wakes of the grain it holds may
/// occupy every storage worker until it finishes.
fn spawn_rewrite_commit(host: &GrainHost, job: Box<dyn FnOnce() + Send>) {
    let job = Arc::new(Mutex::new(Some(job)));
    let run = {
        let job = Arc::clone(&job);
        move || {
            let job = job.lock().unwrap_or_else(PoisonError::into_inner).take();
            if let Some(job) = job {
                job();
            }
        }
    };
    let spawned = std::thread::Builder::new()
        .name("dreamvm-grain-rewrite".into())
        .spawn(run.clone());
    if spawned.is_err() {
        host.spawn_blocking_io(run);
    }
}

/// Stands for a Rust grain type in a rewrite's cursor. Its pages are converted and stored in
/// one step, so each is complete under whichever registration it ran.
const RUST_REGISTRATION: u64 = 0;

fn registered_again() -> GrainError {
    GrainError::HandoffFailed(
        "the grain type was registered again during its rewrite; rewrite it again".into(),
    )
}

/// Store one converted grain, unless its type was registered again since its page loaded. A
/// registration that starts meanwhile waits until the grain is stored.
fn commit_rewrite(
    host: &GrainHost,
    beam_type: &BeamGrainType,
    key: &GrainKey,
    epoch: u64,
    snapshot: Option<&SnapshotRecord>,
    journal: &[JournalRecord],
) -> Result<(), GrainError> {
    let _committing = host
        .beam
        .rewrite_commits
        .read()
        .unwrap_or_else(PoisonError::into_inner);
    let current = host.beam.get_type(&key.grain_type);
    if current.is_none_or(|current| current.registration != beam_type.registration) {
        return Err(registered_again());
    }
    beam_type
        .store
        .replace_snapshot_and_journal(key, epoch, snapshot, journal)?;
    Ok(())
}

/// Fetch a paginated batch of passivated grains requiring schema rewrite. `Cursor` is 0 for
/// the first page, and then the one the page before it returned.
///
/// stability: internal
#[bif(
    raw,
    module = "__dreamvm_host",
    name = "__bif_rewrite_page__",
    arity = 2
)]
fn impl_bif_rewrite_page<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(gt_raw), Some(cursor_raw)) = (
        args.first().map(|v| v.raw(BIF_RAW)),
        args.get(1).map(|v| v.raw(BIF_RAW)),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(gt_str) = env.atom_str(gt_raw) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Ok(gt_atom) = Atom::from_utf8(gt_str.as_bytes()) else {
        return BifRet::err(BifErr::BadArg);
    };
    let (continued, cursor) = match tuple2(env, cursor_raw) {
        Some([registration, cursor]) => (env.as_u64(registration), env.as_u64(cursor)),
        None => (None, env.as_u64(cursor_raw)),
    };
    let Some(cursor) = cursor else {
        return BifRet::err(BifErr::BadArg);
    };

    let Some((host, atoms, _, cs_view, nodes)) = host_and_vm_for_bif(env) else {
        return env.ret_error_atom("notsup");
    };

    let beam_type = host.beam.get_type(&gt_atom);
    let registration = beam_type
        .as_ref()
        .map_or(RUST_REGISTRATION, |beam_type| beam_type.registration);
    if continued.is_some_and(|continued| continued != registration) {
        return ret_grain_error(env, &registered_again());
    }
    let Some(beam_type) = beam_type else {
        // Paginated Rust grain schema rewrite (yields between pages, offloads blocking stores).
        let is_blocking = host
            .lookup_type_and_store(&gt_atom)
            .is_some_and(|(_, store)| store.is_blocking_io());
        if is_blocking {
            let host_spawn = Arc::clone(&host);
            return suspend_for_io(env, &host, move |io| {
                let page = host_spawn.rewrite_rust_grain_type_page(&gt_atom, cursor, 64);
                let Some((at, _, _, _)) = host_spawn.beam.vm_handles() else {
                    return;
                };
                io.deliver(&at, |heap| {
                    page.map(|page| alloc_rust_rewrite_page(heap, &at, page))
                });
            });
        }
        return match host.rewrite_rust_grain_type_page(&gt_atom, cursor, 64) {
            Ok(page) => {
                let page = alloc_rust_rewrite_page(&mut env.ctx.heap, &atoms, page);
                env.ret_raw(page)
            }
            Err(err) => ret_grain_error(env, &err),
        };
    };

    let code_hash = module_code_hash(
        &cs_view,
        &atoms,
        &beam_type.module_name,
        beam_type.options.schema,
    );
    if beam_type.store.is_blocking_io() {
        let host_spawn = Arc::clone(&host);
        return suspend_for_io(env, &host, move |io| {
            let Some((at, _, cs, n)) = host_spawn.beam.vm_handles() else {
                return;
            };
            let page = load_rewrite_page(
                &host_spawn,
                &beam_type,
                &gt_atom,
                cursor,
                code_hash,
                &at,
                &n,
            );
            io.deliver(&at, |heap| {
                alloc_rewrite_page(heap, &at, &cs.current(), &beam_type, page?)
            });
        });
    }
    let page = load_rewrite_page(
        &host, &beam_type, &gt_atom, cursor, code_hash, &atoms, &nodes,
    )
    .and_then(|page| {
        alloc_rewrite_page(
            &mut env.ctx.heap,
            &atoms,
            &cs_view.current(),
            &beam_type,
            page,
        )
    });
    match page {
        Ok(page) => env.ret_raw(page),
        Err(err) => ret_grain_error(env, &err),
    }
}

/// Commit an upcasted snapshot and journal batch item during `dreamvm_grain:rewrite/1`.
/// With the snapshot `discard` the item is given up instead, so its grain can wake.
///
/// stability: internal
#[bif(
    raw,
    module = "__dreamvm_host",
    name = "__bif_rewrite_commit_item__",
    arity = 3
)]
fn impl_bif_rewrite_commit_item<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(capture_raw), Some(snap_raw), Some(journal_raw)) = (
        args.first().map(|v| v.raw(BIF_RAW)),
        args.get(1).map(|v| v.raw(BIF_RAW)),
        args.get(2).map(|v| v.raw(BIF_RAW)),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    // The records this item's page loaded, taken once: a second commit finds none.
    let Some(taken) = env.with_resource::<RewriteCapture, _>(capture_raw, |capture| {
        let loaded = capture
            .loaded
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        loaded.map(|loaded| (capture.key.clone(), capture.beam_type.clone(), loaded))
    }) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some((key, beam_type, (loaded, held))) = taken else {
        return env.ret_atom_str("skipped");
    };
    if env.atom_str(snap_raw).as_deref() == Some("discard") {
        return env.ret_atom_str("skipped");
    }
    let epoch = loaded.epoch;
    let Some((host, atoms, _, cs_view, nodes)) = host_and_vm_for_bif(env) else {
        return env.ret_error_atom("notsup");
    };
    let target_schema = beam_type.options.schema;

    let node_name = host.node_name_str();
    let creation = host.local_creation();
    let Some(journal_items) = collect_raw_list(env, journal_raw) else {
        return BifRet::err(BifErr::BadArg);
    };
    let mut upcast_payloads: HashMap<u64, Vec<u8>> = HashMap::with_capacity(journal_items.len());
    for item in journal_items {
        let Some([seq_w, up_w]) = tuple2(env, item) else {
            return BifRet::err(BifErr::BadArg);
        };
        let Some(seq) = env.as_u64(seq_w) else {
            return BifRet::err(BifErr::BadArg);
        };
        let Ok(etf) = encode_word_to_etf(env, &nodes, &node_name, creation, up_w) else {
            let err = GrainError::CorruptSnapshot("upcast journal entry cannot be encoded".into());
            return ret_grain_error(env, &err);
        };
        upcast_payloads.insert(seq, etf);
    }

    // `{some, State}` replaces the loaded snapshot; `none` means the grain has only a journal,
    // which is rewritten on its own.
    let snapshot = match tuple2(env, snap_raw) {
        Some([tag, state_w]) if env.atom_str(tag).as_deref() == Some("some") => {
            let Ok(slab) = DetachedTermSlab::from_heap(&env.ctx.heap, state_w) else {
                return BifRet::err(BifErr::SystemLimit);
            };
            let code_hash =
                module_code_hash(&cs_view, &atoms, &beam_type.module_name, target_schema);
            let (kind, bytes) = match pack_slab_snapshot_v1(
                &slab,
                target_schema,
                code_hash,
                GrainSnapPackMode::DurableDualLane,
                &atoms,
                &nodes,
                &node_name,
                creation,
            ) {
                Ok(packed) => packed,
                Err(err) => return ret_grain_error(env, &err),
            };
            let (last_turn_seq, dedup_entries) =
                loaded.snapshot.as_ref().map_or((0, Vec::new()), |s| {
                    (s.last_turn_seq, s.dedup_entries.clone())
                });
            Some(SnapshotRecord {
                epoch,
                last_turn_seq,
                schema: target_schema,
                payload_kind: kind,
                bytes,
                dedup_entries,
            })
        }
        _ if env.atom_str(snap_raw).as_deref() == Some("none") => None,
        _ => return BifRet::err(BifErr::BadArg),
    };

    let rewritten_journal: Result<Vec<JournalRecord>, GrainError> = loaded
        .journal
        .into_iter()
        .map(|rec| match rec {
            JournalRecord::TurnStart {
                turn_seq,
                request_id,
                kind,
                payload,
                ..
            } if upcast_payloads.contains_key(&turn_seq) => {
                let up_etf = upcast_payloads[&turn_seq].clone();
                let payload = if kind == JournalTurnKind::Reminder {
                    let mut reminder = JournaledReminder::decode(&payload)?;
                    reminder.payload_etf = up_etf;
                    reminder.encode()?
                } else {
                    up_etf
                };
                Ok(JournalRecord::TurnStart {
                    turn_seq,
                    schema: target_schema,
                    request_id,
                    kind,
                    payload,
                })
            }
            other => Ok(other),
        })
        .collect();
    let journal = match rewritten_journal {
        Ok(j) => j,
        Err(err) => {
            return match alloc_grain_error_term(env, &err) {
                Ok(w) => env.ret_raw(w),
                Err(e) => BifRet::err(e),
            };
        }
    };
    if beam_type.store.is_blocking_io() {
        let host_spawn = Arc::clone(&host);
        let job = move |io: IoReply| {
            let res = commit_rewrite(
                &host_spawn,
                &beam_type,
                &key,
                epoch,
                snapshot.as_ref(),
                &journal,
            );
            drop(held);
            let Some((at, _, _, _)) = host_spawn.beam.vm_handles() else {
                return;
            };
            io.deliver(&at, |_| res.map(|()| RawWord::atom(at.intern("ok"))));
        };
        return suspend_for_io_on(env, &host, job, spawn_rewrite_commit);
    }
    let written = commit_rewrite(&host, &beam_type, &key, epoch, snapshot.as_ref(), &journal);
    drop(held);
    match written {
        Ok(()) => env.ret_atom_str("ok"),
        Err(err) => match alloc_grain_error_term(env, &err) {
            Ok(w) => env.ret_raw(w),
            Err(e) => BifRet::err(e),
        },
    }
}

pub(crate) fn alloc_grain_info_map_on_bif<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    host: &GrainHost,
    nodes: &NodeIdentityTable,
    hot_limit: usize,
) -> Result<RawWord, BifErr> {
    let info = host.info();
    let hot = host.top_hot_grains(hot_limit);
    let node_name = host.node_name_str();
    let creation = host.local_creation();

    let mut hot_items = Vec::with_capacity(hot.len());
    for h in hot {
        let gt_w = env.intern_atom(h.key.grain_type.as_str())?;
        let id_w = decode_grain_id_to_bif(env, nodes, &node_name, creation, &h.key.grain_id)?;
        let key_tup = env.alloc_tuple(&[gt_w, id_w])?;
        let pid_w = match h.pid {
            Some(p) => p,
            None => env.intern_atom("undefined")?,
        };
        let execution_us = env.alloc_u64(h.execution_us);
        let reductions = match h.reductions {
            Some(count) => env.alloc_u64(count),
            None => env.intern_atom("undefined")?,
        };
        let pid_str = h.pid.map_or_else(
            || "none".to_owned(),
            dreamvm_core_exec::snapshot_cbor::format_pid_for_dump,
        );
        let pairs = [
            (env.intern_atom("key")?, key_tup),
            (
                env.intern_atom("grain_type")?,
                env.intern_atom(h.key.grain_type.as_str())?,
            ),
            (env.intern_atom("kind")?, env.intern_atom(h.kind)?),
            (env.intern_atom("pid")?, pid_w),
            (
                env.intern_atom("pid_str")?,
                env.alloc_bytes(pid_str.as_bytes())?,
            ),
            (env.intern_atom("epoch")?, env.alloc_u64(h.epoch)),
            (
                env.intern_atom("mailbox_len")?,
                env.alloc_u64(h.mailbox_len),
            ),
            (env.intern_atom("turns")?, env.alloc_u64(h.turns)),
            (env.intern_atom("execution_us")?, execution_us),
            // The name `dreamvm top` and its process rows use for the same time.
            (env.intern_atom("executing_us")?, execution_us),
            (env.intern_atom("reductions")?, reductions),
            (
                env.intern_atom("memory_bytes")?,
                env.alloc_u64(h.memory_bytes),
            ),
        ];
        hot_items.push(env.alloc_map_from_pairs(&pairs)?);
    }
    let hot_list = env.alloc_proper_list(&hot_items)?;

    let pairs = [
        (
            env.intern_atom("registered_types")?,
            env.alloc_u64(info.registered_types as u64),
        ),
        (
            env.intern_atom("active_grains")?,
            env.alloc_u64(info.active_grains as u64),
        ),
        (
            env.intern_atom("forwarder_stubs")?,
            env.alloc_u64(info.forwarder_stubs as u64),
        ),
        (
            env.intern_atom("total_activations")?,
            env.alloc_u64(info.total_activations),
        ),
        (
            env.intern_atom("total_passivations")?,
            env.alloc_u64(info.total_passivations),
        ),
        (
            env.intern_atom("stale_epoch_kills")?,
            env.alloc_u64(info.stale_epoch_kills),
        ),
        (
            env.intern_atom("active_reminders")?,
            env.alloc_u64(info.active_reminders as u64),
        ),
        (
            env.intern_atom("activations_in_flight")?,
            env.alloc_i64(i64::from(info.activations_in_flight)),
        ),
        (
            env.intern_atom("fast_lane_restores")?,
            env.alloc_u64(info.fast_lane_restores),
        ),
        (
            env.intern_atom("etf_fallback_restores")?,
            env.alloc_u64(info.etf_fallback_restores),
        ),
        (env.intern_atom("hot_grains")?, hot_list),
    ];
    env.alloc_map_from_pairs(&pairs)
}

/// `dreamvm_grain:info/0` implementation returning live grain host counters and hot grains.
///
/// stability: experimental
#[bif(raw, module = "dreamvm_grain", name = "info", arity = 0)]
fn impl_bif_info_0<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some((host, _, _, _, nodes)) = host_and_vm_for_bif(env) else {
        return env.ret_error_atom("notsup");
    };
    match alloc_grain_info_map_on_bif(env, &host, &nodes, 16) {
        Ok(w) => env.ret_raw(w),
        Err(e) => BifRet::err(e),
    }
}

/// `dreamvm_grain:info/1` implementation inspecting a grain type or `{GrainType, Id}` instance.
///
/// stability: experimental
#[bif(raw, module = "dreamvm_grain", name = "info", arity = 1)]
fn impl_bif_info_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(target_raw) = args.first().map(|v| v.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some((host, _, _, _, nodes)) = host_and_vm_for_bif(env) else {
        return env.ret_error_atom("notsup");
    };

    if let Some(gt_str) = env.atom_str(target_raw) {
        let Ok(gt_atom) = Atom::from_utf8(gt_str.as_bytes()) else {
            return env.ret_atom_str("undefined");
        };
        let Some(opts) = host.lookup_type_options(&gt_atom) else {
            return env.ret_atom_str("undefined");
        };
        let active_for_type = host.active_count_for_type(&gt_atom);
        let mode_str = match opts.activation {
            ActivationMode::Single { .. } => "single",
            ActivationMode::StatelessWorker { .. } => "stateless_worker",
        };
        let dur_str = match opts.durability {
            DurabilityMode::None => "none",
            DurabilityMode::Snapshot => "snapshot",
            DurabilityMode::Journal => "journal",
        };
        let part_str = match opts.partition {
            PartitionPolicy::Consistency { .. } => "consistency",
            PartitionPolicy::Availability => "availability",
        };
        let reent_str = match opts.reentrancy {
            ReentrancyPolicy::None => "none",
            ReentrancyPolicy::CallChain => "call_chain",
            ReentrancyPolicy::Interleave => "interleave",
        };
        let res = (|| -> Result<RawWord, BifErr> {
            let pairs = [
                (env.intern_atom("grain_type")?, target_raw),
                (
                    env.intern_atom("active_grains")?,
                    env.alloc_u64(active_for_type as u64),
                ),
                (env.intern_atom("mode")?, env.intern_atom(mode_str)?),
                (env.intern_atom("durability")?, env.intern_atom(dur_str)?),
                (env.intern_atom("partition")?, env.intern_atom(part_str)?),
                (env.intern_atom("reentrancy")?, env.intern_atom(reent_str)?),
                (
                    env.intern_atom("schema")?,
                    env.alloc_i64(i64::from(opts.schema)),
                ),
            ];
            env.alloc_map_from_pairs(&pairs)
        })();
        return match res {
            Ok(w) => env.ret_raw(w),
            Err(e) => BifRet::err(e),
        };
    }

    let Ok(key) = encode_beam_grain_key(
        env,
        &nodes,
        &host.node_name_str(),
        host.local_creation(),
        target_raw,
    ) else {
        return BifRet::err(BifErr::BadArg);
    };

    // Bound first so the slot shard is unlocked before the status reply is built.
    let resident = host.slots.lookup_resident(&key).and_then(|(_, h)| match h {
        ResidentHandle::Beam(actor) => Some(actor),
        _ => None,
    });
    if let Some(beam_actor) = resident {
        let rev = beam_actor
            .cell
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .state_rev;
        let res = (|| -> Result<RawWord, BifErr> {
            let pairs = [
                (env.intern_atom("status")?, env.intern_atom("active")?),
                (env.intern_atom("kind")?, env.intern_atom("beam")?),
                (env.intern_atom("pid")?, beam_actor.pid),
                (
                    env.intern_atom("epoch")?,
                    env.alloc_u64(beam_actor.epoch.as_u64()),
                ),
                (env.intern_atom("state_rev")?, env.alloc_u64(rev)),
                (
                    env.intern_atom("turns")?,
                    env.alloc_u64(beam_actor.turns_completed.load(Ordering::Acquire)),
                ),
            ];
            env.alloc_map_from_pairs(&pairs)
        })();
        return match res {
            Ok(w) => env.ret_raw(w),
            Err(e) => BifRet::err(e),
        };
    }

    if let Some(res_entry) = host.directory().lookup(&key) {
        let res = (|| -> Result<RawWord, BifErr> {
            let pairs = [
                (env.intern_atom("status")?, env.intern_atom("active")?),
                (env.intern_atom("pid")?, res_entry.pid),
                (
                    env.intern_atom("epoch")?,
                    env.alloc_u64(res_entry.epoch.as_u64()),
                ),
            ];
            env.alloc_map_from_pairs(&pairs)
        })();
        return match res {
            Ok(w) => env.ret_raw(w),
            Err(e) => BifRet::err(e),
        };
    }

    env.ret_atom_str("undefined")
}

// ============================================================================
// Actor Lifecycle BIFs (`'__actor_*'`)
// ============================================================================

/// Claim boot specification for a newly spawned BEAM grain actor process.
///
/// stability: internal
#[bif(
    raw,
    module = "__dreamvm_host",
    name = "__actor_claim_boot__",
    arity = 1
)]
fn impl_actor_claim_boot<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(token) = args.first().and_then(|v| env.as_u64(v.raw(BIF_RAW))) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some((host, atoms, dir, cs_view, nodes)) = host_and_vm_for_bif(env) else {
        return env.ret_error_atom("notsup");
    };
    let Some(actor) = host.beam.actor_for_token(token) else {
        return env.ret_error_atom("not_found");
    };
    // Only the activation's own process boots it.
    if env.meta.self_pid != actor.pid {
        return env.ret_error_atom("not_owner");
    }

    let (loaded_opt, branches) = {
        let mut cell = actor.cell.lock().unwrap_or_else(PoisonError::into_inner);
        if cell.boot_claimed {
            return env.ret_error_atom("already_claimed");
        }
        cell.boot_claimed = true;
        (
            cell.boot_loaded.take(),
            // Kept so the merge commit can check each branch is still stored as folded.
            cell.merging.clone(),
        )
    };

    let node_name = host.node_name_str();
    let creation = host.local_creation();
    let target_schema = actor.options.schema;
    let code_hash = module_code_hash(&cs_view, &atoms, &actor.module_name, target_schema);

    let boot_res = (|| -> Result<RawWord, GrainError> {
        let id_w = decode_grain_id_to_bif(env, &nodes, &node_name, creation, &actor.key.grain_id)
            .map_err(|_| GrainError::InvalidKey("invalid grain id".into()))?;

        let restored_w = if let Some(loaded) = &loaded_opt
            && let Some(snap) = &loaded.snapshot
        {
            let (snap_schema, slab) = restore_snapshot_to_slab(
                &host, snap, code_hash, &atoms, &nodes, &node_name, creation,
            )?;
            let st_w = slab
                .copy_into_heap(&mut env.ctx.heap)
                .map_err(|_| GrainError::CorruptSnapshot("heap limit".into()))?;
            let rs_a = env
                .intern_atom("raw_snapshot")
                .map_err(|_| GrainError::CorruptSnapshot("atom limit".into()))?;
            let sc_w = env.alloc_i64(i64::from(snap_schema));
            env.alloc_tuple(&[rs_a, sc_w, st_w])
                .map_err(|_| GrainError::CorruptSnapshot("tuple alloc".into()))?
        } else {
            env.intern_atom("fresh")
                .map_err(|_| GrainError::CorruptSnapshot("atom limit".into()))?
        };

        let branches_list = alloc_branch_specs_on_bif(
            env, &host, &atoms, &nodes, &node_name, creation, code_hash, &branches,
        )?;

        let replay_list = {
            let cursor = actor.cursor.lock().unwrap_or_else(PoisonError::into_inner);
            build_replay_turns_list_on_bif(
                env,
                &nodes,
                &node_name,
                creation,
                cursor.pending_turns(),
                false,
            )?
        };

        let mod_a = env
            .intern_atom(&actor.module_name)
            .map_err(|_| GrainError::CorruptSnapshot("mod atom".into()))?;
        let reent_a = env
            .intern_atom(match actor.options.reentrancy {
                ReentrancyPolicy::None => "none",
                ReentrancyPolicy::CallChain => "call_chain",
                ReentrancyPolicy::Interleave => "interleave",
            })
            .map_err(|_| GrainError::CorruptSnapshot("reent atom".into()))?;
        let ts_w = env.alloc_i64(i64::from(target_schema));
        let spec_tup = env
            .alloc_tuple(&[
                mod_a,
                id_w,
                reent_a,
                ts_w,
                restored_w,
                branches_list,
                replay_list,
            ])
            .map_err(|_| GrainError::CorruptSnapshot("spec tup".into()))?;
        let ok_a = env
            .intern_atom("ok")
            .map_err(|_| GrainError::CorruptSnapshot("ok atom".into()))?;
        env.alloc_tuple(&[ok_a, spec_tup])
            .map_err(|_| GrainError::CorruptSnapshot("ok tup".into()))
    })();

    match boot_res {
        Ok(w) => env.ret_raw(w),
        Err(err) => {
            abort_beam_actor_on_boot_error(&host, &actor, &atoms, &dir, &nodes, &err);
            match alloc_grain_error_term(env, &err) {
                Ok(w) => env.ret_raw(w),
                Err(e) => BifRet::err(e),
            }
        }
    }
}

/// Allocate `{Restored, Turns}` for restoring a branch: its snapshot as
/// `{raw_snapshot, Schema, State}` (or `fresh` without a stored branch or snapshot) and its
/// journal turns with their recorded effects.
#[allow(clippy::too_many_arguments)]
fn alloc_branch_restore_on_bif(
    env: &mut CoreBifEnv<'_, '_, '_>,
    host: &GrainHost,
    atoms: &AtomTable,
    nodes: &NodeIdentityTable,
    node_name: &str,
    creation: u32,
    code_hash: [u8; 32],
    branch: Option<&BranchRecord>,
) -> Result<(RawWord, RawWord), GrainError> {
    let restored = if let Some(snap) = branch.and_then(|b| b.snapshot.as_ref()) {
        let (sc, slab) =
            restore_snapshot_to_slab(host, snap, code_hash, atoms, nodes, node_name, creation)?;
        let st_w = slab
            .copy_into_heap(&mut env.ctx.heap)
            .map_err(|_| GrainError::CorruptSnapshot("branch heap".into()))?;
        let rs_a = env
            .intern_atom("raw_snapshot")
            .map_err(|_| GrainError::CorruptSnapshot("atom limit".into()))?;
        let sc_w = env.alloc_i64(i64::from(sc));
        env.alloc_tuple(&[rs_a, sc_w, st_w])
            .map_err(|_| GrainError::CorruptSnapshot("branch tuple".into()))?
    } else {
        env.intern_atom("fresh")
            .map_err(|_| GrainError::CorruptSnapshot("atom limit".into()))?
    };
    let turns = match branch {
        Some(br) => {
            // A branch fold needs only the branch's turns, not their deduplication.
            let (cursor, _) = JournalReplayCursor::from_snapshot_and_journal(
                br.snapshot.as_ref(),
                &br.journal_entries,
                0,
            )?;
            build_replay_turns_list_on_bif(
                env,
                nodes,
                node_name,
                creation,
                cursor.pending_turns(),
                true,
            )?
        }
        None => RawWord::nil(),
    };
    Ok((restored, turns))
}

/// Project journal `turns` as `{TurnSeq, Schema, Kind, Payload}` tuples, with the turn's
/// recorded effects as a fifth element when `with_effects` is set: a folded branch replays
/// them from the tuple, while main replay takes them from the actor's cursor.
fn build_replay_turns_list_on_bif<'call, 't>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    nodes: &NodeIdentityTable,
    node_name: &str,
    creation: u32,
    turns: impl Iterator<Item = &'t ReplayTurn>,
    with_effects: bool,
) -> Result<RawWord, GrainError> {
    let mut items = Vec::new();
    for turn in turns {
        let kind_str = match turn.kind {
            JournalTurnKind::Call => "call",
            JournalTurnKind::Cast => "cast",
            JournalTurnKind::Reminder => "reminder",
        };
        let payload_w = match turn.kind {
            JournalTurnKind::Reminder => {
                let rem = JournaledReminder::decode(&turn.payload)?;
                let rem_payload =
                    decode_etf_into_bif(env, nodes, node_name, creation, &rem.payload_etf)?;
                let map = (|| -> Result<RawWord, BifErr> {
                    let id_w = alloc_u128_on_bif(env, rem.reminder_id)?;
                    let name_w = env.alloc_bytes(rem.name.as_bytes())?;
                    let due_w = env.alloc_u64(rem.due_epoch_ms);
                    let pairs = [
                        (env.intern_atom("id")?, id_w),
                        (env.intern_atom("name")?, name_w),
                        (env.intern_atom("due_epoch_ms")?, due_w),
                        (env.intern_atom("payload")?, rem_payload),
                    ];
                    env.alloc_map_from_pairs(&pairs)
                })();
                map.map_err(|_| GrainError::CorruptSnapshot("reminder replay map".into()))?
            }
            _ => decode_etf_into_bif(env, nodes, node_name, creation, &turn.payload)?,
        };
        let kind_a = env
            .intern_atom(kind_str)
            .map_err(|_| GrainError::CorruptSnapshot("kind atom".into()))?;
        let seq_w = env.alloc_u64(turn.turn_seq);
        let sch_w = env.alloc_i64(i64::from(turn.schema));
        let tup = if with_effects {
            let mut eff_bins = Vec::with_capacity(turn.effects.len());
            for eff in &turn.effects {
                eff_bins.push(
                    env.alloc_bytes(&eff.result_bytes)
                        .map_err(|_| GrainError::CorruptSnapshot("eff bin".into()))?,
                );
            }
            let eff_list = env
                .alloc_proper_list(&eff_bins)
                .map_err(|_| GrainError::CorruptSnapshot("eff list".into()))?;
            env.alloc_tuple(&[seq_w, sch_w, kind_a, payload_w, eff_list])
        } else {
            env.alloc_tuple(&[seq_w, sch_w, kind_a, payload_w])
        };
        items.push(tup.map_err(|_| GrainError::CorruptSnapshot("replay tup".into()))?);
    }
    env.alloc_proper_list(&items)
        .map_err(|_| GrainError::CorruptSnapshot("replay list".into()))
}

fn abort_beam_actor_on_boot_error(
    host: &GrainHost,
    actor: &BeamGrainActor,
    atoms: &AtomTable,
    dir: &PidSlotDirectory,
    nodes: &NodeIdentityTable,
    err: &GrainError,
) {
    // A later activation's residence stays: only this epoch's entry is cleared.
    host.directory()
        .invalidate_if_epoch_at_most(&actor.key, actor.epoch);
    settle_stopped_beam_actor(
        host,
        actor,
        atoms,
        dir,
        nodes,
        (err, err),
        eviction_outcome(actor.epoch, err),
    );
}

/// Map the reason a BEAM grain's `what` (its activation or a merge) failed with to its
/// [`GrainError`]. A reason without its own variant keeps its text in the `HandoffFailed`
/// message.
fn parse_beam_fail_reason(
    env: &CoreBifEnv<'_, '_, '_>,
    host: &GrainHost,
    nodes: &NodeIdentityTable,
    what: &str,
    raw: RawWord,
) -> GrainError {
    if let Some(a) = env.atom_str(raw)
        && a == "missing_merge_handler"
    {
        return GrainError::MissingMergeHandler;
    }
    if let Some([tag, seq]) = tuple2(env, raw)
        && env.atom_str(tag).as_deref() == Some("replay_diverged")
        && let Some(turn_seq) = env.as_u64(seq)
    {
        return GrainError::ReplayDiverged { turn_seq };
    }
    let schema = |w: RawWord| env.as_i64(w).and_then(|v| u32::try_from(v).ok());
    if let Some([tag, a, b]) = tuple3(env, raw)
        && let (Some(t), Some(x), Some(y)) = (env.atom_str(tag), schema(a), schema(b))
    {
        match t.as_str() {
            "newer_schema" => {
                return GrainError::NewerSchema { stored: x, code: y };
            }
            "missing_upcast" => {
                return GrainError::MissingUpcast {
                    from_schema: x,
                    target_schema: y,
                };
            }
            "missing_journal_upcast" => {
                return GrainError::MissingJournalUpcast {
                    from_schema: x,
                    target_schema: y,
                };
            }
            _ => {}
        }
    }
    GrainError::HandoffFailed(format!(
        "BEAM grain {what} failed: {}",
        beam_reason_text(env, host, nodes, raw)
    ))
}

/// A BEAM failure reason as bounded `~p`-style text.
fn beam_reason_text(
    env: &CoreBifEnv<'_, '_, '_>,
    host: &GrainHost,
    nodes: &NodeIdentityTable,
    raw: RawWord,
) -> String {
    let mut reason = encode_word_to_etf(
        env,
        nodes,
        &host.node_name_str(),
        host.local_creation(),
        raw,
    )
    .ok()
    .and_then(|etf| {
        // A large reason, such as a huge bignum, would be costly to write as text.
        if etf.len() > MAX_FAIL_REASON_ETF_LEN {
            return Some("<reason too large>".to_owned());
        }
        let term = erly_etf::decode_with_prefix(&etf).ok()?;
        Some(erly_etf::io_lib::write_limited(&term, 12))
    })
    .unwrap_or_else(|| "<unprintable reason>".to_owned());
    if reason.len() > MAX_FAIL_REASON_LEN {
        let mut cut = MAX_FAIL_REASON_LEN;
        while !reason.is_char_boundary(cut) {
            cut -= 1;
        }
        reason.truncate(cut);
        reason.push_str("...");
    }
    reason
}

/// Longest BEAM failure reason text kept in a [`GrainError::HandoffFailed`] message.
const MAX_FAIL_REASON_LEN: usize = 1024;

/// Largest BEAM failure reason, in external term format bytes, written as text.
const MAX_FAIL_REASON_ETF_LEN: usize = 4096;

/// Report activation failure during BEAM grain actor boot.
///
/// stability: internal
#[bif(
    raw,
    module = "__dreamvm_host",
    name = "__actor_fail_boot__",
    arity = 2
)]
fn impl_actor_fail_boot<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(token), Some(reason_raw)) = (
        args.first().and_then(|v| env.as_u64(v.raw(BIF_RAW))),
        args.get(1).map(|v| v.raw(BIF_RAW)),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some((host, atoms, dir, _, nodes)) = host_and_vm_for_bif(env) else {
        return env.ret_atom_str("ok");
    };
    if let Some(actor) = host.beam.actor_for_token(token) {
        // A replayed turn that diverged fails for that reason, even when the callback then
        // crashed on the `{error, replay_diverged}` its effect returned.
        let diverged = actor
            .cell
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .replay_diverged;
        let err = match diverged {
            Some(turn_seq) => GrainError::ReplayDiverged { turn_seq },
            None => parse_beam_fail_reason(env, &host, &nodes, "activation", reason_raw),
        };
        abort_beam_actor_on_boot_error(&host, &actor, &atoms, &dir, &nodes, &err);
    }
    env.ret_atom_str("ok")
}

fn collect_binary_list(env: &mut CoreBifEnv<'_, '_, '_>, list: RawWord) -> Option<Vec<Vec<u8>>> {
    let items = collect_raw_list(env, list)?;
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        out.push(read_bin_vec(env, item)?);
    }
    Some(out)
}

/// Load recorded `EffectCompletion` bytes for a minority-branch journal fold turn.
///
/// stability: internal
#[bif(
    raw,
    module = "__dreamvm_host",
    name = "__actor_set_branch_replay__",
    arity = 3
)]
fn impl_actor_set_branch_replay<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(token), Some(turn_seq), Some(eff_raw)) = (
        args.first().and_then(|v| env.as_u64(v.raw(BIF_RAW))),
        args.get(1).and_then(|v| env.as_u64(v.raw(BIF_RAW))),
        args.get(2).map(|v| v.raw(BIF_RAW)),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some((host, _, _, _, _)) = host_and_vm_for_bif(env) else {
        return env.ret_atom_str("ok");
    };
    let Some(actor) = host.beam.actor_for_token(token) else {
        return env.ret_atom_str("ok");
    };
    let Some(effects) = collect_binary_list(env, eff_raw) else {
        return BifRet::err(BifErr::BadArg);
    };
    let mut cell = actor.cell.lock().unwrap_or_else(PoisonError::into_inner);
    if cell.in_branch_replay {
        // The previous folded branch turn must have used all its recorded effects.
        cell.check_replay_effects_used();
    }
    cell.replay_effects = effects;
    cell.replay_idx = 0;
    cell.replay_turn_seq = turn_seq;
    cell.in_branch_replay = true;
    env.ret_atom_str("ok")
}

/// Allocate the stored `branches` a merge folds as `[{BranchIdBin, Restored, Turns, Meta}]`.
#[allow(clippy::too_many_arguments)]
fn alloc_branch_specs_on_bif(
    env: &mut CoreBifEnv<'_, '_, '_>,
    host: &GrainHost,
    atoms: &AtomTable,
    nodes: &NodeIdentityTable,
    node_name: &str,
    creation: u32,
    code_hash: [u8; 32],
    branches: &[BranchRecord],
) -> Result<RawWord, GrainError> {
    let mut branch_specs = Vec::with_capacity(branches.len());
    for br in branches {
        let (br_restored, br_turns) = alloc_branch_restore_on_bif(
            env,
            host,
            atoms,
            nodes,
            node_name,
            creation,
            code_hash,
            Some(br),
        )?;
        let meta_pairs = [
            (
                env.intern_atom("branch_id")
                    .map_err(|_| GrainError::CorruptSnapshot("atom".into()))?,
                alloc_u128_on_bif(env, br.branch_id.as_u128())
                    .map_err(|_| GrainError::CorruptSnapshot("id".into()))?,
            ),
            (
                env.intern_atom("created_epoch_ms")
                    .map_err(|_| GrainError::CorruptSnapshot("atom".into()))?,
                env.alloc_u64(br.meta.created_epoch_ms),
            ),
            (
                env.intern_atom("node_name")
                    .map_err(|_| GrainError::CorruptSnapshot("atom".into()))?,
                env.alloc_bytes(br.meta.node_name.as_bytes())
                    .map_err(|_| GrainError::CorruptSnapshot("bin".into()))?,
            ),
            (
                env.intern_atom("creation")
                    .map_err(|_| GrainError::CorruptSnapshot("atom".into()))?,
                env.alloc_i64(i64::from(br.meta.creation)),
            ),
        ];
        let meta_w = env
            .alloc_map_from_pairs(&meta_pairs)
            .map_err(|_| GrainError::CorruptSnapshot("meta map".into()))?;
        let bid_bin = env
            .alloc_bytes(&br.branch_id.as_u128().to_be_bytes())
            .map_err(|_| GrainError::CorruptSnapshot("bid bin".into()))?;
        branch_specs.push(
            env.alloc_tuple(&[bid_bin, br_restored, br_turns, meta_w])
                .map_err(|_| GrainError::CorruptSnapshot("br spec".into()))?,
        );
    }
    let branches_list = env
        .alloc_proper_list(&branch_specs)
        .map_err(|_| GrainError::CorruptSnapshot("br list".into()))?;
    Ok(branches_list)
}

/// Start merging the stored branches into the running main copy, between its turns, for
/// merge envelope `EnvId`. Returns `{merge, Id, TargetSchema, Branches, MainState}` for the
/// actor to fold with `merge/3`, `skip` once the request is answered without folding (no
/// branch stored, or the merge cannot run here now), or `stop_zombie` when the activation
/// was fenced.
///
/// stability: internal
#[bif(
    raw,
    module = "__dreamvm_host",
    name = "__actor_begin_merge__",
    arity = 2
)]
fn impl_actor_begin_merge<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(token), Some(env_id)) = (
        args.first().and_then(|v| env.as_u64(v.raw(BIF_RAW))),
        args.get(1).and_then(|v| env.as_u64(v.raw(BIF_RAW))),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some((host, atoms, dir, cs_view, nodes)) = host_and_vm_for_bif(env) else {
        return env.ret_atom_str("skip");
    };
    let Some(actor) = host.beam.actor_for_token(token) else {
        return env.ret_atom_str("skip");
    };
    if actor.zombie_killed.load(Ordering::Acquire) {
        return env.ret_atom_str("stop_zombie");
    }
    let (chain_id, done, activate, attempt) = {
        let mut cell = actor.cell.lock().unwrap_or_else(PoisonError::into_inner);
        match cell.envelopes.remove(&env_id) {
            Some(BeamInboundKind::Merge {
                chain_id,
                done,
                activate,
                attempt,
            }) => (chain_id, done, activate, attempt),
            Some(other) => {
                cell.envelopes.insert(env_id, other);
                return env.ret_atom_str("skip");
            }
            None => return env.ret_atom_str("skip"),
        }
    };

    // A merge needs the same admission as a turn, on the main copy's side of a split.
    let mode = host
        .check_local_turn_mode_pub(
            &actor.key,
            actor.options.partition,
            actor.options.schema,
            current_epoch_ms(),
        )
        .map(|mode| activation_turn_mode(mode, actor.branch));
    match mode {
        Ok(LocalTurnMode::Primary) => {}
        Ok(LocalTurnMode::MinorityBranch(_)) => {
            done.resolve(Err(GrainError::MinorityPartition));
            return env.ret_atom_str("skip");
        }
        Err(err) => {
            let fenced = matches!(err, GrainError::LeaseExpired | GrainError::StaleEpoch(_));
            if fenced {
                abort_beam_actor_as_zombie(&host, &actor, &atoms, &dir, &nodes, &err);
            }
            done.resolve(Err(err));
            return env.ret_atom_str(if fenced { "stop_zombie" } else { "skip" });
        }
    }
    let branches = match actor.store.list_branches(&actor.key) {
        Ok(mut branches) => {
            branches.sort_by_key(|b| b.branch_id);
            branches
        }
        Err(err) => {
            done.resolve(Err(err.into()));
            return env.ret_atom_str("skip");
        }
    };
    if branches.is_empty() || actor.is_stateless_worker {
        done.resolve(encode_grain_bytes(&0_u64));
        return env.ret_atom_str("skip");
    }
    // The merged state needs a revision of its own.
    let main = {
        let mut cell = actor.cell.lock().unwrap_or_else(PoisonError::into_inner);
        cell.restore_main_state().and_then(|()| {
            let merged_rev = cell.next_state_rev()?;
            cell.merging.clone_from(&branches);
            Ok((cell.state.clone(), merged_rev))
        })
    };
    let (main_state, merged_rev) = match main {
        Ok(main) => main,
        Err(err) => {
            abort_beam_actor_as_zombie(&host, &actor, &atoms, &dir, &nodes, &err);
            done.resolve(Err(err));
            return env.ret_atom_str("stop_zombie");
        }
    };

    let node_name = host.node_name_str();
    let creation = host.local_creation();
    let code_hash = module_code_hash(&cs_view, &atoms, &actor.module_name, actor.options.schema);
    let spec = (|| -> Result<RawWord, GrainError> {
        let state = main_state
            .as_ref()
            .ok_or_else(|| GrainError::HandoffFailed("missing BEAM grain state".into()))?;
        let id_w = decode_grain_id_to_bif(env, &nodes, &node_name, creation, &actor.key.grain_id)
            .map_err(|_| GrainError::InvalidKey("invalid grain id".into()))?;
        let branches_w = alloc_branch_specs_on_bif(
            env, &host, &atoms, &nodes, &node_name, creation, code_hash, &branches,
        )?;
        let state_w = state
            .copy_into_heap(&mut env.ctx.heap)
            .map_err(|_| GrainError::CorruptSnapshot("heap limit".into()))?;
        let tag = env
            .intern_atom("merge")
            .map_err(|_| GrainError::CorruptSnapshot("atom limit".into()))?;
        let schema_w = env.alloc_i64(i64::from(actor.options.schema));
        env.alloc_tuple(&[tag, id_w, schema_w, branches_w, state_w])
            .map_err(|_| GrainError::CorruptSnapshot("merge tuple".into()))
    })();
    match spec {
        Ok(w) => {
            actor
                .cell
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .live_merge = Some(LiveMerge {
                env_id,
                chain_id,
                done,
                activate,
                attempt,
                main_state,
                merged_rev,
            });
            env.ret_raw(w)
        }
        Err(err) => {
            actor
                .cell
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .merging
                .clear();
            done.resolve(Err(err));
            env.ret_atom_str("skip")
        }
    }
}

/// Finish the merge of the stored branches into the main copy, as its activation's last
/// start step or between its turns. `Folded` is `{ok, Winner, BranchIds}` once `merge/3` has
/// folded every branch, or `{error, Reason}`.
///
/// A folded merge persists the merged state (durable grains) and deletes the merged branch
/// records in one storage operation, and the main copy takes the merged state. Returns `ok`,
/// or the error that stopped the merge. A failed live merge answers its request with the
/// error and leaves the main copy's state and the stored branches as they were; it returns
/// `retry` to fold again when a branch changed while it was folded, and `stop_zombie` when
/// the commit found the activation fenced.
///
/// stability: internal
#[bif(
    raw,
    module = "__dreamvm_host",
    name = "__actor_finish_merge__",
    arity = 2
)]
fn impl_actor_finish_merge<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(token), Some(folded_raw)) = (
        args.first().and_then(|v| env.as_u64(v.raw(BIF_RAW))),
        args.get(1).map(|v| v.raw(BIF_RAW)),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some((host, atoms, dir, cs_view, nodes)) = host_and_vm_for_bif(env) else {
        return env.ret_error_atom("notsup");
    };
    let Some(actor) = host.beam.actor_for_token(token) else {
        return env.ret_error_atom("not_found");
    };
    let folded = match (tuple3(env, folded_raw), tuple2(env, folded_raw)) {
        (Some([tag, winner, ids]), _) if env.atom_str(tag).as_deref() == Some("ok") => {
            let Ok(slab) = DetachedTermSlab::from_heap(&env.ctx.heap, winner) else {
                return BifRet::err(BifErr::SystemLimit);
            };
            let Some(raw_ids) = collect_binary_list(env, ids) else {
                return BifRet::err(BifErr::BadArg);
            };
            let merged_ids: Vec<BranchId> = raw_ids
                .iter()
                .filter_map(|id_b| <[u8; 16]>::try_from(id_b.as_slice()).ok())
                .map(|arr| BranchId(u128::from_be_bytes(arr)))
                .collect();
            Ok((slab, merged_ids))
        }
        (_, Some([_, reason])) => Err(parse_beam_fail_reason(env, &host, &nodes, "merge", reason)),
        _ => return BifRet::err(BifErr::BadArg),
    };
    if actor.store.is_blocking_io() {
        let folded_slab = if folded.is_err() {
            DetachedTermSlab::from_heap(&env.ctx.heap, folded_raw).ok()
        } else {
            None
        };
        let host_spawn = Arc::clone(&host);
        let actor_spawn = Arc::clone(&actor);
        return suspend_for_io(env, &host, move |io| {
            let Some((at, d, cs, n)) = host_spawn.beam.vm_handles() else {
                return;
            };
            let outcome = finish_merge(&host_spawn, &actor_spawn, &at, &d, &n, &cs, folded);
            io.deliver(&at, |heap| match outcome {
                MergeFinish::Continue => Ok(RawWord::atom(at.intern("ok"))),
                MergeFinish::Retry => Ok(RawWord::atom(at.intern("retry"))),
                MergeFinish::Stop => Ok(RawWord::atom(at.intern("stop_zombie"))),
                MergeFinish::BootFailed(None) => match &folded_slab {
                    Some(slab) => slab
                        .copy_into_heap(heap)
                        .map_err(|_| GrainError::HandoffFailed("merge error copy failed".into())),
                    None => Err(GrainError::GrainNotFound),
                },
                MergeFinish::BootFailed(Some(err)) => Err(err),
            });
        });
    }
    match finish_merge(&host, &actor, &atoms, &dir, &nodes, &cs_view, folded) {
        MergeFinish::Continue => env.ret_atom_str("ok"),
        MergeFinish::Retry => env.ret_atom_str("retry"),
        MergeFinish::Stop => env.ret_atom_str("stop_zombie"),
        // The activation fails with the reason `merge/3` gave.
        MergeFinish::BootFailed(None) => env.ret_raw(folded_raw),
        MergeFinish::BootFailed(Some(err)) => match alloc_grain_error_term(env, &err) {
            Ok(w) => env.ret_raw(w),
            Err(e) => BifRet::err(e),
        },
    }
}

/// How `__actor_finish_merge__` leaves the actor.
#[derive(Debug, PartialEq)]
enum MergeFinish {
    /// The activation has started, or the live merge is answered: run on.
    Continue,
    /// A branch changed while it was folded: fold the merge again.
    Retry,
    /// The activation was fenced: stop.
    Stop,
    /// The activation's boot merge failed: with this error, or with the reason `merge/3`
    /// gave when `None`.
    BootFailed(Option<GrainError>),
}

/// Finish `actor`'s merge of the branches it folded into `folded`, the merged state and the
/// IDs of the folded branches, or the error that stopped the fold: the boot merge, as the
/// activation's last start step, or a live merge between turns.
///
/// A folded merge persists the merged state (durable grains) and deletes the merged branch
/// records in one storage operation, and the main copy takes the merged state. A failed
/// live merge answers its request with the error and leaves the main copy's state and the
/// stored branches as they were. A live merge whose activation was fenced meanwhile
/// commits nothing.
fn finish_merge(
    host: &GrainHost,
    actor: &BeamGrainActor,
    atoms: &AtomTable,
    dir: &PidSlotDirectory,
    nodes: &NodeIdentityTable,
    cs_view: &CodeServerView,
    folded: Result<(DetachedTermSlab, Vec<BranchId>), GrainError>,
) -> MergeFinish {
    let (live, branches, diverged) = {
        let mut cell = actor.cell.lock().unwrap_or_else(PoisonError::into_inner);
        if cell.in_branch_replay {
            cell.check_replay_effects_used();
        }
        cell.in_branch_replay = false;
        cell.replay_effects.clear();
        cell.replay_idx = 0;
        let live = cell.live_merge.take();
        // The fence answered the live merge already, unless it lands only now.
        if cell.ready && (live.is_none() || actor.zombie_killed.load(Ordering::Acquire)) {
            cell.merging.clear();
            cell.replay_diverged = None;
            drop(cell);
            if let Some(merge) = live {
                merge.done.resolve(Err(GrainError::GrainNotFound));
            }
            return MergeFinish::Stop;
        }
        // A boot failure reports a diverged branch turn from the cell, so it stays there.
        let diverged = if live.is_some() {
            cell.replay_diverged.take()
        } else {
            cell.replay_diverged
        };
        (live, core::mem::take(&mut cell.merging), diverged)
    };

    // A folded branch turn asked for other effects than it recorded. A boot merge that
    // `merge/3` failed keeps the reason it gave (`None`).
    let folded = match diverged {
        Some(turn_seq) => Err(Some(GrainError::ReplayDiverged { turn_seq })),
        None => folded.map_err(|err| live.is_some().then_some(err)),
    };
    let committed = folded.and_then(|(slab, merged_ids)| {
        let merged: Vec<BranchRecord> = branches
            .into_iter()
            .filter(|b| merged_ids.contains(&b.branch_id))
            .collect();
        commit_merged_branches(host, actor, atoms, nodes, cs_view, &slab, &merged).map_err(Some)?;
        Ok((slab, merged.len()))
    });

    let Some(live) = live else {
        return match committed {
            Ok((slab, _)) => {
                let mut cell = actor.cell.lock().unwrap_or_else(PoisonError::into_inner);
                cell.state = Some(Arc::new(slab));
                cell.state_rev = 0;
                MergeFinish::Continue
            }
            Err(err) => MergeFinish::BootFailed(err),
        };
    };
    let mut cell = actor.cell.lock().unwrap_or_else(PoisonError::into_inner);
    cell.state_rev = live.merged_rev;
    let err = match committed {
        Ok((slab, count)) => {
            cell.state = Some(Arc::new(slab));
            drop(cell);
            live.done.resolve(encode_grain_bytes(&(count as u64)));
            return MergeFinish::Continue;
        }
        // A live merge's errors are all kept.
        Err(err) => err.unwrap_or(GrainError::GrainNotFound),
    };
    cell.state = live.main_state;
    if err == GrainError::Storage(StorageError::BranchChanged) && live.attempt < MERGE_ATTEMPTS {
        cell.envelopes.insert(
            live.env_id,
            BeamInboundKind::Merge {
                chain_id: live.chain_id,
                done: live.done,
                activate: live.activate,
                attempt: live.attempt + 1,
            },
        );
        return MergeFinish::Retry;
    }
    drop(cell);
    if is_fence_error(&err) {
        abort_beam_actor_as_zombie(host, actor, atoms, dir, nodes, &err);
        live.done.resolve(Err(err));
        return MergeFinish::Stop;
    }
    live.done.resolve(Err(err));
    MergeFinish::Continue
}

/// Persist the merged main-copy state `slab` (durable grains) and delete the `merged`
/// branch records, fenced at the activation's epoch, in one storage operation.
fn commit_merged_branches(
    host: &GrainHost,
    actor: &BeamGrainActor,
    atoms: &AtomTable,
    nodes: &NodeIdentityTable,
    cs_view: &CodeServerView,
    slab: &DetachedTermSlab,
    merged: &[BranchRecord],
) -> Result<(), GrainError> {
    // The merged snapshot prunes the journal through its last turn, so every journal turn
    // must have replayed and finished first.
    {
        let cursor = actor.cursor.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(turn_seq) = cursor.active_turn_seq() {
            return Err(StorageError::CorruptData(format!(
                "branch merge refused: journal turn {turn_seq} has not finished"
            ))
            .into());
        }
        if cursor.remaining_turns() > 0 {
            return Err(StorageError::CorruptData(
                "branch merge refused: journal turns have not replayed".into(),
            )
            .into());
        }
    }
    let mut snapshot = None;
    if actor.options.durability != DurabilityMode::None {
        let code_hash = module_code_hash(cs_view, atoms, &actor.module_name, actor.options.schema);
        let (kind, bytes) = pack_slab_snapshot_v1(
            slab,
            actor.options.schema,
            code_hash,
            GrainSnapPackMode::DurableDualLane,
            atoms,
            nodes,
            &host.node_name_str(),
            host.local_creation(),
        )?;
        let last_seq = actor
            .cursor
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .last_turn_seq();
        let dedup = actor
            .dedup_ring
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let snap = build_snapshot_record(
            actor.epoch,
            last_seq,
            actor.options.schema,
            kind,
            bytes,
            &dedup,
        );
        drop(dedup);
        snapshot = Some((snap, last_seq));
    }
    actor.store.merge_branches(
        &actor.key,
        actor.epoch.as_u64(),
        snapshot.as_ref().map(|(snap, last_seq)| (snap, *last_seq)),
        merged,
    )?;
    if snapshot.is_some() {
        actor
            .journal_records_since_snapshot
            .store(0, Ordering::Release);
    }
    for branch in merged {
        host.clear_local_branch_pub(&actor.key, branch.branch_id);
    }
    Ok(())
}

/// Initialize the BEAM grain actor's host state cell after `activate/2` and `merge/3`.
///
/// stability: internal
#[bif(
    raw,
    module = "__dreamvm_host",
    name = "__actor_init_state__",
    arity = 2
)]
fn impl_actor_init_state<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(token), Some(st_raw)) = (
        args.first().and_then(|v| env.as_u64(v.raw(BIF_RAW))),
        args.get(1).map(|v| v.raw(BIF_RAW)),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some((host, _, _, _, _)) = host_and_vm_for_bif(env) else {
        return env.ret_atom_str("ok");
    };
    let Some(actor) = host.beam.actor_for_token(token) else {
        return env.ret_atom_str("ok");
    };
    let Ok(slab) = DetachedTermSlab::from_heap(&env.ctx.heap, st_raw) else {
        return BifRet::err(BifErr::SystemLimit);
    };
    let mut cell = actor.cell.lock().unwrap_or_else(PoisonError::into_inner);
    cell.state = Some(Arc::new(slab));
    cell.state_rev = 0;
    env.ret_atom_str("ok")
}

/// Begin replaying the next journal turn inside a BEAM grain actor, returning
/// `{ok, State}`. The turn's recorded effects come from the actor's replay cursor.
///
/// stability: internal
#[bif(
    raw,
    module = "__dreamvm_host",
    name = "__actor_begin_replay_turn__",
    arity = 2
)]
fn impl_actor_begin_replay_turn<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(token), Some(seq)) = (
        args.first().and_then(|v| env.as_u64(v.raw(BIF_RAW))),
        args.get(1).and_then(|v| env.as_u64(v.raw(BIF_RAW))),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some((host, _, _, _, _)) = host_and_vm_for_bif(env) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(actor) = host.beam.actor_for_token(token) else {
        return BifRet::err(BifErr::BadArg);
    };
    // The state reaches the process before the turn starts, so a refusal changes nothing.
    let state = actor
        .cell
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .state
        .clone();
    let Some(state) = state else {
        return BifRet::err(BifErr::BadArg);
    };
    let begun = (|| -> Result<RawWord, BifErr> {
        let st_w = state
            .copy_into_heap(&mut env.ctx.heap)
            .map_err(|_| BifErr::SystemLimit)?;
        let ok_a = env.intern_atom("ok")?;
        env.alloc_tuple(&[ok_a, st_w])
    })();
    let begun = match begun {
        Ok(w) => w,
        Err(e) => return BifRet::err(e),
    };
    let (turn, effects) = {
        let mut cur = actor.cursor.lock().unwrap_or_else(PoisonError::into_inner);
        if cur.pending_turns().next().map(|turn| turn.turn_seq) != Some(seq) {
            return BifRet::err(BifErr::BadArg);
        }
        let Ok(Some(turn)) = cur.begin_next_replay_turn() else {
            return BifRet::err(BifErr::BadArg);
        };
        let Ok(effects) = cur.take_recorded_effects() else {
            return BifRet::err(BifErr::BadArg);
        };
        (turn, effects)
    };
    let resumed = turn.committed_reply.is_none();

    {
        let mut cell = actor.cell.lock().unwrap_or_else(PoisonError::into_inner);
        cell.in_branch_replay = false;
        cell.replay_effects = effects;
        cell.replay_idx = 0;
        cell.replay_turn_seq = turn.turn_seq;
        let cur_rev = cell.state_rev;
        let undo_state = cell.state.clone();
        cell.turn_stack.push(BeamTurnFrame {
            env_id: 0,
            chain_id: ChainId(1),
            kind: turn.kind,
            // An interrupted turn journals its live effects and its commit.
            should_journal: resumed,
            journal_req_id: turn.request_id,
            reminder_ids: ReminderIds::for_turn(turn.request_id, Some(turn.turn_seq)),
            // A resumed call or reminder deduplicates like a live one once it commits, so a
            // queued redelivery of the same reminder occurrence is acknowledged, not rerun.
            dedup_key: resumed
                .then_some(turn.request_id)
                .flatten()
                .and_then(|id| DedupKey::for_turn(turn.kind, id)),
            caller: None,
            reminder_ack: None,
            journal_mode: if resumed {
                BeamTurnJournalMode::Cursor
            } else {
                BeamTurnJournalMode::None
            },
            observed_rev: cur_rev,
            snapshot_on_commit: false,
            replay: if resumed {
                TurnReplay::Resumed
            } else {
                TurnReplay::Committed
            },
            undo_state,
            undo_rev: cur_rev,
            own_writes: 0,
            effect_depth: 0,
        });
    }
    env.ret_raw(begun)
}

/// Finish a replayed journal turn inside a BEAM grain actor. `Reply` is `{reply, Term}` or
/// `noreply`. An interrupted turn commits here with that reply. With the `turn_error` tag,
/// `Reply` is the failure reason: an interrupted turn aborts with the reply
/// `{error, Reason}`, and a committed turn returns `failed`. Returns `ok`, or
/// `{error, {replay_diverged, TurnSeq}}` when the turn's effects differ from the recorded
/// ones.
///
/// stability: internal
#[bif(
    raw,
    module = "__dreamvm_host",
    name = "__actor_finish_replay_turn__",
    arity = 4
)]
fn impl_actor_finish_replay_turn<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(token), Some(tag_raw), Some(st_raw), Some(reply_raw)) = (
        args.first().and_then(|v| env.as_u64(v.raw(BIF_RAW))),
        args.get(1).map(|v| v.raw(BIF_RAW)),
        args.get(2).map(|v| v.raw(BIF_RAW)),
        args.get(3).map(|v| v.raw(BIF_RAW)),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some((host, atoms, dir, cs_view, nodes)) = host_and_vm_for_bif(env) else {
        return env.ret_atom_str("ok");
    };
    let Some(actor) = host.beam.actor_for_token(token) else {
        return env.ret_atom_str("ok");
    };
    let tag = env.atom_str(tag_raw);
    let failed = tag.as_deref() == Some("turn_error");
    let with_state = tag.as_deref() == Some("with_state");
    let new_slab = if with_state {
        let Ok(slab) = DetachedTermSlab::from_heap(&env.ctx.heap, st_raw) else {
            return BifRet::err(BifErr::SystemLimit);
        };
        Some(Arc::new(slab))
    } else {
        None
    };
    let reply_term = if failed {
        env.intern_atom("error")
            .and_then(|err_a| env.alloc_tuple(&[err_a, reply_raw]))
            .map(Some)
    } else {
        Ok(tuple2(env, reply_raw).and_then(|[tag, reply]| {
            (env.atom_str(tag).as_deref() == Some("reply")).then_some(reply)
        }))
    };
    let reply = reply_term.and_then(|term| {
        term.map(|term| {
            encode_word_to_etf(
                env,
                &nodes,
                &host.node_name_str(),
                host.local_creation(),
                term,
            )
        })
        .transpose()
    });
    let reply = match actor.take_refused_io(&host.beam) {
        Some(_) => Err(BifErr::SystemLimit),
        None => reply,
    };

    let (frame, diverged, reply, failed) = {
        let mut cell = actor.cell.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(mut frame) = cell.turn_stack.pop() else {
            return BifRet::err(BifErr::BadArg);
        };
        // A committed turn that fails on replay fails the activation.
        if failed && frame.replay != TurnReplay::Resumed {
            return env.ret_atom_str("failed");
        }
        if !failed {
            cell.check_replay_effects_used();
        }
        let diverged = cell.replay_diverged;
        cell.replay_effects.clear();
        cell.replay_idx = 0;
        // A refused storage call, or a reply that cannot be encoded, fails an interrupted
        // turn, as it fails a live one. A committed turn's reply is already stored.
        let (reply, failed) = match reply {
            Ok(Some(bytes)) => (Some(bytes), failed),
            Ok(None) if frame.kind == JournalTurnKind::Call => {
                (Some(REPLY_OK_ETF.to_vec()), failed)
            }
            Ok(None) => (Some(Vec::new()), failed),
            Err(_) => (None, failed || frame.replay == TurnReplay::Resumed),
        };
        let settled = match new_slab {
            _ if failed => cell.undo_failed_turn(&frame),
            Some(slab) if diverged.is_none() => cell.install_returned_state(&mut frame, slab),
            _ => Ok(()),
        };
        if let Err(err) = settled {
            drop(cell);
            return ret_grain_error(env, &err);
        }
        (frame, diverged, reply, failed)
    };
    if let Some(turn_seq) = diverged {
        return ret_grain_error(env, &GrainError::ReplayDiverged { turn_seq });
    }

    let finish = ReplayFinish {
        frame,
        reply,
        failed,
        packing: StatePacking {
            code_hash: module_code_hash(&cs_view, &atoms, &actor.module_name, actor.options.schema),
            node_name: host.node_name_str(),
            creation: host.local_creation(),
        },
    };
    if actor.store.is_blocking_io() && finish.writes_storage(&actor) {
        let host_spawn = Arc::clone(&host);
        let actor_spawn = Arc::clone(&actor);
        return suspend_for_io(env, &host, move |io| {
            let Some((at, d, _, n)) = host_spawn.beam.vm_handles() else {
                return;
            };
            let finished = finish.run(&host_spawn, &actor_spawn, &at, &d, &n);
            io.deliver(&at, |_| finished.map(|()| RawWord::atom(at.intern("ok"))));
        });
    }
    match finish.run(&host, &actor, &atoms, &dir, &nodes) {
        Ok(()) => env.ret_atom_str("ok"),
        Err(err) => ret_grain_error(env, &err),
    }
}

/// A replayed turn taken off its activation's stack. An interrupted one is still to be closed
/// in the journal.
struct ReplayFinish {
    frame: BeamTurnFrame,
    reply: Option<Vec<u8>>,
    failed: bool,
    packing: StatePacking,
}

impl ReplayFinish {
    fn writes_storage(&self, actor: &BeamGrainActor) -> bool {
        self.frame.replay == TurnReplay::Resumed
            || (is_last_replayed(actor)
                && (self.frame.snapshot_on_commit
                    || actor.snapshot_requested.load(Ordering::Acquire)))
    }

    /// Close the turn. The last one also writes the snapshot a replayed `persist` asked for,
    /// in the order a live turn does: the journal record, the snapshot with the turn's
    /// receipt, and the receipt in memory. A fence stops the activation.
    fn run(
        self,
        host: &GrainHost,
        actor: &BeamGrainActor,
        atoms: &AtomTable,
        dir: &PidSlotDirectory,
        nodes: &NodeIdentityTable,
    ) -> Result<(), GrainError> {
        self.close(actor)
            .and_then(|(receipt, committed)| {
                if committed && self.frame.snapshot_on_commit {
                    actor.snapshot_requested.store(true, Ordering::Release);
                }
                let key = self.frame.dedup_key.filter(|_| receipt.is_some());
                let reply = receipt.unwrap_or_default();
                if is_last_replayed(actor) {
                    self.packing
                        .compact_if_requested(actor, atoms, nodes, (key, &reply))?;
                }
                if let Some(key) = key {
                    actor
                        .dedup_ring
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .record(key, Arc::from(reply));
                }
                Ok(())
            })
            .inspect_err(|err| {
                if matches!(err, GrainError::StaleEpoch(_)) {
                    abort_beam_actor_as_zombie(host, actor, atoms, dir, nodes, err);
                }
            })
    }

    /// Commit or abort the turn in the journal. Returns the reply a retry of it gets, and
    /// whether it committed.
    fn close(&self, actor: &BeamGrainActor) -> Result<(Option<Vec<u8>>, bool), GrainError> {
        let is_call = self.frame.kind == JournalTurnKind::Call;
        // A retried call gets a failed turn's error reply; a failed reminder occurrence is
        // delivered again.
        let receipt = self.reply.clone().filter(|_| !self.failed || is_call);
        let abort = |receipt: Option<&[u8]>| {
            actor
                .cursor
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .abort_turn(
                    &actor.key,
                    actor.epoch,
                    actor.options.durability,
                    actor.store.as_ref(),
                    receipt,
                )
                .map(drop)
        };
        let finished = if self.failed {
            abort(receipt.as_deref())
        } else {
            actor
                .cursor
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .finish_turn(
                    &actor.key,
                    actor.epoch,
                    actor.options.durability,
                    actor.store.as_ref(),
                    receipt.as_deref().unwrap_or_default(),
                )
                .map(drop)
        };
        if is_record_too_large(&finished) && is_call {
            // The reply is too large to store: the resumed call fails with one that fits, and
            // its state changes are dropped.
            if !self.failed {
                actor
                    .cell
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .undo_failed_turn(&self.frame)?;
            }
            abort(Some(REPLY_TOO_LARGE_ETF))?;
            return Ok((Some(REPLY_TOO_LARGE_ETF.to_vec()), false));
        }
        finished?;
        Ok((receipt, !self.failed))
    }
}

fn is_last_replayed(actor: &BeamGrainActor) -> bool {
    actor
        .cursor
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .remaining_turns()
        == 0
}

/// Mark a BEAM grain actor ready to process queued inbound envelopes. Returns `stop` when
/// the activation is gone (aborted while it booted), so its process exits.
///
/// stability: internal
#[bif(
    raw,
    module = "__dreamvm_host",
    name = "__actor_mark_ready__",
    arity = 1
)]
fn impl_actor_mark_ready<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(token) = args.first().and_then(|v| env.as_u64(v.raw(BIF_RAW))) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some((host, atoms, dir, _, _)) = host_and_vm_for_bif(env) else {
        return env.ret_atom_str("stop");
    };
    let Some(actor) = host.beam.actor_for_token(token) else {
        return env.ret_atom_str("stop");
    };
    // The envelopes queued before the actor was ready are signalled while the cell stays
    // locked: a call admitted once `ready` is set cannot signal ahead of them.
    let mut cell = actor.cell.lock().unwrap_or_else(PoisonError::into_inner);
    // An abort that began after the lookup above marks the activation before it takes
    // the cell lock (zombie) or under it (boot failure), so it is seen here.
    if actor.zombie_killed.load(Ordering::Acquire) || cell.stopped_with.is_some() {
        return env.ret_atom_str("stop");
    }
    for (cid, eid) in core::mem::take(&mut cell.pre_ready_env_ids) {
        signal_admitted(&atoms, &dir, actor.pid, &cell, cid, eid);
    }
    cell.ready = true;
    drop(cell);
    actor.end_boot(&Ok(()));
    env.ret_atom_str("ok")
}

/// Deduplication key of one reminder occurrence. A repeating reminder keeps its ID across
/// occurrences, so the key also carries the occurrence's due time: a redelivered occurrence
/// whose turn already committed is skipped, and the next occurrence still runs. The ring
/// keeps reminder occurrences apart from calls ([`DedupKey::Reminder`]).
fn reminder_occurrence_id(delivery: &ReminderDelivery) -> RequestId {
    let id = delivery.reminder_id.as_u128();
    RequestId(crate::grain_host::mint_128_token(
        (id >> 64) as u64,
        id as u64,
        delivery.due_epoch_ms,
    ))
}

const BEAM_REMINDER_JOURNAL_MAGIC: &[u8] = b"BRM1";

/// A journaled BEAM reminder turn: the registration ID, name and due time of the occurrence,
/// and its ETF payload. The turn's journal request ID is the occurrence key, so recovery
/// restores the occurrence's deduplication from the commit.
struct JournaledReminder {
    reminder_id: u128,
    name: String,
    due_epoch_ms: u64,
    payload_etf: Vec<u8>,
}

impl JournaledReminder {
    fn encode(&self) -> Result<Vec<u8>, GrainError> {
        let mut bytes = BEAM_REMINDER_JOURNAL_MAGIC.to_vec();
        bytes.extend(crate::grain_host::encode_grain_bytes(&(
            self.reminder_id,
            &self.name,
            self.due_epoch_ms,
            dreamvm_nif::Bytes::from(self.payload_etf.clone()),
        ))?);
        Ok(bytes)
    }

    fn decode(bytes: &[u8]) -> Result<Self, GrainError> {
        let envelope = bytes
            .strip_prefix(BEAM_REMINDER_JOURNAL_MAGIC)
            .ok_or_else(|| {
                GrainError::CorruptSnapshot("journaled reminder has no envelope".into())
            })?;
        let (reminder_id, name, due_epoch_ms, payload) =
            crate::grain_host::decode_grain_bytes::<(u128, String, u64, dreamvm_nif::Bytes)>(
                envelope,
            )?;
        Ok(Self {
            reminder_id,
            name,
            due_epoch_ms,
            payload_etf: payload.to_vec(),
        })
    }
}

/// Admit an inbound envelope, check lease/quorum and `RequestId` dedup, and push a `state_rev` frame.
///
/// stability: internal
#[bif(
    raw,
    module = "__dreamvm_host",
    name = "__actor_begin_turn__",
    arity = 2
)]
fn impl_actor_begin_turn<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(token), Some(env_id)) = (
        args.first().and_then(|v| env.as_u64(v.raw(BIF_RAW))),
        args.get(1).and_then(|v| env.as_u64(v.raw(BIF_RAW))),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some((host, atoms, dir, cs_view, nodes)) = host_and_vm_for_bif(env) else {
        return env.ret_atom_str("skip");
    };
    let Some(actor) = host.beam.actor_for_token(token) else {
        return env.ret_atom_str("skip");
    };
    if actor.zombie_killed.load(Ordering::Acquire) {
        return env.ret_atom_str("stop_zombie");
    }

    let inbound_opt = actor
        .cell
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .envelopes
        .remove(&env_id);
    let Some(inbound) = inbound_opt else {
        return env.ret_atom_str("skip");
    };
    if matches!(inbound, BeamInboundKind::Merge { .. }) {
        // A merge runs from its own signal, between turns.
        actor
            .cell
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .envelopes
            .insert(env_id, inbound);
        return env.ret_atom_str("skip");
    }

    actor
        .last_active_mono_ms
        .store(current_monotonic_ms(), Ordering::Release);

    // 1. Check QuorumLease / PartitionPolicy before running the turn!
    let turn_mode = if actor.is_stateless_worker {
        LocalTurnMode::Primary
    } else {
        match host
            .check_local_turn_mode_pub(
                &actor.key,
                actor.options.partition,
                actor.options.schema,
                current_epoch_ms(),
            )
            .map(|mode| activation_turn_mode(mode, actor.branch))
        {
            Ok(m) => m,
            Err(err) => {
                if matches!(err, GrainError::LeaseExpired | GrainError::StaleEpoch(_)) {
                    abort_beam_actor_as_zombie(&host, &actor, &atoms, &dir, &nodes, &err);
                    fail_inbound(&host, &atoms, &dir, &nodes, inbound, err);
                    return env.ret_atom_str("stop_zombie");
                }
                fail_inbound(&host, &atoms, &dir, &nodes, inbound, err);
                return env.ret_atom_str("skip");
            }
        }
    };

    // Reminders belong to the main copy: the occurrence stays armed and is delivered again.
    if matches!(turn_mode, LocalTurnMode::MinorityBranch(_))
        && matches!(inbound, BeamInboundKind::Reminder { .. })
    {
        let err = GrainError::MinorityPartition;
        fail_inbound(&host, &atoms, &dir, &nodes, inbound, err);
        return env.ret_atom_str("skip");
    }

    // A main copy whose node falls into the minority keeps its main state aside: its branch
    // turns run on the stored branch state (or `activate(Id, fresh)`), so the branch holds
    // only what happened while the node was cut off. A nested turn runs on the side of the
    // turn it is nested in.
    if actor.branch.is_none() && !actor.is_stateless_worker {
        let mut cell = actor.cell.lock().unwrap_or_else(PoisonError::into_inner);
        if !cell.turn_stack.is_empty() {
            let running = cell
                .main_aside
                .as_ref()
                .map_or(LocalTurnMode::Primary, |(id, _)| {
                    LocalTurnMode::MinorityBranch(*id)
                });
            // The node changed sides while the running turn waits: a nested turn on the
            // other side would write the wrong copy, so it fails instead.
            if turn_mode != running {
                drop(cell);
                fail_inbound(
                    &host,
                    &atoms,
                    &dir,
                    &nodes,
                    inbound,
                    GrainError::MinorityPartition,
                );
                return env.ret_atom_str("skip");
            }
        } else {
            match turn_mode {
                LocalTurnMode::Primary => {
                    if let Err(err) = cell.restore_main_state() {
                        drop(cell);
                        abort_beam_actor_as_zombie(&host, &actor, &atoms, &dir, &nodes, &err);
                        fail_inbound(&host, &atoms, &dir, &nodes, inbound, err);
                        return env.ret_atom_str("stop_zombie");
                    }
                }
                LocalTurnMode::MinorityBranch(branch_id)
                    if cell
                        .main_aside
                        .as_ref()
                        .is_none_or(|(id, _)| *id != branch_id) =>
                {
                    // Moving to a newer branch keeps the main copy aside, not the old branch.
                    let main = match cell.main_aside.take() {
                        Some((_, main)) => main,
                        None => cell.state.take(),
                    };
                    cell.state = None;
                    cell.main_aside = Some((branch_id, main));
                    cell.envelopes.insert(env_id, inbound);
                    drop(cell);
                    let code_hash = module_code_hash(
                        &cs_view,
                        &atoms,
                        &actor.module_name,
                        actor.options.schema,
                    );
                    return ret_enter_branch(
                        env, &host, &actor, &atoms, &dir, &nodes, code_hash, branch_id, env_id,
                    );
                }
                LocalTurnMode::MinorityBranch(_) => {}
            }
        }
    }

    let node_name = host.node_name_str();
    let creation = host.local_creation();

    // 2. Unpack envelope + handle `RequestId` deduplication / in-flight coalescing!
    let (
        chain_id,
        turn_kind,
        journal_req_id,
        dedup_key,
        payload_etf,
        from_w,
        caller_opt,
        rem_ack,
        rem_meta,
    ) = match inbound {
        BeamInboundKind::Call {
            chain_id,
            request_id,
            from_pid,
            payload_etf,
            mut caller,
        } => {
            if let Some(req_id) = request_id
                && let Some(c) = caller.take()
            {
                let cached_hit = actor
                    .dedup_ring
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .lookup(DedupKey::Call(req_id));
                if let Some(cached) = cached_hit {
                    c.resolve_bytes(&host, &atoms, &dir, &nodes, Ok(cached.to_vec()));
                    return env.ret_atom_str("skip");
                }
                let mut pruned = Vec::new();
                let admission = {
                    let mut inf = actor
                        .in_flight_dedup
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner);
                    let mut ring = actor
                        .dedup_ring
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner);
                    inf.admit_or_coalesce_with(
                        &mut ring,
                        req_id,
                        c,
                        PendingCaller::is_cancelled,
                        &mut pruned,
                    )
                };
                // Dropping a responder may run its callback: only unlocked.
                drop(pruned);
                match admission {
                    Ok(DedupAdmission::CachedHit(_) | DedupAdmission::CoalescedInFlight) => {
                        return env.ret_atom_str("skip");
                    }
                    Ok(DedupAdmission::ExecutePrimary) => {}
                    Err(refused) => {
                        let full = Err(GrainError::ActivationQueueFull);
                        refused.resolve_bytes(&host, &atoms, &dir, &nodes, full);
                        return env.ret_atom_str("skip");
                    }
                }
            }
            let fw = match from_pid {
                Some(p) => p,
                None => env.intern_atom("grain_caller").unwrap_or(RawWord::nil()),
            };
            (
                chain_id,
                JournalTurnKind::Call,
                request_id,
                request_id.map(DedupKey::Call),
                payload_etf,
                fw,
                caller,
                None,
                None,
            )
        }
        BeamInboundKind::Cast {
            chain_id,
            payload_etf,
        } => (
            chain_id,
            JournalTurnKind::Cast,
            None,
            None,
            payload_etf,
            env.intern_atom("cast").unwrap_or(RawWord::nil()),
            None,
            None,
            None,
        ),
        BeamInboundKind::Reminder {
            chain_id,
            delivery,
            ack,
        } => {
            let occurrence = reminder_occurrence_id(&delivery);
            let already_ran = actor
                .dedup_ring
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .lookup(DedupKey::Reminder(occurrence))
                .is_some();
            if already_ran {
                lock(&actor.cell).storing = TurnWaiters { caller: None, ack };
                let mut answer = TurnAnswer {
                    host: Arc::clone(&host),
                    actor: Arc::clone(&actor),
                    dedup_key: None,
                    reminder: Some(delivery.dispatch()),
                    settled: false,
                };
                if actor.store.is_blocking_io() {
                    let host_spawn = Arc::clone(&host);
                    return suspend_for_io(env, &host, move |io| {
                        let Some((at, d, _, n)) = host_spawn.beam.vm_handles() else {
                            return;
                        };
                        let serving = answer.acknowledge_reminder(&at, &d, &n);
                        answer.resolve(&at, &d, &n, Ok(Vec::new()));
                        io.deliver_atom(&at, if serving { "skip" } else { "stop_zombie" });
                    });
                }
                let serving = answer.acknowledge_reminder(&atoms, &dir, &nodes);
                answer.resolve(&atoms, &dir, &nodes, Ok(Vec::new()));
                return env.ret_atom_str(if serving { "skip" } else { "stop_zombie" });
            }
            let dispatch = delivery.dispatch();
            let rem_name = delivery.name;
            let rem_due = delivery.due_epoch_ms;
            (
                chain_id,
                JournalTurnKind::Reminder,
                Some(occurrence),
                Some(DedupKey::Reminder(occurrence)),
                delivery.payload,
                env.intern_atom("reminder").unwrap_or(RawWord::nil()),
                None,
                Some((dispatch, ack)),
                Some((rem_name, rem_due)),
            )
        }
        BeamInboundKind::Merge { .. } => unreachable!("a merge never starts a turn"),
    };

    let should_journal = !actor.is_stateless_worker
        && filter_should_journal(
            actor.options.durability,
            actor.options.journal_filter,
            turn_kind,
        );

    // An envelope whose turn cannot start gets the error, so no caller, coalesced waiter
    // or reminder acknowledgement is left waiting on it.
    let fail_unstarted = |caller: Option<PendingCaller>, err: GrainError| {
        fail_reminder_ack(rem_ack.clone(), &err);
        resolve_completed_callers(
            &host,
            &actor,
            &atoms,
            &dir,
            &nodes,
            dedup_key,
            caller,
            Err(err),
        );
    };

    // A turn nested in one whose native calls are as deep as they go could not be stored.
    let in_branch = matches!(turn_mode, LocalTurnMode::MinorityBranch(_));
    if (should_journal || in_branch || rem_ack.is_some())
        && actor.store.is_blocking_io()
        && !env.can_suspend_reentrant()
    {
        let err = "native calls are nested too deep to store the grain turn";
        fail_unstarted(caller_opt, GrainError::HandoffFailed(err.into()));
        return env.ret_atom_str("skip");
    }

    let journal_payload = match (&rem_ack, &rem_meta) {
        (Some(((rem_id, _), _)), Some((name, due))) if should_journal => match (JournaledReminder {
            reminder_id: rem_id.as_u128(),
            name: name.clone(),
            due_epoch_ms: *due,
            payload_etf: payload_etf.clone(),
        })
        .encode()
        {
            Ok(bytes) => bytes,
            Err(err) => {
                fail_unstarted(caller_opt, err);
                return env.ret_atom_str("skip");
            }
        },
        _ => payload_etf.clone(),
    };

    // Everything that can fail runs before the turn is journaled or its frame published.
    let (state_slab, mut chain_keys) = {
        let cell = actor.cell.lock().unwrap_or_else(PoisonError::into_inner);
        let state = cell.state.clone().ok_or_else(|| {
            cell.stopped_with
                .clone()
                .unwrap_or(GrainError::GrainNotFound)
        });
        let keys: Vec<ChainId> = cell.turn_stack.iter().map(|f| f.chain_id).collect();
        (state, keys)
    };
    let slab = match state_slab {
        Ok(slab) => slab,
        Err(err) => {
            fail_unstarted(caller_opt, err);
            return env.ret_atom_str("skip");
        }
    };
    chain_keys.push(chain_id);
    let projected = (|| -> Result<RawWord, BifErr> {
        let payload_w = match turn_kind {
            JournalTurnKind::Reminder => {
                let inner_p = decode_etf_into_bif(env, &nodes, &node_name, creation, &payload_etf)
                    .map_err(|_| BifErr::BadArg)?;
                let rid = rem_ack.as_ref().map_or(0u128, |((id, _), _)| id.as_u128());
                let rid_w = alloc_u128_on_bif(env, rid)?;
                let (rname, rdue) = rem_meta.as_ref().map_or(("", 0), |(n, d)| (n.as_str(), *d));
                let rname_w = env.alloc_bytes(rname.as_bytes())?;
                let rdue_w = env.alloc_u64(rdue);
                let pairs = [
                    (env.intern_atom("id")?, rid_w),
                    (env.intern_atom("name")?, rname_w),
                    (env.intern_atom("due_epoch_ms")?, rdue_w),
                    (env.intern_atom("payload")?, inner_p),
                ];
                env.alloc_map_from_pairs(&pairs)?
            }
            _ => decode_etf_into_bif(env, &nodes, &node_name, creation, &payload_etf)
                .map_err(|_| BifErr::BadArg)?,
        };
        let state_w = slab
            .copy_into_heap(&mut env.ctx.heap)
            .map_err(|_| BifErr::SystemLimit)?;
        let t_true = env.intern_atom("true")?;
        let mut mpairs = Vec::with_capacity(chain_keys.len());
        for ck in chain_keys {
            mpairs.push((env.alloc_bytes(&ck.as_u128().to_le_bytes())?, t_true));
        }
        let chains_map = env.alloc_map_from_pairs(&mpairs)?;
        let run_a = env.intern_atom("run")?;
        let kind_a = env.intern_atom(match turn_kind {
            JournalTurnKind::Call => "call",
            JournalTurnKind::Cast => "cast",
            JournalTurnKind::Reminder => "reminder",
        })?;
        env.alloc_tuple(&[run_a, kind_a, payload_w, from_w, state_w, chains_map])
    })();
    let run_tuple = match projected {
        Ok(w) => w,
        Err(e) => {
            fail_unstarted(
                caller_opt,
                GrainError::HandoffFailed(format!("grain turn could not start: {e:?}")),
            );
            return env.ret_atom_str("skip");
        }
    };

    let mut journaled_seq = None;
    let journal_mode = match turn_mode {
        LocalTurnMode::MinorityBranch(branch_id) => BeamTurnJournalMode::MinorityBranch {
            branch_id,
            payload_etf: should_journal.then_some(journal_payload),
            effects: Vec::new(),
        },
        LocalTurnMode::Primary => {
            if !should_journal {
                BeamTurnJournalMode::None
            } else if actor.options.reentrancy == ReentrancyPolicy::None {
                if actor.store.is_blocking_io() {
                    let run_slab = match DetachedTermSlab::from_heap(&env.ctx.heap, run_tuple) {
                        Ok(s) => s,
                        Err(e) => {
                            fail_unstarted(
                                caller_opt,
                                GrainError::HandoffFailed(format!(
                                    "grain turn could not start: {e:?}"
                                )),
                            );
                            return env.ret_atom_str("skip");
                        }
                    };
                    {
                        let mut cell = lock(&actor.cell);
                        if let Some(err) = cell.stopped_with.clone() {
                            drop(cell);
                            fail_unstarted(caller_opt, err);
                            return env.ret_atom_str("stop_zombie");
                        }
                        cell.storing = TurnWaiters {
                            caller: caller_opt,
                            ack: rem_ack.as_ref().and_then(|(_, ack)| ack.clone()),
                        };
                    }
                    let host_spawn = Arc::clone(&host);
                    let actor_spawn = Arc::clone(&actor);
                    let mut answer = TurnAnswer {
                        host: Arc::clone(&host),
                        actor: Arc::clone(&actor),
                        dedup_key,
                        reminder: rem_ack.as_ref().map(|(dispatch, _)| *dispatch),
                        settled: false,
                    };
                    return suspend_for_io(env, &host, move |io| {
                        let mut cur = actor_spawn
                            .cursor
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner);
                        let started = cur.begin_live_turn(true).and_then(|turn_seq| {
                            actor_spawn.store.append_journal(
                                &actor_spawn.key,
                                actor_spawn.epoch.as_u64(),
                                &[JournalRecord::TurnStart {
                                    turn_seq,
                                    schema: actor_spawn.options.schema,
                                    request_id: journal_req_id,
                                    kind: turn_kind,
                                    payload: journal_payload,
                                }],
                            )?;
                            Ok(turn_seq)
                        });
                        drop(cur);
                        let Some((at, d, _, n)) = host_spawn.beam.vm_handles() else {
                            return;
                        };
                        let turn_seq = match started {
                            Ok(turn_seq) => turn_seq,
                            Err(gerr) => {
                                answer.stop(&at, &d, &n, gerr);
                                io.deliver_atom(&at, "stop_zombie");
                                return;
                            }
                        };
                        {
                            let mut cell = actor_spawn
                                .cell
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner);
                            // An activation stopped during the write has answered its work,
                            // and nothing would answer this turn.
                            if let Some(err) = cell.stopped_with.clone() {
                                drop(cell);
                                answer.fail(&at, &d, &n, err);
                                io.deliver_atom(&at, "stop_zombie");
                                return;
                            }
                            answer.settled = true;
                            let TurnWaiters { caller, ack } = core::mem::take(&mut cell.storing);
                            let cur_rev = cell.state_rev;
                            let undo_state = cell.state.clone();
                            cell.turn_stack.push(BeamTurnFrame {
                                env_id,
                                chain_id,
                                kind: turn_kind,
                                should_journal,
                                journal_req_id,
                                reminder_ids: ReminderIds::for_turn(journal_req_id, Some(turn_seq)),
                                dedup_key,
                                caller,
                                reminder_ack: answer.reminder.map(|dispatch| (dispatch, ack)),
                                journal_mode: BeamTurnJournalMode::Cursor,
                                observed_rev: cur_rev,
                                snapshot_on_commit: false,
                                replay: TurnReplay::Live,
                                undo_state,
                                undo_rev: cur_rev,
                                own_writes: 0,
                                effect_depth: 0,
                            });
                        }
                        io.deliver(&at, |heap| {
                            run_slab.copy_into_heap(heap).map_err(|_| {
                                GrainError::HandoffFailed("grain turn copy failed".into())
                            })
                        });
                    });
                }
                let mut cur = actor.cursor.lock().unwrap_or_else(PoisonError::into_inner);
                let started = cur.begin_live_turn(true).and_then(|turn_seq| {
                    actor.store.append_journal(
                        &actor.key,
                        actor.epoch.as_u64(),
                        &[JournalRecord::TurnStart {
                            turn_seq,
                            schema: actor.options.schema,
                            request_id: journal_req_id,
                            kind: turn_kind,
                            payload: journal_payload,
                        }],
                    )?;
                    Ok(turn_seq)
                });
                drop(cur);
                match started {
                    Ok(turn_seq) => journaled_seq = Some(turn_seq),
                    Err(gerr) => {
                        // Deregister first, so a retry after the caller hears reaches a fresh
                        // activation rather than failing with this one.
                        abort_beam_actor_as_zombie(&host, &actor, &atoms, &dir, &nodes, &gerr);
                        fail_unstarted(caller_opt, gerr);
                        return env.ret_atom_str("stop_zombie");
                    }
                }
                BeamTurnJournalMode::Cursor
            } else {
                BeamTurnJournalMode::ConcurrentLive {
                    payload_etf: journal_payload,
                    effects: Vec::new(),
                }
            }
        }
    };

    {
        let mut cell = actor.cell.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(err) = cell.stopped_with.clone() {
            drop(cell);
            fail_unstarted(caller_opt, err);
            return env.ret_atom_str("stop_zombie");
        }
        let cur_rev = cell.state_rev;
        let undo_state = cell.state.clone();
        // Turns that overlap share one state, while replay runs them one after another in
        // commit order, so the state they leave is stored once the last one ends.
        if !cell.turn_stack.is_empty()
            && actor.options.durability == DurabilityMode::Journal
            && !matches!(journal_mode, BeamTurnJournalMode::MinorityBranch { .. })
        {
            actor.snapshot_requested.store(true, Ordering::Release);
        }
        cell.turn_stack.push(BeamTurnFrame {
            env_id,
            chain_id,
            kind: turn_kind,
            should_journal,
            journal_req_id,
            reminder_ids: ReminderIds::for_turn(journal_req_id, journaled_seq),
            dedup_key,
            caller: caller_opt,
            reminder_ack: rem_ack,
            journal_mode,
            observed_rev: cur_rev,
            snapshot_on_commit: false,
            replay: TurnReplay::Live,
            undo_state,
            undo_rev: cur_rev,
            own_writes: 0,
            effect_depth: 0,
        });
    }
    env.ret_raw(run_tuple)
}

/// Ask the actor to restore branch `branch_id` before it runs envelope `env_id`:
/// `{enter_branch, Id, Schema, Restored, Turns}`, which it folds as reconciliation folds a
/// branch and passes to `'__actor_enter_branch__'/3`.
#[allow(clippy::too_many_arguments)]
fn ret_enter_branch<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    host: &GrainHost,
    actor: &BeamGrainActor,
    atoms: &AtomTable,
    dir: &PidSlotDirectory,
    nodes: &NodeIdentityTable,
    code_hash: [u8; 32],
    branch_id: BranchId,
    env_id: u64,
) -> BifRet<'call> {
    let node_name = host.node_name_str();
    let creation = host.local_creation();
    let spec = (|| -> Result<RawWord, GrainError> {
        let stored = actor
            .store
            .list_branches(&actor.key)?
            .into_iter()
            .find(|b| b.branch_id == branch_id);
        let (restored, turns) = alloc_branch_restore_on_bif(
            env,
            host,
            atoms,
            nodes,
            &node_name,
            creation,
            code_hash,
            stored.as_ref(),
        )?;
        let id_w = decode_grain_id_to_bif(env, nodes, &node_name, creation, &actor.key.grain_id)
            .map_err(|_| GrainError::InvalidKey("invalid grain id".into()))?;
        let schema_w = env.alloc_i64(i64::from(actor.options.schema));
        let tag = env
            .intern_atom("enter_branch")
            .map_err(|_| GrainError::CorruptSnapshot("atom limit".into()))?;
        env.alloc_tuple(&[tag, id_w, schema_w, restored, turns])
            .map_err(|_| GrainError::CorruptSnapshot("branch spec".into()))
    })();
    match spec {
        Ok(w) => env.ret_raw(w),
        Err(err) => {
            refuse_branch_entry(host, actor, atoms, dir, nodes, env_id, err);
            env.ret_atom_str("skip")
        }
    }
}

/// The branch could not be restored: the main state comes back, and the envelope that
/// needed the branch fails with `err`.
fn refuse_branch_entry(
    host: &GrainHost,
    actor: &BeamGrainActor,
    atoms: &AtomTable,
    dir: &PidSlotDirectory,
    nodes: &NodeIdentityTable,
    env_id: u64,
    err: GrainError,
) {
    let (restored, inbound) = {
        let mut cell = actor.cell.lock().unwrap_or_else(PoisonError::into_inner);
        (cell.restore_main_state(), cell.envelopes.remove(&env_id))
    };
    if let Err(err) = restored {
        abort_beam_actor_as_zombie(host, actor, atoms, dir, nodes, &err);
    }
    if let Some(inbound) = inbound {
        fail_inbound(host, atoms, dir, nodes, inbound, err);
    }
}

/// Fail an envelope without running it: its caller or reminder acknowledgement gets `err`.
fn fail_inbound(
    host: &GrainHost,
    atoms: &AtomTable,
    dir: &PidSlotDirectory,
    nodes: &NodeIdentityTable,
    inbound: BeamInboundKind,
    err: GrainError,
) {
    match inbound {
        BeamInboundKind::Call {
            caller: Some(c), ..
        } => c.resolve_bytes(host, atoms, dir, nodes, Err(err)),
        BeamInboundKind::Reminder { ack: Some(a), .. } => a.resolve(Err(err)),
        BeamInboundKind::Merge { done, .. } => done.resolve(Err(err)),
        _ => {}
    }
}

/// Fail a turn's reminder acknowledgement, if it has one, with `err`.
fn fail_reminder_ack(
    reminder_ack: Option<(ReminderDispatch, Option<ReplyResponder>)>,
    err: &GrainError,
) {
    if let Some((_, Some(ack))) = reminder_ack {
        ack.resolve(Err(err.clone()));
    }
}

/// Who waits for a turn: its caller, or the delivery of its reminder.
#[derive(Default)]
struct TurnWaiters {
    caller: Option<PendingCaller>,
    ack: Option<ReplyResponder>,
}

impl TurnWaiters {
    /// Tell them that the activation stopped before storage said whether it wrote the turn.
    /// The call is not sent again: the turn may have committed.
    fn fail_unknown(
        self,
        host: &GrainHost,
        atoms: &AtomTable,
        dir: &PidSlotDirectory,
        nodes: &NodeIdentityTable,
    ) {
        let unknown = GrainError::HandoffFailed(
            "the BEAM grain activation stopped while storing the turn".into(),
        );
        if let Some(ack) = self.ack {
            ack.resolve(Err(unknown.clone()));
        }
        if let Some(caller) = self.caller {
            caller.resolve_bytes(host, atoms, dir, nodes, Err(unknown));
        }
    }
}

/// Answers a turn that its activation's turn stack does not hold: one that storage is
/// starting or committing, or one whose reminder it acknowledges. Those who wait for it are in
/// [`BeamActorCell::storing`], where the activation finds them if it stops first. Whoever
/// takes them out answers them.
///
/// Dropping it unsettled means the worker failed, so the outcome of its write is unknown: the
/// activation stops, and then everyone gets an error.
struct TurnAnswer {
    host: Arc<GrainHost>,
    actor: Arc<BeamGrainActor>,
    dedup_key: Option<DedupKey>,
    reminder: Option<ReminderDispatch>,
    settled: bool,
}

impl TurnAnswer {
    fn take_waiters(&self) -> TurnWaiters {
        core::mem::take(&mut lock(&self.actor.cell).storing)
    }

    fn fail_reminder(&self, err: &GrainError) {
        let ack = lock(&self.actor.cell).storing.ack.take();
        if let Some(ack) = ack {
            ack.resolve(Err(err.clone()));
        }
    }

    /// Give the turn's callers `outcome`.
    fn resolve(
        &mut self,
        atoms: &AtomTable,
        dir: &PidSlotDirectory,
        nodes: &NodeIdentityTable,
        outcome: Result<Vec<u8>, GrainError>,
    ) {
        let caller = self.take_waiters().caller;
        self.resolve_caller(atoms, dir, nodes, caller, outcome);
    }

    fn resolve_caller(
        &mut self,
        atoms: &AtomTable,
        dir: &PidSlotDirectory,
        nodes: &NodeIdentityTable,
        caller: Option<PendingCaller>,
        outcome: Result<Vec<u8>, GrainError>,
    ) {
        self.settled = true;
        resolve_completed_callers(
            &self.host,
            &self.actor,
            atoms,
            dir,
            nodes,
            self.dedup_key,
            caller,
            outcome,
        );
    }

    /// Acknowledge the reminder occurrence whose turn committed, if this turn has one, and
    /// answer its delivery. Returns `false` when the write found the activation fenced. It is
    /// stopped first, so it answers no call from a state another activation has replaced.
    fn acknowledge_reminder(
        &mut self,
        atoms: &AtomTable,
        dir: &PidSlotDirectory,
        nodes: &NodeIdentityTable,
    ) -> bool {
        // The delivery keeps waiting during the write: if that panics, dropping this stops the
        // activation before the delivery hears.
        let Some(dispatch) = self.reminder else {
            return true;
        };
        let (host, actor) = (&self.host, &self.actor);
        let acked = host.ack_reminder(
            actor.store.as_ref(),
            &actor.key,
            actor.options,
            actor.epoch,
            dispatch,
        );
        let fence = acked.as_ref().err().filter(|err| is_fence_error(err));
        let ack = self.take_waiters().ack;
        if let Some(err) = fence {
            abort_beam_actor_as_zombie(host, actor, atoms, dir, nodes, err);
        }
        let serving = fence.is_none();
        if let Some(ack) = ack {
            ack.resolve(acked.map(|()| Vec::new()));
        }
        serving
    }

    fn fail(
        &mut self,
        atoms: &AtomTable,
        dir: &PidSlotDirectory,
        nodes: &NodeIdentityTable,
        err: GrainError,
    ) {
        self.fail_reminder(&err);
        self.resolve(atoms, dir, nodes, Err(err));
    }

    /// Stop the activation, then fail the turn. It is deregistered first, so a retry after
    /// the caller or the reminder hears reaches a fresh activation.
    fn stop(
        &mut self,
        atoms: &AtomTable,
        dir: &PidSlotDirectory,
        nodes: &NodeIdentityTable,
        err: GrainError,
    ) {
        let TurnWaiters { caller, ack } = self.take_waiters();
        abort_beam_actor_as_zombie(&self.host, &self.actor, atoms, dir, nodes, &err);
        if let Some(ack) = ack {
            ack.resolve(Err(err.clone()));
        }
        self.resolve_caller(atoms, dir, nodes, caller, Err(err));
    }
}

impl Drop for TurnAnswer {
    fn drop(&mut self) {
        if self.settled {
            return;
        }
        match self.host.beam.vm_handles() {
            Some((atoms, dir, _, nodes)) => self.stop(&atoms, &dir, &nodes, worker_failed()),
            // Without its VM no process waits, and a host caller's responder answers as it
            // drops.
            None => drop(self.take_waiters()),
        }
    }
}

/// Install the branch state a main copy folded after `{enter_branch, ...}`. `Entered` is
/// `{ok, State}` or `{error, Reason}`. Returns `retry` to run the envelope on the branch, or
/// `skip` once a failed restore has failed the envelope.
///
/// stability: internal
#[bif(
    raw,
    module = "__dreamvm_host",
    name = "__actor_enter_branch__",
    arity = 3
)]
fn impl_actor_enter_branch<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(token), Some(env_id), Some(entered_raw)) = (
        args.first().and_then(|v| env.as_u64(v.raw(BIF_RAW))),
        args.get(1).and_then(|v| env.as_u64(v.raw(BIF_RAW))),
        args.get(2).map(|v| v.raw(BIF_RAW)),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some((host, atoms, dir, _, nodes)) = host_and_vm_for_bif(env) else {
        return env.ret_atom_str("skip");
    };
    let Some(actor) = host.beam.actor_for_token(token) else {
        return env.ret_atom_str("skip");
    };
    let entered = match tuple2(env, entered_raw) {
        Some([tag, state]) if env.atom_str(tag).as_deref() == Some("ok") => {
            match DetachedTermSlab::from_heap(&env.ctx.heap, state) {
                Ok(slab) => Ok(slab),
                Err(_) => return BifRet::err(BifErr::SystemLimit),
            }
        }
        Some([_, reason]) => Err(parse_beam_fail_reason(
            env,
            &host,
            &nodes,
            "activation",
            reason,
        )),
        None => Err(parse_beam_fail_reason(
            env,
            &host,
            &nodes,
            "activation",
            entered_raw,
        )),
    };
    let entered = {
        let mut cell = actor.cell.lock().unwrap_or_else(PoisonError::into_inner);
        if cell.in_branch_replay {
            cell.check_replay_effects_used();
        }
        cell.in_branch_replay = false;
        cell.replay_effects.clear();
        cell.replay_idx = 0;
        // A folded branch turn that asked for other effects than it recorded fails the entry.
        match (entered, cell.replay_diverged.take()) {
            (Ok(slab), None) => cell.next_state_rev().map(|rev| {
                cell.state = Some(Arc::new(slab));
                cell.state_rev = rev;
            }),
            (_, Some(turn_seq)) => Err(GrainError::ReplayDiverged { turn_seq }),
            (Err(err), None) => Err(err),
        }
    };
    match entered {
        Ok(()) => env.ret_atom_str("retry"),
        Err(err) => {
            refuse_branch_entry(&host, &actor, &atoms, &dir, &nodes, env_id, err);
            env.ret_atom_str("skip")
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn resolve_completed_callers(
    host: &GrainHost,
    actor: &BeamGrainActor,
    atoms: &AtomTable,
    dir: &PidSlotDirectory,
    nodes: &NodeIdentityTable,
    dedup_key: Option<DedupKey>,
    primary_caller: Option<PendingCaller>,
    outcome: Result<Vec<u8>, GrainError>,
) {
    // Only calls coalesce retries; a reminder occurrence has no waiters.
    if let Some(DedupKey::Call(req_id)) = dedup_key {
        let arc_out = outcome
            .as_ref()
            .map(|v| Arc::from(v.as_slice()))
            .map_err(Clone::clone);
        let waiters = {
            let mut inf = actor
                .in_flight_dedup
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let mut ring = actor
                .dedup_ring
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            inf.complete(&mut ring, req_id, &arc_out)
        };
        if let Some(primary) = primary_caller {
            primary.resolve_bytes(host, atoms, dir, nodes, outcome.clone());
        }
        for w in waiters {
            w.resolve_bytes(host, atoms, dir, nodes, outcome.clone());
        }
    } else if let Some(primary) = primary_caller {
        primary.resolve_bytes(host, atoms, dir, nodes, outcome);
    }
}

/// Commit a completed BEAM grain turn, enforcing `state_rev` lost-update protection and WAL writes.
///
/// stability: internal
#[bif(
    raw,
    module = "__dreamvm_host",
    name = "__actor_commit_turn__",
    arity = 5
)]
fn impl_actor_commit_turn<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(token), Some(env_id), Some(kind_raw), Some(reply_raw), Some(state_raw)) = (
        args.first().and_then(|v| env.as_u64(v.raw(BIF_RAW))),
        args.get(1).and_then(|v| env.as_u64(v.raw(BIF_RAW))),
        args.get(2).map(|v| v.raw(BIF_RAW)),
        args.get(3).map(|v| v.raw(BIF_RAW)),
        args.get(4).map(|v| v.raw(BIF_RAW)),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(commit_kind) = env.atom_str(kind_raw) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some((host, atoms, dir, cs_view, nodes)) = host_and_vm_for_bif(env) else {
        return env.ret_atom_str("continue");
    };
    let Some(actor) = host.beam.actor_for_token(token) else {
        return env.ret_atom_str("continue");
    };
    if actor.zombie_killed.load(Ordering::Acquire) {
        return env.ret_atom_str("stop_zombie");
    }

    let with_state = matches!(
        commit_kind.as_str(),
        "reply_with_state" | "noreply_with_state"
    );
    let is_error = commit_kind == "turn_error";
    let has_reply = matches!(
        commit_kind.as_str(),
        "reply_with_state" | "reply_keep_state"
    );

    // Everything taken from the process heap is prepared while the turn is still on the
    // stack, so a term that cannot be stored ends the turn like any other failure.
    let (kind, conflict) = {
        let cell = actor.cell.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(frame) = cell.turn_stack.iter().rfind(|f| f.env_id == env_id) else {
            return env.ret_atom_str("stop_zombie");
        };
        let conflict = (with_state && frame.observed_rev != cell.state_rev).then(|| {
            GrainError::ReentrantStateConflict {
                start_rev: frame.observed_rev,
                current_rev: cell.state_rev,
            }
        });
        (frame.kind, conflict)
    };
    let node_name = host.node_name_str();
    let creation = host.local_creation();
    let prepared = match (actor.take_refused_io(&host.beam), conflict) {
        (Some(refused), _) => Ok((TurnEnd::Fatal(refused), None)),
        (None, Some(conflict)) => Ok((TurnEnd::Failed(conflict), None)),
        (None, None) => (|| {
            let new_state = with_state
                .then(|| DetachedTermSlab::from_heap(&env.ctx.heap, state_raw).map(Arc::new))
                .transpose()
                .map_err(|_| BifErr::SystemLimit)?;
            let end = if is_error {
                let err_a = env.intern_atom("error")?;
                let term = env.alloc_tuple(&[err_a, reply_raw])?;
                TurnEnd::ErrorReply(encode_word_to_etf(env, &nodes, &node_name, creation, term)?)
            } else if has_reply {
                TurnEnd::Commit(encode_word_to_etf(
                    env, &nodes, &node_name, creation, reply_raw,
                )?)
            } else if kind == JournalTurnKind::Call {
                TurnEnd::Commit(REPLY_OK_ETF.to_vec())
            } else {
                TurnEnd::Commit(Vec::new())
            };
            Ok::<_, BifErr>((end, new_state))
        })(),
    };
    let (mut end, new_state) = prepared.unwrap_or_else(|e| {
        let err =
            GrainError::CorruptSnapshot(format!("grain turn result cannot be encoded ({e:?})"));
        (TurnEnd::Fatal(err), None)
    });

    let (frame, reminder, remaining_depth) = {
        let mut cell = actor.cell.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(pos) = cell.turn_stack.iter().rposition(|f| f.env_id == env_id) else {
            return env.ret_atom_str("stop_zombie");
        };
        let mut frame = cell.turn_stack.remove(pos);
        if let Some(slab) = new_state
            && let Err(err) = cell.install_returned_state(&mut frame, slab)
        {
            end = TurnEnd::Fatal(err);
        }
        if !matches!(end, TurnEnd::Commit(_))
            && let Err(err) = cell.undo_failed_turn(&frame)
        {
            end = TurnEnd::Fatal(err);
        }
        let (reminder, ack) = frame.reminder_ack.take().unzip();
        cell.storing = TurnWaiters {
            caller: frame.caller.take(),
            ack: ack.flatten(),
        };
        (frame, reminder, cell.turn_stack.len())
    };
    let answer = TurnAnswer {
        host: Arc::clone(&host),
        actor: Arc::clone(&actor),
        dedup_key: frame.dedup_key,
        reminder,
        settled: false,
    };
    let commit = TurnCommit {
        frame,
        answer,
        end,
        remaining_depth,
        packing: StatePacking {
            code_hash: module_code_hash(&cs_view, &atoms, &actor.module_name, actor.options.schema),
            node_name,
            creation,
        },
    };

    if commit.writes_storage(&actor) && actor.store.is_blocking_io() {
        let host_spawn = Arc::clone(&host);
        let actor_spawn = Arc::clone(&actor);
        return suspend_for_io(env, &host, move |io| {
            let Some((at, d, _, n)) = host_spawn.beam.vm_handles() else {
                return;
            };
            let next = commit.finish(&host_spawn, &actor_spawn, &at, &d, &n);
            io.deliver_atom(&at, next);
        });
    }
    let next = commit.finish(&host, &actor, &atoms, &dir, &nodes);
    env.ret_atom_str(next)
}

/// How a turn's callback ended, with the reply already encoded.
enum TurnEnd {
    /// The turn commits with this reply, which is empty for a cast or reminder.
    Commit(Vec<u8>),
    /// The callback failed: its caller, and a retry of the call, get this error reply.
    ErrorReply(Vec<u8>),
    /// The turn's result was refused: its caller gets the error, and a retry runs again.
    Failed(GrainError),
    /// The turn's result cannot be stored or sent, or the state has no revision left: the
    /// turn fails and the activation stops.
    Fatal(GrainError),
}

/// A turn taken off its activation's stack, ready to be stored and answered.
struct TurnCommit {
    frame: BeamTurnFrame,
    answer: TurnAnswer,
    end: TurnEnd,
    remaining_depth: usize,
    packing: StatePacking,
}

/// What packing a grain's state into a snapshot needs to know about its code and node.
struct StatePacking {
    code_hash: [u8; 32],
    node_name: String,
    creation: u32,
}

impl StatePacking {
    fn pack(
        &self,
        actor: &BeamGrainActor,
        atoms: &AtomTable,
        nodes: &NodeIdentityTable,
        state: &DetachedTermSlab,
    ) -> Result<(SnapshotPayloadKind, Vec<u8>), GrainError> {
        pack_slab_snapshot_v1(
            state,
            actor.options.schema,
            self.code_hash,
            GrainSnapPackMode::DurableDualLane,
            atoms,
            nodes,
            &self.node_name,
            self.creation,
        )
    }

    /// Store the main copy's snapshot if one was asked for, between turns. It carries the
    /// `receipt` of the turn that just ended, as it prunes the journal record that held it.
    /// That turn is already decided, so only a fence fails it; any other error leaves the
    /// snapshot to a later turn.
    fn compact_if_requested(
        &self,
        actor: &BeamGrainActor,
        atoms: &AtomTable,
        nodes: &NodeIdentityTable,
        receipt: (Option<DedupKey>, &[u8]),
    ) -> Result<(), GrainError> {
        if !actor.snapshot_requested.swap(false, Ordering::AcqRel) {
            return Ok(());
        }
        let Some(state) = current_state(actor) else {
            return Ok(());
        };
        let written = (|| {
            let packed = self.pack(actor, atoms, nodes, &state)?;
            let turn_seq = actor
                .cursor
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .last_turn_seq();
            let snap = snapshot_with_receipt(
                actor.epoch,
                turn_seq,
                actor.options.schema,
                packed,
                &actor.dedup_ring,
                receipt,
            );
            actor
                .store
                .put_snapshot(&actor.key, actor.epoch.as_u64(), &snap, turn_seq)?;
            actor
                .journal_records_since_snapshot
                .store(0, Ordering::Release);
            Ok(())
        })();
        defer_failed_snapshot(&actor.key, written, &actor.snapshot_requested)
    }
}

impl TurnCommit {
    fn writes_storage(&self, actor: &BeamGrainActor) -> bool {
        let compacts = self.remaining_depth == 0
            && (self.frame.snapshot_on_commit || actor.snapshot_requested.load(Ordering::Acquire));
        let writes_turn = match self.end {
            TurnEnd::Commit(_) => {
                self.frame.should_journal
                    || self.frame.in_branch()
                    || self.answer.reminder.is_some()
            }
            _ => self.frame.should_journal && !self.frame.in_branch(),
        };
        compacts || writes_turn
    }

    /// Store the turn, answer its callers, and say what the actor does next.
    ///
    /// The order is fixed: the turn's journal record, the snapshot that may prune it, the
    /// receipt in memory, the reminder acknowledgement, and then the callers. A fence found
    /// on the way stops the activation before the receipt is recorded, so a retry reaches
    /// the next activation, which recovers a committed turn's receipt from storage.
    fn finish(
        mut self,
        host: &GrainHost,
        actor: &BeamGrainActor,
        atoms: &AtomTable,
        dir: &PidSlotDirectory,
        nodes: &NodeIdentityTable,
    ) -> &'static str {
        let end = core::mem::replace(&mut self.end, TurnEnd::Commit(Vec::new()));
        let mut fatal = false;
        // The error a failed turn's caller gets, or the reply it and any retry get.
        let mut outcome = match end {
            TurnEnd::Commit(reply) => match self.store_committed(host, actor, atoms, nodes, &reply)
            {
                Ok(()) => Ok((reply, true)),
                Err(err)
                    if is_too_large_error(&err)
                        && self.frame.kind == JournalTurnKind::Call
                        && !self.frame.in_branch() =>
                {
                    // Left open, the call would resume and fail the same way on every
                    // activation, so it fails with a reply that fits.
                    let undone = self.undo(actor);
                    fatal = undone.is_err();
                    undone.map(|()| (REPLY_TOO_LARGE_ETF.to_vec(), false))
                }
                Err(err) => return self.fail_storage(actor, atoms, dir, nodes, err),
            },
            TurnEnd::ErrorReply(reply) => Ok((reply, false)),
            TurnEnd::Failed(err) => Err(err),
            TurnEnd::Fatal(err) => {
                fatal = true;
                Err(err)
            }
        };
        let committed = matches!(outcome, Ok((_, true)));
        if !committed {
            // A retried call gets the error reply; a failed reminder is delivered again.
            let is_call = self.frame.kind == JournalTurnKind::Call;
            let receipt = outcome.as_ref().ok().map(|(reply, _)| reply.as_slice());
            let mut aborted = abort_journaled_turn(actor, &self.frame, receipt.filter(|_| is_call));
            if is_call
                && is_record_too_large(&aborted)
                && receipt.is_some_and(|reply| reply != REPLY_TOO_LARGE_ETF)
            {
                aborted = abort_journaled_turn(actor, &self.frame, Some(REPLY_TOO_LARGE_ETF));
                outcome = Ok((REPLY_TOO_LARGE_ETF.to_vec(), false));
            }
            if let Err(err) = aborted {
                return self.stop(atoms, dir, nodes, err);
            }
            if fatal && let Err(err) = outcome {
                return self.stop(atoms, dir, nodes, err);
            }
        }

        let outcome = outcome.map(|(reply, _)| reply);
        let dedup_key = self.frame.dedup_key;
        let receipt = outcome
            .as_deref()
            .ok()
            .filter(|_| committed || self.frame.kind == JournalTurnKind::Call);
        if let Err(err) = self.compact_if_last(actor, atoms, nodes, receipt) {
            return self.stop(atoms, dir, nodes, err);
        }
        // Answering an enrolled call records its receipt. Reminders are never enrolled, nor
        // are journaled calls that nobody waits for.
        if let (Some(key), Some(reply)) = (dedup_key, receipt)
            && (matches!(key, DedupKey::Reminder(_)) || self.frame.should_journal)
        {
            actor
                .dedup_ring
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .record(key, Arc::from(reply));
        }

        let mut serving = true;
        if committed {
            actor.turns_completed.fetch_add(1, Ordering::Relaxed);
            actor
                .last_active_mono_ms
                .store(current_monotonic_ms(), Ordering::Release);
            serving = self.answer.acknowledge_reminder(atoms, dir, nodes);
        } else {
            // The occurrence stays unacknowledged, so the reminder delivers it again.
            let err =
                outcome.as_ref().err().cloned().unwrap_or_else(|| {
                    GrainError::HandoffFailed("reminder callback failed".into())
                });
            self.answer.fail_reminder(&err);
        }
        self.answer.resolve(atoms, dir, nodes, outcome);
        if serving {
            after_turn(actor, self.remaining_depth)
        } else {
            "stop_zombie"
        }
    }

    /// Write a successful turn to the journal or its branch, as its mode asks.
    fn store_committed(
        &self,
        host: &GrainHost,
        actor: &BeamGrainActor,
        atoms: &AtomTable,
        nodes: &NodeIdentityTable,
        reply: &[u8],
    ) -> Result<(), GrainError> {
        let frame = &self.frame;
        match &frame.journal_mode {
            BeamTurnJournalMode::None => return Ok(()),
            BeamTurnJournalMode::Cursor => {
                actor
                    .cursor
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .finish_turn(
                        &actor.key,
                        actor.epoch,
                        actor.options.durability,
                        actor.store.as_ref(),
                        reply,
                    )?;
            }
            BeamTurnJournalMode::ConcurrentLive {
                payload_etf,
                effects,
            } => {
                let turn_seq = begin_closed_turn(actor)?;
                let mut records = Vec::with_capacity(2 + effects.len());
                records.push(JournalRecord::TurnStart {
                    turn_seq,
                    schema: actor.options.schema,
                    request_id: frame.journal_req_id,
                    kind: frame.kind,
                    payload: payload_etf.clone(),
                });
                for (idx, eff) in effects.iter().enumerate() {
                    records.push(JournalRecord::EffectCompletion {
                        turn_seq,
                        effect_idx: checked_effect_ordinal(idx)?,
                        result_bytes: eff.clone(),
                    });
                }
                records.push(JournalRecord::TurnCommit {
                    turn_seq,
                    reply_bytes: reply.to_vec(),
                });
                actor
                    .store
                    .append_journal(&actor.key, actor.epoch.as_u64(), &records)?;
            }
            BeamTurnJournalMode::MinorityBranch {
                branch_id,
                payload_etf,
                effects,
            } => {
                let Some(state) = current_state(actor) else {
                    return Ok(());
                };
                let (kind, bytes) = self.packing.pack(actor, atoms, nodes, &state)?;
                let journaled = payload_etf.as_ref().map(|payload| {
                    (
                        frame.kind,
                        frame.journal_req_id,
                        payload.clone(),
                        effects.clone(),
                        reply.to_vec(),
                    )
                });
                let dedup_entries = actor
                    .dedup_ring
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .snapshot_entries_with(frame.dedup_key, reply);
                return host.commit_minority_branch_turn_with_kind(
                    actor.store.as_ref(),
                    &actor.key,
                    *branch_id,
                    actor.options.schema,
                    kind,
                    bytes,
                    dedup_entries,
                    journaled,
                    current_epoch_ms(),
                );
            }
        }
        let count = actor
            .journal_records_since_snapshot
            .fetch_add(1, Ordering::AcqRel)
            + 1;
        if should_auto_compact_journal(actor.options, count) {
            actor.snapshot_requested.store(true, Ordering::Release);
        }
        Ok(())
    }

    /// Store the snapshot that is due once no other turn runs, with this turn's `receipt`.
    fn compact_if_last(
        &self,
        actor: &BeamGrainActor,
        atoms: &AtomTable,
        nodes: &NodeIdentityTable,
        receipt: Option<&[u8]>,
    ) -> Result<(), GrainError> {
        if self.frame.in_branch() {
            return Ok(());
        }
        if self.frame.snapshot_on_commit {
            actor.snapshot_requested.store(true, Ordering::Release);
        }
        if self.remaining_depth > 0 {
            return Ok(());
        }
        let pending = receipt.and(self.frame.dedup_key);
        self.packing.compact_if_requested(
            actor,
            atoms,
            nodes,
            (pending, receipt.unwrap_or_default()),
        )
    }

    fn undo(&self, actor: &BeamGrainActor) -> Result<(), GrainError> {
        actor
            .cell
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .undo_failed_turn(&self.frame)
    }

    /// A successful turn could not be stored. A journaled turn may or may not be in the
    /// journal, so the activation stops and the next one resumes it or never saw it. A
    /// branch activation stops too, and the next one starts again from the stored branch.
    fn fail_storage(
        mut self,
        actor: &BeamGrainActor,
        atoms: &AtomTable,
        dir: &PidSlotDirectory,
        nodes: &NodeIdentityTable,
        err: GrainError,
    ) -> &'static str {
        if !self.frame.in_branch()
            || actor.branch.is_some()
            || matches!(err, GrainError::StaleEpoch(_))
        {
            return self.stop(atoms, dir, nodes, err);
        }
        let undone = self.undo(actor).and_then(|()| {
            if self.remaining_depth > 0 {
                return Ok(());
            }
            // A main copy drops its branch state: its next branch turn starts again from the
            // stored branch.
            actor
                .cell
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .restore_main_state()
        });
        if let Err(err) = undone {
            return self.stop(atoms, dir, nodes, err);
        }
        self.answer.fail(atoms, dir, nodes, err);
        after_turn(actor, self.remaining_depth)
    }

    /// Stop the activation and fail the turn.
    fn stop(
        mut self,
        atoms: &AtomTable,
        dir: &PidSlotDirectory,
        nodes: &NodeIdentityTable,
        err: GrainError,
    ) -> &'static str {
        self.answer.stop(atoms, dir, nodes, err);
        "stop_zombie"
    }
}

fn current_state(actor: &BeamGrainActor) -> Option<Arc<DetachedTermSlab>> {
    actor
        .cell
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .state
        .clone()
}

/// Take the next journal sequence for a turn whose records are written together, leaving no
/// turn open on the cursor.
fn begin_closed_turn(actor: &BeamGrainActor) -> Result<u64, GrainError> {
    let mut cursor = actor.cursor.lock().unwrap_or_else(PoisonError::into_inner);
    cursor.begin_live_turn(false)?;
    cursor.abort_turn(
        &actor.key,
        actor.epoch,
        DurabilityMode::None,
        actor.store.as_ref(),
        None,
    )
}

/// What a BEAM grain does once a turn ends, committed or failed: a retiring activation, or
/// one whose turn asked to passivate, passivates once its outermost turn is done. The
/// request stays set until a passivation freezes the grain, so a busy grain tries again
/// after its next turn.
fn after_turn(actor: &BeamGrainActor, remaining_depth: usize) -> &'static str {
    if remaining_depth == 0
        && (actor.retiring.load(Ordering::Acquire)
            || actor.deactivate_requested.load(Ordering::Acquire))
    {
        "passivate_now"
    } else {
        "continue"
    }
}

impl BeamTurnFrame {
    const fn in_branch(&self) -> bool {
        matches!(
            self.journal_mode,
            BeamTurnJournalMode::MinorityBranch { .. }
        )
    }
}

/// Close a failed journaled turn with a `TurnAbort` record, so recovery skips it and a
/// retried request gets `reply`. A cursor turn already wrote its `TurnStart`; a reentrant
/// turn writes its `TurnStart` and `TurnAbort` together.
fn abort_journaled_turn(
    actor: &BeamGrainActor,
    frame: &BeamTurnFrame,
    reply: Option<&[u8]>,
) -> Result<(), GrainError> {
    match &frame.journal_mode {
        BeamTurnJournalMode::Cursor => actor
            .cursor
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .abort_turn(
                &actor.key,
                actor.epoch,
                actor.options.durability,
                actor.store.as_ref(),
                reply,
            )
            .map(drop),
        BeamTurnJournalMode::ConcurrentLive { payload_etf, .. } => {
            let turn_seq = begin_closed_turn(actor)?;
            actor
                .store
                .append_journal(
                    &actor.key,
                    actor.epoch.as_u64(),
                    &[
                        JournalRecord::TurnStart {
                            turn_seq,
                            schema: actor.options.schema,
                            request_id: frame.journal_req_id,
                            kind: frame.kind,
                            payload: payload_etf.clone(),
                        },
                        JournalRecord::TurnAbort {
                            turn_seq,
                            reply_bytes: reply.map(<[u8]>::to_vec),
                        },
                    ],
                )
                .map_err(GrainError::from)
        }
        _ => Ok(()),
    }
}

/// Whether a journal write failed only because the record exceeds the store's size limit.
const fn is_record_too_large(res: &Result<(), GrainError>) -> bool {
    matches!(res, Err(err) if is_too_large_error(err))
}

const fn is_too_large_error(err: &GrainError) -> bool {
    matches!(
        err,
        GrainError::Storage(StorageError::RecordTooLarge { .. })
    )
}

/// Check whether an idle BEAM grain actor should enter passivation freeze.
///
/// stability: internal
#[bif(
    raw,
    module = "__dreamvm_host",
    name = "__actor_check_idle_passivate__",
    arity = 4
)]
fn impl_actor_check_idle_passivate<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(token), Some(force_raw), Some(now_ms), Some(done_token)) = (
        args.first().and_then(|v| env.as_u64(v.raw(BIF_RAW))),
        args.get(1).map(|v| v.raw(BIF_RAW)),
        args.get(2).and_then(|v| env.as_u64(v.raw(BIF_RAW))),
        args.get(3).and_then(|v| env.as_u64(v.raw(BIF_RAW))),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    let force = env.atom_str(force_raw).as_deref() == Some("true");
    let Some((host, atoms, dir, _, nodes)) = host_and_vm_for_bif(env) else {
        return env.ret_atom_str("not_idle");
    };
    let Some(actor) = host.beam.actor_for_token(token) else {
        return env.ret_atom_str("not_idle");
    };

    actor.sweeping.store(false, Ordering::Release);

    if let Err(err) =
        host.minority_generation(&actor.key, actor.options.partition, current_epoch_ms())
    {
        let done = lock(&actor.cell).take_passivation_waiters(done_token);
        resolve_all(done, &Err(err));
        return env.ret_atom_str("not_idle");
    }

    let slab = {
        let last_active = actor.last_active_mono_ms.load(Ordering::Acquire);
        let mut cell = lock(&actor.cell);
        let requested = force && (done_token != 0 || !cell.pending_force_passivate.is_empty());
        let busy = !cell.turn_stack.is_empty() || (!requested && !cell.envelopes.is_empty());
        if (!force && !is_idle(actor.options, last_active, now_ms)) || busy {
            let done = cell.freeze_done_tokens.remove(&done_token);
            if requested && busy {
                cell.pending_force_passivate.extend(done);
                actor.deactivate_requested.store(true, Ordering::Release);
            } else {
                drop(cell);
                resolve_all(done, &Err(GrainError::PassivationRefused));
            }
            return env.ret_atom_str("not_idle");
        }
        // Passivation saves the main copy, never a branch state.
        if let Err(err) = cell.restore_main_state() {
            drop(cell);
            // Answers whoever waits for the passivation, too.
            abort_beam_actor_as_zombie(&host, &actor, &atoms, &dir, &nodes, &err);
            return env.ret_atom_str("not_idle");
        }
        // A stopped activation has no state to save and does not freeze.
        let Some(slab) = cell.state.clone() else {
            let done = cell.take_passivation_waiters(done_token);
            drop(cell);
            resolve_all(done, &Err(GrainError::GrainNotFound));
            return env.ret_atom_str("not_idle");
        };
        // This passivation answers a request from a turn.
        actor.deactivate_requested.store(false, Ordering::Release);
        cell.forwarding.begin_freeze();
        slab
    };

    let res = (|| -> Result<RawWord, BifErr> {
        let st_w = slab
            .copy_into_heap(&mut env.ctx.heap)
            .map_err(|_| BifErr::SystemLimit)?;
        let tag = env.intern_atom("freeze_ok")?;
        env.alloc_tuple(&[tag, st_w])
    })();
    match res {
        Ok(w) => env.ret_raw(w),
        Err(_) => {
            // The state cannot reach the callback, so the grain keeps running unfrozen.
            let done = {
                let mut cell = actor.cell.lock().unwrap_or_else(PoisonError::into_inner);
                resume_after_freeze(&host, &atoms, &dir, &actor, &mut cell);
                cell.take_passivation_waiters(done_token)
            };
            let err = GrainError::HandoffFailed(
                "BEAM grain state does not fit the process heap for passivate/1".into(),
            );
            resolve_all(done, &Err(err));
            env.ret_atom_str("not_idle")
        }
    }
}

/// Take all of an activation's admitted mail: first the envelopes its process drained from
/// its mailbox, in `mailbox_order`, then the rest in admission order.
fn take_admitted_mail(
    envelopes: &mut BTreeMap<u64, BeamInboundKind>,
    mailbox_order: Vec<u64>,
) -> impl Iterator<Item = BeamInboundKind> {
    let drained: Vec<BeamInboundKind> = mailbox_order
        .into_iter()
        .filter_map(|id| envelopes.remove(&id))
        .collect();
    drained
        .into_iter()
        .chain(core::mem::take(envelopes).into_values())
}

/// Signal `actor` again, in mailbox order, for the mail it drained from its mailbox for a
/// freeze that it no longer completes.
fn resignal_drained(
    atoms: &AtomTable,
    dir: &PidSlotDirectory,
    actor: &BeamGrainActor,
    cell: &BeamActorCell,
    drained_ids: Vec<u64>,
) {
    for eid in drained_ids {
        let chain_id = match cell.envelopes.get(&eid) {
            Some(
                BeamInboundKind::Call { chain_id, .. }
                | BeamInboundKind::Cast { chain_id, .. }
                | BeamInboundKind::Reminder { chain_id, .. }
                | BeamInboundKind::Merge { chain_id, .. },
            ) => *chain_id,
            None => continue,
        };
        signal_admitted(atoms, dir, actor.pid, cell, chain_id, eid);
    }
}

/// Cancel `actor`'s passivation or handoff freeze: the mail buffered during it is admitted
/// again, in arrival order, and signalled to the actor.
fn resume_after_freeze(
    host: &Arc<GrainHost>,
    atoms: &AtomTable,
    dir: &PidSlotDirectory,
    actor: &BeamGrainActor,
    cell: &mut BeamActorCell,
) {
    for buffered in cell.forwarding.abort_freeze() {
        let (chain_id, eid) = host.insert_beam_envelope(actor, cell, buffered);
        signal_admitted(atoms, dir, actor.pid, cell, chain_id, eid);
    }
}

/// Finalize clean BEAM grain passivation (`DREAM_GRAIN_SNAP_V1` snapshot + forwarding buffer).
///
/// stability: internal
#[bif(
    raw,
    module = "__dreamvm_host",
    name = "__actor_finalize_passivate__",
    arity = 4
)]
fn impl_actor_finalize_passivate<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(token), Some(outcome_raw), Some(drained_raw), Some(done_token)) = (
        args.first().and_then(|v| env.as_u64(v.raw(BIF_RAW))),
        args.get(1).map(|v| v.raw(BIF_RAW)),
        args.get(2).map(|v| v.raw(BIF_RAW)),
        args.get(3).and_then(|v| env.as_u64(v.raw(BIF_RAW))),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some((host, atoms, dir, cs_view, nodes)) = host_and_vm_for_bif(env) else {
        return env.ret_atom_str("passivated");
    };
    let Some(actor) = host.beam.actor_for_token(token) else {
        return env.ret_atom_str("passivated");
    };

    let mut drained_ids = Vec::new();
    for item in collect_raw_list(env, drained_raw).unwrap_or_default() {
        if let Some(id) = env.as_u64(item) {
            drained_ids.push(id);
        }
    }

    // `{ok, FinalState}`, or `{error, Reason}` when the `passivate/1` callback failed.
    let final_state = match tuple2(env, outcome_raw) {
        Some([tag, state]) if env.atom_str(tag).as_deref() == Some("ok") => Ok(state),
        Some([tag, reason]) if env.atom_str(tag).as_deref() == Some("error") => {
            Err(GrainError::HandoffFailed(format!(
                "BEAM grain passivate/1 failed: {}",
                beam_reason_text(env, &host, &nodes, reason)
            )))
        }
        _ => return BifRet::err(BifErr::BadArg),
    };
    // A branch activation's turns are already in its branch record.
    let needs_snapshot = actor.branch.is_none()
        && matches!(
            actor.options.durability,
            DurabilityMode::Snapshot | DurabilityMode::Journal
        );
    let prepared: Result<Option<(SnapshotRecord, u64)>, GrainError> =
        final_state.and_then(|final_raw| {
            if !needs_snapshot {
                return Ok(None);
            }
            let slab = DetachedTermSlab::from_heap(&env.ctx.heap, final_raw).map_err(|_| {
                GrainError::CorruptSnapshot("passivation state does not fit a snapshot".into())
            })?;
            let code_hash =
                module_code_hash(&cs_view, &atoms, &actor.module_name, actor.options.schema);
            let (kind, bytes) = pack_slab_snapshot_v1(
                &slab,
                actor.options.schema,
                code_hash,
                GrainSnapPackMode::DurableDualLane,
                &atoms,
                &nodes,
                &host.node_name_str(),
                host.local_creation(),
            )?;
            let last_seq = actor
                .cursor
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .last_turn_seq();
            let dedup = actor
                .dedup_ring
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let snap = build_snapshot_record(
                actor.epoch,
                last_seq,
                actor.options.schema,
                kind,
                bytes,
                &dedup,
            );
            Ok(Some((snap, last_seq)))
        });

    if actor.store.is_blocking_io() && prepared.as_ref().is_ok_and(Option::is_some) {
        let host_spawn = Arc::clone(&host);
        let actor_spawn = Arc::clone(&actor);
        return suspend_for_io(env, &host, move |io| {
            let Some((at, d, _, n)) = host_spawn.beam.vm_handles() else {
                return;
            };
            let outcome = finish_beam_passivation_io(
                &host_spawn,
                &actor_spawn,
                &at,
                &d,
                &n,
                prepared,
                drained_ids,
                done_token,
                true,
            );
            io.deliver_atom(&at, outcome);
        });
    }

    let outcome = finish_beam_passivation_io(
        &host,
        &actor,
        &atoms,
        &dir,
        &nodes,
        prepared,
        drained_ids,
        done_token,
        false,
    );
    env.ret_atom_str(outcome)
}

#[allow(clippy::too_many_arguments)]
fn finish_beam_passivation_io(
    host: &Arc<GrainHost>,
    actor: &Arc<BeamGrainActor>,
    atoms: &AtomTable,
    dir: &PidSlotDirectory,
    nodes: &NodeIdentityTable,
    prepared: Result<Option<(SnapshotRecord, u64)>, GrainError>,
    drained_ids: Vec<u64>,
    done_token: u64,
    on_blocking_thread: bool,
) -> &'static str {
    let saved = prepared.and_then(|snap_opt| {
        if let Some((snap, last_seq)) = snap_opt {
            actor
                .store
                .put_snapshot(&actor.key, actor.epoch.as_u64(), &snap, last_seq)?;
        }
        Ok(())
    });
    if let Err(err) = saved {
        if matches!(err, GrainError::StaleEpoch(_)) {
            // Answers whoever waits for the passivation, too.
            abort_beam_actor_as_zombie(host, actor, atoms, dir, nodes, &err);
            return "passivated";
        }
        // Never retire a grain whose state was not saved: it keeps running and gets back,
        // in order, the mail it drained and the mail that arrived during the freeze.
        let done = {
            let mut cell = actor.cell.lock().unwrap_or_else(PoisonError::into_inner);
            resignal_drained(atoms, dir, actor, &cell, drained_ids);
            resume_after_freeze(host, atoms, dir, actor, &mut cell);
            cell.take_passivation_waiters(done_token)
        };
        resolve_all(done, &Err(err));
        return "keep_running";
    }

    let (mut pre_envs, resident_only, expires_at_ms, done) = {
        let mut cell = actor.cell.lock().unwrap_or_else(PoisonError::into_inner);
        let mut pre: Vec<GrainEnvelope> = take_admitted_mail(&mut cell.envelopes, drained_ids)
            .map(|k| convert_beam_env_to_grain_env(host, k))
            .collect();
        // This activation stops either way: it becomes a stub, so a call that reaches it
        // from here on goes to the next activation, and the mail buffered during the freeze
        // follows the mail it drained.
        let (buffered, expires_at_ms) = cell.forwarding.finish_passivation_handing_on(
            actor.key.clone(),
            actor.epoch,
            current_epoch_ms(),
            actor.options.drain_window,
        );
        pre.extend(buffered);
        // A merge that may not wake the grain goes back to routing instead.
        let (resident_only, pre): (Vec<_>, Vec<_>) = pre.into_iter().partition(|ge| {
            matches!(
                ge,
                GrainEnvelope::MergeBranches {
                    activate: false,
                    ..
                }
            )
        });
        // Requests still in the mailbox are answered too: this process reads no more.
        let done = cell.take_all_passivation_waiters();
        (pre, resident_only, expires_at_ms, done)
    };
    for merge in resident_only {
        abort_envelope(merge, &GrainError::GrainNotFound);
    }

    host.record_passivation_pub(&actor.key, actor.epoch);
    // Claimed before the actor leaves its slot, so no other mail gets ahead of this mail.
    let successor = if pre_envs.is_empty() {
        None
    } else {
        host.slots
            .succeed_or_return(&actor.key, actor.epoch, &mut pre_envs, |h| match h {
                ResidentHandle::Beam(cur) => cur.init_token == actor.init_token,
                _ => false,
            })
    };
    host.beam.unregister_actor(
        host,
        actor,
        Ok(PassivationOutcome::Passivated { epoch: actor.epoch }),
    );

    if pre_envs.is_empty() {
        host.slots.mark_passivated_stub(&actor.key, expires_at_ms);
        resolve_all(done, &Ok(()));
        return "passivated";
    }

    // It passivated, whether or not its successor can start.
    resolve_all(done, &Ok(()));
    let claimed = successor.is_some();
    let hand_on = move |host: &Arc<GrainHost>, key: &GrainKey| {
        host.hand_on_beam(key, successor, pre_envs);
    };
    if on_blocking_thread || (!claimed && host.slots.is_live_resident(&actor.key)) {
        hand_on(host, &actor.key);
    } else {
        let host_spawn = Arc::clone(host);
        let key_spawn = actor.key.clone();
        host.spawn_blocking_io(move || hand_on(&host_spawn, &key_spawn));
    }
    "reactivated"
}

/// Complete BEAM grain freeze for live cluster teleportation.
///
/// stability: internal
#[cfg(all(feature = "cluster", feature = "tokio"))]
#[bif(
    raw,
    module = "__dreamvm_host",
    name = "__actor_complete_handoff_freeze__",
    arity = 3
)]
fn impl_actor_complete_handoff_freeze<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(token), Some(htoken), Some(drained_raw)) = (
        args.first().and_then(|v| env.as_u64(v.raw(BIF_RAW))),
        args.get(1).and_then(|v| env.as_u64(v.raw(BIF_RAW))),
        args.get(2).map(|v| v.raw(BIF_RAW)),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some((host, atoms, dir, cs_view, nodes)) = host_and_vm_for_bif(env) else {
        return env.ret_atom_str("ok");
    };
    let Some(actor) = host.beam.actor_for_token(token) else {
        return env.ret_atom_str("ok");
    };

    let mut drained_ids = Vec::new();
    for item in collect_raw_list(env, drained_raw).unwrap_or_default() {
        if let Some(id) = env.as_u64(item) {
            drained_ids.push(id);
        }
    }

    let code_hash = module_code_hash(&cs_view, &atoms, &actor.module_name, actor.options.schema);
    let (tx, state_slab) = {
        let mut cell = actor.cell.lock().unwrap_or_else(PoisonError::into_inner);
        // A freeze no migration of this activation is waiting on changes nothing: the
        // activation serves on, and its drained mail is signalled again. A migration that
        // gave up on its freeze stopped the activation, which then has no token to complete.
        let Some(tx) = cell.handoff_tokens.remove(&htoken) else {
            resignal_drained(&atoms, &dir, &actor, &cell, drained_ids);
            return env.ret_atom_str("keep_running");
        };
        if let Err(err) = cell.restore_main_state() {
            drop(cell);
            abort_beam_actor_as_zombie(&host, &actor, &atoms, &dir, &nodes, &err);
            let _ = tx.send(Err(err));
            return env.ret_atom_str("ok");
        }
        (tx, cell.state.clone())
    };

    // The state is packed before the activation gives up anything, so a state that cannot
    // move leaves the grain running here.
    let packed = (|| -> Result<_, GrainError> {
        let slab = state_slab
            .ok_or_else(|| GrainError::HandoffFailed("missing BEAM grain state".into()))?;
        // The migration also stores these bytes as a durable grain's snapshot, so they keep
        // the portable lane that recovery under other code needs.
        let mode = match actor.options.durability {
            DurabilityMode::None => GrainSnapPackMode::TeleportOnly,
            DurabilityMode::Snapshot | DurabilityMode::Journal => {
                GrainSnapPackMode::DurableDualLane
            }
        };
        pack_slab_snapshot_v1(
            &slab,
            actor.options.schema,
            code_hash,
            mode,
            &atoms,
            &nodes,
            &host.node_name_str(),
            host.local_creation(),
        )
    })();
    let (payload_kind, state_bytes) = match packed {
        Ok(packed) => packed,
        Err(err) => {
            let _ = tx.send(Err(err));
            let mut cell = actor.cell.lock().unwrap_or_else(PoisonError::into_inner);
            cell.handoff = HandoffStage::None;
            resignal_drained(&atoms, &dir, &actor, &cell, drained_ids);
            resume_after_freeze(&host, &atoms, &dir, &actor, &mut cell);
            return env.ret_atom_str("keep_running");
        }
    };

    // The activation keeps its grain until the migration ends the handoff, which it does
    // here when the frozen state cannot reach the migration.
    let frozen = BeamFrozenHandoff {
        from_epoch: actor.epoch,
        schema: actor.options.schema,
        payload_kind,
        code_blake3_hash: code_hash,
        state_bytes,
        dedup_entries: actor
            .dedup_ring
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .snapshot_entries(),
        last_turn_seq: actor
            .cursor
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .last_turn_seq(),
        // Mail that reaches this activation from here on waits in its buffer until the
        // handoff ends, and then goes wherever the grain runs.
        drained_envelopes: take_handoff_mail(&host, &actor, drained_ids),
    };
    // Work drained from the actor goes with the frozen state, or fails when the migration
    // is no longer there to take it.
    if let Err(Ok(frozen)) = tx.send(Ok(frozen)) {
        let err = GrainError::HandoffFailed("BEAM grain handoff abandoned".into());
        for env in frozen.drained_envelopes {
            abort_envelope(env, &err);
        }
        host.end_beam_handoff(&actor);
    }
    env.ret_atom_str("ok")
}

/// Take the mail `actor` drained from its mailbox, in mailbox order, and the mail that
/// reached it since its freeze, out of the activation for its handoff.
#[cfg(all(feature = "cluster", feature = "tokio"))]
fn take_handoff_mail(
    host: &GrainHost,
    actor: &BeamGrainActor,
    drained_ids: Vec<u64>,
) -> Vec<GrainEnvelope> {
    let mut cell = actor.cell.lock().unwrap_or_else(PoisonError::into_inner);
    let mut mail: Vec<GrainEnvelope> = take_admitted_mail(&mut cell.envelopes, drained_ids)
        .map(|k| convert_beam_env_to_grain_env(host, k))
        .collect();
    mail.extend(cell.forwarding.drain_stub_queue());
    cell.handoff_mail = mail.len();
    mail
}

// ============================================================================
// BIF Link Anchor
// ============================================================================

/// Retains all `dreamvm_grain` BIF registrations in the linker.
pub(crate) fn link_anchor() -> usize {
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    let handoff =
        core::hint::black_box([impl_actor_complete_handoff_freeze_shim as *const ()]).len();
    #[cfg(not(all(feature = "cluster", feature = "tokio")))]
    let handoff = 0;
    let passivation_barriers = core::hint::black_box([
        impl_bif_passivate_grain_shim as *const (),
        impl_bif_await_grain_passivation_shim as *const (),
    ])
    .len();
    core::hint::black_box([
        impl_bif_register_type_shim as *const (),
        impl_bif_pre_outbound_call_shim as *const (),
        impl_bif_dispatch_call_shim as *const (),
        impl_bif_dispatch_cast_shim as *const (),
        impl_bif_state_shim as *const (),
        impl_bif_put_state_shim as *const (),
        impl_bif_persist_shim as *const (),
        impl_bif_try_replay_effect_shim as *const (),
        impl_bif_record_effect_shim as *const (),
        impl_bif_leave_effect_shim as *const (),
        impl_bif_schedule_reminder_shim as *const (),
        impl_bif_cancel_reminder_shim as *const (),
        impl_bif_request_passivate_shim as *const (),
        impl_bif_drain_shim as *const (),
        impl_bif_rewrite_page_shim as *const (),
        impl_bif_rewrite_commit_item_shim as *const (),
        impl_bif_info_0_shim as *const (),
        impl_bif_info_1_shim as *const (),
        impl_actor_claim_boot_shim as *const (),
        impl_actor_fail_boot_shim as *const (),
        impl_actor_set_branch_replay_shim as *const (),
        impl_actor_begin_merge_shim as *const (),
        impl_actor_finish_merge_shim as *const (),
        impl_actor_enter_branch_shim as *const (),
        impl_actor_init_state_shim as *const (),
        impl_actor_begin_replay_turn_shim as *const (),
        impl_actor_finish_replay_turn_shim as *const (),
        impl_actor_mark_ready_shim as *const (),
        impl_actor_begin_turn_shim as *const (),
        impl_actor_commit_turn_shim as *const (),
        impl_actor_check_idle_passivate_shim as *const (),
        impl_actor_finalize_passivate_shim as *const (),
    ])
    .len()
        + handoff
        + passivation_barriers
}

#[cfg(test)]
mod admitted_mail_tests {
    use std::collections::BTreeMap;

    use dreamvm_core_actor::grain::ChainId;

    use super::{BeamInboundKind, take_admitted_mail};

    fn cast(id: u64) -> BeamInboundKind {
        BeamInboundKind::Cast {
            chain_id: ChainId(u128::from(id)),
            payload_etf: Vec::new(),
        }
    }

    fn id_of(kind: &BeamInboundKind) -> u64 {
        match kind {
            BeamInboundKind::Cast { chain_id, .. } => chain_id.as_u128() as u64,
            _ => unreachable!("only casts are admitted here"),
        }
    }

    /// Drained mail leaves in mailbox order, then mail whose signal the process had not
    /// read leaves in admission order, whatever order it was stored in.
    #[test]
    fn admitted_mail_leaves_in_mailbox_then_admission_order() {
        let mut envelopes = BTreeMap::new();
        for id in [40, 7, 23, 3, 31] {
            envelopes.insert(id, cast(id));
        }
        let order: Vec<u64> = take_admitted_mail(&mut envelopes, vec![23, 40])
            .map(|k| id_of(&k))
            .collect();
        assert_eq!(order, [23, 40, 3, 7, 31]);
        assert!(envelopes.is_empty());
    }
}

/// A multi-scheduler VM with one compiled probe module loaded, for tests that drive real
/// BEAM grains.
#[cfg(test)]
pub(crate) mod test_vm {
    use std::process::Command;
    use std::time::Duration;

    use dreamvm_test_toolchain::{OtpInstallation, output_bounded};

    use crate::core_vm::{CodePath, ExecOutcome, VmIsolate, VmIsolateConfig};

    /// Compile `source` as `module` and return its `.beam`.
    pub(crate) fn compile_probe(module: &str, source: &str) -> Vec<u8> {
        let tmp = tempfile::tempdir().expect("tempdir");
        let src = tmp.path().join(format!("{module}.erl"));
        std::fs::write(&src, source).expect("write source");
        let otp = OtpInstallation::discover().expect("pinned OTP");
        let erlc = otp.executable("erlc").expect("erlc");
        let out = output_bounded(
            Command::new(&erlc).arg("-o").arg(tmp.path()).arg(&src),
            Duration::from_secs(15),
        );
        assert!(
            out.status.success(),
            "erlc failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        std::fs::read(tmp.path().join(format!("{module}.beam"))).expect("read probe")
    }

    /// Compile `source` as `module`, load it, and run `module:run/0`, which must return `ok`.
    pub(crate) fn boot_probe(module: &str, source: &str) -> VmIsolate {
        boot_probe_with(
            module,
            source,
            VmIsolateConfig {
                schedulers: 2,
                multi_threaded: true,
                ..VmIsolateConfig::default()
            },
        )
    }

    pub(crate) fn boot_probe_with(
        module: &str,
        source: &str,
        config: VmIsolateConfig,
    ) -> VmIsolate {
        let beam = compile_probe(module, source);
        let otp = OtpInstallation::discover().expect("pinned OTP");
        let mut vm = VmIsolate::with_config(config);
        vm.configure_code_path(CodePath::from_dirs(otp.ebin_dirs().expect("OTP ebin dirs")));
        vm.preload_boot_support_modules()
            .expect("preload boot support modules");
        vm.load_bytes(&beam, module).expect("load probe");
        match vm.run_scheduled_etf(module, "run", &[]) {
            Ok(ExecOutcome::Value(erly_etf::Term::Atom(ref a))) if a.as_str() == "ok" => {}
            other => panic!("{module}:run/0 returned {other:?}"),
        }
        vm
    }
}

/// A cast that starts a cold grain, and the callers that wait for it.
#[cfg(all(test, feature = "tokio"))]
mod cast_start_tests {
    use std::sync::mpsc;
    use std::time::Duration;

    use dreamvm_core_actor::grain::{ChainId, GrainKey};

    use crate::grain_host::slot_table::CastProbe;
    use crate::grain_host::{GrainEnvelope, GrainHost, ReplyResponder, wait_sync_reply_for};

    const PROBE: &str = r#"
-module(cast_start_probe).
-export([activate/2, handle_call/3, handle_cast/2, run/0]).

activate(_Id, _Restored) -> {ok, 0}.
handle_call(get, _From, S) -> {reply, S, S}.
handle_cast(inc, S) -> {noreply, S + 1}.

run() ->
    ok = dreamvm_grain:register_type(cast_start_probe, #{durability => none}),
    ok.
"#;

    /// ETF for the atoms `get` and `inc`.
    const GET: [u8; 6] = [131, 119, 3, b'g', b'e', b't'];
    const INC: [u8; 6] = [131, 119, 3, b'i', b'n', b'c'];

    const WAIT: Duration = Duration::from_secs(10);

    fn host_and_key(
        id: &str,
    ) -> (
        std::sync::Arc<GrainHost>,
        GrainKey,
        crate::core_vm::VmIsolate,
    ) {
        let vm = super::test_vm::boot_probe("cast_start_probe", PROBE);
        let host = GrainHost::get_or_init_for_atoms(vm.atoms());
        assert!(
            host.tokio_handle_opt().is_none(),
            "the host has no Tokio runtime, so storage jobs run on the fallback pool"
        );
        (host, GrainKey::from_static("cast_start_probe", id), vm)
    }

    /// Calls that wait for a starting grain take no more of the pool than leaves a thread
    /// for the job that starts it, though the job is queued behind all of them.
    #[test]
    fn many_calls_waiting_for_a_cast_do_not_starve_its_start() {
        let (host, key, _vm) = host_and_key("many");
        let beam_type = host.beam.get_type(&key.grain_type).expect("registered");
        // The cast holds the slot, and its start has yet to be submitted.
        let CastProbe::Claimed(claim) = host.slots.cast_or_claim(&key, None, INC.to_vec(), 8)
        else {
            panic!("the cast claims the cold slot");
        };
        let (done, results) = mpsc::channel();
        for _ in 0..6 {
            let (host, key, done) = (host.clone(), key.clone(), done.clone());
            host.clone().spawn_blocking_io(move || {
                let _ = done.send(host.resolve_or_activate_beam(&key).map(|_| ()));
            });
        }
        let starter = host.clone();
        let started_key = key.clone();
        host.spawn_blocking_io(move || {
            let started =
                starter.activate_claimed_beam(&started_key, &beam_type, claim, &mut Vec::new());
            let _ = done.send(started.map(|_| ()));
        });
        for _ in 0..7 {
            assert_eq!(
                results.recv_timeout(WAIT),
                Ok(Ok(())),
                "a job waits for a start that is queued behind it"
            );
        }
    }

    /// A call sent after two casts to a grain that is starting runs after both, though the
    /// start is held open until the call is on its way.
    #[test]
    fn a_call_after_two_casts_to_a_starting_grain_sees_both() {
        let (host, key, _vm) = host_and_key("two");
        let beam_type = host.beam.get_type(&key.grain_type).expect("registered");
        let CastProbe::Claimed(claim) = host.slots.cast_or_claim(&key, None, INC.to_vec(), 8)
        else {
            panic!("the cast claims the cold slot");
        };
        assert_eq!(
            host.dispatch_polyglot_cast(&key, None, INC.to_vec()),
            Ok(())
        );

        let (reply, slot) = ReplyResponder::new_sync();
        let caller = host.clone();
        let call_key = key.clone();
        let call = std::thread::spawn(move || {
            let actor = caller
                .resolve_or_activate_beam(&call_key)
                .expect("the grain");
            caller.route_to_beam_actor(
                &actor,
                GrainEnvelope::Call {
                    chain_id: ChainId(1),
                    request_id: None,
                    payload: GET.to_vec(),
                    reply,
                },
                false,
            );
        });
        // The call is waiting for the start, or the start has finished: either way it is last.
        std::thread::sleep(Duration::from_millis(50));
        host.activate_claimed_beam(&key, &beam_type, claim, &mut Vec::new())
            .expect("the start");
        call.join().expect("the call is sent");
        assert_eq!(wait_sync_reply_for(&slot, Some(WAIT)), Ok(vec![131, 97, 2]));
    }

    /// Casts that fill the starting grain's queue are refused, and the rest are not lost.
    #[test]
    fn casts_to_a_starting_grain_are_bounded_by_its_queue() {
        let (host, key, _vm) = host_and_key("bounded");
        let beam_type = host.beam.get_type(&key.grain_type).expect("registered");
        let CastProbe::Claimed(claim) = host.slots.cast_or_claim(&key, None, INC.to_vec(), 2)
        else {
            panic!("the cast claims the cold slot");
        };
        assert!(matches!(
            host.slots.cast_or_claim(&key, None, INC.to_vec(), 2),
            CastProbe::Queued
        ));
        assert!(matches!(
            host.slots.cast_or_claim(&key, None, INC.to_vec(), 2),
            CastProbe::Full
        ));
        host.activate_claimed_beam(&key, &beam_type, claim, &mut Vec::new())
            .expect("the start");
        let (reply, slot) = ReplyResponder::new_sync();
        let actor = host.resolve_or_activate_beam(&key).expect("the grain");
        host.route_to_beam_actor(
            &actor,
            GrainEnvelope::Call {
                chain_id: ChainId(1),
                request_id: None,
                payload: GET.to_vec(),
                reply,
            },
            false,
        );
        assert_eq!(wait_sync_reply_for(&slot, Some(WAIT)), Ok(vec![131, 97, 2]));
        assert_eq!(
            host.dispatch_polyglot_cast(&key, None, INC.to_vec()),
            Ok(()),
            "a running grain takes casts again"
        );
    }

    /// A Tokio runtime that cannot start a blocking thread panics when the start of a cast
    /// is submitted, with the job queued. The slot goes cold, so a call is not left waiting.
    #[test]
    fn a_refused_start_releases_the_slot_its_cast_claimed() {
        let (host, key, _vm) = host_and_key("refused");
        // No thread can have this stack, so the runtime cannot start a blocking thread.
        let runtime = tokio::runtime::Builder::new_current_thread()
            .thread_stack_size(1 << 50)
            .build()
            .expect("runtime");
        let _in_runtime = runtime.enter();
        let sent = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            host.dispatch_polyglot_cast(&key, None, INC.to_vec())
        }));
        assert!(sent.is_err(), "the runtime refused the start");
        assert!(matches!(
            host.slots.cast_or_claim(&key, None, INC.to_vec(), 1),
            CastProbe::Claimed(_)
        ));
    }
}

#[cfg(test)]
mod retirement_tests {
    use std::sync::{Arc, Mutex};

    use dreamvm_core_actor::grain::{ChainId, GrainError, GrainKey};
    use erly_etf::Term;

    use super::BeamGrainActor;
    use crate::core_vm::{ExecOutcome, VmIsolate};
    use crate::grain_host::slot_table::ResidentHandle;
    use crate::grain_host::{GrainEnvelope, GrainHost, ReplyResponder};

    const PROBE: &str = r#"
-module(retirement_probe).
-export([activate/2, handle_call/3, run/0, passivate_mid_turn/2, register_again/0,
         kill_worker/0, wide_pool/0, total/0, handle_cast/2, telemetry/0]).

activate(_Id, fresh) -> {ok, 0};
activate(_Id, {snapshot, S}) -> {ok, S}.

handle_cast(_, S) -> {noreply, S + 1}.

handle_call({add, N}, _From, S) -> {reply, {self(), S + N}, S + N};
handle_call({passivate, Token, Done, Driver}, _From, S) ->
    not_idle = '__dreamvm_host':'__actor_check_idle_passivate__'(Token, true, 0, Done),
    Driver ! {asked, self()},
    receive go -> {reply, asked, S + 1} end.

register(Type, Opts) -> ok = dreamvm_grain:register_type(Type, Opts#{module => ?MODULE}).

add(Type, N) -> dreamvm_grain:call({Type, <<"k">>}, {add, N}).

run() ->
    register(retirement_probe, #{durability => snapshot, max_queued_requests => 1}),
    {_, 0} = add(retirement_probe, 0),
    ok.

telemetry() ->
    #{hot_grains := [#{reductions := Reductions, execution_us := Us}]} = dreamvm_grain:info(),
    true = is_integer(Us),
    Reductions.

passivate_mid_turn(Token, Done) ->
    Driver = self(),
    Key = {retirement_probe, <<"k">>},
    spawn(fun() ->
        Driver ! {first, dreamvm_grain:call(Key, {passivate, Token, Done, Driver})}
    end),
    Actor = receive {asked, Pid} -> Pid end,
    Second = spawn(fun() -> Driver ! {second, add(retirement_probe, 10)} end),
    waiting(Second),
    Full = (catch add(retirement_probe, 100)),
    Actor ! go,
    asked = receive {first, First} -> First end,
    {error, activation_queue_full} = Full,
    case receive {second, Reply} -> Reply end of
        {Next, 11} when Next =/= Actor -> ran_next;
        {error, Refused} -> Refused
    end.

waiting(Pid) ->
    case process_info(Pid, status) of
        {status, waiting} -> ok;
        _ -> erlang:yield(), waiting(Pid)
    end.

register_again() ->
    Saved = #{durability => snapshot},
    Pool = #{mode => {stateless_worker, 1}},
    register(saved, Saved),
    register(pool, Pool),
    {Grain, 5} = add(saved, 5),
    {Worker, 0} = add(pool, 0),
    register(saved, Saved),
    register(pool, Pool),
    {Grain, 5} = add(saved, 0),
    {Worker, 0} = add(pool, 0),
    Refs = [erlang:monitor(process, Pid) || Pid <- [Grain, Worker]],
    register(saved, Saved#{idle_timeout => 60000}),
    register(pool, Pool#{max_queued_requests => 7}),
    [receive {'DOWN', Ref, process, _, _} -> ok end || Ref <- Refs],
    {NextGrain, 5} = add(saved, 0),
    {NextWorker, 0} = add(pool, 0),
    true = NextGrain =/= Grain andalso NextWorker =/= Worker,
    ok.

wide_pool() ->
    register(pool, #{mode => {stateless_worker, 2}}),
    {_, 0} = add(pool, 0),
    ok.

total() ->
    case add(retirement_probe, 0) of
        {Pid, Total} when is_pid(Pid) -> Total;
        {error, activation_queue_full} -> erlang:yield(), total()
    end.

kill_worker() ->
    register(pool, #{mode => {stateless_worker, 1}}),
    {Worker, 0} = add(pool, 0),
    Ref = erlang:monitor(process, Worker),
    exit(Worker, kill),
    receive {'DOWN', Ref, process, _, _} -> ok end,
    {Next, 0} = add(pool, 0),
    true = Next =/= Worker,
    ok.
"#;

    fn eval(vm: &mut VmIsolate, function: &str, args: &[Term]) -> Term {
        match vm.run_scheduled_etf("retirement_probe", function, args) {
            Ok(ExecOutcome::Value(value)) => value,
            other => panic!("{function} returned {other:?}"),
        }
    }

    fn resident(host: &GrainHost, key: &GrainKey) -> Option<Arc<BeamGrainActor>> {
        match host.slots.lookup_resident(key) {
            Some((_, ResidentHandle::Beam(actor))) => Some(actor),
            _ => None,
        }
    }

    /// A forced passivation asked for during a turn is answered only once the activation has
    /// passivated after that turn, though a call is queued behind it. That call fills the
    /// grain's queue, so another is refused. It runs on the next activation if one may start;
    /// otherwise it alone fails, not the passivation.
    #[test]
    fn a_forced_passivation_waits_for_the_running_turn() {
        for (room, second) in [(true, "ran_next"), (false, "activation_queue_full")] {
            let mut vm = super::test_vm::boot_probe("retirement_probe", PROBE);
            let host = GrainHost::get_or_init_for_atoms(vm.atoms());
            let key = GrainKey::from_static("retirement_probe", "k");
            let actor = resident(&host, &key).expect("resident");
            let answers = Arc::new(Mutex::new(Vec::new()));
            let done = ReplyResponder::from_callback({
                let (host, answers, token) =
                    (Arc::clone(&host), Arc::clone(&answers), actor.init_token);
                move |res| {
                    let runs = host.beam.actor_for_token(token).is_some();
                    answers.lock().expect("answers").push((res, runs));
                }
            });
            let done_token = host.next_seq();
            super::lock(&actor.cell)
                .freeze_done_tokens
                .insert(done_token, done);

            let args = [actor.init_token, done_token]
                .map(|n| Term::Integer(i32::try_from(n).expect("small")));
            let mut waking: Vec<_> =
                std::iter::from_fn(|| host.semaphore().try_acquire().ok()).collect();
            if room {
                waking.pop();
            }
            let outcome = eval(&mut vm, "passivate_mid_turn", &args);
            drop(waking);
            assert!(
                matches!(&outcome, Term::Atom(a) if a.as_str() == second),
                "{outcome:?}"
            );
            assert_eq!(
                *answers.lock().expect("answers"),
                [(Ok(Vec::new()), false)],
                "answered once, after the activation stopped"
            );
        }
    }

    /// `info/0` says that reductions are not measured instead of making up a count.
    #[test]
    fn unmeasured_reductions_are_undefined() {
        let mut vm = super::test_vm::boot_probe("retirement_probe", PROBE);
        let reductions = eval(&mut vm, "telemetry", &[]);
        assert!(matches!(&reductions, Term::Atom(a) if a.as_str() == "undefined"));
    }

    /// Casts sent at once to a grain with room for one leave one in its queue, and every
    /// other sender hears that the queue is full.
    #[cfg(feature = "tokio")]
    #[test]
    fn concurrent_casts_never_overfill_a_beam_grain() {
        let vm = super::test_vm::boot_probe("retirement_probe", PROBE);
        let host = GrainHost::get_or_init_for_atoms(vm.atoms());
        let key = GrainKey::from_static("retirement_probe", "k");
        let actor = resident(&host, &key).expect("resident");
        // An activation that is not ready keeps what it is sent.
        super::lock(&actor.cell).ready = false;
        let cast = || host.dispatch_polyglot_cast(&key, None, super::REPLY_OK_ETF.to_vec());
        let start = std::sync::Barrier::new(8);
        let sent: Vec<_> = std::thread::scope(|scope| {
            let senders: Vec<_> = (0..8)
                .map(|_| {
                    scope.spawn(|| {
                        start.wait();
                        cast()
                    })
                })
                .collect();
            senders
                .into_iter()
                .map(|sender| sender.join().expect("join"))
                .collect()
        });
        assert_eq!(sent.iter().filter(|sent| sent.is_ok()).count(), 1);
        assert_eq!(cast(), Err(GrainError::ActivationQueueFull));
        assert!(
            sent.iter()
                .all(|sent| matches!(sent, Ok(()) | Err(GrainError::ActivationQueueFull)))
        );
        assert_eq!(super::lock(&actor.cell).envelopes.len(), 1);
    }

    /// Casts to a cold grain with room for one, sent before it can start, are refused after
    /// the first, which runs. A full stateless worker refuses a cast too.
    #[cfg(feature = "tokio")]
    #[test]
    fn casts_hear_that_a_cold_beam_grain_or_a_worker_is_full() {
        let mut vm = super::test_vm::boot_probe("retirement_probe", PROBE);
        let host = GrainHost::get_or_init_for_atoms(vm.atoms());
        let key = GrainKey::from_static("retirement_probe", "k");
        let cast =
            |key: &GrainKey| host.dispatch_polyglot_cast(key, None, super::REPLY_OK_ETF.to_vec());
        let full = || Err(GrainError::ActivationQueueFull);
        host.passivate_grain_blocking(&key, std::time::Duration::from_secs(10))
            .expect("passivate");
        let (claimed, _, _pw) =
            host.slots
                .probe_or_claim(&key, |_| false, || super::SlotWaiter::Sync(Arc::default()));
        assert!(matches!(claimed, super::SlotProbe::Claimed(_)));
        assert_eq!([(); 3].map(|()| cast(&key)), [Ok(()), full(), full()]);
        drop(claimed);
        while !host.beam.starting_casts.is_empty() {
            std::thread::yield_now();
        }
        let total = eval(&mut vm, "total", &[]);
        assert!(matches!(total, Term::SmallInteger(1)), "{total:?}");

        // Registered with room for seven.
        eval(&mut vm, "register_again", &[]);
        let key = GrainKey::from_static("pool", "k");
        let worker = host.resolve_or_activate_beam(&key).expect("worker");
        super::lock(&worker.cell).ready = false;
        assert_eq!([(); 7].map(|()| cast(&key)), [const { Ok(()) }; 7]);
        assert_eq!(cast(&key), full());
    }

    /// A stateless worker needs a place among the waking grains to start, and gives it back
    /// once it is ready. Without one, only a pool with a running worker takes work.
    #[test]
    fn a_stateless_beam_worker_counts_against_the_wake_limit() {
        let mut vm = super::test_vm::boot_probe("retirement_probe", PROBE);
        let host = GrainHost::get_or_init_for_atoms(vm.atoms());
        eval(&mut vm, "wide_pool", &[]);
        let [running, cold] = ["k", "cold"].map(|id| GrainKey::from_static("pool", id));
        let start = |key| host.resolve_or_activate_beam(key).map(|w| w.init_token);

        let waking: Vec<_> = std::iter::from_fn(|| host.semaphore().try_acquire().ok()).collect();
        assert_eq!(start(&cold), Err(GrainError::ActivationQueueFull));
        let first = start(&running).expect("its first worker runs");
        assert_eq!(start(&running), Ok(first));
        drop(waking);
        assert_ne!(start(&running).expect("a second worker"), first);
        start(&cold).expect("a worker");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while host.semaphore().in_flight() > 0 {
            assert!(
                std::time::Instant::now() < deadline,
                "a worker kept its place"
            );
            std::thread::yield_now();
        }
    }

    /// Stopping every activation answers the call a stateless worker never ran, with no
    /// registry locked, and leaves none registered.
    #[test]
    fn stopping_the_host_answers_a_workers_queue_unlocked() {
        let mut vm = super::test_vm::boot_probe("retirement_probe", PROBE);
        let host = GrainHost::get_or_init_for_atoms(vm.atoms());
        eval(&mut vm, "register_again", &[]);
        let worker = host
            .resolve_or_activate_beam(&GrainKey::from_static("pool", "k"))
            .expect("worker");
        super::lock(&worker.cell).ready = false;
        let answers = Arc::new(Mutex::new(Vec::new()));
        let reply = ReplyResponder::from_callback({
            let (host, answers) = (Arc::clone(&host), Arc::clone(&answers));
            move |res| {
                let unlocked = host.beam.actors_by_token.try_lock().is_ok();
                answers.lock().expect("answers").push((res, unlocked));
            }
        });
        host.enqueue_envelope_to_beam_actor(
            &worker,
            GrainEnvelope::Call {
                chain_id: ChainId(1),
                request_id: None,
                payload: super::REPLY_OK_ETF.to_vec(),
                reply,
            },
        );
        drop(worker);
        host.beam.stop_all_actors(&host);
        assert_eq!(
            *answers.lock().expect("answers"),
            [(Err(GrainError::GrainNotFound), true)]
        );
        assert!(super::lock(&host.beam.actors_by_token).is_empty());
        let registered = &host.beam.live_beam_grain_pids;
        assert_eq!(registered.load(std::sync::atomic::Ordering::Relaxed), 0);
    }

    /// Registering a type again with other options passivates its activations and workers;
    /// registering it unchanged keeps them.
    #[test]
    fn a_changed_registration_retires_beam_activations() {
        let mut vm = super::test_vm::boot_probe("retirement_probe", PROBE);
        let done = eval(&mut vm, "register_again", &[]);
        assert!(matches!(&done, Term::Atom(a) if a.as_str() == "ok"));
    }

    /// The longest timeout there is means no deadline, not an overflow, while a BEAM grain
    /// stops and while the host shuts down.
    #[cfg(feature = "tokio")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn beam_grains_stop_within_the_longest_timeout() {
        let (hang, forever) = (std::time::Duration::from_secs(10), std::time::Duration::MAX);
        let probe = super::test_vm::compile_probe("retirement_probe", PROBE);
        let vm = crate::Vm::start(crate::VmConfig::new().with_beam_bytes(probe))
            .await
            .expect("start vm");
        let host = vm.node().grain_host();
        let key = GrainKey::from_static("retirement_probe", "k");
        for stop in [
            GrainHost::passivate_grain_blocking,
            GrainHost::evict_without_passivate_blocking,
            |host: &Arc<GrainHost>, key: &GrainKey, timeout| {
                host.evict_and_purge_grain_blocking(key, timeout).map(drop)
            },
        ] {
            let _: erly_symbols::Atom = vm
                .node()
                .eval("retirement_probe", "run", Vec::<i64>::new(), hang)
                .await
                .expect("run");
            let (host, key) = (Arc::clone(&host), key.clone());
            let stopped = tokio::task::spawn_blocking(move || stop(&host, &key, forever));
            let stopped = tokio::time::timeout(hang, stopped).await;
            assert_eq!(stopped.expect("no hang").expect("no overflow"), Ok(()));
        }
        let _: erly_symbols::Atom = vm
            .node()
            .eval("retirement_probe", "run", Vec::<i64>::new(), hang)
            .await
            .expect("run");
        let purged = tokio::time::timeout(hang, host.evict_and_purge_grain(&key, forever)).await;
        assert_eq!(purged.expect("no hang"), Ok(true));

        let core = vm.node().core.clone();
        let shutdown = tokio::task::spawn_blocking(move || {
            GrainHost::shutdown_grains_if_present(&core, true, forever);
        });
        let shutdown = tokio::time::timeout(hang, shutdown).await;
        shutdown.expect("no hang").expect("no overflow");
        let _ = vm.stop().await.expect("stop");
    }

    /// A worker whose process died leaves its pool, so the pool never hands it out again.
    #[test]
    fn a_dead_worker_leaves_its_pool() {
        let mut vm = super::test_vm::boot_probe("retirement_probe", PROBE);
        let host = GrainHost::get_or_init_for_atoms(vm.atoms());
        let done = eval(&mut vm, "kill_worker", &[]);
        assert!(matches!(&done, Term::Atom(a) if a.as_str() == "ok"));
        let key = GrainKey::from_static("pool", "k");
        let runs_as = host.beam.get_type(&key.grain_type).expect("type").runs_as;
        let pool = host.beam.worker_pools.pool(&key, runs_as, 1);
        assert_eq!(pool.snapshot_workers().len(), 1);
    }
}

#[cfg(test)]
mod boot_abort_tests {
    use dreamvm_core_actor::grain::{GrainEpoch, GrainError, GrainKey, GrainResidence};
    use dreamvm_core_word::RawWord;

    use super::abort_beam_actor_on_boot_error;
    use crate::grain_host::GrainHost;

    const PROBE: &str = r#"
-module(boot_abort_probe).
-export([activate/2, handle_call/3, run/0]).

activate(_Id, _Restored) -> {ok, 0}.
handle_call(get, _From, S) -> {reply, S}.

run() ->
    ok = dreamvm_grain:register_type(boot_abort_probe, #{durability => none}),
    0 = dreamvm_grain:call({boot_abort_probe, <<"k">>}, get),
    ok.
"#;

    /// A failed boot clears only its own activation's directory entry: a newer activation's
    /// residence stays.
    #[test]
    fn a_failed_boot_leaves_a_newer_residence_in_place() {
        let vm = super::test_vm::boot_probe("boot_abort_probe", PROBE);
        let host = GrainHost::get_or_init_for_atoms(vm.atoms());
        let key = GrainKey::from_static("boot_abort_probe", "k");
        let actor = match host.slots.lookup_resident(&key) {
            Some((_, crate::grain_host::slot_table::ResidentHandle::Beam(a))) => a,
            _ => panic!("the grain is resident"),
        };
        let newer = GrainResidence {
            pid: RawWord::pid(1, 0),
            node_slot: 0,
            creation: 0,
            epoch: GrainEpoch(actor.epoch.as_u64() + 1),
            schema: 1,
        };
        host.directory().invalidate(&key);
        host.directory().insert_or_adopt(key.clone(), newer);

        let (atoms, dir, _, nodes) = host.beam.vm_handles().expect("VM handles");
        abort_beam_actor_on_boot_error(
            &host,
            &actor,
            &atoms,
            &dir,
            &nodes,
            &GrainError::GrainNotFound,
        );
        assert_eq!(host.directory().lookup(&key), Some(newer));
    }
}

#[cfg(test)]
mod undeliverable_mail_tests {
    use dreamvm_core_actor::grain::{ChainId, GrainError, GrainKey};
    use erly_etf::Term;

    use crate::core_vm::ExecOutcome;
    use crate::grain_host::{GrainEnvelope, GrainHost, ReplyResponder};

    const PROBE: &str = r#"
-module(undeliverable_probe).
-export([activate/2, handle_call/3, run/0, kill/0]).

activate(_Id, _Restored) -> {ok, 0}.
handle_call(get, _From, S) -> {reply, S}.

run() ->
    ok = dreamvm_grain:register_type(undeliverable_probe, #{durability => none}),
    0 = dreamvm_grain:call({undeliverable_probe, <<"k">>}, get),
    ok.

kill() ->
    Pid = maps:get(pid, dreamvm_grain:info({undeliverable_probe, <<"k">>})),
    Ref = erlang:monitor(process, Pid),
    exit(Pid, kill),
    receive {'DOWN', Ref, process, Pid, _} -> ok after 2000 -> still_running end.
"#;

    /// A call sent to an activation whose process has already exited is answered with
    /// `GrainNotFound` at once.
    #[test]
    fn a_call_to_an_exited_activation_is_answered_at_once() {
        let mut vm = super::test_vm::boot_probe("undeliverable_probe", PROBE);
        let host = GrainHost::get_or_init_for_atoms(vm.atoms());
        let key = GrainKey::from_static("undeliverable_probe", "k");
        let actor = match host.slots.lookup_resident(&key) {
            Some((_, crate::grain_host::slot_table::ResidentHandle::Beam(a))) => a,
            _ => panic!("the grain is resident"),
        };
        match vm.run_scheduled_etf("undeliverable_probe", "kill", &[]) {
            Ok(ExecOutcome::Value(Term::Atom(ref a))) if a.as_str() == "ok" => {}
            other => panic!("kill returned {other:?}"),
        }

        // The call resolved the activation before its process exited.
        let (reply, slot) = ReplyResponder::new_sync();
        host.enqueue_envelope_to_beam_actor(
            &actor,
            GrainEnvelope::Call {
                chain_id: ChainId(1),
                request_id: None,
                payload: crate::grain_host::encode_grain_bytes(&()).expect("etf"),
                reply,
            },
        );
        let answered = slot.0.lock().expect("reply slot").clone();
        assert_eq!(answered, Some(Err(GrainError::GrainNotFound)));
    }
}

#[cfg(all(test, feature = "tokio"))]
mod forwarded_waiter_tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use dreamvm_core_actor::grain::{
        ChainId, GrainError, GrainOptions, InMemoryGrainStore, MAX_COALESCED_WAITERS,
        ReentrancyPolicy, RequestId,
    };
    use dreamvm_core_bif::nif_rustler_bridge::DetachedTermSlab;
    use dreamvm_core_heap::region::RegionOwner;
    use dreamvm_core_word::{AtomTable, RawWord};
    use tokio::sync::Notify;

    use super::{CallerWait, PendingCaller, create_forwarding_responder};
    use crate::NoMessage;
    use crate::grain_host::{
        GrainCtx, GrainEnvelope, GrainHost, GrainSpec, ReplyResponder, encode_grain_bytes,
    };

    static TURNS: AtomicUsize = AtomicUsize::new(0);
    static RELEASE: Notify = Notify::const_new();

    struct Held;

    impl GrainSpec for Held {
        const GRAIN_TYPE: &'static str = "forwarded_waiters";
        // Without it the actor would not take retries while the turn runs.
        const OPTIONS: GrainOptions =
            GrainOptions::single().reentrancy(ReentrancyPolicy::Interleave);

        type Key = String;
        type State = ();
        type Call = u64;
        type Reply = u64;
        type Cast = NoMessage;

        fn initial_state(_key: &String) {}

        async fn handle_call(n: u64, _ctx: &GrainCtx<Self>) -> Result<u64, GrainError> {
            TURNS.fetch_add(1, Ordering::SeqCst);
            RELEASE.notified().await;
            Ok(n)
        }
    }

    /// BEAM calls forwarded to another activation fill a request's waiter cap while they
    /// wait. Once their callers give up, a live retry takes a place and gets the reply.
    #[tokio::test(flavor = "current_thread")]
    async fn cancelled_forwarded_beam_callers_make_room_for_a_live_retry() {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let host = GrainHost::get_or_init_for_atoms(&atoms);
        host.register_grain::<Held>(Arc::new(InMemoryGrainStore::new()))
            .expect("register");
        let key = host.grain::<Held>("k").expect("ref").key().clone();
        let send = async |reply| {
            let call = GrainEnvelope::Call {
                chain_id: ChainId(1),
                request_id: Some(RequestId(7)),
                payload: encode_grain_bytes(&3_u64).expect("encode"),
                reply,
            };
            host.reroute_late_envelope(&key, call).await;
        };

        let mut owner = RegionOwner::with_capacity(8, 0);
        let (slab, _) = owner
            .with_heap_mut(|heap| DetachedTermSlab::from_heap(heap, RawWord::small(7)))
            .expect("heap");
        let reply_ref = Arc::new(slab.expect("reply ref"));
        let wait = Arc::new(CallerWait::default());
        for cancel_token in 0..MAX_COALESCED_WAITERS as u64 {
            let caller = PendingCaller::Beam {
                caller_pid: RawWord::pid(1, 0),
                reply_ref: Arc::clone(&reply_ref),
                wait: Arc::clone(&wait),
                cancel_token,
            };
            send(create_forwarding_responder(&host, Some(caller))).await;
        }
        let (refused_reply, refused) = ReplyResponder::new_async();
        send(refused_reply).await;
        assert_eq!(
            refused.await.expect("reply"),
            Err(GrainError::ActivationQueueFull),
            "every place is taken by a waiting caller"
        );

        wait.cancel();
        let (live_reply, live) = ReplyResponder::new_async();
        send(live_reply).await;
        // The turn is still held, so only admitting the live retry can drop these callers.
        tokio::time::timeout(Duration::from_secs(10), async {
            while Arc::strong_count(&wait) > 1 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the live retry drops the cancelled callers");
        RELEASE.notify_one();
        assert_eq!(
            live.await.expect("reply"),
            Ok(encode_grain_bytes(&3_u64).expect("encode"))
        );
        assert_eq!(TURNS.load(Ordering::SeqCst), 1);
    }
}

#[cfg(test)]
mod rewrite_page_tests {
    use dreamvm_core_actor::grain::{GrainKey, SnapshotPayloadKind, SnapshotRecord};
    use erly_etf::Term;
    use erly_symbols::Atom;

    use crate::core_vm::ExecOutcome;
    use crate::grain_host::{GrainHost, encode_grain_bytes};

    const PROBE: &str = r#"
-module(rewrite_page_probe).
-export([activate/2, handle_call/3, upcast/2, run/0, commit_twice/0, start_rewrite/0,
         kill_rewriter/0]).

activate(_Id, _Restored) -> {ok, 0}.
handle_call(get, _From, S) -> {reply, S}.

%% Holds while a driver waits for it, so the rewrite can be stopped mid-page.
upcast(1, S) ->
    case persistent_term:get({?MODULE, hold}, undefined) of
        undefined ->
            {ok, S};
        Driver ->
            Driver ! {upcasting, self()},
            receive go -> {ok, S} end
    end.

run() ->
    dreamvm_grain:register_type(rewrite_page_probe, #{durability => snapshot, schema => 2}).

commit_twice() ->
    {batch, _, 2, [{Capture, {some, 1, S}, []}], none} =
        '__dreamvm_host':'__bif_rewrite_page__'(rewrite_page_probe, 0),
    ok = '__dreamvm_host':'__bif_rewrite_commit_item__'(Capture, {some, S}, []),
    '__dreamvm_host':'__bif_rewrite_commit_item__'(Capture, {some, S + 1}, []).

start_rewrite() ->
    persistent_term:put({?MODULE, hold}, self()),
    Rewriter = spawn(fun() -> dreamvm_grain:rewrite(rewrite_page_probe) end),
    receive
        {upcasting, Rewriter} ->
            persistent_term:put({?MODULE, rewriter}, Rewriter),
            ok
    after 2000 -> no_upcast
    end.

kill_rewriter() ->
    Rewriter = persistent_term:get({?MODULE, rewriter}),
    Ref = erlang:monitor(process, Rewriter),
    exit(Rewriter, kill),
    receive {'DOWN', Ref, process, Rewriter, _} -> ok after 2000 -> still_running end.
"#;

    fn seed_schema_1_snapshot(host: &GrainHost, id: &'static str, bytes: Vec<u8>) {
        let grain_type = Atom::from_static("rewrite_page_probe");
        let store = host.beam.get_type(&grain_type).expect("registered").store;
        let key = GrainKey::from_static("rewrite_page_probe", id);
        let epoch = store.fence_bump_and_load(&key, 1).expect("load").epoch;
        let snap = SnapshotRecord {
            epoch,
            last_turn_seq: 3,
            schema: 1,
            payload_kind: SnapshotPayloadKind::PortableEtf,
            bytes,
            dedup_entries: Vec::new(),
        };
        store.put_snapshot(&key, epoch, &snap, 3).expect("seed");
    }

    fn run_ok(vm: &mut crate::core_vm::VmIsolate, function: &str) {
        match vm.run_scheduled_etf("rewrite_page_probe", function, &[]) {
            Ok(ExecOutcome::Value(Term::Atom(ref a))) if a.as_str() == "ok" => {}
            other => panic!("{function} returned {other:?}"),
        }
    }

    /// The records a rewrite page loaded belong to the rewriting process: when it dies
    /// mid-page, they are freed with it.
    #[test]
    fn a_rewrite_page_is_freed_with_its_caller() {
        let mut vm = super::test_vm::boot_probe("rewrite_page_probe", PROBE);
        let host = GrainHost::get_or_init_for_atoms(vm.atoms());
        seed_schema_1_snapshot(&host, "a", encode_grain_bytes(&5_i64).expect("etf"));
        let live = |vm: &crate::core_vm::VmIsolate| {
            vm.drain_resource_finalizers();
            vm.code_server().resources.live_count()
        };

        let before = live(&vm);
        run_ok(&mut vm, "start_rewrite");
        assert_eq!(
            live(&vm),
            before + 1,
            "the rewriter holds the page's capture"
        );
        run_ok(&mut vm, "kill_rewriter");
        assert_eq!(live(&vm), before, "the capture outlived its caller");
    }

    /// An item commits once: committing it again, with no loaded records left to rewrite,
    /// is skipped and writes nothing.
    #[test]
    fn a_rewrite_item_commits_once() {
        let mut vm = super::test_vm::boot_probe("rewrite_page_probe", PROBE);
        let host = GrainHost::get_or_init_for_atoms(vm.atoms());
        seed_schema_1_snapshot(&host, "c", encode_grain_bytes(&5_i64).expect("etf"));

        match vm.run_scheduled_etf("rewrite_page_probe", "commit_twice", &[]) {
            Ok(ExecOutcome::Value(Term::Atom(ref a))) if a.as_str() == "skipped" => {}
            other => panic!("expected the second commit to be skipped, got {other:?}"),
        }
        let store = host
            .beam
            .get_type(&Atom::from_static("rewrite_page_probe"))
            .expect("registered")
            .store;
        let key = GrainKey::from_static("rewrite_page_probe", "c");
        let snap = store
            .fence_bump_and_load(&key, 1)
            .expect("load")
            .snapshot
            .expect("snapshot");
        assert_eq!((snap.schema, snap.last_turn_seq), (2, 3));
    }
}

#[cfg(test)]
mod state_revision_tests {
    use std::sync::Arc;

    use dreamvm_core_actor::grain::{BranchId, GrainKey};
    use erly_etf::Term;

    use super::BeamGrainActor;
    use crate::core_vm::{ExecOutcome, VmIsolate};
    use crate::grain_host::GrainHost;
    use crate::grain_host::slot_table::ResidentHandle;

    const PROBE: &str = r#"
-module(state_rev_probe).
-export([activate/2, handle_call/3, merge/3, run/0, ask/1]).

activate(_Id, fresh) -> {ok, 0};
activate(_Id, {snapshot, S}) -> {ok, S}.
handle_call(get, _From, S) -> {reply, S};
handle_call(return, _From, S) -> {reply, ok, S + 1};
handle_call(put, _From, S) -> _ = dreamvm_grain:put_state(S + 1), {reply, ok};
handle_call(persist, _From, S) -> _ = dreamvm_grain:persist(S + 1), {reply, ok};
handle_call(undo, _From, S) -> ok = dreamvm_grain:put_state(S + 1), error(refused).
merge(Main, Branch, _Meta) -> {ok, Main + Branch}.

run() ->
    ok = dreamvm_grain:register_type(state_rev_probe, #{
        durability => snapshot,
        partition => availability
    }),
    0 = ask(get),
    ok.

ask(Request) -> dreamvm_grain:call({state_rev_probe, <<"k">>}, Request).
"#;

    fn resident(host: &GrainHost) -> Arc<BeamGrainActor> {
        let key = GrainKey::from_static("state_rev_probe", "k");
        match host.slots.lookup_resident(&key) {
            Some((_, ResidentHandle::Beam(actor))) => actor,
            _ => panic!("the grain is resident"),
        }
    }

    fn ask(vm: &mut VmIsolate, request: &'static str) -> Term {
        let request = Term::Atom(erly_symbols::Atom::known(request));
        match vm.run_scheduled_etf("state_rev_probe", "ask", &[request]) {
            Ok(ExecOutcome::Value(reply)) => reply,
            other => panic!("ask/1 returned {other:?}"),
        }
    }

    /// An activation that runs out of state revisions fails the turn and stops, so two
    /// states never share a revision. The next activation starts from the stored state.
    #[test]
    fn an_activation_out_of_state_revisions_stops() {
        let mut vm = super::test_vm::boot_probe("state_rev_probe", PROBE);
        let host = GrainHost::get_or_init_for_atoms(vm.atoms());
        // The failing turn's own write takes the last revision, and undoing it needs another.
        for (request, rev) in [
            ("return", u64::MAX),
            ("put", u64::MAX),
            ("persist", u64::MAX),
            ("undo", u64::MAX - 1),
        ] {
            let actor = resident(&host);
            actor.cell.lock().expect("cell").state_rev = rev;
            let failed = ask(&mut vm, request);
            assert!(
                matches!(&failed, Term::Tuple(items) if matches!(&items[0], Term::Atom(a) if a.as_str() == "error")),
                "{request}: {failed:?}"
            );
            assert_eq!(ask(&mut vm, "get"), Term::SmallInteger(0), "{request}");
            assert!(!Arc::ptr_eq(&actor, &resident(&host)), "{request}");
        }

        // So does one that cannot put its main state back after a branch turn.
        let actor = resident(&host);
        {
            let mut cell = actor.cell.lock().expect("cell");
            cell.state_rev = u64::MAX;
            cell.main_aside = Some((BranchId(9), cell.state.clone()));
            assert!(cell.restore_main_state().is_err());
            assert!(cell.main_aside.is_some(), "nothing changed");
        }
        assert!(matches!(ask(&mut vm, "get"), Term::Tuple(_)), "an error");
        assert_eq!(ask(&mut vm, "get"), Term::SmallInteger(0));
        assert!(!Arc::ptr_eq(&actor, &resident(&host)));
    }

    /// A live merge that no revision is left for changes no storage.
    #[cfg(feature = "tokio")]
    #[test]
    fn a_merge_without_a_state_revision_keeps_the_branch() {
        let mut vm = super::test_vm::boot_probe("state_rev_probe", PROBE);
        let host = GrainHost::get_or_init_for_atoms(vm.atoms());
        let key = GrainKey::from_static("state_rev_probe", "k");
        let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
        host.quorum().set_voters(3, 1);
        assert_eq!(
            ask(&mut vm, "return"),
            Term::Atom(erly_symbols::Atom::known("ok"))
        );
        host.quorum().set_voters(3, 2);
        assert_eq!(ask(&mut vm, "get"), Term::SmallInteger(0), "the main copy");
        let actor = resident(&host);
        actor.cell.lock().expect("cell").state_rev = u64::MAX;
        assert!(rt.block_on(host.reconcile_branches(&key)).is_err());
        assert_eq!(actor.store.list_branches(&key).expect("branches").len(), 1);
        // The next activation merges the branch as it starts.
        assert_eq!(ask(&mut vm, "get"), Term::SmallInteger(1));
        assert_eq!(actor.store.list_branches(&key), Ok(Vec::new()));
    }
}

#[cfg(test)]
mod live_merge_fence_tests {
    use dreamvm_core_actor::grain::{BranchId, BranchMeta, BranchRecord, GrainKey};
    use dreamvm_core_bif::nif_rustler_bridge::DetachedTermSlab;
    use dreamvm_core_heap::region::RegionOwner;
    use dreamvm_core_word::RawWord;

    use super::{MergeFinish, finish_merge};
    use crate::grain_host::GrainHost;

    const PROBE: &str = r#"
-module(fence_merge_probe).
-export([activate/2, handle_call/3, merge/3, run/0]).

activate(_Id, _Restored) -> {ok, 0}.
handle_call(get, _From, S) -> {reply, S}.
merge(Main, Branch, _Meta) -> {ok, Main + Branch}.

run() ->
    ok = dreamvm_grain:register_type(fence_merge_probe, #{
        durability => snapshot,
        partition => availability
    }),
    0 = dreamvm_grain:call({fence_merge_probe, <<"k">>}, get),
    ok.
"#;

    /// A live merge that a fence took after its branches were folded finishes without
    /// committing: the branch stays stored and no merged state is written.
    #[test]
    fn a_live_merge_cancelled_by_a_fence_leaves_storage_untouched() {
        let vm = super::test_vm::boot_probe("fence_merge_probe", PROBE);
        let host = GrainHost::get_or_init_for_atoms(vm.atoms());
        let key = GrainKey::from_static("fence_merge_probe", "k");
        let actor = match host.slots.lookup_resident(&key) {
            Some((_, crate::grain_host::slot_table::ResidentHandle::Beam(a))) => a,
            _ => panic!("running main copy"),
        };
        let branch_id = BranchId(9);
        let branch = BranchRecord {
            branch_id,
            origin_epoch: 0,
            schema: 1,
            snapshot: None,
            journal_entries: Vec::new(),
            meta: BranchMeta {
                branch_id,
                created_epoch_ms: 1,
                node_name: "cut@127.0.0.1".into(),
                creation: 1,
            },
        };
        actor.store.put_branch(&key, &branch).expect("branch");
        {
            // The merge folded the branch; then the fence answered it and took it away.
            let mut cell = actor.cell.lock().expect("cell");
            assert!(cell.ready && cell.live_merge.is_none());
            cell.merging = vec![branch.clone()];
        }

        let (atoms, dir, code_view, nodes) = host.beam.vm_handles().expect("VM handles");
        let mut owner = RegionOwner::with_capacity(8, 0);
        let (slab, _) = owner
            .with_heap_mut(|heap| DetachedTermSlab::from_heap(heap, RawWord::small(7)))
            .expect("heap");
        let finished = finish_merge(
            &host,
            &actor,
            &atoms,
            &dir,
            &nodes,
            &code_view,
            Ok((slab.expect("slab"), vec![branch_id])),
        );
        assert_eq!(finished, MergeFinish::Stop);
        assert_eq!(
            actor.store.list_branches(&key).expect("branches"),
            vec![branch]
        );
        assert!(actor.cell.lock().expect("cell").merging.is_empty());
    }

    #[test]
    fn grain_exit_watch_zero_live_fast_path_and_reattachment() {
        use std::sync::Arc;
        use std::sync::atomic::Ordering;

        let watch = super::GrainExitWatch::default();
        assert_eq!(watch.live.load(Ordering::Relaxed), 0);
        // Zero-live fast path returns immediately without touching `host`.
        watch.on_process_exit(RawWord::pid(1, 0));

        let atoms1 = Arc::new(dreamvm_core_word::AtomTable::with_bootstrap());
        let atoms2 = Arc::new(dreamvm_core_word::AtomTable::with_bootstrap());
        let host1 = GrainHost::get_or_init_for_atoms(&atoms1);
        let host2 = GrainHost::get_or_init_for_atoms(&atoms2);
        watch.attach_host(&host1);
        assert!(Arc::ptr_eq(
            &watch.host.read().expect("read").upgrade().expect("host1"),
            &host1
        ));
        watch.attach_host(&host2);
        assert!(Arc::ptr_eq(
            &watch.host.read().expect("read").upgrade().expect("host2"),
            &host2
        ));
        watch.inc_live();
        assert_eq!(watch.live.load(Ordering::Relaxed), 1);
        watch.dec_live();
        assert_eq!(watch.live.load(Ordering::Relaxed), 0);
    }

    /// A storage call waits for the process that made it: no other process and no other ID
    /// can start it, and the exit of its process frees it.
    #[test]
    fn a_pending_storage_call_belongs_to_its_process() {
        use std::sync::Arc;
        use std::sync::atomic::Ordering;

        let atoms = Arc::new(dreamvm_core_word::AtomTable::with_bootstrap());
        let host = GrainHost::get_or_init_for_atoms(&atoms);
        let watch = Arc::new(super::GrainExitWatch::default());
        watch.attach_host(&host);
        *host.beam.exit_watch.lock().expect("watch") = Some(Arc::clone(&watch));
        let (owner, other) = (RawWord::pid(1, 0), RawWord::pid(2, 0));
        let held = Arc::new(());
        let job = Arc::clone(&held);
        let start = Box::new(move || {
            drop(job);
            crate::oneshot::channel().1
        });
        let io = super::PendingIo { id: 7, start };
        assert!(host.beam.put_pending_io(owner, io).is_none());

        assert!(host.beam.has_pending_io(owner, 7));
        for (pid, id) in [(other, 7), (owner, 8)] {
            assert!(!host.beam.has_pending_io(pid, id));
            assert!(host.beam.take_pending_io(pid, Some(id)).is_none());
        }
        watch.on_process_exit(other);
        assert_eq!(Arc::strong_count(&held), 2);
        watch.on_process_exit(owner);
        assert_eq!(Arc::strong_count(&held), 1);
        assert_eq!(watch.live.load(Ordering::Relaxed), 0);
    }

    /// The exit of an ordinary process frees the storage call it never started, though no
    /// grain process has ever started in its VM.
    #[test]
    fn a_process_exit_frees_its_storage_call_before_any_grain_starts() {
        use std::sync::Arc;
        use std::sync::atomic::Ordering;

        use dreamvm_core_bif::RegionOwnerBifExt;
        use dreamvm_core_bif::registry::{CoreBifEnv, fallback_ets_registry};

        let vm = crate::core_vm::VmIsolate::new();
        let host = GrainHost::get_or_init_for_atoms(vm.atoms());
        let caller = RawWord::pid(1, 0);
        let held = Arc::new(());
        let job = Arc::clone(&held);
        dreamvm_core_heap::RegionOwner::with_capacity(64, 0)
            .with_bif_ctx(|ctx| {
                ctx.can_suspend_reentrant = true;
                let ets = fallback_ets_registry();
                let mut env = CoreBifEnv::with_defaults(ctx, caller, vm.atoms(), ets);
                let _ = super::suspend_for_io(&mut env, &host, move |_| drop(job));
            })
            .expect("context");
        assert_eq!(Arc::strong_count(&held), 2, "the call waits to start");

        let watch = super::exit_watch_for_atoms(vm.atoms()).expect("the VM's watch");
        watch.on_process_exit(caller);
        assert_eq!(Arc::strong_count(&held), 1);
        assert_eq!(watch.live.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn beam_call_chain_128_bit_ids_never_collide_on_low_59_bits() {
        use crate::grain_host::{GrainEnvelope, ReplyResponder};
        use dreamvm_core_actor::grain::ChainId;
        use erly_symbols::Atom;
        use std::time::Duration;

        // Two distinct 128-bit ChainIds with IDENTICAL low 64 bits (and therefore identical low
        // 59 bits) must NOT collide under `ReentrancyPolicy::CallChain`.
        let chain_a = ChainId((1_u128 << 64) | 7);
        let chain_b = ChainId((2_u128 << 64) | 7);
        assert_ne!(
            chain_a.as_u128().to_le_bytes(),
            chain_b.as_u128().to_le_bytes()
        );

        let source = r#"
-module(chain128_probe).
-behaviour(dreamvm_grain).
-export([activate/2, handle_call/3, run/0]).

activate(_Id, _Restored) -> {ok, 0}.

handle_call({hold_then_done, DelayMs}, _From, S) ->
    ok = dreamvm_grain:call({chain128_partner, <<"p">>}, {sleep, DelayMs}),
    {reply, {first_done, S}, S + 1};
handle_call(ping, _From, S) ->
    {reply, {ping_seen, S}, S}.

run() ->
    ok = dreamvm_grain:register_type(chain128_probe, #{
        durability => none,
        reentrancy => call_chain
    }),
    ok.
"#;
        let partner = r#"
-module(chain128_partner).
-behaviour(dreamvm_grain).
-export([activate/2, handle_call/3, run/0]).

activate(_Id, _Restored) -> {ok, 0}.
handle_call({sleep, Ms}, _From, S) ->
    receive after Ms -> ok end,
    {reply, ok, S}.

run() ->
    ok = dreamvm_grain:register_type(chain128_partner, #{durability => none}),
    ok.
"#;
        let mut vm = super::test_vm::boot_probe("chain128_probe", source);
        let tmp = tempfile::tempdir().expect("tempdir");
        let p_erl = tmp.path().join("chain128_partner.erl");
        std::fs::write(&p_erl, partner).expect("write partner");
        let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
        let erlc = otp.executable("erlc").expect("erlc");
        let out = dreamvm_test_toolchain::output_bounded(
            std::process::Command::new(&erlc)
                .arg("-o")
                .arg(tmp.path())
                .arg(&p_erl),
            Duration::from_secs(15),
        );
        assert!(
            out.status.success(),
            "erlc partner failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let p_beam = tmp.path().join("chain128_partner.beam");
        vm.load_file(&p_beam).expect("load partner");
        let _ = vm.run_scheduled_etf("chain128_partner", "run", &[]);

        let host = GrainHost::get_or_init_for_atoms(vm.atoms());
        let key = GrainKey::from_static("chain128_probe", "k");
        let actor = host.resolve_or_activate_beam(&key).expect("activate");

        let hold_etf = erly_etf::encode_with_prefix(&erly_etf::Term::Tuple(vec![
            erly_etf::Term::Atom(Atom::known("hold_then_done")),
            erly_etf::Term::SmallInteger(80),
        ]));
        let ping_etf = erly_etf::encode_with_prefix(&erly_etf::Term::Atom(Atom::known("ping")));

        let (tx1, rx1) = std::sync::mpsc::channel();
        let r1 = ReplyResponder::from_callback(move |res| {
            let _ = tx1.send(res);
        });
        host.enqueue_envelope_to_beam_actor(
            &actor,
            GrainEnvelope::Call {
                chain_id: chain_a,
                request_id: None,
                payload: hold_etf,
                reply: r1,
            },
        );
        std::thread::sleep(Duration::from_millis(20));

        // Send `ping` under `chain_b` (distinct top 64 bits, IDENTICAL low 64 bits).
        // Because 128-bit binary equality does not collide, `ping` MUST wait until `chain_a`
        // finishes (observing state `1`, NOT reentering at state `0`!).
        let (tx2, rx2) = std::sync::mpsc::channel();
        let r2 = ReplyResponder::from_callback(move |res| {
            let _ = tx2.send(res);
        });
        host.enqueue_envelope_to_beam_actor(
            &actor,
            GrainEnvelope::Call {
                chain_id: chain_b,
                request_id: None,
                payload: ping_etf,
                reply: r2,
            },
        );

        let out1 = rx1
            .recv_timeout(Duration::from_secs(3))
            .expect("first reply")
            .expect("first ok");
        let out2 = rx2
            .recv_timeout(Duration::from_secs(3))
            .expect("second reply")
            .expect("second ok");
        let t1 = erly_etf::decode_with_prefix(&out1).expect("decode t1");
        let t2 = erly_etf::decode_with_prefix(&out2).expect("decode t2");
        assert_eq!(
            t1,
            erly_etf::Term::Tuple(vec![
                erly_etf::Term::Atom(Atom::known("first_done")),
                erly_etf::Term::SmallInteger(0),
            ])
        );
        assert_eq!(
            t2,
            erly_etf::Term::Tuple(vec![
                erly_etf::Term::Atom(Atom::known("ping_seen")),
                erly_etf::Term::SmallInteger(1),
            ]),
            "chain_b must NOT collide with chain_a and reenter while state is still 0"
        );
    }
}

#[cfg(test)]
mod awaited_call_tests {
    use std::sync::Arc;

    use dreamvm_core_actor::grain::GrainError;
    use dreamvm_core_word::AtomTable;

    use super::{CallerWait, PendingCallCancel};
    use crate::grain_host::{GrainHost, ReplyResponder, wait_sync_reply_for};

    /// A worker thread waiting without a deadline for a synchronous grain's reply is released
    /// when the caller gives up, and when the host shuts down.
    #[test]
    fn an_endless_wait_ends_with_its_caller_or_the_host() {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let host = GrainHost::get_or_init_for_atoms(&atoms);
        for shutdown in [false, true] {
            let (reply, slot) = ReplyResponder::new_sync();
            let wait = Arc::new(CallerWait::default());
            host.beam.register_cancel_token(
                9,
                0,
                PendingCallCancel {
                    wait: Arc::clone(&wait),
                    caller_pid: 0,
                    awaited: Some(reply),
                    passivation: None,
                    #[cfg(feature = "tokio")]
                    abort_handle: None,
                },
            );
            let waiting = std::thread::spawn(move || wait_sync_reply_for(&slot, None));
            let released = if shutdown {
                host.beam.release_awaited_calls();
                GrainError::GrainNotFound
            } else {
                host.beam.cancel_call_token(&host, 9);
                GrainError::CallTimedOut
            };
            assert_eq!(waiting.join().expect("join"), Err(released));
            assert_eq!(wait.is_cancelled(), !shutdown);
        }
    }

    #[test]
    fn no_reply_is_sent_once_its_caller_gave_up() {
        use std::{sync::mpsc, time::Duration};

        let atoms = Arc::new(AtomTable::with_bootstrap());
        let host = GrainHost::get_or_init_for_atoms(&atoms);
        let wait = Arc::new(CallerWait::default());
        host.beam.register_cancel_token(
            9,
            0,
            PendingCallCancel {
                wait: Arc::clone(&wait),
                caller_pid: 0,
                awaited: None,
                passivation: None,
                #[cfg(feature = "tokio")]
                abort_handle: None,
            },
        );
        let (cancel_started, started) = mpsc::channel();
        let (cancel_done, done) = mpsc::channel();
        std::thread::scope(|scope| {
            wait.deliver(|| {
                scope.spawn(|| {
                    cancel_started.send(()).expect("receiver");
                    host.beam.cancel_call_token(&host, 9);
                    cancel_done.send(()).expect("receiver");
                });
                started
                    .recv_timeout(Duration::from_secs(2))
                    .expect("cancel started");
                assert_eq!(
                    done.recv_timeout(Duration::from_millis(50)),
                    Err(mpsc::RecvTimeoutError::Timeout),
                    "cancel waits until the in-progress send finishes",
                );
            });
            done.recv_timeout(Duration::from_secs(2))
                .expect("cancel finished");
        });
        wait.deliver(|| panic!("send already finished"));

        let cancelled = CallerWait::default();
        std::thread::scope(|scope| {
            scope.spawn(|| cancelled.cancel()).join().expect("cancel");
            cancelled.deliver(|| panic!("the caller already gave up"));
        });
    }
}

#[cfg(test)]
mod rewrite_commit_tests {
    use dreamvm_core_actor::grain::{FaultOp, InMemoryGrainStore};

    use super::*;

    /// A converted grain is stored only while the registration its page was loaded for is
    /// the current one, which the commit checks as it writes.
    #[test]
    fn a_rewrite_commit_checks_the_registration() {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let host = GrainHost::get_or_init_for_atoms(&atoms);
        let store = Arc::new(InMemoryGrainStore::new());
        let key = GrainKey::from_static("rewritten", "k");
        let register = |registration| {
            let beam_type = BeamGrainType {
                module_name: "rewritten".into(),
                options: GrainOptions::single(),
                store: store.clone(),
                registration,
                runs_as: registration,
            };
            let mut types = host.beam.types.write().expect("types");
            types.insert(key.grain_type.clone(), beam_type.clone());
            beam_type
        };
        let epoch = store.fence_bump_and_load(&key, 1).expect("fence").epoch;
        let snapshot = SnapshotRecord {
            epoch,
            last_turn_seq: 0,
            schema: 1,
            payload_kind: SnapshotPayloadKind::PortableEtf,
            bytes: REPLY_OK_ETF.to_vec(),
            dedup_entries: Vec::new(),
        };
        let commit = |beam_type: &BeamGrainType| {
            commit_rewrite(&host, beam_type, &key, epoch, Some(&snapshot), &[])
        };

        let loaded_for = register(1);
        let current = register(2);
        assert_eq!(commit(&loaded_for), Err(registered_again()));
        assert_eq!(store.has_state(&key), Ok(false));
        assert_eq!(commit(&current), Ok(()));
        assert_eq!(store.has_state(&key), Ok(true));
    }

    /// A registration that starts while a rewrite stores a grain waits until it is stored.
    #[test]
    fn a_registration_waits_for_the_rewrite_commit_in_progress() {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let host = GrainHost::get_or_init_for_atoms(&atoms);
        let store = grain_support::HookedStore::new(InMemoryGrainStore::new());
        let key = GrainKey::from_static("rewritten", "k");
        let beam_type = |registration| BeamGrainType {
            module_name: "rewritten".into(),
            options: GrainOptions::single(),
            store: store.clone(),
            registration,
            runs_as: registration,
        };
        let registration = |host: &GrainHost, key: &GrainKey| {
            let current = host.beam.get_type(&key.grain_type);
            current.map(|current| current.registration)
        };
        let loaded_for = beam_type(1);
        publish_beam_type(&host, key.grain_type.clone(), loaded_for.clone()).expect("register");
        let epoch = store.fence_bump_and_load(&key, 1).expect("fence").epoch;

        let replacement = Mutex::new(Some(beam_type(2)));
        let (during_tx, during) = std::sync::mpsc::channel();
        store.hook({
            let (host, key) = (Arc::clone(&host), key.clone());
            move |call| {
                if !call.is(
                    grain_support::At::Before,
                    FaultOp::ReplaceSnapshotAndJournal,
                ) {
                    return Ok(());
                }
                let replacement = replacement.lock().expect("replacement").take();
                let (grain_type, to) = (key.grain_type.clone(), Arc::clone(&host));
                let registering = std::thread::spawn(move || {
                    publish_beam_type(&to, grain_type, replacement.expect("one commit"))
                        .map(|replaced| replaced.map(|replaced| replaced.registration))
                });
                // Time for the registration to land if nothing holds it back.
                std::thread::sleep(Duration::from_millis(100));
                let _ = during_tx.send((registering, registration(&host, &key)));
                Ok(())
            }
        });
        let committed = commit_rewrite(&host, &loaded_for, &key, epoch, None, &[]);
        store.unhook();
        let (registering, seen) = during.recv().expect("the commit reached the store");
        assert_eq!(committed, Ok(()));
        assert_eq!(seen, Some(1));
        assert_eq!(registering.join().expect("join"), Ok(Some(1)));
        assert_eq!(registration(&host, &key), Some(2));
    }
}

#[cfg(test)]
#[allow(dead_code)]
#[path = "../tests/grain_support/mod.rs"]
mod grain_support;

#[cfg(test)]
mod reminder_ack_tests {
    use std::panic::{AssertUnwindSafe, catch_unwind};

    use dreamvm_core_actor::grain::{FaultOp, InMemoryGrainStore};

    use super::*;

    const PROBE: &str = r#"
-module(ack_probe).
-export([activate/2, handle_call/3, run/0, start/0]).

activate(_Id, _Restored) -> {ok, 0}.
handle_call(get, _From, S) -> {reply, S}.

run() -> ok.

start() ->
    ok = dreamvm_grain:register_type(ack_probe, #{durability => snapshot}),
    dreamvm_grain:call({ack_probe, <<"k">>}, get).
"#;

    /// When the store panics during an acknowledgement, the activation stops before the
    /// reminder's delivery hears, so a retry never reaches the stopping activation.
    #[test]
    fn a_panicking_acknowledgement_stops_the_activation_first() {
        let mut vm = test_vm::boot_probe("ack_probe", PROBE);
        let host = GrainHost::get_or_init_for_atoms(vm.atoms());
        let store = grain_support::HookedStore::new(InMemoryGrainStore::new());
        host.set_default_store(store.clone());
        vm.run_scheduled_etf("ack_probe", "start", &[])
            .expect("start");
        let key = GrainKey::from_static("ack_probe", "k");
        let Some((epoch, ResidentHandle::Beam(actor))) = host.slots.lookup_resident(&key) else {
            panic!("running grain");
        };
        host.register_reminder(
            store.as_ref(),
            key,
            actor.options,
            epoch,
            grain_support::one_shot(1, 10),
        )
        .expect("reminder");
        let (due, _) = host.reminders.lock().expect("reminders").poll_due(10);
        store.hook(|call| {
            assert!(call.op != FaultOp::AckReminder, "the store fails");
            Ok(())
        });

        let (heard_tx, heard) = std::sync::mpsc::channel();
        let owner = Arc::clone(&actor);
        let delivery = ReplyResponder::from_callback(move |result| {
            let _ = heard_tx.send((result.is_err(), owner.owns_grain()));
        });
        lock(&actor.cell).storing.ack = Some(delivery);
        let mut answer = TurnAnswer {
            host: Arc::clone(&host),
            actor,
            dedup_key: None,
            reminder: Some((ReminderId(1), due[0].lease)),
            settled: false,
        };
        let (atoms, dir, _, nodes) = host.beam.vm_handles().expect("VM handles");
        let acked = catch_unwind(AssertUnwindSafe(move || {
            answer.acknowledge_reminder(&atoms, &dir, &nodes)
        }));
        assert!(acked.is_err());
        let heard = heard.try_recv();
        assert_eq!(heard, Ok((true, false)), "failed, after it stopped");
    }
}

#[cfg(test)]
pub(crate) mod passivation_barrier_tests {
    use super::*;
    use crate::core_vm::{ExecOutcome, VmIsolate};

    const PROBE: &str = r#"
-module(grain_barrier_probe).
-export([activate/2, handle_call/3, passivate/1, run/0, zero/0,
         hold/0, release/0, force/0, forever/0, idle/0, await_modes/0, force_pending/0, pending_result/0, ping/0]).
activate(Id, _) -> {ok, Id}.
handle_call(get, _, Id) -> {reply, Id}.
passivate(<<"refuse">>) -> {error, denied};
passivate(Id) -> {ok, Id}.
run() ->
    ok = dreamvm_grain:register_type(?MODULE, #{durability => none, idle_timeout => 0}),
    {ok, already_cold} = dreamvm_grain:await_passivation({?MODULE, <<"cold">>}),
    {ok, already_cold} = dreamvm_grain:await_passivation({?MODULE, <<"cold">>}, infinity),
    ok.
zero() ->
    Key = {?MODULE, <<"wait">>},
    <<"wait">> = dreamvm_grain:call(Key, get, infinity),
    %% Every timed-out caller cancels an actual attached waiter.
    [{error, timeout} = dreamvm_grain:await_passivation(Key, 0) || _ <- lists:seq(1, 1030)],
    ForceKey = {?MODULE, <<"force_zero">>},
    <<"force_zero">> = dreamvm_grain:call(ForceKey, get, infinity),
    {error, timeout} = dreamvm_grain:passivate(ForceKey, 0),
    ok.
hold() ->
    Parent = self(),
    Child = spawn(fun() ->
        Ref = make_ref(),
        {wait, Ref, _} = '__dreamvm_host':'__bif_await_grain_passivation__'({?MODULE, <<"wait">>}, Ref),
        Parent ! {attached, self()},
        receive stop -> ok end
    end),
    receive {attached, Child} -> ok end,
    persistent_term:put({?MODULE, caller}, Child),
    ok.
release() ->
    Child = persistent_term:get({?MODULE, caller}),
    Mon = monitor(process, Child),
    Child ! stop,
    receive {'DOWN', Mon, process, Child, normal} -> ok end.
force() ->
    {ok, {passivated, Epoch}} = dreamvm_grain:passivate({?MODULE, <<"wait">>}, 60000),
    true = Epoch > 0,
    Key = {?MODULE, <<"refuse">>},
    <<"refuse">> = dreamvm_grain:call(Key, get, infinity),
    {error, {handoff_failed, _}} = dreamvm_grain:passivate(Key, infinity),
    <<"refuse">> = dreamvm_grain:call(Key, get, infinity),
    ok.
forever() ->
    Key = {?MODULE, <<"forever">>},
    <<"forever">> = dreamvm_grain:call(Key, get, infinity),
    {ok, {passivated, Epoch}} = dreamvm_grain:passivate(Key, infinity),
    true = Epoch > 0,
    ok.
force_pending() ->
    Parent = self(),
    Child = spawn(fun() ->
        Ref = make_ref(),
        Target = {pending_passivation_sync, <<"k">>},
        {wait, Ref, _} = '__dreamvm_host':'__bif_passivate_grain__'(Target, Ref),
        Parent ! {attached, self()},
        Result = receive {'$dreamvm_grain_reply', Ref, Value} -> Value end,
        receive {collect, To} -> To ! Result end
    end),
    receive {attached, Child} -> ok end,
    persistent_term:put({?MODULE, pending}, Child),
    ok.
pending_result() ->
    persistent_term:get({?MODULE, pending}) ! {collect, self()},
    receive {ok, {passivated, Epoch}} when Epoch > 0 -> ok end.
ping() -> ok.
idle() -> <<"idle">> = dreamvm_grain:call({?MODULE, <<"idle">>}, get), ok.
await_modes() ->
    Key = {?MODULE, <<"await">>},
    <<"await">> = dreamvm_grain:call(Key, get, infinity),
    Parent = self(),
    Waiters = [spawn(fun() ->
        receive go -> ok end,
        Result = case Mode of
            default -> dreamvm_grain:await_passivation(Key);
            _ -> dreamvm_grain:await_passivation(Key, Mode)
        end,
        Parent ! {self(), Result}
    end) || Mode <- [default, 60000, infinity]],
    [begin
        1 = erlang:trace(Waiter, true, [running]),
        Waiter ! go,
        receive
            {trace, Waiter, out, {dreamvm_grain, await_passivation, 2}} -> ok
        after 2000 -> erlang:error(barrier_did_not_attach)
        end
    end || Waiter <- Waiters],
    Result = {ok, {passivated, _}} = dreamvm_grain:passivate(Key, infinity),
    [receive {Waiter, Result} -> ok end || Waiter <- Waiters],
    ok.
"#;

    fn run(vm: &mut VmIsolate, name: &str) {
        let outcome = vm.run_scheduled_etf_bounded(
            "grain_barrier_probe",
            name,
            &[],
            crate::core_vm::EntryBudget {
                max_reductions: 2_000_000,
                max_idle: Duration::from_secs(5),
            },
        );
        assert!(
            matches!(&outcome, Ok(ExecOutcome::Value(erly_etf::Term::Atom(atom))) if atom.as_str() == "ok"),
            "{name}: {outcome:?}"
        );
    }

    #[test]
    fn beam_grain_passivation_barriers_cancel_and_settle() {
        let mut vm = test_vm::boot_probe_with(
            "grain_barrier_probe",
            PROBE,
            crate::core_vm::VmIsolateConfig {
                schedulers: 1,
                multi_threaded: false,
                ..crate::core_vm::VmIsolateConfig::default()
            },
        );
        vm.enable_real_time_clock();
        let host = vm.grain_host();
        let key = GrainKey::from_static("grain_barrier_probe", "wait");
        run(&mut vm, "zero");
        assert_eq!(host.slots.passivation_waiter_count(&key), 0);
        let forced = GrainKey::from_static("grain_barrier_probe", "force_zero");
        assert_eq!(host.slots.passivation_waiter_count(&forced), 0);
        run(&mut vm, "hold");
        assert_eq!(host.slots.passivation_waiter_count(&key), 1);
        run(&mut vm, "release");
        assert_eq!(host.slots.passivation_waiter_count(&key), 0);
        assert!(lock(&host.beam.pending_call_cancels).by_token.is_empty());
        run(&mut vm, "force");
        run(&mut vm, "forever");
        run(&mut vm, "await_modes");
    }

    #[test]
    fn beam_grain_passivation_dispatches_after_sync_activation_off_scheduler() {
        use crate::grain_host::{SyncGrainCtx, SyncGrainSpec};
        use dreamvm_core_actor::grain::InMemoryGrainStore;
        use std::sync::mpsc;

        struct Gates {
            started: AtomicBool,
            activation_entered: mpsc::Sender<()>,
            activation_release: Mutex<mpsc::Receiver<()>>,
            passivation_entered: mpsc::Sender<()>,
            passivation_release: Mutex<mpsc::Receiver<()>>,
        }
        struct PendingSync;
        impl SyncGrainSpec for PendingSync {
            const GRAIN_TYPE: &'static str = "pending_passivation_sync";
            type Key = String;
            type State = ();
            type Call = ();
            type Reply = ();
            type Cast = crate::NoMessage;

            fn initial_state(_: &String) {}

            fn on_activate(ctx: &SyncGrainCtx<Self>, _: bool) -> Result<(), GrainError> {
                let gates = ctx.extension::<Gates>().expect("gates");
                if !gates.started.swap(true, Ordering::AcqRel) {
                    gates.activation_entered.send(()).expect("starting");
                    lock(&gates.activation_release)
                        .recv_timeout(Duration::from_secs(5))
                        .expect("release activation");
                }
                Ok(())
            }

            fn handle_call((): (), _: &SyncGrainCtx<Self>) -> Result<(), GrainError> {
                Ok(())
            }

            fn on_passivate(ctx: &SyncGrainCtx<Self>) -> Result<(), GrainError> {
                let gates = ctx.extension::<Gates>().expect("gates");
                gates.passivation_entered.send(()).expect("passivating");
                lock(&gates.passivation_release)
                    .recv_timeout(Duration::from_secs(5))
                    .expect("release passivation");
                Ok(())
            }
        }

        let mut vm = test_vm::boot_probe("grain_barrier_probe", PROBE);
        let host = vm.grain_host();
        host.register_sync_grain::<PendingSync>(Arc::new(InMemoryGrainStore::new()))
            .expect("register");
        let (activation_entered, activating) = mpsc::channel();
        let (activate, activation_release) = mpsc::channel();
        let (passivation_entered, passivating) = mpsc::channel();
        let (passivate, passivation_release) = mpsc::channel();
        host.insert_extension(Arc::new(Gates {
            started: AtomicBool::new(false),
            activation_entered,
            activation_release: Mutex::new(activation_release),
            passivation_entered,
            passivation_release: Mutex::new(passivation_release),
        }));
        let grain = host.sync_grain::<PendingSync>("k").expect("ref");
        let key = grain.key().clone();
        let initial = {
            let grain = grain.clone();
            std::thread::spawn(move || grain.call_blocking((), Duration::from_secs(5)))
        };
        activating
            .recv_timeout(Duration::from_secs(5))
            .expect("activation entered");
        run(&mut vm, "force_pending");
        assert_eq!(host.slots.passivation_waiter_count(&key), 1);
        activate.send(()).expect("release activation");
        passivating
            .recv_timeout(Duration::from_secs(5))
            .expect("passivation dispatched");
        run(&mut vm, "ping");
        passivate.send(()).expect("release passivation");
        run(&mut vm, "pending_result");
        assert_eq!(host.slots.passivation_waiter_count(&key), 0);
        initial.join().expect("call thread").expect("initial call");
        grain
            .call_blocking((), Duration::from_secs(5))
            .expect("resident");
        run(&mut vm, "force_pending");
        passivating
            .recv_timeout(Duration::from_secs(5))
            .expect("resident passivation entered");
        run(&mut vm, "ping");
        passivate.send(()).expect("release resident passivation");
        run(&mut vm, "pending_result");
        assert_eq!(host.slots.passivation_waiter_count(&key), 0);
        vm.stop();
    }

    #[test]
    fn beam_first_and_rust_first_grain_hosts_share_isolate_extensions() {
        for beam_first in [true, false] {
            let vm = if beam_first {
                test_vm::boot_probe("grain_barrier_probe", PROBE)
            } else {
                VmIsolate::with_config(crate::core_vm::VmIsolateConfig::default())
            };
            vm.insert_extension(31_u32).expect("VM extension");
            let host = vm.grain_host();
            let from_beam = GrainHost::for_atoms(vm.atoms()).expect("BEAM host");
            assert!(Arc::ptr_eq(&host, &from_beam));
            assert_eq!(host.extension::<u32>().as_deref(), Some(&31));
            host.insert_extension(Arc::new(47_u64));
            assert_eq!(vm.extension::<u64>().as_deref(), Some(&47));
            GrainHost::shutdown_standalone_for_atoms(Arc::as_ptr(vm.atoms()), None);
            assert_eq!(vm.extension::<u64>().as_deref(), Some(&47));
            vm.insert_extension(53_u64)
                .expect("VM still owns extensions");
            vm.stop();
            assert!(host.extension::<u64>().is_none());
        }
    }

    #[cfg(feature = "tokio")]
    pub(crate) fn idle_vm() -> VmIsolate {
        let mut vm = test_vm::boot_probe("grain_barrier_probe", PROBE);
        run(&mut vm, "idle");
        vm
    }
}

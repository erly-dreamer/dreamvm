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
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex, PoisonError, RwLock, Weak};
use std::time::Duration;

use dreamvm_bif_macro::bif;
use dreamvm_core_actor::grain::DedupEntry;
use dreamvm_core_actor::grain::{
    ActivationMode, BranchId, BranchRecord, ChainId, DEFAULT_DEDUP_CAPACITY, DEFAULT_DRAIN_WINDOW,
    DEFAULT_LEASE_TTL, DEFAULT_MAX_CONCURRENT_ACTIVATIONS, DedupAdmission, DedupKey,
    DurabilityMode, ForwardingBuffer, FsWalGrainStore, GrainEpoch, GrainError, GrainKey,
    GrainOptions, GrainStorageAdapter, InFlightDedup, JournalFilter, JournalRecord,
    JournalReplayCursor, JournalTurnKind, LoadedGrainRecord, PartitionPolicy, ReconcileRefusal,
    ReentrancyPolicy, ReminderId, ReminderRecord, ReminderSchedule, ReplayTurn, RequestDedupRing,
    RequestId, SnapshotPayloadKind, SnapshotRecord, StorageError, build_snapshot_record,
    checked_effect_ordinal, filter_should_journal,
};
use dreamvm_core_actor::{
    DetachedTerm, PendingSpawn, PidSlotDirectory, SignalEnvelope, SpawnMemOpts, SpawnTarget,
};
use dreamvm_core_bif::nif_rustler_bridge::DetachedTermSlab;
use dreamvm_core_bif::registry::CoreBifEnv;
use dreamvm_core_bif::{BifErr, BifRet, BifVal};
use dreamvm_core_code::CodeServer;
use dreamvm_core_exec::CodeServerView;
use dreamvm_core_heap::etf_wire::{
    EtfDecodeOpts, EtfEncodeOpts, VmIdentity, decode_etf_v131_to_heap, encode_etf_v131,
};
use dreamvm_core_heap::grain_snap::{
    DREAM_GRAIN_SNAP_MAGIC, GrainSnapError, GrainSnapPackMode, SnapLane, pack_grain_snapshot_v1,
    restore_grain_snapshot_v1,
};
use dreamvm_core_heap::region::{RegionOwner, TurnRead};
use dreamvm_core_word::{AtomTable, NodeIdentityTable, RawWord};
use erly_symbols::Atom;
#[cfg(all(feature = "cluster", feature = "tokio"))]
use erly_symbols::NodeName;
use sha2::{Digest as _, Sha256};

use crate::grain_host::kernel::should_auto_compact_journal;
use crate::grain_host::slot_table::{
    CachePadded, ResidentHandle, SLOT_SHARDS, SlotProbe, SlotWaiter,
};
use crate::grain_host::{
    GrainEnvelope, GrainHost, GrainKind, HotGrainSnapshot, LocalTurnMode, ReminderDelivery,
    ReminderDispatch, ReplyResponder, WorkerPool, activation_turn_mode, current_epoch_ms,
    current_monotonic_ms, defer_failed_snapshot, encode_grain_bytes, is_fence_error,
    mint_128_token, wait_sync_slot,
};

/// The first bytes of a grain ID that holds the ETF encoding of an Erlang ID: a zero tag
/// followed by the ETF version byte. A non-binary ID is stored this way, and so is a binary
/// ID that starts with these bytes, so a stored ID decodes back to the term it came from.
const ENCODED_ID_PREFIX: [u8; 2] = [0x00, 131];
const DEFAULT_CALL_TIMEOUT_MS: u64 = 5_000;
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
    pub exit_watch: Arc<GrainExitWatch>,
    pub grain_host_load_mu: Arc<Mutex<Option<Weak<CodeServer>>>>,
}

/// The grain host that a VM's process exits report to.
///
/// When `live_grains == 0`, `on_process_exit` returns immediately after one relaxed atomic
/// load without touching any lock (zero exit-path tax on non-grain workloads). Uses `RwLock`
/// so recreating a `GrainHost` on the same `AtomTable` re-attaches cleanly.
#[derive(Default)]
pub(crate) struct GrainExitWatch {
    live_grains: AtomicUsize,
    host: RwLock<Weak<GrainHost>>,
}

impl GrainExitWatch {
    pub(crate) fn attach_host(&self, host: &Arc<GrainHost>) {
        *self.host.write().unwrap_or_else(PoisonError::into_inner) = Arc::downgrade(host);
    }

    pub(crate) fn inc_live(&self) {
        self.live_grains.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn dec_live(&self) {
        let _ = self
            .live_grains
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |cur| {
                Some(cur.saturating_sub(1))
            });
    }

    pub(crate) fn sub_live(&self, count: usize) {
        let _ = self
            .live_grains
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |cur| {
                Some(cur.saturating_sub(count))
            });
    }

    /// The VM's process `pid` has exited: retire the grain activation it ran, if any, so
    /// the mail it never ran is answered now.
    pub(crate) fn on_process_exit(&self, pid: RawWord) {
        if self.live_grains.load(Ordering::Relaxed) == 0 {
            return;
        }
        let host_opt = self
            .host
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .upgrade();
        if let Some(host) = host_opt
            && let Some(actor) = host.beam.actor_for_pid(pid)
        {
            host.retire_exited_beam_actor(&actor);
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
) -> Arc<GrainExitWatch> {
    let exit_watch = Arc::new(GrainExitWatch::default());
    let key = core::ptr::from_ref(atoms.as_ref()) as usize;
    let mut map = BEAM_VM_ATTACHMENTS
        .write()
        .unwrap_or_else(PoisonError::into_inner);
    map.retain(|_, v| v.atoms.strong_count() > 0 && v.dir.strong_count() > 0);
    map.insert(
        key,
        BeamVmAttachment {
            atoms: Arc::downgrade(atoms),
            dir: Arc::downgrade(dir),
            code_view,
            nodes: Arc::downgrade(nodes),
            exit_watch: Arc::clone(&exit_watch),
            grain_host_load_mu: Arc::new(Mutex::new(None)),
        },
    );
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
    Some((
        entry.atoms.upgrade()?,
        entry.dir.upgrade()?,
        entry.code_view.clone(),
        entry.nodes.upgrade()?,
    ))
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
}

enum PendingCaller {
    Beam {
        caller_pid: RawWord,
        reply_ref: Arc<DetachedTermSlab>,
        cancelled: Arc<AtomicBool>,
        cancel_token: u64,
    },
    Host(ReplyResponder),
}

impl PendingCaller {
    /// Whether the caller stopped waiting, so nobody would read the reply.
    fn is_cancelled(&self) -> bool {
        match self {
            Self::Beam { cancelled, .. } => cancelled.load(Ordering::Acquire),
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
                cancelled,
                cancel_token,
            } => {
                host.beam.remove_cancel_token(cancel_token);
                if cancelled.load(Ordering::Acquire) {
                    return;
                }
                let _ = deliver_reply_to_beam_caller(
                    host, atoms, dir, nodes, caller_pid, &reply_ref, &res,
                );
            }
        }
    }
}

struct PendingCallCancel {
    cancelled: Arc<AtomicBool>,
    #[cfg(feature = "tokio")]
    abort_handle: Option<tokio::task::AbortHandle>,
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
    /// The main copy's state and its revision before the merge, restored if it fails.
    main_state: Option<Arc<DetachedTermSlab>>,
    main_rev: u64,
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
        if self.effect_depth > 0 {
            return ReplayStep::Live;
        }
        let replay = if self.in_branch_replay {
            TurnReplay::Committed
        } else {
            self.turn_stack
                .last()
                .map_or(TurnReplay::Live, |f| f.replay)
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

    /// Put a main copy's own state back in place of its branch state.
    fn restore_main_state(&mut self) {
        if let Some((_, main)) = self.main_aside.take() {
            self.state = main;
            self.state_rev = self.state_rev.saturating_add(1);
        }
    }

    /// Replace the state from inside the running turn (`put_state/1`, `persist/1`).
    fn write_turn_state(&mut self, slab: Arc<DetachedTermSlab>) {
        self.state = Some(slab);
        self.state_rev = self.state_rev.saturating_add(1);
        let rev = self.state_rev;
        if let Some(top) = self.turn_stack.last_mut() {
            top.observed_rev = rev;
            top.own_writes += 1;
        }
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
    /// since, the changes cannot be told apart and stay.
    fn undo_failed_turn(&mut self, frame: &BeamTurnFrame) {
        if frame.own_writes > 0 && self.state_rev == frame.undo_rev + frame.own_writes {
            self.state = frame.undo_state.clone();
            self.state_rev = self.state_rev.saturating_add(1);
        }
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

struct BeamActorCell {
    state: Option<Arc<DetachedTermSlab>>,
    state_rev: u64,
    /// A main copy's state while its node is in the minority, with the branch whose state
    /// its turns run on in `state`.
    main_aside: Option<(BranchId, Option<Arc<DetachedTermSlab>>)>,
    turn_stack: Vec<BeamTurnFrame>,
    replay_effects: Vec<Vec<u8>>,
    replay_idx: usize,
    in_branch_replay: bool,
    /// Journal sequence of the turn that is replaying.
    replay_turn_seq: u64,
    /// The first replayed turn whose effects differ from the ones it recorded.
    replay_diverged: Option<u64>,
    /// How many `effect/2` funs are running. The outermost effect is one journal boundary:
    /// the effects its fun performs run live and are neither journaled nor replayed.
    effect_depth: u32,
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
    cursor: Mutex<JournalReplayCursor>,
    dedup_ring: Mutex<RequestDedupRing>,
    in_flight_dedup: Mutex<InFlightDedup<PendingCaller>>,
    deactivate_requested: AtomicBool,
    /// Set when a healed branch retires: every committed turn asks to passivate until one
    /// finds no accepted work left.
    retiring: AtomicBool,
    /// Set when the snapshot a committed turn asked for failed: the next commit writes it.
    snapshot_retry: AtomicBool,
    journal_records_since_snapshot: AtomicUsize,
    zombie_killed: AtomicBool,
    turns_completed: AtomicU64,
    last_active_mono_ms: AtomicU64,
}

impl BeamGrainActor {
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

    /// Whether this activation runs turns itself right now: it owns its grain and is not
    /// frozen for a passivation that may hand its mail on.
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    pub(crate) fn runs_turns_now(&self) -> bool {
        if self.zombie_killed.load(Ordering::Acquire) {
            return false;
        }
        let cell = self.cell.lock().unwrap_or_else(PoisonError::into_inner);
        cell.stopped_with.is_none() && cell.forwarding.is_active()
    }
}

type BeamWorkerPoolEntry = WorkerPool<Arc<BeamGrainActor>>;
type BeamActorPidShard = CachePadded<Mutex<HashMap<u64, Arc<BeamGrainActor>>>>;

#[inline]
fn pid_shard_idx(pid_raw: u64) -> usize {
    ((pid_raw.wrapping_mul(0x9E37_79B9_7F4A_7C15)) >> 58) as usize & (SLOT_SHARDS - 1)
}

pub(crate) struct BeamGrainState {
    atoms_weak: Mutex<Option<Weak<AtomTable>>>,
    exit_watch: Mutex<Option<Arc<GrainExitWatch>>>,
    pub(crate) types: Mutex<HashMap<Atom, BeamGrainType>>,
    filesystem_stores: Mutex<HashMap<PathBuf, Weak<FsWalGrainStore>>>,
    worker_pools: Mutex<HashMap<GrainKey, BeamWorkerPoolEntry>>,
    actors_by_pid: Box<[BeamActorPidShard; SLOT_SHARDS]>,
    live_beam_grain_pids: AtomicUsize,
    actors_by_token: Mutex<HashMap<u64, Arc<BeamGrainActor>>>,
    pending_call_cancels: Mutex<HashMap<u64, PendingCallCancel>>,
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
            types: Mutex::new(HashMap::new()),
            filesystem_stores: Mutex::new(HashMap::new()),
            worker_pools: Mutex::new(HashMap::new()),
            actors_by_pid,
            live_beam_grain_pids: AtomicUsize::new(0),
            actors_by_token: Mutex::new(HashMap::new()),
            pending_call_cancels: Mutex::new(HashMap::new()),
        }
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
            if let Some(watch) = self
                .exit_watch
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .as_ref()
            {
                watch.inc_live();
            }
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
            if let Some(watch) = self
                .exit_watch
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .as_ref()
            {
                watch.dec_live();
            }
        }
        removed
    }

    fn clear_all_actor_pids(&self) -> Vec<RawWord> {
        let mut pids = Vec::new();
        for stripe in self.actors_by_pid.iter() {
            let mut map = stripe.0.lock().unwrap_or_else(PoisonError::into_inner);
            pids.extend(map.keys().map(|&raw| RawWord(raw)));
            map.clear();
        }
        let count = pids.len();
        if count > 0 {
            let _ =
                self.live_beam_grain_pids
                    .try_update(Ordering::Relaxed, Ordering::Relaxed, |c| {
                        Some(c.saturating_sub(count))
                    });
            if let Some(watch) = self
                .exit_watch
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .as_ref()
            {
                watch.sub_live(count);
            }
        }
        pids
    }

    fn register_cancel_token(&self, token: u64, entry: PendingCallCancel) {
        self.pending_call_cancels
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(token, entry);
    }

    fn cancel_call_token(&self, token: u64) {
        if let Some(entry) = self
            .pending_call_cancels
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&token)
        {
            entry.cancelled.store(true, Ordering::Release);
            #[cfg(feature = "tokio")]
            if let Some(handle) = entry.abort_handle {
                handle.abort();
            }
        }
    }

    fn remove_cancel_token(&self, token: u64) {
        if token != 0 {
            self.pending_call_cancels
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&token);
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
                return Err(GrainError::HandoffFailed(
                    "the evicted BEAM grain process did not exit".into(),
                ));
            }
            std::thread::sleep(Duration::from_micros(250));
        }
        Ok(())
    }

    /// Best-effort passivates each resident BEAM grain within the remaining
    /// `timeout` (a passivation error does not stop shutdown), sends
    /// `evict_zombie` to its actor processes, then observes them all against
    /// one shared `50 ms` window before killing any actor still alive, so
    /// shutdown can outlast `timeout` by up to that observation window.
    pub(crate) fn shutdown_all_actors(
        &self,
        host: &Arc<GrainHost>,
        core: &crate::core_host::homes::CoreNode,
        graceful: bool,
        timeout: Duration,
    ) {
        let deadline = std::time::Instant::now() + timeout;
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
                let rem = deadline
                    .saturating_duration_since(std::time::Instant::now())
                    .min(Duration::from_millis(500));
                if !rem.is_zero() {
                    let _ = host.passivate_grain_blocking(&key, rem);
                }
            }
        }
        let mut pids: Vec<RawWord> = self.clear_all_actor_pids();
        for (_, pool) in self
            .worker_pools
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .drain()
        {
            for w in pool.workers {
                pids.push(w.pid);
            }
        }
        self.actors_by_token
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();

        if let Some((atoms, dir, _, _)) = self.vm_handles() {
            for pid in &pids {
                if dir.is_alive(*pid) {
                    let evict =
                        DetachedTerm::immediate(RawWord::atom(atoms.intern("evict_zombie")));
                    send_ctrl_to_actor(&atoms, &dir, *pid, evict);
                }
            }
        }
        let grace = std::time::Instant::now() + Duration::from_millis(50);
        for pid in &pids {
            while core.is_alive_raw(*pid) && std::time::Instant::now() < grace {
                std::thread::sleep(Duration::from_micros(250));
            }
            if core.is_alive_raw(*pid) {
                let _ = core.exit_raw(*pid, "kill");
            }
        }
    }

    pub(crate) fn clear_all_registrations(&self) {
        self.worker_pools
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        let _ = self.clear_all_actor_pids();
        self.actors_by_token
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        self.pending_call_cancels
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        self.types
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        self.filesystem_stores
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }

    pub(crate) fn get_type(&self, grain_type: &Atom) -> Option<BeamGrainType> {
        self.types
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(grain_type)
            .cloned()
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
        self.types
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }

    #[cfg(all(feature = "cluster", feature = "tokio"))]
    pub(crate) fn registered_type_stores(&self) -> Vec<(Atom, Arc<dyn GrainStorageAdapter>)> {
        self.types
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|(gt, t)| (gt.clone(), Arc::clone(&t.store)))
            .collect()
    }

    #[cfg(all(feature = "cluster", feature = "tokio"))]
    pub(crate) fn min_lease_ttl(&self) -> Option<Duration> {
        let map = self.types.lock().unwrap_or_else(PoisonError::into_inner);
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

    fn unregister_actor(&self, host: &GrainHost, actor: &BeamGrainActor) {
        let _ = self.remove_actor_pid(actor.pid);
        self.actors_by_token
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&actor.init_token);
        let _ = host.slots.remove_resident_if(&actor.key, |_, h| match h {
            ResidentHandle::Beam(cur) => cur.init_token == actor.init_token,
            _ => false,
        });
    }

    pub(crate) fn push_hot_grain_snapshot(
        &self,
        actor: &BeamGrainActor,
        dir_opt: Option<&PidSlotDirectory>,
        out: &mut Vec<HotGrainSnapshot>,
    ) {
        let (mbox, reds, mem) = if let Some(dir) = dir_opt
            && let Some(slot) = dir.slot_for_pid(actor.pid)
        {
            let m = u64::from(
                slot.msg_queue_len
                    .load(Ordering::Acquire)
                    .saturating_add(slot.pending_signal_len()),
            );
            let r = slot.wait_profile_snapshot(0).executing_ns / 1_000;
            let mem_b = slot
                .total_heap_words
                .load(Ordering::Acquire)
                .saturating_mul(8);
            (m, r, mem_b)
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
            reductions: reds,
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
    encode_slab_to_etf(&slab, env.atoms, nodes, node_name, creation).map_err(|_| BifErr::BadArg)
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
    let local_id = VmIdentity::new(env.atoms, node_name, creation);
    decode_etf_v131_to_heap(
        etf_bytes,
        &mut env.ctx.heap,
        env.atoms,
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
            other => GrainError::CorruptSnapshot(other.to_string()),
        })?;
        match restored.lane {
            SnapLane::FastLane => host.record_fast_lane_restore(),
            SnapLane::PortableEtf => host.record_etf_fallback_restore(),
        }
        let (slab_res, _) = owner
            .with_heap_mut(|heap| DetachedTermSlab::from_heap(heap, restored.root))
            .ok_or_else(|| GrainError::CorruptSnapshot("restored slab detach failed".into()))?;
        let slab = slab_res
            .map_err(|_| GrainError::CorruptSnapshot("restored slab copy failed".into()))?;
        return Ok((restored.schema, slab));
    }

    host.record_etf_fallback_restore();
    let slab = decode_etf_to_slab(&snap.bytes, atoms, nodes, node_name, creation)?;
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
        GrainError::GrainNotFound => env.intern_atom("grain_not_found")?,
        GrainError::MinorityPartition => env.intern_atom("minority_partition")?,
        GrainError::LeaseExpired => env.intern_atom("lease_expired")?,
        GrainError::MissingMergeHandler => env.intern_atom("missing_merge_handler")?,
        GrainError::ActivationQueueFull => env.intern_atom("activation_queue_full")?,
        GrainError::StaleEpoch(s) => {
            let tag = env.intern_atom("stale_epoch")?;
            let a = env.alloc_i64(i64::try_from(s.attempted_epoch).unwrap_or(i64::MAX));
            let c = env.alloc_i64(i64::try_from(s.current_epoch).unwrap_or(i64::MAX));
            env.alloc_tuple(&[tag, a, c])?
        }
        GrainError::ReentrantStateConflict {
            start_rev,
            current_rev,
        } => {
            let tag = env.intern_atom("reentrant_state_conflict")?;
            let s = env.alloc_i64(i64::try_from(*start_rev).unwrap_or(i64::MAX));
            let c = env.alloc_i64(i64::try_from(*current_rev).unwrap_or(i64::MAX));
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
    let mut owner = RegionOwner::with_capacity(32, 0);
    let Some((mut tup, overflow)) = owner.with_heap_mut(|heap| {
        let tag = RawWord::atom(atoms.intern("$dreamvm_grain_env"));
        let cid_w =
            dreamvm_core_heap::binary::alloc_binary_raw(heap, &chain_id.as_u128().to_le_bytes());
        let eid_w = RawWord::small((env_id & ((1u64 << 59) - 1)) as i64);
        heap.alloc_tuple(&[tag, cid_w, eid_w])
    }) else {
        return false;
    };
    if overflow.is_some() {
        owner.collect_minor(core::slice::from_mut(&mut tup), overflow.as_ref());
    }
    let det = DetachedTerm::from_owner(&mut owner, tup);
    deliver_detached_to_pid(dir, pid, det)
}

/// Deliver an off-scheduler grain storage or sync-call result back to `caller_pid`
/// as `{'$dreamvm_grain_io', OpId, Payload}`.
fn deliver_io_result_to_beam<F>(
    dir: &PidSlotDirectory,
    atoms: &AtomTable,
    caller_pid: RawWord,
    op_id: u64,
    build_payload: F,
) where
    F: FnOnce(&mut dreamvm_core_heap::region::HeapMut<'_>) -> Result<RawWord, GrainError>,
{
    let mut owner = RegionOwner::with_capacity(64, 0);
    let Some((msg_res, overflow)) = owner.with_heap_mut(|heap| {
        let tag = RawWord::atom(atoms.intern("$dreamvm_grain_io"));
        let op_w = RawWord::small((op_id & ((1u64 << 59) - 1)) as i64);
        let payload_w = build_payload(heap)?;
        Ok::<RawWord, GrainError>(heap.alloc_tuple(&[tag, op_w, payload_w]))
    }) else {
        return;
    };
    let Ok(mut msg_w) = msg_res else {
        return;
    };
    if overflow.is_some() {
        owner.collect_minor(core::slice::from_mut(&mut msg_w), overflow.as_ref());
    }
    let det = DetachedTerm::from_owner(&mut owner, msg_w);
    deliver_detached_to_pid(dir, caller_pid, det);
}

fn ret_wait_io<'call>(env: &mut CoreBifEnv<'_, 'call, '_>, op_id: u64) -> BifRet<'call> {
    let wait_io = (|| -> Result<RawWord, BifErr> {
        let tag = env.intern_atom("wait_io")?;
        let id_w = env.alloc_i64(op_id as i64);
        env.alloc_tuple(&[tag, id_w])
    })();
    match wait_io {
        Ok(w) => env.ret_raw(w),
        Err(e) => BifRet::err(e),
    }
}

fn deliver_zombie_killed_io(
    dir: &PidSlotDirectory,
    atoms: &AtomTable,
    caller_pid: RawWord,
    op_id: u64,
    err: &GrainError,
) {
    deliver_io_result_to_beam(dir, atoms, caller_pid, op_id, |heap| {
        let z = RawWord::atom(atoms.intern("zombie_killed"));
        let e = alloc_error_on_heap_mut(heap, atoms, err)?;
        Ok(heap.alloc_tuple(&[z, e]))
    });
}

fn record_live_effect_needs_io(actor: &BeamGrainActor) -> bool {
    if !actor.store.is_blocking_io() || actor.options.durability != DurabilityMode::Journal {
        return false;
    }
    let cell = actor.cell.lock().unwrap_or_else(PoisonError::into_inner);
    if cell.effect_depth > 0 {
        return false;
    }
    cell.turn_stack.last().is_some_and(|top| {
        top.should_journal && matches!(top.journal_mode, BeamTurnJournalMode::Cursor)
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
    let mut owner = RegionOwner::with_capacity(8, 0);
    let tag = RawWord::atom(atoms.intern("$dreamvm_grain_merge"));
    let eid_w = RawWord::small((env_id & ((1u64 << 59) - 1)) as i64);
    let tup = owner
        .try_alloc_tuple(&[tag, eid_w])
        .expect("tuple fits reserved young");
    let det = DetachedTerm::from_owner(&mut owner, tup);
    deliver_detached_to_pid(dir, pid, det);
}

fn send_ctrl_to_actor(
    atoms: &AtomTable,
    dir: &PidSlotDirectory,
    pid: RawWord,
    ctrl_det: DetachedTerm,
) {
    let mut owner = RegionOwner::with_capacity(32, 0);
    let ctrl_w = ctrl_det.materialize_into(&mut owner);
    let tag = RawWord::atom(atoms.intern("$dreamvm_grain_ctrl"));
    owner.reserve_young(4);
    let tup = owner
        .try_alloc_tuple(&[tag, ctrl_w])
        .expect("ctrl tuple fits");
    let det = DetachedTerm::from_owner(&mut owner, tup);
    deliver_detached_to_pid(dir, pid, det);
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
                Err(err) => alloc_error_on_heap_mut(heap, atoms, err)?,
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

fn alloc_error_on_heap_mut(
    heap: &mut dreamvm_core_heap::region::HeapMut<'_>,
    atoms: &AtomTable,
    err: &GrainError,
) -> Result<RawWord, GrainError> {
    use dreamvm_core_heap::bigint::{from_u64, from_u128};

    let err_atom = RawWord::atom(atoms.intern("error"));
    let reason = match err {
        GrainError::GrainNotFound => RawWord::atom(atoms.intern("grain_not_found")),
        GrainError::MinorityPartition => RawWord::atom(atoms.intern("minority_partition")),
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
    Ok(heap.alloc_tuple(&[err_atom, reason]))
}

// ============================================================================
// Spawning & Dispatching BEAM Grain Actors on `GrainHost`
// ============================================================================

#[allow(clippy::too_many_arguments)]
fn spawn_beam_grain_actor_process(
    host: &Arc<GrainHost>,
    atoms: &AtomTable,
    dir: &PidSlotDirectory,
    key: GrainKey,
    epoch: GrainEpoch,
    beam_type: &BeamGrainType,
    loaded: Option<LoadedGrainRecord>,
    branches: Vec<BranchRecord>,
    reserved_pid: Option<(u16, RawWord, u32)>,
    branch: Option<BranchId>,
) -> Result<Arc<BeamGrainActor>, GrainError> {
    // Replay preparation is the only fallible step, so it runs before a PID is reserved;
    // a reservation the caller made is released when it fails.
    let empty_loaded = LoadedGrainRecord {
        epoch: epoch.as_u64(),
        snapshot: None,
        journal: Vec::new(),
        reminders: Vec::new(),
    };
    let (cursor, dedup_ring) = match JournalReplayCursor::from_loaded(
        loaded.as_ref().unwrap_or(&empty_loaded),
        beam_type.options.dedup_capacity.max(1),
    ) {
        Ok(prepared) => prepared,
        Err(err) => {
            if let Some((_, pid, _)) = reserved_pid {
                dir.release_pid(pid);
            }
            return Err(err);
        }
    };
    let (sched_id, pid, slot_idx) = match reserved_pid {
        Some(r) => r,
        None => dir
            .try_reserve_pid_round_robin()
            .ok_or(GrainError::ActivationQueueFull)?,
    };

    let init_token = host.next_seq();
    let is_stateless = matches!(
        beam_type.options.activation,
        ActivationMode::StatelessWorker { .. }
    );
    let initial_journal_len = loaded.as_ref().map_or(0, |l| l.journal.len());

    let actor = Arc::new(BeamGrainActor {
        init_token,
        pid,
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
            replay_effects: Vec::new(),
            replay_idx: 0,
            in_branch_replay: false,
            replay_turn_seq: 0,
            replay_diverged: None,
            effect_depth: 0,
            boot_claimed: false,
            ready: false,
            stopped_with: None,
            boot_loaded: loaded,
            merging: branches,
            live_merge: None,
            envelopes: BTreeMap::new(),
            pre_ready_env_ids: Vec::new(),
            forwarding: ForwardingBuffer::new(),
            freeze_done_tokens: HashMap::new(),
            #[cfg(all(feature = "cluster", feature = "tokio"))]
            handoff: HandoffStage::None,
            #[cfg(all(feature = "cluster", feature = "tokio"))]
            handoff_tokens: HashMap::new(),
        }),
        cursor: Mutex::new(cursor),
        dedup_ring: Mutex::new(dedup_ring),
        in_flight_dedup: Mutex::new(InFlightDedup::new()),
        deactivate_requested: AtomicBool::new(false),
        retiring: AtomicBool::new(false),
        snapshot_retry: AtomicBool::new(false),
        journal_records_since_snapshot: AtomicUsize::new(initial_journal_len),
        zombie_killed: AtomicBool::new(false),
        turns_completed: AtomicU64::new(0),
        last_active_mono_ms: AtomicU64::new(current_monotonic_ms()),
    });

    let _ = ensure_grain_host_loaded_for_atoms(atoms);
    host.beam.attach_exit_watch(host, atoms);
    host.beam.insert_actor_pid(pid, Arc::clone(&actor));
    host.beam
        .actors_by_token
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(init_token, Arc::clone(&actor));

    let mod_atom = atoms.intern("__dreamvm_grain_host");
    let fun_atom = atoms.intern("__actor_boot__");
    if let Some(slot) = dir.slot_for_pid(pid) {
        slot.set_initial_call(mod_atom, fun_atom, 1);
    }

    let mut owner = RegionOwner::with_capacity(8, 0);
    let tok_w = RawWord::small((init_token & ((1u64 << 59) - 1)) as i64);
    let arg_list = owner
        .try_alloc_cons(tok_w, RawWord::nil())
        .expect("cons fits");
    let det_args = DetachedTerm::from_owner(&mut owner, arg_list);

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
    });

    Ok(actor)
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
                &GrainError::HandoffFailed(
                    "the BEAM grain activation exited during the turn".into(),
                ),
                &GrainError::GrainNotFound,
            );
        } else {
            self.beam.unregister_actor(self, actor);
        }
        if actor.is_stateless_worker
            && let Some(pool) = self
                .beam
                .worker_pools
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get_mut(&actor.key)
        {
            pool.workers.retain(|w| w.init_token != actor.init_token);
        }
    }

    /// Retires a minority-branch BEAM activation whose node is back in the majority: new
    /// work goes to the main copy, while the activation finishes the turns it accepted and
    /// then passivates.
    pub(crate) fn retire_healed_beam_branch(self: &Arc<Self>, branch: &Arc<BeamGrainActor>) {
        let _ = self.slots.remove_resident_if(&branch.key, |_, h| match h {
            ResidentHandle::Beam(cur) => cur.init_token == branch.init_token,
            _ => false,
        });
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
                done: None,
            },
        );
    }

    pub(crate) fn resolve_or_activate_beam(
        self: &Arc<Self>,
        key: &GrainKey,
    ) -> Result<Arc<BeamGrainActor>, GrainError> {
        let beam_type = self
            .beam
            .get_type(&key.grain_type)
            .ok_or(GrainError::GrainNotFound)?;
        let (atoms, dir, _, _) = self
            .beam
            .vm_handles()
            .ok_or_else(|| GrainError::HandoffFailed("BEAM VM handles unavailable".into()))?;

        if let ActivationMode::StatelessWorker { max_local_workers } = beam_type.options.activation
        {
            let cap = max_local_workers.max(1);
            let mut pools = self
                .beam
                .worker_pools
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let pool = pools.entry(key.clone()).or_default();
            pool.workers
                .retain(|a| dir.is_alive(a.pid) && !a.zombie_killed.load(Ordering::Acquire));
            if pool.workers.len() < cap as usize {
                let idx = pool.workers.len() as u64 + 1;
                let actor = spawn_beam_grain_actor_process(
                    self,
                    &atoms,
                    &dir,
                    key.clone(),
                    GrainEpoch(idx),
                    &beam_type,
                    None,
                    Vec::new(),
                    None,
                    None,
                )?;
                pool.workers.push(Arc::clone(&actor));
                return Ok(actor);
            }
            return Ok(pool.take_turn());
        }

        let claim = loop {
            if self.is_stopped() {
                return Err(GrainError::GrainNotFound);
            }
            let mut wait_pair: Option<Arc<(Mutex<bool>, Condvar)>> = None;
            let (probe, _retired) = self.slots.probe_or_claim(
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
                    let _ = self.slots.remove_resident_if(key, |_, h| match h {
                        ResidentHandle::Beam(cur) => cur.init_token == existing.init_token,
                        _ => false,
                    });
                    self.directory().invalidate(key);
                    continue;
                }
                SlotProbe::Resident(_) => return Err(GrainError::GrainNotFound),
                SlotProbe::Claimed(claim) => {
                    if self.is_stopped() {
                        drop(claim);
                        return Err(GrainError::GrainNotFound);
                    }
                    break claim;
                }
                SlotProbe::Waiting => {
                    if let Some(pair) = wait_pair {
                        wait_sync_slot(&pair);
                    }
                }
                #[cfg(all(feature = "cluster", feature = "tokio"))]
                SlotProbe::MigratingOut => return Err(GrainError::GrainNotFound),
            }
        };

        // Stored branches come from the grain's storage adapter, which may call back into
        // this host; no slot shard lock is held while `claim` owns `Activating`.
        let mut stored_branches = if beam_type.options.partition == PartitionPolicy::Availability {
            beam_type.store.list_branches(key)?
        } else {
            Vec::new()
        };

        // Enforce per-type activation concurrency cap (`max_concurrent_activations`).
        if let ActivationMode::Single {
            max_concurrent_activations,
        } = beam_type.options.activation
            && self.semaphore().in_flight() >= max_concurrent_activations.max(1)
        {
            return Err(GrainError::ActivationQueueFull);
        }

        let now_ms = current_epoch_ms();
        if beam_type.options.partition == PartitionPolicy::Availability
            && let Ok(LocalTurnMode::MinorityBranch(branch_id)) = self.check_local_turn_mode_pub(
                key,
                beam_type.options.partition,
                beam_type.options.schema,
                now_ms,
            )
        {
            let existing_branch = stored_branches
                .into_iter()
                .find(|b| b.branch_id == branch_id);
            let branch_loaded = existing_branch.map(|b| LoadedGrainRecord {
                epoch: 1,
                snapshot: b.snapshot,
                journal: b.journal_entries,
                reminders: Vec::new(),
            });
            let actor = spawn_beam_grain_actor_process(
                self,
                &atoms,
                &dir,
                key.clone(),
                GrainEpoch(1),
                &beam_type,
                branch_loaded,
                Vec::new(),
                None,
                Some(branch_id),
            )?;
            self.bump_total_activations();
            claim.publish(GrainEpoch(1), ResidentHandle::Beam(Arc::clone(&actor)));
            return Ok(actor);
        }

        self.check_shared_store_pub(key, beam_type.options)?;
        let reserved = dir
            .try_reserve_pid_round_robin()
            .ok_or(GrainError::ActivationQueueFull)?;
        let pid = reserved.1;
        let (local_slot, creation) = self.local_slot_and_creation();
        self.directory().invalidate(key);
        let act = match self.arbiter_ref().locate_or_activate(
            key,
            beam_type.options,
            beam_type.store.as_ref(),
            now_ms,
            |_ep| (pid, local_slot, creation),
        ) {
            Ok(a) if !a.was_existing => a,
            Ok(_) => {
                dir.release_pid(pid);
                return Err(GrainError::GrainNotFound);
            }
            Err(e) => {
                dir.release_pid(pid);
                return Err(e);
            }
        };

        // This attempt published `act.residence`; until the actor exists, a failure retires
        // it and the reserved PID.
        let epoch = act.residence.epoch;
        let retire = |err: GrainError| {
            self.directory().invalidate_if_epoch_at_most(key, epoch);
            err
        };
        if !self.quorum().has_quorum() {
            stored_branches.clear();
        }
        stored_branches.sort_by_key(|b| b.branch_id);

        let reminders = act
            .loaded
            .as_ref()
            .map(|loaded| loaded.reminders.clone())
            .unwrap_or_default();
        let actor = spawn_beam_grain_actor_process(
            self,
            &atoms,
            &dir,
            key.clone(),
            epoch,
            &beam_type,
            act.loaded,
            stored_branches,
            Some(reserved),
            None,
        )
        .map_err(retire)?;
        for rem in reminders {
            self.schedule_reminder_local_pub(key.clone(), epoch, rem);
        }
        self.bump_total_activations();
        claim.publish(epoch, ResidentHandle::Beam(Arc::clone(&actor)));
        Ok(actor)
    }

    pub(crate) fn enqueue_envelope_to_beam_actor(
        self: &Arc<Self>,
        actor: &Arc<BeamGrainActor>,
        env: GrainEnvelope,
    ) {
        let Some((atoms, dir, _, nodes)) = self.beam.vm_handles() else {
            if let GrainEnvelope::Call { reply, .. } = env {
                reply.resolve(Err(GrainError::GrainNotFound));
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
                        Ok(next_actor) => self.enqueue_envelope_to_beam_actor(
                            &next_actor,
                            GrainEnvelope::Call {
                                chain_id,
                                request_id,
                                payload,
                                reply,
                            },
                        ),
                        Err(err) => reply.resolve(Err(err)),
                    }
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
                let cid = chain_id.unwrap_or_else(|| {
                    ChainId(mint_128_token(
                        actor.key.stable_hash(),
                        current_epoch_ms(),
                        self.next_seq(),
                    ))
                });
                let mut cell = actor.cell.lock().unwrap_or_else(PoisonError::into_inner);
                if cell.stopped_with.is_some() {
                    #[cfg(all(feature = "cluster", feature = "tokio"))]
                    let handoff_ended = cell.handoff == HandoffStage::Ended;
                    #[cfg(not(all(feature = "cluster", feature = "tokio")))]
                    let handoff_ended = false;
                    drop(cell);
                    #[cfg(all(feature = "cluster", feature = "tokio"))]
                    if handoff_ended {
                        let _ = self.dispatch_polyglot_cast(&actor.key, Some(cid), payload);
                        return;
                    }
                    let _ = handoff_ended;
                    self.retire_exited_beam_actor(actor);
                    let _ =
                        deliver_beam_cast_with_retry(self, &atoms, &dir, &actor.key, cid, payload);
                    return;
                }
                if cell.forwarding.stub_reply().is_some() {
                    drop(cell);
                    if let Ok(next_actor) = self.next_beam_activation(actor) {
                        self.enqueue_envelope_to_beam_actor(
                            &next_actor,
                            GrainEnvelope::Cast {
                                chain_id: Some(cid),
                                payload,
                            },
                        );
                    }
                    return;
                }
                let Err(admitted) = cell.forwarding.route_incoming(GrainEnvelope::Cast {
                    chain_id: Some(cid),
                    payload,
                }) else {
                    return;
                };
                let (cid, env_id) = self.insert_beam_envelope(actor, &mut cell, admitted);
                if cell.ready {
                    drop(cell);
                    if !deliver_env_signal_to_actor(&atoms, &dir, actor.pid, cid, env_id) {
                        let withdrawn = actor
                            .cell
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .envelopes
                            .remove(&env_id);
                        if let Some(BeamInboundKind::Cast {
                            chain_id: w_cid,
                            payload_etf,
                        }) = withdrawn
                        {
                            self.retire_exited_beam_actor(actor);
                            let _ = deliver_beam_cast_with_retry(
                                self,
                                &atoms,
                                &dir,
                                &actor.key,
                                w_cid,
                                payload_etf,
                            );
                        }
                    }
                } else {
                    cell.pre_ready_env_ids.push((cid, env_id));
                }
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
                        Ok(next_actor) => self.enqueue_envelope_to_beam_actor(
                            &next_actor,
                            GrainEnvelope::Reminder { delivery, ack_tx },
                        ),
                        Err(err) => {
                            if let Some(ack) = ack_tx {
                                ack.resolve(Err(err));
                            }
                        }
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
                done,
            } => {
                let done_token = if let Some(resp) = done {
                    let tok = self.next_seq();
                    actor
                        .cell
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .freeze_done_tokens
                        .insert(tok, resp);
                    tok
                } else {
                    0
                };
                let mut owner = RegionOwner::with_capacity(16, 0);
                let p_atom = RawWord::atom(atoms.intern("passivate"));
                let f_atom = RawWord::atom(atoms.intern(if force { "true" } else { "false" }));
                let now_w = RawWord::small((now_mono_ms & ((1u64 << 59) - 1)) as i64);
                let tok_w = RawWord::small((done_token & ((1u64 << 59) - 1)) as i64);
                let tup = owner
                    .try_alloc_tuple(&[p_atom, f_atom, now_w, tok_w])
                    .expect("passivate tuple fits");
                let det = DetachedTerm::from_owner(&mut owner, tup);
                send_ctrl_to_actor(&atoms, &dir, actor.pid, det);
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
                        Ok(next_actor) => self.enqueue_envelope_to_beam_actor(
                            &next_actor,
                            GrainEnvelope::MergeBranches {
                                branches: Vec::new(),
                                done,
                                activate,
                            },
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
            } => BeamInboundKind::Call {
                chain_id,
                request_id,
                from_pid: None,
                payload_etf: payload,
                caller: Some(PendingCaller::Host(reply)),
            },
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
        let mut owner = RegionOwner::with_capacity(8, 0);
        let tag = RawWord::atom(atoms.intern("freeze_handoff"));
        let tok_w = RawWord::small((h_tok & ((1u64 << 59) - 1)) as i64);
        let tup = owner
            .try_alloc_tuple(&[tag, tok_w])
            .expect("freeze tuple fits");
        let det = DetachedTerm::from_owner(&mut owner, tup);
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

    /// Detach `actor` at the end of a live handoff and return the mail held during the
    /// handoff in arrival order. When `enter_migrating_out` is `true`, the slot transitions
    /// atomically to `MigratingOut` so late arrivals buffer strictly behind the drained tail.
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    pub(crate) fn finish_beam_handoff_and_drain_held(
        &self,
        actor: &BeamGrainActor,
        enter_migrating_out: bool,
    ) -> Vec<GrainEnvelope> {
        let (held, waiting_passivations) = {
            let mut cell = actor.cell.lock().unwrap_or_else(PoisonError::into_inner);
            cell.handoff = HandoffStage::Ended;
            cell.stopped_with.get_or_insert(GrainError::GrainNotFound);
            (
                cell.forwarding.drain_stub_queue(),
                core::mem::take(&mut cell.freeze_done_tokens),
            )
        };
        if enter_migrating_out {
            let _ = self.beam.remove_actor_pid(actor.pid);
            self.beam
                .actors_by_token
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&actor.init_token);
            let _ = self.slots.enter_migrating_out(&actor.key);
        } else {
            self.beam.unregister_actor(self, actor);
        }
        // The grain no longer runs here.
        for done in waiting_passivations.into_values() {
            done.resolve(Ok(Vec::new()));
        }
        held
    }

    /// End the live handoff of `actor`'s grain after a failed move: the activation stops
    /// and leaves the resident map, and the mail that reached it during the handoff is
    /// dispatched again, in arrival order, to a new activation here.
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    pub(crate) fn end_beam_handoff(self: &Arc<Self>, actor: &BeamGrainActor) {
        let held = self.finish_beam_handoff_and_drain_held(actor, false);
        self.dispatch_beam_mail_again(&actor.key, held);
    }

    /// Dispatch `mail`, which reached an activation of `key` that no longer serves it, as
    /// new calls, casts, merges, and reminder deliveries of `key`. One task dispatches it in order,
    /// each call or cast answered before the next envelope goes.
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    fn dispatch_beam_mail_again(self: &Arc<Self>, key: &GrainKey, mail: Vec<GrainEnvelope>) {
        if mail.is_empty() {
            return;
        }
        let Some(rt) = self.tokio_handle_opt() else {
            for env in mail {
                fail_grain_envelope(env, &GrainError::GrainNotFound);
            }
            return;
        };
        let host = Arc::clone(self);
        let key = key.clone();
        rt.spawn(async move {
            for env in mail {
                match env {
                    GrainEnvelope::Call {
                        chain_id,
                        request_id,
                        payload,
                        reply,
                    } => reply.resolve(
                        host.dispatch_polyglot_async_call(
                            &key,
                            Some(chain_id),
                            request_id,
                            payload,
                        )
                        .await,
                    ),
                    GrainEnvelope::Cast { chain_id, payload } => {
                        // Await remote or local cast delivery so subsequent calls stay in FIFO order.
                        let _ = host
                            .dispatch_polyglot_cast_await(&key, chain_id, payload)
                            .await;
                    }
                    // The next envelope waits for the merge, as for a call.
                    GrainEnvelope::MergeBranches { done, activate, .. } => {
                        done.resolve(host.route_merge_again(&key, activate).await);
                    }
                    other => fail_grain_envelope(other, &GrainError::GrainNotFound),
                }
            }
        });
    }

    /// Start the BEAM actor for a grain teleported here. The caller publishes it as the
    /// grain's resident once the transferred envelopes are queued ahead of new calls.
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn install_teleported_beam_grain(
        self: &Arc<Self>,
        key: GrainKey,
        new_epoch: GrainEpoch,
        schema: u32,
        payload_kind: SnapshotPayloadKind,
        state_bytes: Vec<u8>,
        dedup_entries: Vec<DedupEntry>,
        last_turn_seq: u64,
    ) -> Result<Arc<BeamGrainActor>, GrainError> {
        let beam_type = self
            .beam
            .get_type(&key.grain_type)
            .ok_or(GrainError::GrainNotFound)?;
        let (atoms, dir, _, _) = self
            .beam
            .vm_handles()
            .ok_or_else(|| GrainError::HandoffFailed("BEAM VM handles unavailable".into()))?;
        let snap = SnapshotRecord {
            epoch: new_epoch.as_u64(),
            last_turn_seq,
            schema,
            payload_kind,
            bytes: state_bytes,
            dedup_entries,
        };
        let loaded = LoadedGrainRecord {
            epoch: new_epoch.as_u64(),
            snapshot: Some(snap),
            journal: Vec::new(),
            reminders: Vec::new(),
        };
        let actor = spawn_beam_grain_actor_process(
            self,
            &atoms,
            &dir,
            key.clone(),
            new_epoch,
            &beam_type,
            Some(loaded),
            Vec::new(),
            None,
            None,
        )?;
        self.bump_total_activations();
        Ok(actor)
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
    if !actor.zombie_killed.swap(true, Ordering::AcqRel)
        && matches!(
            err,
            GrainError::StaleEpoch(_) | GrainError::MinorityPartition | GrainError::LeaseExpired
        )
    {
        host.record_stale_epoch_kill_pub(&actor.key, actor.epoch);
    }
    settle_stopped_beam_actor(host, actor, atoms, dir, nodes, err, err);
    let evict = DetachedTerm::immediate(RawWord::atom(atoms.intern("evict_zombie")));
    send_ctrl_to_actor(atoms, dir, actor.pid, evict);
}

/// Unregister the stopped activation `actor` and answer its work: the turns it started, and
/// the callers coalesced on them, fail with `turn_err`; the mail it never ran, its merge, and
/// later mail that reaches it fail with `queued_err`.
fn settle_stopped_beam_actor(
    host: &GrainHost,
    actor: &BeamGrainActor,
    atoms: &AtomTable,
    dir: &PidSlotDirectory,
    nodes: &NodeIdentityTable,
    turn_err: &GrainError,
    queued_err: &GrainError,
) {
    host.beam.unregister_actor(host, actor);

    let (drained_frames, drained_envs, drained_forwarding, live_merge) = {
        let mut cell = actor.cell.lock().unwrap_or_else(PoisonError::into_inner);
        cell.state = None;
        if cell.stopped_with.is_none() {
            cell.stopped_with = Some(queued_err.clone());
        }
        let frames = core::mem::take(&mut cell.turn_stack);
        let envs: Vec<BeamInboundKind> =
            core::mem::take(&mut cell.envelopes).into_values().collect();
        cell.forwarding.begin_freeze();
        let fwd = cell.forwarding.drain_stub_queue();
        (frames, envs, fwd, cell.live_merge.take())
    };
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
    if total_waiters > 4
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
        host_arc.spawn_blocking_io(move || {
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
                fail_grain_envelope(fenv, &queued_err);
            }
        });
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
        fail_grain_envelope(fenv, queued_err);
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
            cancelled,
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
            ReplyResponder::from_cancellable_callback(Arc::clone(&cancelled), move |res| {
                if let Some(host_arc) = watch_opt.as_ref().and_then(|w| {
                    w.host
                        .read()
                        .unwrap_or_else(PoisonError::into_inner)
                        .upgrade()
                }) {
                    host_arc.beam.remove_cancel_token(cancel_token);
                }
                if cancelled.load(Ordering::Acquire) {
                    return;
                }
                if let Some(aw) = atoms_w
                    && let Some(at) = aw.upgrade()
                    && let Some((_, d, _, n)) = lookup_beam_vm_attachment(&at)
                {
                    let _ = deliver_reply_to_beam_caller_with_node(
                        &host_name, creation, &at, &d, &n, caller_pid, &reply_ref, &res,
                    );
                }
            })
        }
        None => ReplyResponder::detached(),
    }
}

// ============================================================================
// Options Parsing for `dreamvm_grain:register_type/2`
// ============================================================================

fn parse_beam_grain_options(
    env: &mut CoreBifEnv<'_, '_, '_>,
    opts_raw: RawWord,
) -> Result<(GrainOptions, Option<String>), BifErr> {
    let pairs = env.collect_map_pairs(opts_raw).ok_or(BifErr::BadArg)?;
    let mut opts = GrainOptions::single();
    let mut custom_max_act = DEFAULT_MAX_CONCURRENT_ACTIVATIONS;
    let mut is_stateless: Option<u32> = None;
    let mut explicit_lease_ttl: Option<Duration> = None;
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
                            is_stateless = Some((env.schedulers.max(1)) as u32);
                        }
                        _ => return Err(BifErr::BadArg),
                    }
                } else if let Some([tag, n_w]) = tuple2(env, v)
                    && env.atom_str(tag).as_deref() == Some("stateless_worker")
                    && let Some(n) = env.as_i64(n_w)
                    && n > 0
                {
                    is_stateless = Some(u32::try_from(n).unwrap_or(u32::MAX));
                } else {
                    return Err(BifErr::BadArg);
                }
            }
            "max_concurrent_activations" => {
                let n = env.as_i64(v).ok_or(BifErr::BadArg)?;
                if n <= 0 {
                    return Err(BifErr::BadArg);
                }
                custom_max_act = u32::try_from(n).unwrap_or(u32::MAX);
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
                                lease_ttl: explicit_lease_ttl.unwrap_or(DEFAULT_LEASE_TTL),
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
                    let d = Duration::from_millis(ms as u64);
                    explicit_lease_ttl = Some(d);
                    opts.partition = PartitionPolicy::Consistency { lease_ttl: d };
                } else {
                    return Err(BifErr::BadArg);
                }
            }
            "lease_ttl" => {
                let ms = env.as_i64(v).ok_or(BifErr::BadArg)?;
                if ms <= 0 {
                    return Err(BifErr::BadArg);
                }
                let d = Duration::from_millis(ms as u64);
                explicit_lease_ttl = Some(d);
                if matches!(opts.partition, PartitionPolicy::Consistency { .. }) {
                    opts.partition = PartitionPolicy::Consistency { lease_ttl: d };
                }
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
                let s = env.as_i64(v).ok_or(BifErr::BadArg)?;
                if s <= 0 {
                    return Err(BifErr::BadArg);
                }
                opts.schema = u32::try_from(s).map_err(|_| BifErr::BadArg)?;
            }
            "dedup_capacity" => {
                let c = env.as_i64(v).ok_or(BifErr::BadArg)?;
                if c <= 0 {
                    return Err(BifErr::BadArg);
                }
                opts.dedup_capacity = usize::try_from(c).unwrap_or(DEFAULT_DEDUP_CAPACITY);
            }
            "max_journal_entries_before_snapshot" => {
                let c = env.as_i64(v).ok_or(BifErr::BadArg)?;
                if c < 0 {
                    return Err(BifErr::BadArg);
                }
                opts.max_journal_entries_before_snapshot = usize::try_from(c).unwrap_or(usize::MAX);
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
    let host = GrainHost::for_atoms(env.atoms)?;
    let (atoms, dir, cs_view, nodes) = lookup_beam_vm_attachment(env.atoms)?;
    host.beam.bind_atoms(&atoms);
    Some((host, atoms, dir, cs_view, nodes))
}

/// Register a BEAM grain type on the VM's [`GrainHost`].
///
/// stability: internal
#[bif(module = "__dreamvm_host", name = "__bif_register_type__", arity = 3)]
fn impl_bif_register_type<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(gt_raw), Some(mod_raw), Some(opts_raw)) = (
        args.first().map(|v| v.raw()),
        args.get(1).map(|v| v.raw()),
        args.get(2).map(|v| v.raw()),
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

    let replaced = match host.claim_type_kind(&gt_atom, GrainKind::Beam) {
        Ok(_registering) => host
            .beam
            .types
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(
                gt_atom,
                BeamGrainType {
                    module_name: mod_str,
                    options,
                    store,
                },
            ),
        Err(err) => {
            return match alloc_grain_error_term(env, &err) {
                Ok(w) => env.ret_raw(w),
                Err(e) => BifRet::err(e),
            };
        }
    };
    drop(replaced);
    host.schedule_stored_reminders(reminders);
    host.sync_cluster_lease_ttl();
    env.ret_atom_str("ok")
}

/// Check whether the current outbound `dreamvm_grain:call/2,3` has a recorded replay completion.
///
/// stability: internal
#[bif(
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
    let Some(actor) = host.beam.actor_for_pid(env.self_pid) else {
        return env.ret_atom_str("not_replaying");
    };

    let step = actor
        .cell
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .replay_step();
    let bytes = match step {
        ReplayStep::Recorded(bytes) => bytes,
        ReplayStep::Live => return env.ret_atom_str("not_replaying"),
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
    let tok_w = env.alloc_i64(actor.init_token as i64);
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
    module = "__dreamvm_host",
    name = "__bif_ensure_grain_host_loaded__",
    arity = 0
)]
fn impl_bif_ensure_grain_host_loaded<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    match ensure_grain_host_loaded_for_atoms(env.atoms) {
        Some(true) | None => env.ret_atom_str("ok"),
        Some(false) => env.ret_atom_str("pending"),
    }
}

/// Cancel a pending outbound grain call after timeout so late replies are suppressed
/// and spawned async dispatch tasks abort cleanly.
///
/// stability: internal
#[bif(module = "__dreamvm_host", name = "__bif_cancel_reply__", arity = 1)]
fn impl_bif_cancel_reply<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(tok_i64) = args.first().and_then(|v| env.as_i64(v.raw())) else {
        return env.ret_atom_str("ok");
    };
    if let Some((host, _, _, _, _)) = host_and_vm_for_bif(env) {
        host.beam.cancel_call_token(tok_i64 as u64);
    }
    env.ret_atom_str("ok")
}

/// Dispatch an outbound `dreamvm_grain:call/2,3` to a local or remote BEAM/Rust grain.
///
/// stability: internal
#[bif(module = "__dreamvm_host", name = "__bif_dispatch_call__", arity = 4)]
fn impl_bif_dispatch_call<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(target_raw), Some(req_raw), Some(opts_raw), Some(ref_raw)) = (
        args.first().map(|v| v.raw()),
        args.get(1).map(|v| v.raw()),
        args.get(2).map(|v| v.raw()),
        args.get(3).map(|v| v.raw()),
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

    let caller_actor = host.beam.actor_for_pid(env.self_pid);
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
        Some(ms) => env.alloc_i64(ms as i64),
        None => match env.intern_atom("infinity") {
            Ok(a) => a,
            Err(e) => return BifRet::err(e),
        },
    };
    let cancel_token = host.next_seq() & ((1u64 << 59) - 1);
    let cancel_tok_w = env.alloc_i64(cancel_token as i64);
    let cancelled = Arc::new(AtomicBool::new(false));

    // 1. Synchronous Rust `SyncGrainSpec` path: offload onto `StorageExecutor` so a BEAM
    //    scheduler OS thread NEVER blocks on synchronous Rust handlers or `FsWalGrainStore`!
    if host.has_sync_type(&key.grain_type) && !host.is_cluster_active() {
        host.beam.register_cancel_token(
            cancel_token,
            PendingCallCancel {
                cancelled: Arc::clone(&cancelled),
                #[cfg(feature = "tokio")]
                abort_handle: None,
            },
        );
        let dur = timeout_opt.map_or(Duration::from_secs(60), Duration::from_millis);
        let caller_pid = env.self_pid;
        let host_spawn = Arc::clone(&host);
        let key_spawn = key.clone();
        let ref_spawn = Arc::clone(&reply_ref_arc);
        let cancelled_spawn = Arc::clone(&cancelled);
        host.spawn_blocking_io(move || {
            let _guard = CancelTokenGuard {
                host: Arc::clone(&host_spawn),
                token: cancel_token,
            };
            let res =
                host_spawn.dispatch_sync_call_pub(&key_spawn, Some(cid), request_id, req_etf, dur);
            if cancelled_spawn.load(Ordering::Acquire) {
                return;
            }
            if let Some((at, d, _, n)) = host_spawn.beam.vm_handles() {
                let _ = deliver_reply_to_beam_caller(
                    &host_spawn,
                    &at,
                    &d,
                    &n,
                    caller_pid,
                    &ref_spawn,
                    &res,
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

    // 2. When cluster routing is active OR target is an async Rust `GrainSpec`, route via async
    //    `GrainHost` task on `tokio_handle` without blocking any BEAM scheduler thread!
    #[cfg(feature = "tokio")]
    if (host.is_cluster_active() || host.has_async_type(&key.grain_type))
        && let Some(th) = host.tokio_handle_opt()
    {
        let caller_pid = env.self_pid;
        let host_spawn = Arc::clone(&host);
        let key_spawn = key.clone();
        let ref_spawn = Arc::clone(&reply_ref_arc);
        let cancelled_spawn = Arc::clone(&cancelled);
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
            if cancelled_spawn.load(Ordering::Acquire) {
                return;
            }
            if let Some((at, d, _, n)) = host_spawn.beam.vm_handles() {
                let _ = deliver_reply_to_beam_caller(
                    &host_spawn,
                    &at,
                    &d,
                    &n,
                    caller_pid,
                    &ref_spawn,
                    &res,
                );
            }
        });
        host.beam.register_cancel_token(
            cancel_token,
            PendingCallCancel {
                cancelled: Arc::clone(&cancelled),
                abort_handle: Some(join.abort_handle()),
            },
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
        PendingCallCancel {
            cancelled: Arc::clone(&cancelled),
            #[cfg(feature = "tokio")]
            abort_handle: None,
        },
    );
    if needs_offload {
        let caller_pid = env.self_pid;
        let host_spawn = Arc::clone(&host);
        let key_spawn = key.clone();
        let ref_spawn = Arc::clone(&reply_ref_arc);
        let cancelled_spawn = Arc::clone(&cancelled);
        host.spawn_blocking_io(move || {
            let caller_entry = PendingCaller::Beam {
                caller_pid,
                reply_ref: Arc::clone(&ref_spawn),
                cancelled: Arc::clone(&cancelled_spawn),
                cancel_token,
            };
            let target_actor = match host_spawn.resolve_or_activate_beam(&key_spawn) {
                Ok(a) => a,
                Err(err) => {
                    if let Some((at, d, _, n)) = host_spawn.beam.vm_handles() {
                        caller_entry.resolve_bytes(&host_spawn, &at, &d, &n, Err(err));
                    }
                    return;
                }
            };
            if let Some((at, d, _, n)) = host_spawn.beam.vm_handles() {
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
                    caller_entry,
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

    let caller_entry = PendingCaller::Beam {
        caller_pid: env.self_pid,
        reply_ref: reply_ref_arc,
        cancelled,
        cancel_token,
    };
    enqueue_beam_call_to_actor(
        &host,
        &atoms,
        &dir,
        &nodes,
        &target_actor,
        env.self_pid,
        cid,
        request_id,
        req_etf,
        caller_entry,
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
#[bif(module = "__dreamvm_host", name = "__bif_dispatch_cast__", arity = 2)]
fn impl_bif_dispatch_cast<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(target_raw), Some(msg_raw)) =
        (args.first().map(|v| v.raw()), args.get(1).map(|v| v.raw()))
    else {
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
    let sender = host.beam.actor_for_pid(env.self_pid);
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
    if offload_sync || offload_beam_io {
        let op_id = host.next_seq() & ((1u64 << 59) - 1);
        let caller_pid = env.self_pid;
        let host_spawn = Arc::clone(&host);
        let key_spawn = key.clone();
        host.spawn_blocking_io(move || {
            let Some((at, d, _, _)) = host_spawn.beam.vm_handles() else {
                return;
            };
            let res = send_grain_cast(&host_spawn, &at, &d, &key_spawn, inherited_chain, msg_etf);
            deliver_io_result_to_beam(&d, &at, caller_pid, op_id, |heap| {
                let outcome_w = match &res {
                    Ok(()) => RawWord::atom(at.intern("ok")),
                    Err(err) => alloc_error_on_heap_mut(heap, &at, err)?,
                };
                if should_record_effect {
                    let tag = RawWord::atom(at.intern("record_effect"));
                    Ok(heap.alloc_tuple(&[tag, outcome_w]))
                } else {
                    Ok(outcome_w)
                }
            });
        });
        return ret_wait_io(env, op_id);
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

/// Reliably deliver a BEAM grain cast across passivation, process exit, or live handoff.
fn deliver_beam_cast_with_retry(
    host: &Arc<GrainHost>,
    atoms: &AtomTable,
    dir: &PidSlotDirectory,
    key: &GrainKey,
    cid: ChainId,
    mut payload: Vec<u8>,
) -> Result<(), GrainError> {
    for _attempt in 0..4 {
        let actor = host.resolve_or_activate_beam(key)?;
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
    deliver_beam_cast_with_retry(host, atoms, dir, key, cid, msg_etf)
}

/// Read the latest in-cell BEAM grain state and refresh `observed_rev = state_rev`.
///
/// stability: internal
#[bif(module = "__dreamvm_host", name = "__bif_state__", arity = 0)]
fn impl_bif_state<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some((host, _, _, _, _)) = host_and_vm_for_bif(env) else {
        return env.ret_atom_str("bad_context");
    };
    let Some(actor) = host.beam.actor_for_pid(env.self_pid) else {
        return env.ret_atom_str("bad_context");
    };
    let slab_opt = {
        let mut cell = actor.cell.lock().unwrap_or_else(PoisonError::into_inner);
        let cur_rev = cell.state_rev;
        if let Some(top) = cell.turn_stack.last_mut() {
            top.observed_rev = cur_rev;
        }
        cell.state.clone()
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
        Ok(w) => env.ret_raw(w),
        Err(e) => BifRet::err(e),
    }
}

/// Update the in-cell BEAM grain state mid-turn and advance `state_rev += 1`.
///
/// stability: internal
#[bif(module = "__dreamvm_host", name = "__bif_put_state__", arity = 1)]
fn impl_bif_put_state<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(new_s) = args.first().map(|v| v.raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some((host, _, _, _, _)) = host_and_vm_for_bif(env) else {
        return env.ret_atom_str("bad_context");
    };
    let Some(actor) = host.beam.actor_for_pid(env.self_pid) else {
        return env.ret_atom_str("bad_context");
    };
    let Ok(slab) = DetachedTermSlab::from_heap(&env.ctx.heap, new_s) else {
        return BifRet::err(BifErr::SystemLimit);
    };
    let mut cell = actor.cell.lock().unwrap_or_else(PoisonError::into_inner);
    if cell.turn_stack.is_empty() && !cell.in_branch_replay {
        return env.ret_atom_str("bad_context");
    }
    cell.write_turn_state(Arc::new(slab));
    env.ret_atom_str("ok")
}

fn persist_effect_unit_bytes(atoms: &AtomTable, nodes: &NodeIdentityTable) -> Vec<u8> {
    let owner = RegionOwner::with_capacity(4, 0);
    let ok_w = RawWord::atom(atoms.intern("ok"));
    let local_id = VmIdentity::new(atoms, "nonode@nohost", 0);
    let read = TurnRead::new([&[], &[], &[], &[]], &owner.bins);
    encode_etf_v131(
        &read,
        ok_w,
        atoms,
        nodes,
        &local_id,
        EtfEncodeOpts::default(),
    )
    .unwrap_or_else(|_| vec![131, 100, 0, 2, b'o', b'k'])
}

/// Persist the current BEAM grain state mid-turn, after adopting `{some, State}` as the
/// turn's state. How depends on the grain's durability: `none` stores nothing, `snapshot`
/// writes a fenced snapshot before returning, and `journal` records the call as an effect
/// and writes the snapshot when the turn commits. A minority-branch turn writes its branch
/// snapshot before returning, and a replayed turn returns its recorded result.
///
/// stability: internal
#[bif(module = "__dreamvm_host", name = "__bif_persist__", arity = 1)]
fn impl_bif_persist<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(arg_raw) = args.first().map(|v| v.raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some((host, atoms, dir, cs_view, nodes)) = host_and_vm_for_bif(env) else {
        return env.ret_atom_str("bad_context");
    };
    let Some(actor) = host.beam.actor_for_pid(env.self_pid) else {
        return env.ret_atom_str("bad_context");
    };

    if let Some([tag, s_w]) = tuple2(env, arg_raw)
        && env.atom_str(tag).as_deref() == Some("some")
    {
        let Ok(slab) = DetachedTermSlab::from_heap(&env.ctx.heap, s_w) else {
            return BifRet::err(BifErr::SystemLimit);
        };
        let mut cell = actor.cell.lock().unwrap_or_else(PoisonError::into_inner);
        if cell.turn_stack.is_empty() {
            return env.ret_atom_str("bad_context");
        }
        cell.write_turn_state(Arc::new(slab));
    }

    // A replayed turn consumes its recorded persist effect instead of writing again.
    let step = actor
        .cell
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .replay_step();
    match step {
        ReplayStep::Recorded(_) => return env.ret_atom_str("ok"),
        ReplayStep::Diverged => return ret_replay_diverged(env),
        ReplayStep::Live => {}
    }

    let node_name = host.node_name_str();
    let creation = host.local_creation();
    let code_hash = module_code_hash(&cs_view, &atoms, &actor.module_name, actor.options.schema);

    // Check if running in a minority branch.
    let maybe_branch_id = {
        let mut cell = actor.cell.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(top) = cell.turn_stack.last_mut() else {
            return env.ret_atom_str("bad_context");
        };
        if let BeamTurnJournalMode::MinorityBranch {
            branch_id, effects, ..
        } = &mut top.journal_mode
        {
            if actor.options.durability == DurabilityMode::Journal && top.should_journal {
                effects.push(persist_effect_unit_bytes(&atoms, &nodes));
            }
            Some(*branch_id)
        } else {
            None
        }
    };

    if let Some(branch_id) = maybe_branch_id {
        let state_slab = actor
            .cell
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .state
            .clone();
        if let Some(slab) = state_slab {
            let packed = pack_slab_snapshot_v1(
                &slab,
                actor.options.schema,
                code_hash,
                GrainSnapPackMode::DurableDualLane,
                &atoms,
                &nodes,
                &node_name,
                creation,
            );
            let dedup_entries = actor
                .dedup_ring
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .snapshot_entries();
            let (kind, bytes) = match packed {
                Ok(v) => v,
                Err(err) => {
                    return match alloc_grain_error_term(env, &err) {
                        Ok(w) => env.ret_raw(w),
                        Err(e) => BifRet::err(e),
                    };
                }
            };
            if actor.store.is_blocking_io() {
                let op_id = host.next_seq() & ((1u64 << 59) - 1);
                let caller_pid = env.self_pid;
                let host_spawn = Arc::clone(&host);
                let actor_spawn = Arc::clone(&actor);
                host.spawn_blocking_io(move || {
                    let res = host_spawn.persist_minority_branch_snapshot_with_kind(
                        actor_spawn.store.as_ref(),
                        &actor_spawn.key,
                        branch_id,
                        actor_spawn.options.schema,
                        kind,
                        bytes,
                        dedup_entries,
                        current_epoch_ms(),
                    );
                    let Some((at, d, _, _)) = host_spawn.beam.vm_handles() else {
                        return;
                    };
                    match res {
                        Ok(()) => {
                            keep_persisted_turn_state(&actor_spawn);
                            deliver_io_result_to_beam(&d, &at, caller_pid, op_id, |_| {
                                Ok(RawWord::atom(at.intern("ok")))
                            });
                        }
                        Err(err) => {
                            deliver_io_result_to_beam(&d, &at, caller_pid, op_id, |heap| {
                                alloc_error_on_heap_mut(heap, &at, &err)
                            });
                        }
                    }
                });
                return ret_wait_io(env, op_id);
            }
            return match host.persist_minority_branch_snapshot_with_kind(
                actor.store.as_ref(),
                &actor.key,
                branch_id,
                actor.options.schema,
                kind,
                bytes,
                dedup_entries,
                current_epoch_ms(),
            ) {
                Ok(()) => {
                    keep_persisted_turn_state(&actor);
                    env.ret_atom_str("ok")
                }
                Err(err) => match alloc_grain_error_term(env, &err) {
                    Ok(w) => env.ret_raw(w),
                    Err(e) => BifRet::err(e),
                },
            };
        }
        return env.ret_atom_str("ok");
    }

    match actor.options.durability {
        DurabilityMode::None => env.ret_atom_str("ok"),
        DurabilityMode::Snapshot => {
            let state_slab = actor
                .cell
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .state
                .clone();
            let Some(slab) = state_slab else {
                return env.ret_atom_str("bad_context");
            };
            let packed_snap = (|| -> Result<(SnapshotRecord, u64), GrainError> {
                let (kind, bytes) = pack_slab_snapshot_v1(
                    &slab,
                    actor.options.schema,
                    code_hash,
                    GrainSnapPackMode::DurableDualLane,
                    &atoms,
                    &nodes,
                    &node_name,
                    creation,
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
                Ok((snap, last_seq))
            })();
            let (snap, last_seq) = match packed_snap {
                Ok(v) => v,
                Err(err) => {
                    return match alloc_grain_error_term(env, &err) {
                        Ok(w) => env.ret_raw(w),
                        Err(e) => BifRet::err(e),
                    };
                }
            };
            if actor.store.is_blocking_io() {
                let op_id = host.next_seq() & ((1u64 << 59) - 1);
                let caller_pid = env.self_pid;
                let host_spawn = Arc::clone(&host);
                let actor_spawn = Arc::clone(&actor);
                host.spawn_blocking_io(move || {
                    let res = actor_spawn.store.put_snapshot(
                        &actor_spawn.key,
                        actor_spawn.epoch.as_u64(),
                        &snap,
                        last_seq,
                    );
                    let Some((at, d, _, n)) = host_spawn.beam.vm_handles() else {
                        return;
                    };
                    match res {
                        Ok(()) => {
                            actor_spawn
                                .journal_records_since_snapshot
                                .store(0, Ordering::Release);
                            keep_persisted_turn_state(&actor_spawn);
                            deliver_io_result_to_beam(&d, &at, caller_pid, op_id, |_| {
                                Ok(RawWord::atom(at.intern("ok")))
                            });
                        }
                        Err(se) => {
                            let err = GrainError::from(se);
                            if matches!(err, GrainError::StaleEpoch(_)) {
                                abort_beam_actor_as_zombie(
                                    &host_spawn,
                                    &actor_spawn,
                                    &at,
                                    &d,
                                    &n,
                                    &err,
                                );
                                deliver_zombie_killed_io(&d, &at, caller_pid, op_id, &err);
                            } else {
                                deliver_io_result_to_beam(&d, &at, caller_pid, op_id, |heap| {
                                    alloc_error_on_heap_mut(heap, &at, &err)
                                });
                            }
                        }
                    }
                });
                return ret_wait_io(env, op_id);
            }
            let persist_res = actor
                .store
                .put_snapshot(&actor.key, actor.epoch.as_u64(), &snap, last_seq)
                .map_err(GrainError::from);

            match persist_res {
                Ok(()) => {
                    actor
                        .journal_records_since_snapshot
                        .store(0, Ordering::Release);
                    keep_persisted_turn_state(&actor);
                    env.ret_atom_str("ok")
                }
                Err(err @ GrainError::StaleEpoch(_)) => {
                    abort_beam_actor_as_zombie(&host, &actor, &atoms, &dir, &nodes, &err);
                    return_zombie_killed_tuple(env, &err)
                }
                Err(err) => match alloc_grain_error_term(env, &err) {
                    Ok(w) => env.ret_raw(w),
                    Err(e) => BifRet::err(e),
                },
            }
        }
        DurabilityMode::Journal => {
            let unit_bytes = persist_effect_unit_bytes(&atoms, &nodes);
            if record_live_effect_needs_io(&actor) {
                let op_id = host.next_seq() & ((1u64 << 59) - 1);
                let caller_pid = env.self_pid;
                let host_spawn = Arc::clone(&host);
                let actor_spawn = Arc::clone(&actor);
                host.spawn_blocking_io(move || {
                    let res = record_live_effect_bytes(&actor_spawn, unit_bytes, true);
                    let Some((at, d, _, n)) = host_spawn.beam.vm_handles() else {
                        return;
                    };
                    match res {
                        Ok(()) => {
                            deliver_io_result_to_beam(&d, &at, caller_pid, op_id, |_| {
                                Ok(RawWord::atom(at.intern("ok")))
                            });
                        }
                        Err(err) => {
                            abort_beam_actor_as_zombie(
                                &host_spawn,
                                &actor_spawn,
                                &at,
                                &d,
                                &n,
                                &err,
                            );
                            deliver_zombie_killed_io(&d, &at, caller_pid, op_id, &err);
                        }
                    }
                });
                return ret_wait_io(env, op_id);
            }
            match record_live_effect_bytes(&actor, unit_bytes, true) {
                Ok(()) => env.ret_atom_str("ok"),
                Err(err) => {
                    abort_beam_actor_as_zombie(&host, &actor, &atoms, &dir, &nodes, &err);
                    return_zombie_killed_tuple(env, &err)
                }
            }
        }
    }
}

/// A snapshot `persist` stored the running turn's state, so the turn keeps it if it fails.
fn keep_persisted_turn_state(actor: &BeamGrainActor) {
    actor
        .cell
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .keep_turn_state();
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
        let nested = cell.effect_depth > 0;
        let Some(top) = cell.turn_stack.last_mut() else {
            return Ok(());
        };
        if mark_snapshot {
            top.snapshot_on_commit = true;
        }
        if nested {
            // Part of an enclosing `effect/2`, which journals only its own result.
            return Ok(());
        }
        if !top.should_journal || actor.options.durability != DurabilityMode::Journal {
            return Ok(());
        }
        match &mut top.journal_mode {
            BeamTurnJournalMode::None => None,
            BeamTurnJournalMode::Cursor => Some(bytes),
            BeamTurnJournalMode::ConcurrentLive { effects, .. }
            | BeamTurnJournalMode::MinorityBranch { effects, .. } => {
                effects.push(bytes);
                None
            }
        }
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
    }
    Ok(())
}

/// Check whether the current `dreamvm_grain:effect/2` step has a recorded replay result.
///
/// stability: internal
#[bif(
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
    let Some(actor) = host.beam.actor_for_pid(env.self_pid) else {
        return env.ret_atom_str("bad_context");
    };

    let step = {
        let mut cell = actor.cell.lock().unwrap_or_else(PoisonError::into_inner);
        if cell.turn_stack.is_empty() && !cell.in_branch_replay {
            return env.ret_atom_str("bad_context");
        }
        let step = cell.replay_step();
        if matches!(step, ReplayStep::Live) {
            // The fun runs now; `__bif_leave_effect__/0` closes it.
            cell.effect_depth += 1;
        }
        step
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
        ReplayStep::Live => env.ret_atom_str("live"),
    }
}

/// Close the `effect/2` fun that `__bif_try_replay_effect__/1` let run, whether it returned
/// or raised.
///
/// stability: internal
#[bif(module = "__dreamvm_host", name = "__bif_leave_effect__", arity = 0)]
fn impl_bif_leave_effect<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    if let Some((host, _, _, _, _)) = host_and_vm_for_bif(env)
        && let Some(actor) = host.beam.actor_for_pid(env.self_pid)
    {
        let mut cell = actor.cell.lock().unwrap_or_else(PoisonError::into_inner);
        cell.effect_depth = cell.effect_depth.saturating_sub(1);
    }
    env.ret_atom_str("ok")
}

/// Record an `EffectCompletion` entry in the durable grain journal.
///
/// stability: internal
#[bif(module = "__dreamvm_host", name = "__bif_record_effect__", arity = 1)]
fn impl_bif_record_effect<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(val_raw) = args.first().map(|v| v.raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some((host, atoms, dir, _, nodes)) = host_and_vm_for_bif(env) else {
        return env.ret_atom_str("bad_context");
    };
    let Some(actor) = host.beam.actor_for_pid(env.self_pid) else {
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
        let op_id = host.next_seq() & ((1u64 << 59) - 1);
        let caller_pid = env.self_pid;
        let host_spawn = Arc::clone(&host);
        let actor_spawn = Arc::clone(&actor);
        host.spawn_blocking_io(move || {
            let res = record_live_effect_bytes(&actor_spawn, bytes, false);
            let Some((at, d, _, n)) = host_spawn.beam.vm_handles() else {
                return;
            };
            match res {
                Ok(()) => {
                    deliver_io_result_to_beam(&d, &at, caller_pid, op_id, |_| {
                        Ok(RawWord::atom(at.intern("ok")))
                    });
                }
                Err(err) => {
                    abort_beam_actor_as_zombie(&host_spawn, &actor_spawn, &at, &d, &n, &err);
                    deliver_zombie_killed_io(&d, &at, caller_pid, op_id, &err);
                }
            }
        });
        return ret_wait_io(env, op_id);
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
    module = "__dreamvm_host",
    name = "__bif_schedule_reminder__",
    arity = 3
)]
fn impl_bif_schedule_reminder<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(name_raw), Some(sched_raw), Some(payload_raw)) = (
        args.first().map(|v| v.raw()),
        args.get(1).map(|v| v.raw()),
        args.get(2).map(|v| v.raw()),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some((host, atoms, dir, _, nodes)) = host_and_vm_for_bif(env) else {
        return env.ret_atom_str("bad_context");
    };
    let Some(actor) = host.beam.actor_for_pid(env.self_pid) else {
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

    let step = actor
        .cell
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .replay_step();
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

    let rem_id = host.mint_reminder_id_pub(&actor.key);
    let record = ReminderRecord {
        reminder_id: rem_id,
        name: name_str,
        schedule,
        payload: payload_etf,
    };
    if actor.store.is_blocking_io() {
        let op_id = host.next_seq() & ((1u64 << 59) - 1);
        let caller_pid = env.self_pid;
        let host_spawn = Arc::clone(&host);
        let actor_spawn = Arc::clone(&actor);
        host.spawn_blocking_io(move || {
            let reg_res = host_spawn.register_reminder_pub(
                actor_spawn.store.as_ref(),
                actor_spawn.key.clone(),
                actor_spawn.epoch,
                record,
            );
            let Some((at, d, _, n)) = host_spawn.beam.vm_handles() else {
                return;
            };
            if let Err(err @ GrainError::StaleEpoch(_)) = reg_res {
                abort_beam_actor_as_zombie(&host_spawn, &actor_spawn, &at, &d, &n, &err);
                deliver_zombie_killed_io(&d, &at, caller_pid, op_id, &err);
                return;
            }
            let mut owner = RegionOwner::with_capacity(64, 0);
            let Some((outcome_res, overflow)) = owner.with_heap_mut(|heap| match &reg_res {
                Ok(()) => {
                    let ok_a = RawWord::atom(at.intern("ok"));
                    let id_w = dreamvm_core_heap::bigint::from_u128(heap, rem_id.as_u128());
                    Ok::<RawWord, GrainError>(heap.alloc_tuple(&[ok_a, id_w]))
                }
                Err(err) => alloc_error_on_heap_mut(heap, &at, err),
            }) else {
                return;
            };
            let Ok(mut outcome_w) = outcome_res else {
                return;
            };
            if overflow.is_some() {
                owner.collect_minor(core::slice::from_mut(&mut outcome_w), overflow.as_ref());
            }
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
                deliver_zombie_killed_io(&d, &at, caller_pid, op_id, &err);
                return;
            }
            let Some((msg_w, overflow2)) = owner.with_heap_mut(|heap| {
                let tag = RawWord::atom(at.intern("$dreamvm_grain_io"));
                let op_w = RawWord::small((op_id & ((1u64 << 59) - 1)) as i64);
                heap.alloc_tuple(&[tag, op_w, outcome_w])
            }) else {
                return;
            };
            let mut msg_w = msg_w;
            if overflow2.is_some() {
                owner.collect_minor(core::slice::from_mut(&mut msg_w), overflow2.as_ref());
            }
            deliver_detached_to_pid(&d, caller_pid, DetachedTerm::from_owner(&mut owner, msg_w));
        });
        return ret_wait_io(env, op_id);
    }
    let reg_res =
        host.register_reminder_pub(actor.store.as_ref(), actor.key.clone(), actor.epoch, record);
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

/// Cancel a durable `ReminderId` from inside a BEAM grain turn.
///
/// stability: internal
#[bif(module = "__dreamvm_host", name = "__bif_cancel_reminder__", arity = 1)]
fn impl_bif_cancel_reminder<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(id_raw) = args.first().map(|v| v.raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some((host, atoms, dir, _, nodes)) = host_and_vm_for_bif(env) else {
        return env.ret_atom_str("bad_context");
    };
    let Some(actor) = host.beam.actor_for_pid(env.self_pid) else {
        return env.ret_atom_str("bad_context");
    };
    let Some(id_u128) = parse_u128_from_bif(env, id_raw) else {
        return BifRet::err(BifErr::BadArg);
    };

    let step = actor
        .cell
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .replay_step();
    if let Some(replayed) = ret_replayed_outcome(env, &host, &nodes, &actor, step) {
        return replayed;
    }

    if let Some(refused) = refuse_branch_reminder_write(env, &host, &atoms, &dir, &nodes, &actor) {
        return refused;
    }
    if actor.store.is_blocking_io() {
        let op_id = host.next_seq() & ((1u64 << 59) - 1);
        let caller_pid = env.self_pid;
        let host_spawn = Arc::clone(&host);
        let actor_spawn = Arc::clone(&actor);
        host.spawn_blocking_io(move || {
            let cancel_res = host_spawn.cancel_reminder_pub(
                actor_spawn.store.as_ref(),
                &actor_spawn.key,
                actor_spawn.epoch,
                ReminderId(id_u128),
            );
            let Some((at, d, _, n)) = host_spawn.beam.vm_handles() else {
                return;
            };
            if let Err(err @ GrainError::StaleEpoch(_)) = cancel_res {
                abort_beam_actor_as_zombie(&host_spawn, &actor_spawn, &at, &d, &n, &err);
                deliver_zombie_killed_io(&d, &at, caller_pid, op_id, &err);
                return;
            }
            let mut owner = RegionOwner::with_capacity(64, 0);
            let Some((outcome_res, overflow)) = owner.with_heap_mut(|heap| match &cancel_res {
                Ok(removed) => {
                    let ok_a = RawWord::atom(at.intern("ok"));
                    let rm_a = RawWord::atom(at.intern(if *removed { "true" } else { "false" }));
                    Ok::<RawWord, GrainError>(heap.alloc_tuple(&[ok_a, rm_a]))
                }
                Err(err) => alloc_error_on_heap_mut(heap, &at, err),
            }) else {
                return;
            };
            let Ok(mut outcome_w) = outcome_res else {
                return;
            };
            if overflow.is_some() {
                owner.collect_minor(core::slice::from_mut(&mut outcome_w), overflow.as_ref());
            }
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
                deliver_zombie_killed_io(&d, &at, caller_pid, op_id, &err);
                return;
            }
            let Some((msg_w, overflow2)) = owner.with_heap_mut(|heap| {
                let tag = RawWord::atom(at.intern("$dreamvm_grain_io"));
                let op_w = RawWord::small((op_id & ((1u64 << 59) - 1)) as i64);
                heap.alloc_tuple(&[tag, op_w, outcome_w])
            }) else {
                return;
            };
            let mut msg_w = msg_w;
            if overflow2.is_some() {
                owner.collect_minor(core::slice::from_mut(&mut msg_w), overflow2.as_ref());
            }
            deliver_detached_to_pid(&d, caller_pid, DetachedTerm::from_owner(&mut owner, msg_w));
        });
        return ret_wait_io(env, op_id);
    }
    let outcome = match host.cancel_reminder_pub(
        actor.store.as_ref(),
        &actor.key,
        actor.epoch,
        ReminderId(id_u128),
    ) {
        Ok(removed) => (|| -> Result<RawWord, BifErr> {
            let ok_a = env.intern_atom("ok")?;
            let rm_a = env.intern_atom(if removed { "true" } else { "false" })?;
            env.alloc_tuple(&[ok_a, rm_a])
        })(),
        Err(err @ GrainError::StaleEpoch(_)) => {
            abort_beam_actor_as_zombie(&host, &actor, &atoms, &dir, &nodes, &err);
            return return_zombie_killed_tuple(env, &err);
        }
        Err(err) => alloc_grain_error_term(env, &err),
    };
    ret_journaled_outcome(env, &host, &atoms, &dir, &nodes, &actor, outcome)
}

/// Request cooperative passivation once the active BEAM grain turn completes.
///
/// stability: internal
#[bif(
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
    let Some(actor) = host.beam.actor_for_pid(env.self_pid) else {
        return env.ret_atom_str("bad_context");
    };
    actor.deactivate_requested.store(true, Ordering::Release);
    env.ret_atom_str("ok")
}

/// Drain local active grains to `TargetNode` via live cluster teleportation.
///
/// stability: internal
#[bif(module = "__dreamvm_host", name = "__bif_drain__", arity = 2)]
fn impl_bif_drain<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(target_raw), Some(ref_raw)) =
        (args.first().map(|v| v.raw()), args.get(1).map(|v| v.raw()))
    else {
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
            let caller_pid = env.self_pid;
            let host_spawn = Arc::clone(&host);
            th.spawn(async move {
                let drain_res = host_spawn.drain_local_grains_to(&target_node).await;
                if let Some((at, d, _, n)) = host_spawn.beam.vm_handles() {
                    let encoded = drain_res.and_then(|cnt| {
                        crate::grain_host::encode_grain_bytes(&(Atom::known("ok"), cnt as u64))
                    });
                    let _ = deliver_reply_to_beam_caller(
                        &host_spawn,
                        &at,
                        &d,
                        &n,
                        caller_pid,
                        &reply_ref_slab,
                        &encoded,
                    );
                }
            });
            let res = (|| -> Result<RawWord, BifErr> {
                let wait_a = env.intern_atom("wait")?;
                let t_w = env.alloc_i64(15_000);
                env.alloc_tuple(&[wait_a, ref_raw, t_w])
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

/// The records one `dreamvm_grain:rewrite/1` page item loaded, held as a resource by the
/// rewriting process: the item's commit takes them once, and they are freed with the last
/// term that names them, as when the process exits mid-page.
struct RewriteCapture {
    key: GrainKey,
    loaded: Mutex<Option<LoadedGrainRecord>>,
}

/// Fetch a paginated batch of passivated grains requiring schema rewrite.
///
/// stability: internal
#[bif(module = "__dreamvm_host", name = "__bif_rewrite_page__", arity = 2)]
fn impl_bif_rewrite_page<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(gt_raw), Some(cursor_raw)) =
        (args.first().map(|v| v.raw()), args.get(1).map(|v| v.raw()))
    else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(gt_str) = env.atom_str(gt_raw) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Ok(gt_atom) = Atom::from_utf8(gt_str.as_bytes()) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(cursor_i64) = env.as_i64(cursor_raw) else {
        return BifRet::err(BifErr::BadArg);
    };
    if cursor_i64 < 0 {
        return BifRet::err(BifErr::BadArg);
    }

    let Some((host, atoms, _, cs_view, nodes)) = host_and_vm_for_bif(env) else {
        return env.ret_error_atom("notsup");
    };

    let Some(beam_type) = host.beam.get_type(&gt_atom) else {
        // Paginated Rust grain schema rewrite (yields between pages, offloads blocking stores).
        let is_blocking = host
            .lookup_type_and_store(&gt_atom)
            .is_some_and(|(_, store)| store.is_blocking_io());
        if is_blocking {
            let op_id = host.next_seq() & ((1u64 << 59) - 1);
            let caller_pid = env.self_pid;
            let host_spawn = Arc::clone(&host);
            let gt_spawn = gt_atom.clone();
            let cursor_u64 = cursor_i64 as u64;
            host.spawn_blocking_io(move || {
                let res = host_spawn.rewrite_rust_grain_type_page(&gt_spawn, cursor_u64, 64);
                let Some((at, d, _, _)) = host_spawn.beam.vm_handles() else {
                    return;
                };
                deliver_io_result_to_beam(&d, &at, caller_pid, op_id, |heap| match &res {
                    Ok((cnt, next_opt)) => {
                        let tag = RawWord::atom(at.intern("rust_page"));
                        let c_w = RawWord::small(*cnt as i64);
                        let next_w = match next_opt {
                            Some(nc) => RawWord::small(*nc as i64),
                            None => RawWord::atom(at.intern("none")),
                        };
                        Ok(heap.alloc_tuple(&[tag, c_w, next_w]))
                    }
                    Err(err) => alloc_error_on_heap_mut(heap, &at, err),
                });
            });
            let wait_io = (|| -> Result<RawWord, BifErr> {
                let tag = env.intern_atom("wait_io")?;
                let id_w = env.alloc_i64(op_id as i64);
                env.alloc_tuple(&[tag, id_w])
            })();
            return match wait_io {
                Ok(w) => env.ret_raw(w),
                Err(e) => BifRet::err(e),
            };
        }
        return match host.rewrite_rust_grain_type_page(&gt_atom, cursor_i64 as u64, 64) {
            Ok((cnt, next_opt)) => {
                let res = (|| -> Result<RawWord, BifErr> {
                    let tag = env.intern_atom("rust_page")?;
                    let c_w = env.alloc_i64(cnt as i64);
                    let next_w = match next_opt {
                        Some(nc) => env.alloc_i64(nc as i64),
                        None => env.intern_atom("none")?,
                    };
                    env.alloc_tuple(&[tag, c_w, next_w])
                })();
                match res {
                    Ok(w) => env.ret_raw(w),
                    Err(e) => BifRet::err(e),
                }
            }
            Err(err) => match alloc_grain_error_term(env, &err) {
                Ok(w) => env.ret_raw(w),
                Err(e) => BifRet::err(e),
            },
        };
    };

    if beam_type.store.is_blocking_io() {
        let op_id = host.next_seq() & ((1u64 << 59) - 1);
        let caller_pid = env.self_pid;
        let host_spawn = Arc::clone(&host);
        let gt_spawn = gt_atom.clone();
        let cursor_u64 = cursor_i64 as u64;
        let target_schema = beam_type.options.schema;
        let module_name = beam_type.module_name.clone();
        let code_hash = module_code_hash(&cs_view, &atoms, &module_name, target_schema);
        let node_name = host.node_name_str();
        let creation = host.local_creation();
        host.spawn_blocking_io(move || {
            let Some((at, d, cs, n)) = host_spawn.beam.vm_handles() else {
                return;
            };
            let page = match beam_type.store.list_keys_by_type(&gt_spawn, cursor_u64, 64) {
                Ok(p) => p,
                Err(se) => {
                    let err = GrainError::Storage(se);
                    deliver_io_result_to_beam(&d, &at, caller_pid, op_id, |heap| {
                        alloc_error_on_heap_mut(heap, &at, &err)
                    });
                    return;
                }
            };
            if page.keys.is_empty() && page.next_cursor.is_none() {
                deliver_io_result_to_beam(&d, &at, caller_pid, op_id, |heap| {
                    let done_a = RawWord::atom(at.intern("done"));
                    let zero_w = RawWord::small(0);
                    Ok(heap.alloc_tuple(&[done_a, zero_w]))
                });
                return;
            }
            type PreparedRewriteItem = (
                GrainKey,
                LoadedGrainRecord,
                Option<(u32, DetachedTermSlab)>,
                Vec<(u64, u32, Vec<u8>)>,
            );
            let mut prepared: Result<Vec<PreparedRewriteItem>, GrainError> = Ok(Vec::new());
            for key in &page.keys {
                if host_spawn.slots.is_live_resident(key) {
                    continue;
                }
                let Ok(loaded) = beam_type.store.fence_bump_and_load(key, 1) else {
                    continue;
                };
                let snap_needs = loaded
                    .snapshot
                    .as_ref()
                    .is_some_and(|s| s.schema < target_schema);
                let journal_needs = loaded.journal.iter().any(|r| {
                    matches!(r, JournalRecord::TurnStart { schema, .. } if *schema < target_schema)
                });
                if !snap_needs && !journal_needs {
                    continue;
                }
                let snap_opt = if let Some(snap) = &loaded.snapshot {
                    match restore_snapshot_to_slab(
                        &host_spawn,
                        snap,
                        code_hash,
                        &at,
                        &n,
                        &node_name,
                        creation,
                    ) {
                        Ok(v) => Some(v),
                        Err(e) => {
                            prepared = Err(e);
                            break;
                        }
                    }
                } else {
                    None
                };
                let mut j_entries = Vec::new();
                let mut j_err = None;
                for rec in &loaded.journal {
                    if let JournalRecord::TurnStart {
                        turn_seq,
                        schema,
                        payload,
                        kind,
                        ..
                    } = rec
                    {
                        let inner_payload = if *kind == JournalTurnKind::Reminder {
                            match JournaledReminder::decode(payload) {
                                Ok(rem) => rem.payload_etf,
                                Err(e) => {
                                    j_err = Some(e);
                                    break;
                                }
                            }
                        } else {
                            payload.clone()
                        };
                        j_entries.push((*turn_seq, *schema, inner_payload));
                    }
                }
                if let Some(e) = j_err {
                    prepared = Err(e);
                    break;
                }
                if let Ok(list) = &mut prepared {
                    list.push((key.clone(), loaded, snap_opt, j_entries));
                }
            }
            let vm = VmIdentity::new(&at, &node_name, creation);
            let cs_cur = cs.current();
            deliver_io_result_to_beam(&d, &at, caller_pid, op_id, |heap| {
                let items = match prepared {
                    Ok(items) => items,
                    Err(err) => return alloc_error_on_heap_mut(heap, &at, &err),
                };
                let mut batch_items = Vec::with_capacity(items.len());
                for (key, loaded, snap_opt, j_entries) in items {
                    let snap_opt_w = if let Some((snap_schema, slab)) = snap_opt {
                        let st_w = slab.copy_into_heap(heap).map_err(|_| {
                            GrainError::CorruptSnapshot("snapshot heap copy failed".into())
                        })?;
                        let some_a = RawWord::atom(at.intern("some"));
                        let sc_w = RawWord::small(i64::from(snap_schema));
                        heap.alloc_tuple(&[some_a, sc_w, st_w])
                    } else {
                        RawWord::atom(at.intern("none"))
                    };
                    let mut j_list = RawWord::nil();
                    for (turn_seq, schema, payload_etf) in j_entries.into_iter().rev() {
                        let p_w = decode_etf_v131_to_heap(
                            &payload_etf,
                            heap,
                            &at,
                            &n,
                            &vm,
                            None,
                            EtfDecodeOpts::default(),
                        )
                        .map_err(|_| {
                            GrainError::CorruptSnapshot("journal ETF decode failed".into())
                        })?
                        .root;
                        let seq_w = dreamvm_core_heap::bigint::from_u64(heap, turn_seq);
                        let sch_w = RawWord::small(i64::from(schema));
                        let tup = heap.alloc_tuple(&[seq_w, sch_w, p_w]);
                        j_list = heap.alloc_cons(tup, j_list);
                    }
                    let cold = cs_cur.resources.alloc_resource(RewriteCapture {
                        key,
                        loaded: Mutex::new(Some(loaded)),
                    });
                    let capture_w =
                        dreamvm_core_heap::cold_resources::alloc_cold_handle_in_heap(heap, &cold);
                    batch_items.push(heap.alloc_tuple(&[capture_w, snap_opt_w, j_list]));
                }
                let mut items_list = RawWord::nil();
                for item in batch_items.into_iter().rev() {
                    items_list = heap.alloc_cons(item, items_list);
                }
                let batch_a = RawWord::atom(at.intern("batch"));
                let mod_a = RawWord::atom(at.intern(&module_name));
                let ts_w = RawWord::small(i64::from(target_schema));
                let next_w = match page.next_cursor {
                    Some(nc) => dreamvm_core_heap::bigint::from_u64(heap, nc),
                    None => RawWord::atom(at.intern("none")),
                };
                Ok(heap.alloc_tuple(&[batch_a, mod_a, ts_w, items_list, next_w]))
            });
        });
        return ret_wait_io(env, op_id);
    }

    let page = match beam_type
        .store
        .list_keys_by_type(&gt_atom, cursor_i64 as u64, 64)
    {
        Ok(p) => p,
        Err(se) => {
            let err = GrainError::Storage(se);
            return match alloc_grain_error_term(env, &err) {
                Ok(w) => env.ret_raw(w),
                Err(e) => BifRet::err(e),
            };
        }
    };

    if page.keys.is_empty() && page.next_cursor.is_none() {
        let res = (|| -> Result<RawWord, BifErr> {
            let done_a = env.intern_atom("done")?;
            let zero_w = env.alloc_i64(0);
            env.alloc_tuple(&[done_a, zero_w])
        })();
        return match res {
            Ok(w) => env.ret_raw(w),
            Err(e) => BifRet::err(e),
        };
    }

    let target_schema = beam_type.options.schema;
    let code_hash = module_code_hash(&cs_view, &atoms, &beam_type.module_name, target_schema);
    let node_name = host.node_name_str();
    let creation = host.local_creation();

    let res = (|| -> Result<RawWord, BifErr> {
        let mut batch_items = Vec::new();
        for key in &page.keys {
            // Skip actively resident grains so rewrite never steals their live epoch!
            let is_live = host.slots.is_live_resident(key);
            if is_live {
                continue;
            }
            let Ok(loaded) = beam_type.store.fence_bump_and_load(key, 1) else {
                continue;
            };
            let snap_needs = loaded
                .snapshot
                .as_ref()
                .is_some_and(|s| s.schema < target_schema);
            let journal_needs = loaded.journal.iter().any(
                |r| matches!(r, JournalRecord::TurnStart { schema, .. } if *schema < target_schema),
            );
            if !snap_needs && !journal_needs {
                continue;
            }

            let snap_opt_w = if let Some(snap) = &loaded.snapshot {
                let (snap_schema, slab) = restore_snapshot_to_slab(
                    &host, snap, code_hash, &atoms, &nodes, &node_name, creation,
                )
                .map_err(|_| BifErr::BadArg)?;
                let st_w = slab
                    .copy_into_heap(&mut env.ctx.heap)
                    .map_err(|_| BifErr::SystemLimit)?;
                let some_a = env.intern_atom("some")?;
                let sc_w = env.alloc_i64(i64::from(snap_schema));
                env.alloc_tuple(&[some_a, sc_w, st_w])?
            } else {
                env.intern_atom("none")?
            };

            let mut j_items = Vec::new();
            for rec in &loaded.journal {
                if let JournalRecord::TurnStart {
                    turn_seq,
                    schema,
                    payload,
                    kind,
                    ..
                } = rec
                {
                    // A reminder turn's schema covers its payload, not its envelope.
                    let reminder;
                    let payload = if *kind == JournalTurnKind::Reminder {
                        reminder =
                            JournaledReminder::decode(payload).map_err(|_| BifErr::BadArg)?;
                        &reminder.payload_etf
                    } else {
                        payload
                    };
                    let p_w = decode_etf_into_bif(env, &nodes, &node_name, creation, payload)
                        .map_err(|_| BifErr::BadArg)?;
                    let seq_w = env.alloc_u64(*turn_seq);
                    let sch_w = env.alloc_i64(i64::from(*schema));
                    let tup = env.alloc_tuple(&[seq_w, sch_w, p_w])?;
                    j_items.push(tup);
                }
            }
            let j_list = env.alloc_proper_list(&j_items)?;
            let capture_w = env.alloc_resource(RewriteCapture {
                key: key.clone(),
                loaded: Mutex::new(Some(loaded)),
            });
            batch_items.push(env.alloc_tuple(&[capture_w, snap_opt_w, j_list])?);
        }

        let batch_a = env.intern_atom("batch")?;
        let mod_a = env.intern_atom(&beam_type.module_name)?;
        let ts_w = env.alloc_i64(i64::from(target_schema));
        let items_list = env.alloc_proper_list(&batch_items)?;
        let next_w = match page.next_cursor {
            Some(nc) => env.alloc_i64(nc as i64),
            None => env.intern_atom("none")?,
        };
        env.alloc_tuple(&[batch_a, mod_a, ts_w, items_list, next_w])
    })();
    match res {
        Ok(w) => env.ret_raw(w),
        Err(e) => BifRet::err(e),
    }
}

/// Commit an upcasted snapshot and journal batch item during `dreamvm_grain:rewrite/1`.
///
/// stability: internal
#[bif(
    module = "__dreamvm_host",
    name = "__bif_rewrite_commit_item__",
    arity = 3
)]
fn impl_bif_rewrite_commit_item<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(capture_raw), Some(snap_raw), Some(journal_raw)) = (
        args.first().map(|v| v.raw()),
        args.get(1).map(|v| v.raw()),
        args.get(2).map(|v| v.raw()),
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
        loaded.map(|loaded| (capture.key.clone(), loaded))
    }) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some((key, loaded)) = taken else {
        return env.ret_atom_str("skipped");
    };
    let epoch = loaded.epoch;
    let Some((host, atoms, _, cs_view, nodes)) = host_and_vm_for_bif(env) else {
        return env.ret_error_atom("notsup");
    };
    let Some(beam_type) = host.beam.get_type(&key.grain_type) else {
        return env.ret_atom_str("skipped");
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
            return env.ret_atom_str("skipped");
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
            let Ok((kind, bytes)) = pack_slab_snapshot_v1(
                &slab,
                target_schema,
                code_hash,
                GrainSnapPackMode::DurableDualLane,
                &atoms,
                &nodes,
                &node_name,
                creation,
            ) else {
                return env.ret_atom_str("skipped");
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
        let op_id = host.next_seq() & ((1u64 << 59) - 1);
        let caller_pid = env.self_pid;
        let host_spawn = Arc::clone(&host);
        let store_spawn = Arc::clone(&beam_type.store);
        host.spawn_blocking_io(move || {
            let res = store_spawn
                .replace_snapshot_and_journal(&key, epoch, snapshot.as_ref(), &journal)
                .map_err(GrainError::from);
            let Some((at, d, _, _)) = host_spawn.beam.vm_handles() else {
                return;
            };
            deliver_io_result_to_beam(&d, &at, caller_pid, op_id, |heap| match &res {
                Ok(()) => Ok(RawWord::atom(at.intern("ok"))),
                Err(err) => alloc_error_on_heap_mut(heap, &at, err),
            });
        });
        let wait_io = (|| -> Result<RawWord, BifErr> {
            let tag = env.intern_atom("wait_io")?;
            let id_w = env.alloc_i64(op_id as i64);
            env.alloc_tuple(&[tag, id_w])
        })();
        return match wait_io {
            Ok(w) => env.ret_raw(w),
            Err(e) => BifRet::err(e),
        };
    }
    let written = beam_type
        .store
        .replace_snapshot_and_journal(&key, epoch, snapshot.as_ref(), &journal)
        .map_err(GrainError::from);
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
            (
                env.intern_atom("epoch")?,
                env.alloc_i64(i64::try_from(h.epoch).unwrap_or(i64::MAX)),
            ),
            (
                env.intern_atom("mailbox_len")?,
                env.alloc_i64(i64::try_from(h.mailbox_len).unwrap_or(i64::MAX)),
            ),
            (
                env.intern_atom("turns")?,
                env.alloc_i64(i64::try_from(h.turns).unwrap_or(i64::MAX)),
            ),
            (
                env.intern_atom("reductions")?,
                env.alloc_i64(i64::try_from(h.reductions).unwrap_or(i64::MAX)),
            ),
            (
                env.intern_atom("memory_bytes")?,
                env.alloc_i64(i64::try_from(h.memory_bytes).unwrap_or(i64::MAX)),
            ),
        ];
        hot_items.push(env.alloc_map_from_pairs(&pairs)?);
    }
    let hot_list = env.alloc_proper_list(&hot_items)?;

    let pairs = [
        (
            env.intern_atom("registered_types")?,
            env.alloc_i64(info.registered_types as i64),
        ),
        (
            env.intern_atom("active_grains")?,
            env.alloc_i64(info.active_grains as i64),
        ),
        (
            env.intern_atom("forwarder_stubs")?,
            env.alloc_i64(info.forwarder_stubs as i64),
        ),
        (
            env.intern_atom("total_activations")?,
            env.alloc_i64(info.total_activations as i64),
        ),
        (
            env.intern_atom("total_passivations")?,
            env.alloc_i64(info.total_passivations as i64),
        ),
        (
            env.intern_atom("stale_epoch_kills")?,
            env.alloc_i64(info.stale_epoch_kills as i64),
        ),
        (
            env.intern_atom("active_reminders")?,
            env.alloc_i64(info.active_reminders as i64),
        ),
        (
            env.intern_atom("activations_in_flight")?,
            env.alloc_i64(i64::from(info.activations_in_flight)),
        ),
        (
            env.intern_atom("fast_lane_restores")?,
            env.alloc_i64(info.fast_lane_restores as i64),
        ),
        (
            env.intern_atom("etf_fallback_restores")?,
            env.alloc_i64(info.etf_fallback_restores as i64),
        ),
        (env.intern_atom("hot_grains")?, hot_list),
    ];
    env.alloc_map_from_pairs(&pairs)
}

/// `dreamvm_grain:info/0` implementation returning live grain host counters and hot grains.
///
/// stability: experimental
#[bif(module = "dreamvm_grain", name = "info", arity = 0)]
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
#[bif(module = "dreamvm_grain", name = "info", arity = 1)]
fn impl_bif_info_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(target_raw) = args.first().map(|v| v.raw()) else {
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
                    env.alloc_i64(active_for_type as i64),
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
                    env.alloc_i64(beam_actor.epoch.as_u64() as i64),
                ),
                (env.intern_atom("state_rev")?, env.alloc_i64(rev as i64)),
                (
                    env.intern_atom("turns")?,
                    env.alloc_i64(beam_actor.turns_completed.load(Ordering::Acquire) as i64),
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
                    env.alloc_i64(res_entry.epoch.as_u64() as i64),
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
#[bif(module = "__dreamvm_host", name = "__actor_claim_boot__", arity = 1)]
fn impl_actor_claim_boot<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(tok_i64) = args.first().and_then(|v| env.as_i64(v.raw())) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some((host, atoms, dir, cs_view, nodes)) = host_and_vm_for_bif(env) else {
        return env.ret_error_atom("notsup");
    };
    let Some(actor) = host.beam.actor_for_token(tok_i64 as u64) else {
        return env.ret_error_atom("not_found");
    };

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
            abort_beam_actor_on_boot_error(&host, &actor, &atoms, &dir, &nodes, err.clone());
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
    err: GrainError,
) {
    // A later activation's residence stays: only this epoch's entry is cleared.
    host.directory()
        .invalidate_if_epoch_at_most(&actor.key, actor.epoch);
    host.beam.unregister_actor(host, actor);
    let drained_envs = {
        let mut cell = actor.cell.lock().unwrap_or_else(PoisonError::into_inner);
        cell.stopped_with = Some(err.clone());
        core::mem::take(&mut cell.envelopes)
            .into_values()
            .collect::<Vec<BeamInboundKind>>()
    };
    for inbound in drained_envs {
        fail_inbound(host, atoms, dir, nodes, inbound, err.clone());
    }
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
#[bif(module = "__dreamvm_host", name = "__actor_fail_boot__", arity = 2)]
fn impl_actor_fail_boot<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(tok_i64), Some(reason_raw)) = (
        args.first().and_then(|v| env.as_i64(v.raw())),
        args.get(1).map(|v| v.raw()),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some((host, atoms, dir, _, nodes)) = host_and_vm_for_bif(env) else {
        return env.ret_atom_str("ok");
    };
    if let Some(actor) = host.beam.actor_for_token(tok_i64 as u64) {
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
        abort_beam_actor_on_boot_error(&host, &actor, &atoms, &dir, &nodes, err);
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
    module = "__dreamvm_host",
    name = "__actor_set_branch_replay__",
    arity = 3
)]
fn impl_actor_set_branch_replay<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(tok_i64), Some(turn_seq), Some(eff_raw)) = (
        args.first().and_then(|v| env.as_i64(v.raw())),
        args.get(1).and_then(|v| env.as_u64(v.raw())),
        args.get(2).map(|v| v.raw()),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some((host, _, _, _, _)) = host_and_vm_for_bif(env) else {
        return env.ret_atom_str("ok");
    };
    let Some(actor) = host.beam.actor_for_token(tok_i64 as u64) else {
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
                env.alloc_i64(br.meta.created_epoch_ms as i64),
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
#[bif(module = "__dreamvm_host", name = "__actor_begin_merge__", arity = 2)]
fn impl_actor_begin_merge<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(tok_i64), Some(eid_i64)) = (
        args.first().and_then(|v| env.as_i64(v.raw())),
        args.get(1).and_then(|v| env.as_i64(v.raw())),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some((host, atoms, dir, cs_view, nodes)) = host_and_vm_for_bif(env) else {
        return env.ret_atom_str("skip");
    };
    let Some(actor) = host.beam.actor_for_token(tok_i64 as u64) else {
        return env.ret_atom_str("skip");
    };
    if actor.zombie_killed.load(Ordering::Acquire) {
        return env.ret_atom_str("stop_zombie");
    }
    let env_id = eid_i64 as u64;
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
    let (main_state, main_rev) = {
        let mut cell = actor.cell.lock().unwrap_or_else(PoisonError::into_inner);
        cell.restore_main_state();
        cell.merging.clone_from(&branches);
        (cell.state.clone(), cell.state_rev)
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
                main_rev,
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
#[bif(module = "__dreamvm_host", name = "__actor_finish_merge__", arity = 2)]
fn impl_actor_finish_merge<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(tok_i64), Some(folded_raw)) = (
        args.first().and_then(|v| env.as_i64(v.raw())),
        args.get(1).map(|v| v.raw()),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some((host, atoms, dir, cs_view, nodes)) = host_and_vm_for_bif(env) else {
        return env.ret_error_atom("notsup");
    };
    let Some(actor) = host.beam.actor_for_token(tok_i64 as u64) else {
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
        let op_id = host.next_seq() & ((1u64 << 59) - 1);
        let caller_pid = env.self_pid;
        let host_spawn = Arc::clone(&host);
        let actor_spawn = Arc::clone(&actor);
        host.spawn_blocking_io(move || {
            let Some((at, d, cs, n)) = host_spawn.beam.vm_handles() else {
                return;
            };
            let outcome = finish_merge(&host_spawn, &actor_spawn, &at, &d, &n, &cs, folded);
            deliver_io_result_to_beam(&d, &at, caller_pid, op_id, |heap| match outcome {
                MergeFinish::Continue => Ok(RawWord::atom(at.intern("ok"))),
                MergeFinish::Retry => Ok(RawWord::atom(at.intern("retry"))),
                MergeFinish::Stop => Ok(RawWord::atom(at.intern("stop_zombie"))),
                MergeFinish::BootFailed(None) => match &folded_slab {
                    Some(slab) => slab
                        .copy_into_heap(heap)
                        .map_err(|_| GrainError::HandoffFailed("merge error copy failed".into())),
                    None => alloc_error_on_heap_mut(heap, &at, &GrainError::GrainNotFound),
                },
                MergeFinish::BootFailed(Some(err)) => alloc_error_on_heap_mut(heap, &at, &err),
            });
        });
        return ret_wait_io(env, op_id);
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
    cell.state_rev = live.main_rev.saturating_add(1);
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
#[bif(module = "__dreamvm_host", name = "__actor_init_state__", arity = 2)]
fn impl_actor_init_state<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(tok_i64), Some(st_raw)) = (
        args.first().and_then(|v| env.as_i64(v.raw())),
        args.get(1).map(|v| v.raw()),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some((host, _, _, _, _)) = host_and_vm_for_bif(env) else {
        return env.ret_atom_str("ok");
    };
    let Some(actor) = host.beam.actor_for_token(tok_i64 as u64) else {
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
    module = "__dreamvm_host",
    name = "__actor_begin_replay_turn__",
    arity = 2
)]
fn impl_actor_begin_replay_turn<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(tok_i64), Some(seq)) = (
        args.first().and_then(|v| env.as_i64(v.raw())),
        args.get(1).and_then(|v| env.as_u64(v.raw())),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some((host, _, _, _, _)) = host_and_vm_for_bif(env) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(actor) = host.beam.actor_for_token(tok_i64 as u64) else {
        return BifRet::err(BifErr::BadArg);
    };
    let (turn, effects) = {
        let mut cur = actor.cursor.lock().unwrap_or_else(PoisonError::into_inner);
        let Ok(Some(turn)) = cur.begin_next_replay_turn() else {
            return BifRet::err(BifErr::BadArg);
        };
        let Ok(effects) = cur.take_recorded_effects() else {
            return BifRet::err(BifErr::BadArg);
        };
        (turn, effects)
    };
    if turn.turn_seq != seq {
        return BifRet::err(BifErr::BadArg);
    }
    let resumed = turn.committed_reply.is_none();

    let slab = {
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
        });
        cell.state.clone()
    };
    let Some(slab) = slab else {
        return BifRet::err(BifErr::BadArg);
    };
    let res = (|| -> Result<RawWord, BifErr> {
        let st_w = slab
            .copy_into_heap(&mut env.ctx.heap)
            .map_err(|_| BifErr::SystemLimit)?;
        let ok_a = env.intern_atom("ok")?;
        env.alloc_tuple(&[ok_a, st_w])
    })();
    match res {
        Ok(w) => env.ret_raw(w),
        Err(e) => BifRet::err(e),
    }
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
    module = "__dreamvm_host",
    name = "__actor_finish_replay_turn__",
    arity = 4
)]
fn impl_actor_finish_replay_turn<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(tok_i64), Some(tag_raw), Some(st_raw), Some(reply_raw)) = (
        args.first().and_then(|v| env.as_i64(v.raw())),
        args.get(1).map(|v| v.raw()),
        args.get(2).map(|v| v.raw()),
        args.get(3).map(|v| v.raw()),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some((host, atoms, dir, _, nodes)) = host_and_vm_for_bif(env) else {
        return env.ret_atom_str("ok");
    };
    let Some(actor) = host.beam.actor_for_token(tok_i64 as u64) else {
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
    let reply_bytes = match tuple2(env, reply_raw) {
        _ if failed => {
            let tup = match env.intern_atom("error") {
                Ok(err_a) => env.alloc_tuple(&[err_a, reply_raw]),
                Err(e) => Err(e),
            };
            match tup.and_then(|t| {
                encode_word_to_etf(env, &nodes, &host.node_name_str(), host.local_creation(), t)
            }) {
                Ok(b) => b,
                Err(e) => return BifRet::err(e),
            }
        }
        Some([tag, reply]) if env.atom_str(tag).as_deref() == Some("reply") => {
            match encode_word_to_etf(
                env,
                &nodes,
                &host.node_name_str(),
                host.local_creation(),
                reply,
            ) {
                Ok(b) => b,
                Err(e) => return BifRet::err(e),
            }
        }
        _ => Vec::new(),
    };

    let (frame, diverged) = {
        let mut cell = actor.cell.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(frame) = cell.turn_stack.pop() else {
            return BifRet::err(BifErr::BadArg);
        };
        if failed {
            // A committed turn that fails on replay fails the activation.
            if frame.replay != TurnReplay::Resumed {
                return env.ret_atom_str("failed");
            }
            cell.undo_failed_turn(&frame);
        } else {
            cell.check_replay_effects_used();
        }
        let diverged = cell.replay_diverged;
        cell.replay_effects.clear();
        cell.replay_idx = 0;
        if diverged.is_none()
            && let Some(s) = new_slab
        {
            cell.state = Some(s);
            cell.state_rev = cell.state_rev.saturating_add(1);
        }
        (frame, diverged)
    };
    if let Some(turn_seq) = diverged {
        return match alloc_grain_error_term(env, &GrainError::ReplayDiverged { turn_seq }) {
            Ok(w) => env.ret_raw(w),
            Err(e) => BifRet::err(e),
        };
    }

    // A retried call gets a failed turn's error reply; a failed reminder occurrence is
    // delivered again.
    let cache_reply = !failed || frame.kind == JournalTurnKind::Call;
    let mut reply_bytes = reply_bytes;
    let abort = |reply: &[u8]| {
        actor
            .cursor
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .abort_turn(
                &actor.key,
                actor.epoch,
                actor.options.durability,
                actor.store.as_ref(),
                cache_reply.then_some(reply),
            )
            .map(drop)
    };
    let committed = if failed {
        let mut aborted = abort(&reply_bytes);
        if is_record_too_large(&aborted) && cache_reply {
            // The error reply is too large to store: the turn fails with one that fits.
            reply_bytes = match reply_too_large_etf(
                env,
                &nodes,
                &host.node_name_str(),
                host.local_creation(),
            ) {
                Ok(b) => b,
                Err(e) => return BifRet::err(e),
            };
            aborted = abort(&reply_bytes);
        }
        aborted
    } else {
        let finished = actor
            .cursor
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .finish_turn(
                &actor.key,
                actor.epoch,
                actor.options.durability,
                actor.store.as_ref(),
                &reply_bytes,
            )
            .map(drop);
        if is_record_too_large(&finished) && frame.kind == JournalTurnKind::Call {
            // The reply is too large to store: the resumed call fails with one that fits,
            // and its state changes are dropped.
            {
                let mut cell = actor.cell.lock().unwrap_or_else(PoisonError::into_inner);
                cell.state = frame.undo_state.clone();
                cell.state_rev = cell.state_rev.saturating_add(1);
            }
            reply_bytes = match reply_too_large_etf(
                env,
                &nodes,
                &host.node_name_str(),
                host.local_creation(),
            ) {
                Ok(b) => b,
                Err(e) => return BifRet::err(e),
            };
            abort(&reply_bytes)
        } else {
            finished
        }
    };
    match committed {
        Ok(_) => {
            if let Some(key) = frame.dedup_key.filter(|_| cache_reply) {
                actor
                    .dedup_ring
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .record(key, Arc::from(reply_bytes.as_slice()));
            }
            env.ret_atom_str("ok")
        }
        Err(err) => {
            if matches!(err, GrainError::StaleEpoch(_)) {
                abort_beam_actor_as_zombie(&host, &actor, &atoms, &dir, &nodes, &err);
            }
            match alloc_grain_error_term(env, &err) {
                Ok(w) => env.ret_raw(w),
                Err(e) => BifRet::err(e),
            }
        }
    }
}

/// Mark a BEAM grain actor ready to process queued inbound envelopes. Returns `stop` when
/// the activation is gone (aborted while it booted), so its process exits.
///
/// stability: internal
#[bif(module = "__dreamvm_host", name = "__actor_mark_ready__", arity = 1)]
fn impl_actor_mark_ready<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(tok_i64) = args.first().and_then(|v| env.as_i64(v.raw())) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some((host, atoms, dir, _, _)) = host_and_vm_for_bif(env) else {
        return env.ret_atom_str("stop");
    };
    let Some(actor) = host.beam.actor_for_token(tok_i64 as u64) else {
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
#[bif(module = "__dreamvm_host", name = "__actor_begin_turn__", arity = 2)]
fn impl_actor_begin_turn<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(tok_i64), Some(eid_i64)) = (
        args.first().and_then(|v| env.as_i64(v.raw())),
        args.get(1).and_then(|v| env.as_i64(v.raw())),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some((host, atoms, dir, cs_view, nodes)) = host_and_vm_for_bif(env) else {
        return env.ret_atom_str("skip");
    };
    let Some(actor) = host.beam.actor_for_token(tok_i64 as u64) else {
        return env.ret_atom_str("skip");
    };
    if actor.zombie_killed.load(Ordering::Acquire) {
        return env.ret_atom_str("stop_zombie");
    }

    let env_id = eid_i64 as u64;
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
                LocalTurnMode::Primary => cell.restore_main_state(),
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
                if actor.store.is_blocking_io() {
                    let op_id = host.next_seq() & ((1u64 << 59) - 1);
                    let caller_pid = env.self_pid;
                    let host_spawn = Arc::clone(&host);
                    let actor_spawn = Arc::clone(&actor);
                    let dispatch = delivery.dispatch();
                    host.spawn_blocking_io(move || {
                        let acked = host_spawn.ack_reminder_pub(
                            actor_spawn.store.as_ref(),
                            &actor_spawn.key,
                            actor_spawn.epoch,
                            dispatch,
                        );
                        if let Some(a) = ack {
                            a.resolve(acked.map(|()| Vec::new()));
                        }
                        if let Some((at, d, _, _)) = host_spawn.beam.vm_handles() {
                            deliver_io_result_to_beam(&d, &at, caller_pid, op_id, |_| {
                                Ok(RawWord::atom(at.intern("skip")))
                            });
                        }
                    });
                    return ret_wait_io(env, op_id);
                }
                let acked = host.ack_reminder_pub(
                    actor.store.as_ref(),
                    &actor.key,
                    actor.epoch,
                    delivery.dispatch(),
                );
                if let Some(a) = ack {
                    a.resolve(acked.map(|()| Vec::new()));
                }
                return env.ret_atom_str("skip");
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
                    let op_id = host.next_seq() & ((1u64 << 59) - 1);
                    let caller_pid = env.self_pid;
                    let host_spawn = Arc::clone(&host);
                    let actor_spawn = Arc::clone(&actor);
                    host.spawn_blocking_io(move || {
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
                            Ok(())
                        });
                        drop(cur);
                        let Some((at, d, _, n)) = host_spawn.beam.vm_handles() else {
                            return;
                        };
                        if let Err(gerr) = started {
                            abort_beam_actor_as_zombie(
                                &host_spawn,
                                &actor_spawn,
                                &at,
                                &d,
                                &n,
                                &gerr,
                            );
                            fail_reminder_ack(rem_ack, &gerr);
                            resolve_completed_callers(
                                &host_spawn,
                                &actor_spawn,
                                &at,
                                &d,
                                &n,
                                dedup_key,
                                caller_opt,
                                Err(gerr),
                            );
                            deliver_io_result_to_beam(&d, &at, caller_pid, op_id, |_| {
                                Ok(RawWord::atom(at.intern("stop_zombie")))
                            });
                            return;
                        }
                        {
                            let mut cell = actor_spawn
                                .cell
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner);
                            let cur_rev = cell.state_rev;
                            let undo_state = cell.state.clone();
                            cell.turn_stack.push(BeamTurnFrame {
                                env_id,
                                chain_id,
                                kind: turn_kind,
                                should_journal,
                                journal_req_id,
                                dedup_key,
                                caller: caller_opt,
                                reminder_ack: rem_ack,
                                journal_mode: BeamTurnJournalMode::Cursor,
                                observed_rev: cur_rev,
                                snapshot_on_commit: false,
                                replay: TurnReplay::Live,
                                undo_state,
                                undo_rev: cur_rev,
                                own_writes: 0,
                            });
                        }
                        deliver_io_result_to_beam(&d, &at, caller_pid, op_id, |heap| {
                            run_slab.copy_into_heap(heap).map_err(|_| {
                                GrainError::HandoffFailed("grain turn copy failed".into())
                            })
                        });
                    });
                    return ret_wait_io(env, op_id);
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
                    Ok(())
                });
                drop(cur);
                if let Err(gerr) = started {
                    // Deregister first, so a retry after the caller hears reaches a fresh
                    // activation rather than failing with this one.
                    abort_beam_actor_as_zombie(&host, &actor, &atoms, &dir, &nodes, &gerr);
                    fail_unstarted(caller_opt, gerr);
                    return env.ret_atom_str("stop_zombie");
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
        let cur_rev = cell.state_rev;
        let undo_state = cell.state.clone();
        cell.turn_stack.push(BeamTurnFrame {
            env_id,
            chain_id,
            kind: turn_kind,
            should_journal,
            journal_req_id,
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
    let inbound = {
        let mut cell = actor.cell.lock().unwrap_or_else(PoisonError::into_inner);
        cell.restore_main_state();
        cell.envelopes.remove(&env_id)
    };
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

/// Fail a host envelope without running it: its caller or reminder acknowledgement gets
/// `err`.
fn fail_grain_envelope(env: GrainEnvelope, err: &GrainError) {
    match env {
        GrainEnvelope::Call { reply, .. } => reply.resolve(Err(err.clone())),
        GrainEnvelope::Reminder {
            ack_tx: Some(ack), ..
        } => ack.resolve(Err(err.clone())),
        GrainEnvelope::MergeBranches { done, .. } => done.resolve(Err(err.clone())),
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

/// Install the branch state a main copy folded after `{enter_branch, ...}`. `Entered` is
/// `{ok, State}` or `{error, Reason}`. Returns `retry` to run the envelope on the branch, or
/// `skip` once a failed restore has failed the envelope.
///
/// stability: internal
#[bif(module = "__dreamvm_host", name = "__actor_enter_branch__", arity = 3)]
fn impl_actor_enter_branch<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(tok_i64), Some(eid_i64), Some(entered_raw)) = (
        args.first().and_then(|v| env.as_i64(v.raw())),
        args.get(1).and_then(|v| env.as_i64(v.raw())),
        args.get(2).map(|v| v.raw()),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some((host, atoms, dir, _, nodes)) = host_and_vm_for_bif(env) else {
        return env.ret_atom_str("skip");
    };
    let Some(actor) = host.beam.actor_for_token(tok_i64 as u64) else {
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
            (Ok(slab), None) => {
                cell.state = Some(Arc::new(slab));
                cell.state_rev = cell.state_rev.saturating_add(1);
                Ok(())
            }
            (_, Some(turn_seq)) => Err(GrainError::ReplayDiverged { turn_seq }),
            (Err(err), None) => Err(err),
        }
    };
    match entered {
        Ok(()) => env.ret_atom_str("retry"),
        Err(err) => {
            refuse_branch_entry(&host, &actor, &atoms, &dir, &nodes, eid_i64 as u64, err);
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
#[bif(module = "__dreamvm_host", name = "__actor_commit_turn__", arity = 5)]
fn impl_actor_commit_turn<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(tok_i64), Some(eid_i64), Some(kind_raw), Some(reply_raw), Some(state_raw)) = (
        args.first().and_then(|v| env.as_i64(v.raw())),
        args.get(1).and_then(|v| env.as_i64(v.raw())),
        args.get(2).map(|v| v.raw()),
        args.get(3).map(|v| v.raw()),
        args.get(4).map(|v| v.raw()),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(commit_kind) = env.atom_str(kind_raw) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some((host, atoms, dir, cs_view, nodes)) = host_and_vm_for_bif(env) else {
        return env.ret_atom_str("continue");
    };
    let Some(actor) = host.beam.actor_for_token(tok_i64 as u64) else {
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

    let new_slab_opt = if with_state {
        let Ok(s) = DetachedTermSlab::from_heap(&env.ctx.heap, state_raw) else {
            return BifRet::err(BifErr::SystemLimit);
        };
        Some(Arc::new(s))
    } else {
        None
    };

    let node_name = host.node_name_str();
    let creation = host.local_creation();

    // Pop matching frame & enforce `state_rev` lost-update protection!
    let (frame, conflict_err, remaining_depth, post_state_slab) = {
        let mut cell = actor.cell.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(pos) = cell
            .turn_stack
            .iter()
            .rposition(|f| f.env_id == eid_i64 as u64)
        else {
            return env.ret_atom_str("stop_zombie");
        };
        let frame = cell.turn_stack.remove(pos);
        if is_error {
            cell.undo_failed_turn(&frame);
        }

        if with_state && frame.observed_rev != cell.state_rev {
            let err = GrainError::ReentrantStateConflict {
                start_rev: frame.observed_rev,
                current_rev: cell.state_rev,
            };
            (frame, Some(err), cell.turn_stack.len(), cell.state.clone())
        } else {
            if let Some(new_s) = new_slab_opt {
                cell.state = Some(new_s);
                cell.state_rev = cell.state_rev.saturating_add(1);
            }
            (frame, None, cell.turn_stack.len(), cell.state.clone())
        }
    };

    // Pre-encode any heap-derived payloads before potentially offloading storage I/O.
    let err_wrapped = if conflict_err.is_none() && is_error {
        let err_a = match env.intern_atom("error") {
            Ok(a) => a,
            Err(e) => return BifRet::err(e),
        };
        let tup = match env.alloc_tuple(&[err_a, reply_raw]) {
            Ok(t) => t,
            Err(e) => return BifRet::err(e),
        };
        Some(
            encode_word_to_etf(env, &nodes, &node_name, creation, tup)
                .map_err(|_| GrainError::HandoffFailed("callback error encode failed".into())),
        )
    } else {
        None
    };
    let reply_bytes = if conflict_err.is_none()
        && !is_error
        && matches!(
            commit_kind.as_str(),
            "reply_with_state" | "reply_keep_state"
        ) {
        match encode_word_to_etf(env, &nodes, &node_name, creation, reply_raw) {
            Ok(b) => b,
            Err(e) => return BifRet::err(e),
        }
    } else {
        Vec::new()
    };
    let bounded_too_large_etf = if frame.kind == JournalTurnKind::Call && frame.should_journal {
        match reply_too_large_etf(env, &nodes, &node_name, creation) {
            Ok(b) => Some(b),
            Err(e) => return BifRet::err(e),
        }
    } else {
        None
    };
    let code_hash = module_code_hash(&cs_view, &atoms, &actor.module_name, actor.options.schema);

    let needs_blocking_io = actor.store.is_blocking_io()
        && if conflict_err.is_some() || is_error {
            frame.journal_mode_is_cursor()
                || (matches!(
                    frame.journal_mode,
                    BeamTurnJournalMode::ConcurrentLive { .. }
                ) && frame.should_journal)
        } else {
            frame.should_journal
                || matches!(
                    frame.journal_mode,
                    BeamTurnJournalMode::MinorityBranch { .. }
                )
                || frame.reminder_ack.is_some()
                || frame.snapshot_on_commit
                || actor.snapshot_retry.load(Ordering::Acquire)
        };

    if needs_blocking_io {
        let op_id = host.next_seq() & ((1u64 << 59) - 1);
        let caller_pid = env.self_pid;
        let host_spawn = Arc::clone(&host);
        let actor_spawn = Arc::clone(&actor);
        host.spawn_blocking_io(move || {
            let Some((at, d, _, n)) = host_spawn.beam.vm_handles() else {
                return;
            };
            let outcome = finish_commit_turn_io(
                &host_spawn,
                &actor_spawn,
                &at,
                &d,
                &n,
                frame,
                conflict_err,
                is_error,
                with_state,
                remaining_depth,
                post_state_slab,
                err_wrapped,
                reply_bytes,
                bounded_too_large_etf,
                code_hash,
                &node_name,
                creation,
            );
            deliver_io_result_to_beam(&d, &at, caller_pid, op_id, |_| {
                Ok(RawWord::atom(at.intern(outcome)))
            });
        });
        return ret_wait_io(env, op_id);
    }

    let outcome = finish_commit_turn_io(
        &host,
        &actor,
        &atoms,
        &dir,
        &nodes,
        frame,
        conflict_err,
        is_error,
        with_state,
        remaining_depth,
        post_state_slab,
        err_wrapped,
        reply_bytes,
        bounded_too_large_etf,
        code_hash,
        &node_name,
        creation,
    );
    env.ret_atom_str(outcome)
}

#[allow(clippy::too_many_arguments)]
fn finish_commit_turn_io(
    host: &GrainHost,
    actor: &BeamGrainActor,
    atoms: &AtomTable,
    dir: &PidSlotDirectory,
    nodes: &NodeIdentityTable,
    frame: BeamTurnFrame,
    conflict_err: Option<GrainError>,
    is_error: bool,
    with_state: bool,
    remaining_depth: usize,
    post_state_slab: Option<Arc<DetachedTermSlab>>,
    err_wrapped: Option<Result<Vec<u8>, GrainError>>,
    reply_bytes: Vec<u8>,
    bounded_too_large_etf: Option<Vec<u8>>,
    code_hash: [u8; 32],
    node_name: &str,
    creation: u32,
) -> &'static str {
    let stop_failed = |frame: BeamTurnFrame, err: GrainError| -> &'static str {
        abort_beam_actor_as_zombie(host, actor, atoms, dir, nodes, &err);
        fail_reminder_ack(frame.reminder_ack, &err);
        resolve_completed_callers(
            host,
            actor,
            atoms,
            dir,
            nodes,
            frame.dedup_key,
            frame.caller,
            Err(err),
        );
        "stop_zombie"
    };

    // 1. Handle `state_rev` lost-update conflict without clobbering the cell!
    if let Some(conflict) = conflict_err {
        if let Err(err) = abort_journaled_turn(actor, &frame, None) {
            return stop_failed(frame, err);
        }
        fail_reminder_ack(frame.reminder_ack, &conflict);
        resolve_completed_callers(
            host,
            actor,
            atoms,
            dir,
            nodes,
            frame.dedup_key,
            frame.caller,
            Err(conflict),
        );
        return after_turn(actor, remaining_depth);
    }

    // 2. Handle explicit callback `{error, Reason}` or uncaught exception!
    if is_error {
        let mut err_wrapped = err_wrapped
            .unwrap_or_else(|| Err(GrainError::HandoffFailed("callback error missing".into())));
        // A retried call gets the error reply; a failed reminder occurrence is delivered again.
        let cache_reply = frame.kind == JournalTurnKind::Call;
        let reply = err_wrapped.as_deref().ok().filter(|_| cache_reply);
        let mut aborted = abort_journaled_turn(actor, &frame, reply);
        if is_record_too_large(&aborted)
            && cache_reply
            && let Some(bounded) = bounded_too_large_etf
        {
            // The error reply is too large to store: the turn fails with one that fits.
            aborted = abort_journaled_turn(actor, &frame, Some(&bounded));
            err_wrapped = Ok(bounded);
        }
        if let Err(err) = aborted {
            return stop_failed(frame, err);
        }
        // The occurrence stays unacknowledged, so the reminder delivers it again.
        fail_reminder_ack(
            frame.reminder_ack,
            &GrainError::HandoffFailed("reminder callback failed".into()),
        );
        resolve_completed_callers(
            host,
            actor,
            atoms,
            dir,
            nodes,
            frame.dedup_key,
            frame.caller,
            err_wrapped,
        );
        return after_turn(actor, remaining_depth);
    }

    // The snapshot a committed turn asked for. The turn is already durable, so a failed one
    // is retried at the next commit instead of failing the turn.
    let write_snapshot = |slab: &DetachedTermSlab, turn_seq: u64| -> Result<(), GrainError> {
        let written = (|| {
            let (kind, bytes) = pack_slab_snapshot_v1(
                slab,
                actor.options.schema,
                code_hash,
                GrainSnapPackMode::DurableDualLane,
                atoms,
                nodes,
                node_name,
                creation,
            )?;
            let dedup = actor
                .dedup_ring
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let snap = build_snapshot_record(
                actor.epoch,
                turn_seq,
                actor.options.schema,
                kind,
                bytes,
                &dedup,
            );
            drop(dedup);
            actor
                .store
                .put_snapshot(&actor.key, actor.epoch.as_u64(), &snap, turn_seq)?;
            actor
                .journal_records_since_snapshot
                .store(0, Ordering::Release);
            Ok(())
        })();
        defer_failed_snapshot(&actor.key, written, &actor.snapshot_retry)
    };

    let note_journal = || {
        if frame.should_journal {
            let count = actor
                .journal_records_since_snapshot
                .fetch_add(1, Ordering::AcqRel)
                + 1;
            if should_auto_compact_journal(actor.options, count) {
                actor.snapshot_retry.store(true, Ordering::Release);
            }
        }
    };

    // 4. Commit durable journal / minority branch / snapshot!
    let mut journal_write_failed = false;
    // The turn's commit record, which holds its reply, exceeds the store's record limit.
    let mut commit_too_large = false;
    let storage_res = (|| -> Result<(), GrainError> {
        match &frame.journal_mode {
            BeamTurnJournalMode::None => {
                // A call's reply is recorded once by its primary's completion
                // (`resolve_completed_callers`); recording here too would
                // allocate and insert the same reply twice. A reminder
                // occurrence has no completion path, so its commit receipt
                // must be recorded here.
                if let Some(key @ DedupKey::Reminder(_)) = frame.dedup_key {
                    actor
                        .dedup_ring
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .record(key, Arc::from(reply_bytes.as_slice()));
                }
                Ok(())
            }
            BeamTurnJournalMode::Cursor => {
                let committed_seq = actor
                    .cursor
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .finish_turn(
                        &actor.key,
                        actor.epoch,
                        actor.options.durability,
                        actor.store.as_ref(),
                        &reply_bytes,
                    )
                    .inspect_err(|e| commit_too_large = is_too_large_error(e))?;
                note_journal();
                if let Some(req_id) = frame.dedup_key {
                    actor
                        .dedup_ring
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .record(req_id, Arc::from(reply_bytes.as_slice()));
                }
                if remaining_depth == 0
                    && let Some(slab) = &post_state_slab
                    && (frame.snapshot_on_commit
                        | actor.snapshot_retry.swap(false, Ordering::AcqRel))
                {
                    write_snapshot(slab, committed_seq)?;
                }
                Ok(())
            }
            BeamTurnJournalMode::ConcurrentLive {
                payload_etf,
                effects,
            } => {
                let mut cur = actor.cursor.lock().unwrap_or_else(PoisonError::into_inner);
                let turn_seq = cur
                    .begin_live_turn(false)
                    .inspect_err(|_| journal_write_failed = true)?;
                drop(cur);
                if frame.should_journal {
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
                        reply_bytes: reply_bytes.clone(),
                    });
                    actor
                        .store
                        .append_journal(&actor.key, actor.epoch.as_u64(), &records)
                        .inspect_err(|e| {
                            journal_write_failed = true;
                            commit_too_large = matches!(e, StorageError::RecordTooLarge { .. });
                        })?;
                }
                note_journal();
                if let Some(req_id) = frame.dedup_key {
                    actor
                        .dedup_ring
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .record(req_id, Arc::from(reply_bytes.as_slice()));
                }
                if remaining_depth == 0
                    && let Some(slab) = &post_state_slab
                    && (frame.snapshot_on_commit
                        | actor.snapshot_retry.swap(false, Ordering::AcqRel))
                {
                    write_snapshot(slab, turn_seq)?;
                }
                Ok(())
            }
            BeamTurnJournalMode::MinorityBranch {
                branch_id,
                payload_etf,
                effects,
            } => {
                if let Some(slab) = &post_state_slab {
                    let (kind, bytes) = pack_slab_snapshot_v1(
                        slab,
                        actor.options.schema,
                        code_hash,
                        GrainSnapPackMode::DurableDualLane,
                        atoms,
                        nodes,
                        node_name,
                        creation,
                    )?;
                    let j_turn = payload_etf.as_ref().map(|p| {
                        (
                            frame.kind,
                            frame.journal_req_id,
                            p.clone(),
                            effects.clone(),
                            reply_bytes.clone(),
                        )
                    });
                    let mut dedup_entries = actor
                        .dedup_ring
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .snapshot_entries();
                    if let Some(req_id) = frame.journal_req_id
                        && let Some(dk) = DedupKey::for_turn(frame.kind, req_id)
                    {
                        dedup_entries.push(DedupEntry {
                            key: dk,
                            reply_bytes: Arc::from(reply_bytes.as_slice()),
                        });
                    }
                    host.commit_minority_branch_turn_with_kind(
                        actor.store.as_ref(),
                        &actor.key,
                        *branch_id,
                        actor.options.schema,
                        kind,
                        bytes,
                        dedup_entries,
                        j_turn,
                        current_epoch_ms(),
                    )?;
                }
                Ok(())
            }
        }
    })();

    // A call whose reply is too large to journal fails instead of staying open, which would
    // make every reactivation resume it and fail the same way: its state changes are
    // dropped, and the caller and any retry get `{error, reply_too_large}`.
    if commit_too_large
        && frame.kind == JournalTurnKind::Call
        && let Some(bounded) = bounded_too_large_etf
    {
        {
            let mut cell = actor.cell.lock().unwrap_or_else(PoisonError::into_inner);
            let own_writes = frame.own_writes + u64::from(with_state);
            if own_writes > 0 && cell.state_rev == frame.undo_rev + own_writes {
                cell.state = frame.undo_state.clone();
                cell.state_rev = cell.state_rev.saturating_add(1);
            }
        }
        if let Err(err) = abort_journaled_turn(actor, &frame, Some(&bounded)) {
            return stop_failed(frame, err);
        }
        resolve_completed_callers(
            host,
            actor,
            atoms,
            dir,
            nodes,
            frame.dedup_key,
            frame.caller,
            Ok(bounded),
        );
        return after_turn(actor, remaining_depth);
    }

    if let Err(err) = storage_res {
        // A main copy drops the failed turn's branch state: its next branch turn starts
        // again from the stored branch.
        if matches!(
            frame.journal_mode,
            BeamTurnJournalMode::MinorityBranch { .. }
        ) && actor.branch.is_none()
            && remaining_depth == 0
        {
            actor
                .cell
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .restore_main_state();
        }
        // A journaled turn whose commit was not written must not be followed by another
        // turn, and its state, already in the cell, must never be served or saved: the
        // activation stops, and the next one resumes the turn or never saw it.
        let unterminated = journal_write_failed
            || frame.journal_mode_is_cursor()
                && actor
                    .cursor
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .active_turn_seq()
                    .is_some();
        // A branch activation stops after a failed branch write, so no queued turn builds on
        // the failed one: the next activation starts again from the stored branch.
        let failed_branch_activation = actor.branch.is_some()
            && matches!(
                frame.journal_mode,
                BeamTurnJournalMode::MinorityBranch { .. }
            );
        if unterminated || failed_branch_activation || matches!(err, GrainError::StaleEpoch(_)) {
            // Deregister before the failed reminder occurrence is rearmed, so its retry
            // reaches a fresh activation.
            return stop_failed(frame, err);
        }
        fail_reminder_ack(frame.reminder_ack, &err);
        resolve_completed_callers(
            host,
            actor,
            atoms,
            dir,
            nodes,
            frame.dedup_key,
            frame.caller,
            Err(err),
        );
        return after_turn(actor, remaining_depth);
    }

    actor.turns_completed.fetch_add(1, Ordering::Relaxed);
    actor
        .last_active_mono_ms
        .store(current_monotonic_ms(), Ordering::Release);

    if let Some((dispatch, ack_opt)) = frame.reminder_ack {
        let acked = host.ack_reminder_pub(actor.store.as_ref(), &actor.key, actor.epoch, dispatch);
        if let Some(a) = ack_opt {
            a.resolve(acked.map(|()| Vec::new()));
        }
    }

    resolve_completed_callers(
        host,
        actor,
        atoms,
        dir,
        nodes,
        frame.dedup_key,
        frame.caller,
        Ok(reply_bytes),
    );

    after_turn(actor, remaining_depth)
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
    const fn journal_mode_is_cursor(&self) -> bool {
        matches!(self.journal_mode, BeamTurnJournalMode::Cursor)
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
    let mut cursor = actor.cursor.lock().unwrap_or_else(PoisonError::into_inner);
    match &frame.journal_mode {
        BeamTurnJournalMode::Cursor => cursor
            .abort_turn(
                &actor.key,
                actor.epoch,
                actor.options.durability,
                actor.store.as_ref(),
                reply,
            )
            .map(drop),
        BeamTurnJournalMode::ConcurrentLive { payload_etf, .. } if frame.should_journal => {
            let turn_seq = cursor.begin_live_turn(false)?;
            cursor.abort_turn(
                &actor.key,
                actor.epoch,
                actor.options.durability,
                actor.store.as_ref(),
                None,
            )?;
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

/// `{error, reply_too_large}`: the reply of a call whose own reply, or error reply, is too
/// large to store.
fn reply_too_large_etf(
    env: &mut CoreBifEnv<'_, '_, '_>,
    nodes: &NodeIdentityTable,
    node_name: &str,
    creation: u32,
) -> Result<Vec<u8>, BifErr> {
    let err_a = env.intern_atom("error")?;
    let reason = env.intern_atom("reply_too_large")?;
    let tup = env.alloc_tuple(&[err_a, reason])?;
    encode_word_to_etf(env, nodes, node_name, creation, tup)
}

/// Check whether an idle BEAM grain actor should enter passivation freeze.
///
/// stability: internal
#[bif(
    module = "__dreamvm_host",
    name = "__actor_check_idle_passivate__",
    arity = 4
)]
fn impl_actor_check_idle_passivate<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(tok_i64), Some(force_raw), Some(now_i64), Some(done_i64)) = (
        args.first().and_then(|v| env.as_i64(v.raw())),
        args.get(1).map(|v| v.raw()),
        args.get(2).and_then(|v| env.as_i64(v.raw())),
        args.get(3).and_then(|v| env.as_i64(v.raw())),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    let force = env.atom_str(force_raw).as_deref() == Some("true");
    let Some((host, atoms, dir, _, _)) = host_and_vm_for_bif(env) else {
        return env.ret_atom_str("not_idle");
    };
    let Some(actor) = host.beam.actor_for_token(tok_i64 as u64) else {
        return env.ret_atom_str("not_idle");
    };

    if !force {
        let Some(idle_dur) = actor.options.idle_timeout else {
            return env.ret_atom_str("not_idle");
        };
        let idle_ms = u64::try_from(idle_dur.as_millis()).unwrap_or(u64::MAX);
        let last = actor.last_active_mono_ms.load(Ordering::Acquire);
        if (now_i64 as u64).saturating_sub(last) < idle_ms {
            return env.ret_atom_str("not_idle");
        }
    }

    let slab = {
        let mut cell = actor.cell.lock().unwrap_or_else(PoisonError::into_inner);
        if !cell.turn_stack.is_empty() || !cell.envelopes.is_empty() {
            if done_i64 != 0
                && let Some(resp) = cell.freeze_done_tokens.remove(&(done_i64 as u64))
            {
                resp.resolve(Ok(Vec::new()));
            }
            return env.ret_atom_str("not_idle");
        }
        // Passivation saves the main copy, never a branch state.
        cell.restore_main_state();
        // A stopped activation has no state to save and does not freeze.
        let Some(slab) = cell.state.clone() else {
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
                (done_i64 != 0)
                    .then(|| cell.freeze_done_tokens.remove(&(done_i64 as u64)))
                    .flatten()
            };
            if let Some(d) = done {
                d.resolve(Err(GrainError::HandoffFailed(
                    "BEAM grain state does not fit the process heap for passivate/1".into(),
                )));
            }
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
    module = "__dreamvm_host",
    name = "__actor_finalize_passivate__",
    arity = 4
)]
fn impl_actor_finalize_passivate<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(tok_i64), Some(outcome_raw), Some(drained_raw), Some(done_i64)) = (
        args.first().and_then(|v| env.as_i64(v.raw())),
        args.get(1).map(|v| v.raw()),
        args.get(2).map(|v| v.raw()),
        args.get(3).and_then(|v| env.as_i64(v.raw())),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some((host, atoms, dir, cs_view, nodes)) = host_and_vm_for_bif(env) else {
        return env.ret_atom_str("passivated");
    };
    let Some(actor) = host.beam.actor_for_token(tok_i64 as u64) else {
        return env.ret_atom_str("passivated");
    };

    let mut drained_ids = Vec::new();
    for item in collect_raw_list(env, drained_raw).unwrap_or_default() {
        if let Some(id) = env.as_i64(item) {
            drained_ids.push(id as u64);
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
        let op_id = host.next_seq() & ((1u64 << 59) - 1);
        let caller_pid = env.self_pid;
        let host_spawn = Arc::clone(&host);
        let actor_spawn = Arc::clone(&actor);
        host.spawn_blocking_io(move || {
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
                done_i64,
                true,
            );
            deliver_io_result_to_beam(&d, &at, caller_pid, op_id, |_| {
                Ok(RawWord::atom(at.intern(outcome)))
            });
        });
        return ret_wait_io(env, op_id);
    }

    let outcome = finish_beam_passivation_io(
        &host,
        &actor,
        &atoms,
        &dir,
        &nodes,
        prepared,
        drained_ids,
        done_i64,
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
    done_i64: i64,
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
            abort_beam_actor_as_zombie(host, actor, atoms, dir, nodes, &err);
            let done = (done_i64 != 0)
                .then(|| {
                    actor
                        .cell
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .freeze_done_tokens
                        .remove(&(done_i64 as u64))
                })
                .flatten();
            if let Some(d) = done {
                d.resolve(Err(err));
            }
            return "passivated";
        }
        // Never retire a grain whose state was not saved: it keeps running and gets back,
        // in order, the mail it drained and the mail that arrived during the freeze.
        let done = {
            let mut cell = actor.cell.lock().unwrap_or_else(PoisonError::into_inner);
            resignal_drained(atoms, dir, actor, &cell, drained_ids);
            resume_after_freeze(host, atoms, dir, actor, &mut cell);
            (done_i64 != 0)
                .then(|| cell.freeze_done_tokens.remove(&(done_i64 as u64)))
                .flatten()
        };
        if let Some(d) = done {
            d.resolve(Err(err));
        }
        return "keep_running";
    }

    let (pre_envs, expires_at_ms, done_resp) = {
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
        for merge in resident_only {
            fail_grain_envelope(merge, &GrainError::GrainNotFound);
        }
        let done = if done_i64 != 0 {
            cell.freeze_done_tokens.remove(&(done_i64 as u64))
        } else {
            None
        };
        (pre, expires_at_ms, done)
    };

    host.beam.unregister_actor(host, actor);

    // Mail that arrived while the grain passivated goes to its next activation; when that
    // activation fails, the mail and the passivation request get its error.
    let hand_on = |pre_envs: Vec<GrainEnvelope>, done_resp: Option<ReplyResponder>| {
        let handed_on = match host.resolve_or_activate_beam(&actor.key) {
            Ok(next_actor) => {
                for ge in pre_envs {
                    host.enqueue_envelope_to_beam_actor(&next_actor, ge);
                }
                Ok(Vec::new())
            }
            Err(err) => {
                for ge in pre_envs {
                    fail_grain_envelope(ge, &err);
                }
                Err(err)
            }
        };
        if let Some(d) = done_resp {
            d.resolve(handed_on);
        }
    };

    // The passivated activation's residence retires either way.
    host.record_passivation_pub(&actor.key, actor.epoch);
    if !pre_envs.is_empty() {
        if on_blocking_thread || host.slots.is_live_resident(&actor.key) {
            hand_on(pre_envs, done_resp);
        } else {
            let host_spawn = Arc::clone(host);
            let key_spawn = actor.key.clone();
            host.spawn_blocking_io(move || {
                let handed_on = match host_spawn.resolve_or_activate_beam(&key_spawn) {
                    Ok(next_actor) => {
                        for ge in pre_envs {
                            host_spawn.enqueue_envelope_to_beam_actor(&next_actor, ge);
                        }
                        Ok(Vec::new())
                    }
                    Err(err) => {
                        for ge in pre_envs {
                            fail_grain_envelope(ge, &err);
                        }
                        Err(err)
                    }
                };
                if let Some(d) = done_resp {
                    d.resolve(handed_on);
                }
            });
        }
        return "reactivated";
    }
    host.slots.mark_passivated_stub(&actor.key, expires_at_ms);
    if let Some(d) = done_resp {
        d.resolve(Ok(Vec::new()));
    }
    "passivated"
}

/// Complete BEAM grain freeze for live cluster teleportation.
///
/// stability: internal
#[cfg(all(feature = "cluster", feature = "tokio"))]
#[bif(
    module = "__dreamvm_host",
    name = "__actor_complete_handoff_freeze__",
    arity = 3
)]
fn impl_actor_complete_handoff_freeze<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(tok_i64), Some(htok_i64), Some(drained_raw)) = (
        args.first().and_then(|v| env.as_i64(v.raw())),
        args.get(1).and_then(|v| env.as_i64(v.raw())),
        args.get(2).map(|v| v.raw()),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some((host, atoms, dir, cs_view, nodes)) = host_and_vm_for_bif(env) else {
        return env.ret_atom_str("ok");
    };
    let Some(actor) = host.beam.actor_for_token(tok_i64 as u64) else {
        return env.ret_atom_str("ok");
    };

    let mut drained_ids = Vec::new();
    for item in collect_raw_list(env, drained_raw).unwrap_or_default() {
        if let Some(id) = env.as_i64(item) {
            drained_ids.push(id as u64);
        }
    }

    let code_hash = module_code_hash(&cs_view, &atoms, &actor.module_name, actor.options.schema);
    let (tx, state_slab) = {
        let mut cell = actor.cell.lock().unwrap_or_else(PoisonError::into_inner);
        // A freeze no migration of this activation is waiting on changes nothing: the
        // activation serves on, and its drained mail is signalled again. A migration that
        // gave up on its freeze stopped the activation, which then has no token to complete.
        let Some(tx) = cell.handoff_tokens.remove(&(htok_i64 as u64)) else {
            resignal_drained(&atoms, &dir, &actor, &cell, drained_ids);
            return env.ret_atom_str("keep_running");
        };
        cell.restore_main_state();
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
            fail_grain_envelope(env, &err);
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

    /// Compile `source` as `module`, load it, and run `module:run/0`, which must return `ok`.
    pub(crate) fn boot_probe(module: &str, source: &str) -> VmIsolate {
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

        let mut vm = VmIsolate::with_config(VmIsolateConfig {
            schedulers: 2,
            multi_threaded: true,
            ..VmIsolateConfig::default()
        });
        vm.configure_code_path(CodePath::from_dirs(otp.ebin_dirs().expect("OTP ebin dirs")));
        vm.preload_boot_support_modules()
            .expect("preload boot support modules");
        vm.load_file(tmp.path().join(format!("{module}.beam")))
            .expect("load probe");
        match vm.run_scheduled_etf(module, "run", &[]) {
            Ok(ExecOutcome::Value(erly_etf::Term::Atom(ref a))) if a.as_str() == "ok" => {}
            other => panic!("{module}:run/0 returned {other:?}"),
        }
        vm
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
            GrainError::GrainNotFound,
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
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::Duration;

    use dreamvm_core_actor::grain::{
        ChainId, GrainError, GrainOptions, InMemoryGrainStore, MAX_COALESCED_WAITERS,
        ReentrancyPolicy, RequestId,
    };
    use dreamvm_core_bif::nif_rustler_bridge::DetachedTermSlab;
    use dreamvm_core_heap::region::RegionOwner;
    use dreamvm_core_word::{AtomTable, RawWord};
    use tokio::sync::Notify;

    use super::{PendingCaller, create_forwarding_responder};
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
        type Cast = ();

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
        let cancelled = Arc::new(AtomicBool::new(false));
        for cancel_token in 0..MAX_COALESCED_WAITERS as u64 {
            let caller = PendingCaller::Beam {
                caller_pid: RawWord::pid(1, 0),
                reply_ref: Arc::clone(&reply_ref),
                cancelled: Arc::clone(&cancelled),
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

        cancelled.store(true, Ordering::Release);
        let (live_reply, live) = ReplyResponder::new_async();
        send(live_reply).await;
        // The turn is still held, so only admitting the live retry can drop these callers.
        tokio::time::timeout(Duration::from_secs(10), async {
            while Arc::strong_count(&cancelled) > 1 {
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
        assert_eq!(watch.live_grains.load(Ordering::Relaxed), 0);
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
        assert_eq!(watch.live_grains.load(Ordering::Relaxed), 1);
        watch.dec_live();
        assert_eq!(watch.live_grains.load(Ordering::Relaxed), 0);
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

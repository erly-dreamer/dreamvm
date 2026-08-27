//! Per-scheduler process storage and lifecycle coordination.
//!
//! A `ProcessTable` owns the [`Process`] records resident on one scheduler. The
//! owning scheduler mutates it through `&mut`; sibling tables communicate by
//! staging typed effects rather than sharing mutable process records. Tables in
//! one VM share the pid generator, name and alias registries, live-pid view,
//! inbound registered-name monitor index, spawn and pending-work defaults, and
//! inbox directory.
//!
//! # Spawn coordination
//!
//! Spawn allocates a pid, constructs a process, publishes its shared registry
//! entries, and returns the pid to the scheduler for task creation and run-queue
//! placement.
//!
//! # Exit propagation
//!
//! `exit_process` performs the full BEAM exit sequence:
//!
//! 1. Mark the process as `Exiting`.
//! 2. For each linked PID: deliver an exit signal (BEAM semantics per
//!    `SignalDispatch::deliver_exit_signal`).
//! 3. For each monitor-in entry: deliver `{'DOWN', Ref, process, Pid, Reason}`
//!    to the observer's mailbox.
//! 4. Unregister any name and aliases held by the dying process (BEAM: the name
//!    is freed when the owning process exits; `erts_unregister_name` clears
//!    `proc->common.u.alive.reg` on process cleanup).
//! 5. Mark the process as `Exited` and remove it from the table.
//!
//! # Registered names
//!
//! The local name registry (`name_to_id` / `id_to_name`) is the
//! `erlang:register/2` / `erlang:whereis/1` registry, entirely separate from
//! the distributed REG_SEND routing in `dreamvm-node`. The two serve different
//! purposes:
//!
//! - Local registry (this module): maps atom names to a local target
//!   ([`RegName`], a pid OR a port) for `erlang:register/2`,
//!   `erlang:whereis/1`, `erlang:unregister/1`, and `erlang:registered/0`.
//!   BEAM semantics per OTP `erts_register_name`, which accepts an internal
//!   pid OR an internal port.
//! - Distribution routing maps remote registered names at the node and
//!   connection layers.
//!
//! OTP invariant: a name may be held by at most one live target, and a
//! target may hold at most one registered name at a time (enforced via the
//! reverse lookup `id_to_name`). See `erts_register_name` for the
//! `am_registered_name` guard.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
#[cfg(feature = "term-heap-kernel-migration")]
use std::num::NonZeroUsize;
use std::sync::{Arc, RwLock};

#[cfg(not(feature = "term-heap-kernel-migration"))]
use crate::inbox::{NifSendReservation, StagedEntry, StagedSignal};
use crate::inbox_directory::InboxDirectory;
#[cfg(feature = "test-observability")]
use crate::message_observation::{
    AliasStageOutcome, LocalDeliveryOutcome, MailboxTargetState, MessageCounters, MessageSnapshot,
};
use dreamvm_atom_table::AtomTable;
use dreamvm_bif_traits::{
    ExportLookup, LocalPidDomain, NativeSpawner, TraceCodeBarrier, TraceMatchSpecValidator,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_mailbox::SweepAction;
use dreamvm_resources::cross_sched::Sender as CrossSchedSenderT;
use dreamvm_resources::cross_sched::{CrossSchedSignal, CrossSchedulerActivity};

/// A cross-scheduler inbox sender carrying [`CrossSchedSignal`] (multi-scheduler R2).
type CrossSchedSender = CrossSchedSenderT<CrossSchedSignal>;

/// A delivery-wake sender carrying one exact route observation.
type RoutedCrossSchedSender = CrossSchedSenderT<crate::RoutedPidSignal>;

/// Resolve the static scheduler chosen for a process at initial placement.
type PlacementHomeResolver = Box<dyn Fn(&Pid) -> Option<usize> + Send + Sync>;

/// Scheduler-installed hook for ordinary receive tracing at mailbox enqueue.
///
/// The process layer owns the single message-visibility point but not trace
/// term construction or tracer routing. A scheduler installs the trace
/// implementation from `dreamvm-bif-erlang`; bare `ProcessTable` tests leave
/// the hook absent.
pub type ReceiveTraceHook = fn(&mut crate::ResidentOps<'_>, &Pid, &Term);

/// Whether a [`CrossSchedSignal`] is a DELIVERY signal: one that ends up in the
/// target process's `Inbox` (as a message or a drained signal) and is therefore
/// subject to per-sender FIFO against the target's message stream.
///
/// These are the signals routed through the receiver's `InboxProducer` (the
/// decoupled-delivery path). The COORDINATION signals (`IntrospectRequest` /
/// `IntrospectReply` / `CheckProcessCode`, which act on the owning scheduler's
/// live `Process`/table state, not a mailbox), plus the `Wake` hint (the wakeup
/// half of the
/// split), are NOT mailbox-ordered and keep the per-scheduler-inbox transport.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn is_cross_sched_delivery(signal: &CrossSchedSignal) -> bool {
    matches!(
        signal,
        CrossSchedSignal::Send { .. }
            | CrossSchedSignal::Exit { .. }
            | CrossSchedSignal::Link { .. }
            | CrossSchedSignal::Unlink { .. }
            | CrossSchedSignal::UnlinkAck { .. }
            | CrossSchedSignal::Monitor { .. }
            | CrossSchedSignal::Demonitor { .. }
            | CrossSchedSignal::MonitorDown { .. }
            | CrossSchedSignal::GroupLeader { .. }
            | CrossSchedSignal::SystemTask { .. }
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
enum CrossSchedRouteOutcome {
    NotRouted,
    TransferHandoff,
    HandledWithoutTransfer,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl CrossSchedRouteOutcome {
    const fn handled(self) -> bool {
        !matches!(self, Self::NotRouted)
    }
}
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_gc::OwnedTermFanout;
use dreamvm_term::{
    AtomIndex, LocalPidIdentityKey, LocalRefIdentityKey, OffHeapTerm, Pid, Port as DreamPort,
    Ref as DreamRef, ReprView, Term, VmIdentityDomain,
};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{
    ExecutionWord, OwnedTerm, OwnedTermCohort, SchedulerTermLease, TermDomainOwner,
    VmIdentityRuntimeOwner,
};
use dreamvm_timer::{TimerRootAuthority, TimerWheel};
use erly_symbols::NodeName;

#[cfg(feature = "term-heap-kernel-migration")]
use crate::PortMonitorOut;
use crate::alias_registry::{CompletionSender, SharedAliasRegistry};
use crate::dist_spawn_cleanup_limit::DistributedSpawnCleanupLimit;
use crate::live_set::{DirectoryGeneration, PublicationPhase, RouteEpoch, SharedLiveSet};
use crate::name_registry::{RegisteredId, SharedNameRegistry};
use crate::pending_work_limits::{
    PendingWorkDefaultsCache, PendingWorkDefaultsStore, PendingWorkKind, PendingWorkLimit,
    PendingWorkLimits,
};
use crate::pid_directory::{
    FreshPidReservation, PidActivationError, PidDirectory, PidMigrationError, ResidentCloseClaim,
    ResolvedPidRoute, ResolvedPidRouteState,
};
use crate::pid_gen::PidGenerator;
use crate::process::{
    ExitStatusReason, FiberPark, OutgoingMonitorTarget, PendingIntrospect, PidRegistrySet,
    PortRegistryMap, Process, ProcessPriority, ProcessStatus, SpawnDefaultsStore, SpawnIntent,
    SpawnOpts, TrapFuture, process_status_atom_name,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use crate::process::{FiberCallTarget, MsgToken, PreparedSpawnParent, SeqTraceToken};
#[cfg(feature = "term-heap-kernel-migration")]
use crate::process::{PreparedResidentSeqTraceExit, ProcessAdmission};
use crate::process_services::{self, ProcessServices};
use crate::resident_owner::ResidentOwner;
use crate::signal_queue::Signal;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use crate::signal_queue::SystemTaskKind;
use crate::signals::{ExitReason, MonitorRef, SignalDispatch};

/// The node name of an un-distributed VM (OTP's `nonode@nohost`). `local_node()`
/// equals this iff distribution has never been started -- so there are no
/// connections, no `dist_links`, and no remote linkers/monitors. Used to skip
/// parking provably-undeliverable outbound dist signals (the
/// `pending_dist_link_exits` leak on the non-daemon drive paths).
const NON_DISTRIBUTED_NODE: &str = "nonode@nohost";

// ---------------------------------------------------------------------------
// SpawnLimitError -- error from try_spawn / try_spawn_link
// ---------------------------------------------------------------------------

/// The `+P` limit or exact process-publication capacity prevented creation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpawnLimitError;

impl std::fmt::Display for SpawnLimitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "process admission capacity reached (system_limit)")
    }
}

impl std::error::Error for SpawnLimitError {}

/// Execution state installed before a new process becomes observable.
///
/// Legacy direct scheduler and runtime-helper admission retains its immediately
/// [`ProcessStatus::Runnable`] classification. BEAM spawn BIFs publish a
/// detached [`SpawnIntent`] first and remain
/// [`ProcessStatus::Created`] until the scheduler turns that intent into the
/// process's task.
#[cfg(not(feature = "term-heap-kernel-migration"))]
enum InitialExecution {
    Runnable,
    PendingSpawn(SpawnIntent),
}

// ---------------------------------------------------------------------------
// DistSpawnOptions -- the DOP_SPAWN_REQUEST option grammar
// ---------------------------------------------------------------------------

/// The `Opts` element of an inbound `DOP_SPAWN_REQUEST` was outside the set the
/// receiver accepts.
///
/// The receiver answers a `DOP_SPAWN_REPLY` carrying the atom `badopt` with a
/// zero flag word, and keeps the connection. It is emphatically NOT a framing
/// fault: OTP reaches its `invalid_message` label (which does tear the
/// connection down) only for structural faults -- wrong control-tuple arity, a
/// non-external ref or pid, a non-pid group leader, a malformed MFA. Option
/// grammar is not structure.
///
/// OTP: `erts_parse_spawn_opts` (`erl_process.c:12222`) returns `<0` for a bad
/// option and `1` for an improper list; `dist.c:2930-2935` maps ANY non-zero
/// return to `error = am_badopt`. Its `if (opts_error > 1) goto
/// invalid_message` guard at `dist.c:2933` is dead code -- the parser never
/// returns a value greater than 1 (`erl_process.c:12425-12427` is the only
/// positive return, and it returns exactly `1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BadSpawnOpt;

impl std::fmt::Display for BadSpawnOpt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("spawn request option list outside the accepted set")
    }
}

impl std::error::Error for BadSpawnOpt {}

/// A validated `DOP_SPAWN_REQUEST` option list.
///
/// Produced by [`ProcessState::parse_dist_spawn_opts`]. `link` and `monitor`
/// drive the relationship bookkeeping and the reply flag word; `spawn_opts`
/// carries the process-creation options the child is spawned with.
#[derive(Debug, Clone, Default)]
pub struct DistSpawnOptions {
    /// The `link` option was present (bare atom or `{link, LinkOpts}`).
    pub link: bool,
    /// The `monitor` option was present (bare atom or `{monitor, MonOpts}`).
    pub monitor: bool,
    /// Process-creation options for the new child.
    pub spawn_opts: SpawnOpts,
}

/// Returns `true` when `term` is the atom named `name`.
fn term_is_atom(term: &Term, name: &str) -> bool {
    matches!(term.view(), ReprView::Atom(a) if a.atom().as_str() == name)
}

/// Read `{max_heap_size, N | #{...}}`'s value into `out`, OTP-faithfully.
///
/// Mirrors `erts_max_heap_size` (`erl_gc.c:3794-3842`): a non-negative small
/// integer, or a map whose `size` key is mandatory and whose `kill`,
/// `error_logger` and `include_shared_binaries` keys must each be `true` or
/// `false`. Anything else is a bad option.
fn read_max_heap_size(val: &Term, out: &mut SpawnOpts) -> Result<(), BadSpawnOpt> {
    fn read_bool(v: &Term) -> Result<bool, BadSpawnOpt> {
        if term_is_atom(v, "true") {
            Ok(true)
        } else if term_is_atom(v, "false") {
            Ok(false)
        } else {
            Err(BadSpawnOpt)
        }
    }
    fn apply_size(n: i64, out: &mut SpawnOpts) -> Result<(), BadSpawnOpt> {
        if n < 0 {
            return Err(BadSpawnOpt);
        }
        out.max_heap_size = (n != 0).then_some(n as usize);
        Ok(())
    }

    // The integer form supplies `size` directly; in the map form `size` is
    // mandatory and every other key is optional.
    let entries: Vec<(&Term, &Term)> = match val.view() {
        ReprView::Int(n) => return apply_size(n, out),
        ReprView::Map(map) => map.iter().map(|(k, v)| (k, v)).collect(),
        ReprView::HamtMap(map) => map.iter().collect(),
        _ => return Err(BadSpawnOpt),
    };
    let mut saw_size = false;
    for (k, v) in entries {
        if term_is_atom(k, "size") {
            let ReprView::Int(n) = v.view() else {
                return Err(BadSpawnOpt);
            };
            apply_size(n, out)?;
            saw_size = true;
        } else if term_is_atom(k, "kill") {
            out.max_heap_size_kill = Some(read_bool(v)?);
        } else if term_is_atom(k, "error_logger") {
            out.max_heap_size_error_logger = Some(read_bool(v)?);
        } else if term_is_atom(k, "include_shared_binaries") {
            // Validated and dropped: DREAM's per-spawn opts carry no slot for
            // it, so the VM-wide default governs.
            read_bool(v)?;
        }
        // Unknown map keys are ignored: `erts_maps_get` only looks up the four
        // keys above and never sees the rest.
    }
    if saw_size { Ok(()) } else { Err(BadSpawnOpt) }
}

/// Validate a `{link, LinkOpts}` value list.
///
/// OTP `erts_link_opts` (`bif.c:670-694`): a proper list whose only accepted
/// element is the atom `priority`.
fn validate_link_opts(val: &Term) -> Result<(), BadSpawnOpt> {
    let mut cur = val;
    loop {
        match cur.view() {
            ReprView::Nil => return Ok(()),
            ReprView::Cons(head, tail) => {
                if !term_is_atom(head, "priority") {
                    return Err(BadSpawnOpt);
                }
                cur = tail;
            }
            _ => return Err(BadSpawnOpt),
        }
    }
}

/// Validate a `{monitor, MonOpts}` value list.
///
/// OTP `erts_monitor_opts` (`bif.c:697-751`): a proper list of the atom
/// `priority`, `{alias, explicit_unalias | demonitor | reply_demonitor}`, or
/// `{tag, Term}`. Any other element -- including a tuple of any arity other
/// than two -- rejects the whole option.
fn validate_monitor_opts(val: &Term) -> Result<(), BadSpawnOpt> {
    let mut cur = val;
    loop {
        match cur.view() {
            ReprView::Nil => return Ok(()),
            ReprView::Cons(head, tail) => {
                if !term_is_atom(head, "priority") {
                    let ReprView::Tuple(elems) = head.view() else {
                        return Err(BadSpawnOpt);
                    };
                    if elems.len() != 2 {
                        return Err(BadSpawnOpt);
                    }
                    if term_is_atom(&elems[0], "alias") {
                        if !term_is_atom(&elems[1], "explicit_unalias")
                            && !term_is_atom(&elems[1], "demonitor")
                            && !term_is_atom(&elems[1], "reply_demonitor")
                        {
                            return Err(BadSpawnOpt);
                        }
                    } else if !term_is_atom(&elems[0], "tag") {
                        // `{tag, T}` accepts any term as the tag.
                        return Err(BadSpawnOpt);
                    }
                }
                cur = tail;
            }
            _ => return Err(BadSpawnOpt),
        }
    }
}

// ---------------------------------------------------------------------------
// DistSpawnOutcome -- transport-neutral result of applying a remote
// DOP_SPAWN_REQUEST to the local process table.
// ---------------------------------------------------------------------------

/// The outcome of [`ProcessTable::apply_dist_spawn_request`].
///
/// Transport-neutral: the two SPAWN_REQUEST adapters (the distribution
/// single-peer `apply_events_to_table` path and the sched inbox-drain path)
/// each map this to their own reply shape (`DistMessage::SpawnReply` vs
/// `PendingDistSpawnReply`). Converging the spawn-application logic here keeps
/// the two adapters in agreement -- they previously carried duplicated handler
/// bodies that had diverged (different error atoms for the same failure).
///
/// OTP: `erl_create_process` (the child-creation plus `SPO_LINK` dist-link
/// insertion and the `SPO_MONITOR` dist-monitor insertion) and the
/// `DOP_SPAWN_REQUEST` handling in the distribution layer. On success OTP
/// replies with `{DOP_SPAWN_REPLY, Ref, To, Flags, Pid}` where `Flags` bit 0
/// (`ERTS_DIST_SPAWN_FLAG_LINK`) is set when the link was established and bit 1
/// (`ERTS_DIST_SPAWN_FLAG_MONITOR`) when a monitor was established. The only
/// failure the receiver can hit after option parsing is `am_system_limit` from
/// a failed `erl_create_process`.
#[derive(Debug, Clone)]
pub enum DistSpawnOutcome {
    /// The child was created locally. `link_setup` is `true` when the request
    /// carried the link option and the remote parent was recorded in the
    /// child's link set (driving the reverse DOP_EXIT on the child's death).
    /// `monitor_setup` is `true` when the request carried the monitor option
    /// and the remote requester was recorded in the child's `monitors_in`
    /// (driving the reverse DOP_MONITOR_P_EXIT on the child's death).
    Spawned {
        /// The newly spawned local child pid.
        child: Pid,
        /// Whether a link to the remote parent was established (reply bit 0).
        link_setup: bool,
        /// Whether a monitor (remote requester -> new child) was established
        /// (reply bit 1, `ERTS_DIST_SPAWN_FLAG_MONITOR`).
        monitor_setup: bool,
    },
    /// Spawn failed: the `+P` process-table limit was hit. The reply carries
    /// `am_system_limit`, matching OTP.
    Failed,
    /// The request's option list was outside the set the receiver accepts, so
    /// no child was created. The reply carries `am_badopt` with a zero flag
    /// word and the connection stays up.
    ///
    /// OTP: `dist.c:2930-2935` -- any non-zero `erts_parse_spawn_opts` return
    /// becomes `error = am_badopt` and falls into `dist_spawn_error:`, which
    /// sends `erts_dsig_send_spawn_reply(..., make_small(0), error, token)`.
    BadOpt,
}

// ---------------------------------------------------------------------------
// ProcessSnapshot -- plain-data crashdump snapshot of one process
// ---------------------------------------------------------------------------

/// A plain-data snapshot of a single BEAM process for crashdump capture.
///
/// Produced by [`ProcessTable::process_snapshot`] and converted to
/// `dreamvm_logging::crashdump::ProcessInfo` at the L9 capture site.
/// Kept here to avoid a dependency on `dreamvm-logging`.
///
/// Field semantics mirror OTP `erl_crash.dump` "Process Information" per OTP's
/// `print_process_info` (the writer that emits `=proc:<pid>` sections in OTP's
/// text-format dump). The
/// `spawned_as` field maps to OTP's "Spawned as" line; `reductions` to
/// "Reductions"; `stack_heap_words` to "Stack+heap" (the combined word
/// count of both heap generations, equivalent to OTP's
/// `ERTS_PROC_AN_PH_MAX_AREA`).
#[derive(Debug, Clone)]
pub struct ProcessSnapshot {
    /// The PID formatted as `<N.N.N>`.
    pub pid: String,
    /// The registered name atom string, if any.
    pub registered_name: Option<String>,
    /// Current lifecycle state, e.g. `"Runnable"` / `"Waiting"` / `"Running"`.
    pub state: String,
    /// Message-queue depth.
    pub message_queue_len: u64,
    /// Spawn entry point as `"module:function/arity"`, if recorded.
    ///
    /// Populated from `Process::initial_call` when present.  Absent for
    /// the root/init process and for processes spawned directly by the
    /// scheduler (no MFA record at layer 6).
    ///
    /// OTP: "Spawned as" in `erl_crash.dump` (written by
    /// `print_process_info` in `erl_crash_dump.c`).
    pub spawned_as: Option<String>,
    /// Cumulative reductions consumed, snapshotted from `Process::reductions`.
    ///
    /// OTP: "Reductions" in `erl_crash.dump`.
    pub reductions: u64,
    /// Combined young + old heap word count at snapshot time.
    ///
    /// `heap.young_len() + heap.old_len()` in machine words (each `Term`
    /// is one word). Does not account for the stack (DREAM has no separate
    /// stack segment; the call stack lives in the interpreter frame, not on
    /// the heap).
    ///
    /// OTP: "Stack+heap" in `erl_crash.dump` which is `erts_proc_an_ph_max_area`
    /// over both heap areas (young + old).
    pub stack_heap_words: u64,
}

// ---------------------------------------------------------------------------
// Default export registry
// ---------------------------------------------------------------------------

/// A no-op [`ExportLookup`] used as the default in [`ProcessTable::new`].
///
/// Returns `false` for every `is_exported` query and ignores
/// `register_module_exports` calls. The semantic is identical to the old
/// `None` sentinel (`bif_function_exported` falls through to its built-in
/// check, then returns `false`) but typed, so test paths that construct a
/// bare `ProcessTable` never trip on a missing registry.
///
/// `dreamvm-bif-erlang::ExportRegistry` is the production impl; it lives in
/// the same layer 6 as `dreamvm-process`, so a direct dependency would create
/// a same-layer cycle. `EmptyExportLookup` breaks that: it satisfies the
/// `Arc<dyn ExportLookup>` field at construction time without any cross-crate
/// dep, and `Scheduler::new` overwrites it with the live registry via
/// [`ProcessTable::set_export_lookup`] before any BEAM code runs.
struct EmptyExportLookup;

impl ExportLookup for EmptyExportLookup {
    fn is_exported(
        &self,
        _module: &erly_symbols::Atom,
        _function: &erly_symbols::Atom,
        _arity: u32,
    ) -> bool {
        false
    }

    fn register_module_exports(
        &self,
        _module: &erly_symbols::Atom,
        _exports: &[(erly_symbols::Atom, u32)],
    ) {
        // no-op: the empty registry does not track exports
    }
}

// ---------------------------------------------------------------------------
// Name registry error
// ---------------------------------------------------------------------------

/// Errors returned by `ProcessTable::register_name`.
///
/// Matches the BEAM-observable badarg conditions from OTP `erts_register_name`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NameRegError {
    /// The name is already registered (by any process).
    ///
    /// OTP: `erts_register_name` returns 0 when `hash_put` finds the name
    /// already present in `process_reg`.
    NameAlreadyRegistered,
    /// The pid already holds a registered name.
    ///
    /// OTP: `register.c::erts_register_name` checks
    /// `proc->common.u.alive.reg` and returns 0 with `c_p->fvalue =
    /// am_registered_name` when the process already has a registration.
    PidAlreadyNamed,
    /// The process is not observably alive (absent, exiting, exited, or
    /// carrying a queued fatal exit).
    ///
    /// OTP: `register.c::erts_register_name` uses `erts_pid2proc`, whose
    /// liveness predicate rejects `ERTS_PROC_IS_EXITING`, and sets
    /// `c_p->fvalue = am_notalive` when no live process is returned.
    ProcessNotAlive,
}

/// Exact failure of a name-registration attempt made during child admission.
///
/// For an occupied name, `existing` is captured under the same node-global
/// registry write lock that rejects the insert. A later lookup cannot replace
/// this evidence with a different owner after an exit or re-registration.
#[doc(hidden)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NameRegistrationFailure {
    reason: NameRegError,
    existing: Option<RegName>,
}

impl NameRegistrationFailure {
    /// Split the stable rejection reason and exact conflicting owner.
    #[must_use]
    pub fn into_parts(self) -> (NameRegError, Option<RegName>) {
        (self.reason, self.existing)
    }
}

/// A target in the local name registry: a process OR a port.
///
/// OTP `erts_register_name` accepts an internal pid OR an internal port
/// (`is_not_internal_pid(id) && is_not_internal_port(id)` rejects everything
/// else), and `erts_whereis_name_to_id` returns either `rp->p->common.id`
/// (a pid) or `rp->pt->common.id` (a port). The local registry therefore stores
/// a pid-or-port identity rather than a bare pid.
///
/// The variants retain VM-domain provenance. The cold private registry keeps
/// those proven wrappers intact across node naming and lifecycle transitions.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum RegName {
    /// A registered process.
    Pid(Pid),
    /// A registered port.
    Port(DreamPort),
}

/// Target of a pending outbound distribution send.
///
/// `bif_send` / `bif_send_3` push one of these onto
/// the scheduler state's pending outbound-send queue (drained by
/// `take_pending_dist_sends`) whenever the BEAM-side target lives
/// on a remote node. The scheduler drains the queue at slot end and the
/// daemon routes each entry through `dreamvm_node::DreamNode::send` /
/// `send_reg` / `send_alias`.
///
/// Atom-to-name resolution happens at drain time on the daemon side, which
/// holds the `AtomTable`. Identity targets retain their provenance until that
/// wire boundary.
#[derive(Debug, Clone)]
pub enum DistSendTarget {
    /// A remote process pid: route via `DreamNode::send`.
    Pid(Pid),
    /// `{Name, Node}` tuple-target: route via `DreamNode::send_reg`.
    ///
    /// `name` and `node` are atom indices in the shared `AtomTable`. The
    /// daemon resolves them to `&str` at drain time.
    RegName {
        /// The registered name on the remote node.
        name: AtomIndex,
        /// The remote node name.
        node: AtomIndex,
    },
    /// A remote process alias ref: route via `DreamNode::send_alias`.
    ///
    /// Created by `deliver_send` when the `Repr::Ref` target's node differs
    /// from the local node -- the alias ref was minted by a process on a
    /// remote node and sent here for later reply. The daemon resolves
    /// `alias.node()` to the peer name at drain time.
    ///
    /// Emits `DOP_ALIAS_SEND` (op 33) for an ordinary alias send; when
    /// `priority` is set and the peer negotiated `DFLAG_ALTACT_SIG`, emits
    /// `DOP_ALTACT_SIG_SEND` (op 37) with `ERTS_DOP_ALTACT_SIG_FLG_PRIO`
    /// instead (EEP-76). Without `DFLAG_ALTACT_SIG` the priority bit cannot
    /// be carried, so OTP falls back to the ordinary alias send.
    ///
    /// OTP: `erts_dsig_send_msg` (`(prio || is_external_ref(remote)) &&
    /// DFLAG_ALTACT_SIG` selects `DOP_ALTACT_SIG_SEND`, else the
    /// `DOP_ALIAS_SEND` emit path).
    AliasRef {
        /// The remote alias reference (owns its node name).
        alias: DreamRef,
        /// Whether the `[priority]` send option (EEP-76) was passed. The
        /// sending node cannot verify the remote alias is an active priority
        /// alias (that state lives on the owning node), so this is the raw
        /// option value; the receiving node downgrades it if the alias is
        /// not actually a priority alias.
        priority: bool,
    },
}

impl DistSendTarget {
    fn assert_detached_root_contract(&self) {
        match self {
            Self::Pid(pid) => {
                let _: &Pid = pid;
            }
            Self::RegName { name, node } => {
                let _: &AtomIndex = name;
                let _: &AtomIndex = node;
            }
            Self::AliasRef { alias, priority } => {
                let _: &DreamRef = alias;
                let _: &bool = priority;
            }
        }
    }
}

/// Reason `ProcessTable::deliver_send` could not route a message.
///
/// Only one variant today (the target term wasn't a recognised shape);
/// callers map it to BEAM's `badarg`. Kept a sum type rather than
/// `Result<_, ()>` so a future variant (e.g. "target node atom not
/// interned") can be added without rewriting call sites.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SendError {
    /// The target term was not a pid, atom, `{Name, Node}` tuple, or
    /// alias ref -- BEAM's `!` and `erlang:send/2,3` raise `badarg`.
    BadTarget,
}

/// Structured trace for `deliver_send` resolution.
///
/// Enable with `DREAM_LOG=dreamvm_process::send=trace`. Emits the target
/// shape, destination node (vs local) for pid targets, and the caller's
/// pid -- enough to diagnose whether a remote send is routing through the
/// dist queue.
/// Detach a message bound for a REMOTE peer off the sending process's heap.
///
/// A `RemotePid ! Msg` (and the `{Name,Node}` / alias-ref variants) parks `Msg`
/// on the table-global `pending_dist_sends` queue, which the daemon loop drains
/// and ETF-encodes AFTER the sending process's slot returns -- and possibly
/// after that process has EXITED (its heap dropped). Under the `unsafe-arena`
/// copying collector `Msg` was built in the sender's young `Region`, so it would
/// dangle into a bulk-reclaimed slab the moment the sender GCs or exits, and the
/// daemon would encode freed memory -- the GAP-9-class use-after-free that
/// segfaults the EPMD-hosting daemon under inbound dist-RPC churn.
///
/// Copying into the heap-independent off-heap `Box`-RAII form here makes the
/// parked message survive detached from any process arena, exactly as
/// `Process::push_with_token` copies a LOCAL message into the receiver's arena
/// and as the message / ETS / exception escape boundaries already do. The
/// resulting [`dreamvm_term::OffHeapTerm`] is not a process GC root: it owns
/// heap-independent storage and can outlive both the slot and the sender.
///
/// With the snapshot collector, `copy_into` is behaviorally a clone of the
/// already heap-independent term.
#[inline]
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn detach_remote_msg(msg: &Term) -> dreamvm_term::OffHeapTerm {
    dreamvm_term::OffHeapTerm::detach(msg)
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn pending_gen_call_matches(
    send: &PendingDistSend,
    caller: &Pid,
    server: &FiberCallTarget,
    reply_ref: &DreamRef,
) -> bool {
    let target_matches = match (&send.target, server) {
        (DistSendTarget::Pid(pid), FiberCallTarget::Pid(server)) => pid == server,
        (
            DistSendTarget::RegName { name, node },
            FiberCallTarget::RemoteName {
                name: server_name,
                node: server_node,
            },
        ) => name == server_name && node == server_node,
        _ => false,
    };
    if &send.from != caller || !target_matches {
        return false;
    }
    let ReprView::Tuple(envelope) = send.msg.view() else {
        return false;
    };
    if envelope.len() != 3
        || !matches!(envelope[0].view(), ReprView::Atom(a) if a.atom().as_str() == "$gen_call")
    {
        return false;
    }
    let ReprView::Tuple(from) = envelope[1].view() else {
        return false;
    };
    from.len() == 2
        && matches!(from[0].view(), ReprView::Pid(pid) if pid == caller)
        && matches!(from[1].view(), ReprView::Ref(r) if r == reply_ref)
}

fn trace_send(caller: &Pid, to: &Term, local_node: &erly_symbols::Atom) {
    if !tracing::enabled!(target: "dreamvm_process::send", tracing::Level::TRACE) {
        return;
    }
    match to.view() {
        ReprView::Pid(p) => {
            let t = p.to_erly();
            let same = t.node() == local_node;
            tracing::trace!(
                target: "dreamvm_process::send",
                target_node = t.node().as_str(),
                local = local_node.as_str(),
                same,
                from = caller.id(),
                "deliver_send pid",
            );
        }
        ReprView::Atom(a) => tracing::trace!(
            target: "dreamvm_process::send",
            name = a.atom().as_str(),
            from = caller.id(),
            "deliver_send atom",
        ),
        ReprView::Tuple(t) if t.len() == 2 => {
            let name = match t[0].view() {
                ReprView::Atom(a) => a.atom().as_str().to_owned(),
                _ => "<non-atom>".to_owned(),
            };
            let node = match t[1].view() {
                ReprView::Atom(a) => a.atom().as_str().to_owned(),
                _ => "<non-atom>".to_owned(),
            };
            tracing::trace!(
                target: "dreamvm_process::send",
                name,
                node,
                local = local_node.as_str(),
                from = caller.id(),
                "deliver_send tuple",
            );
        }
        ReprView::Ref(_) => tracing::trace!(
            target: "dreamvm_process::send",
            from = caller.id(),
            "deliver_send ref",
        ),
        _ => tracing::trace!(
            target: "dreamvm_process::send",
            from = caller.id(),
            "deliver_send other",
        ),
    }
}

/// One pending outbound distribution send.
///
/// `from` is the caller pid (the sender's local pid). `DreamNode::send`
/// uses it as the `From` field of the dist SEND frame so the peer's
/// `process_info(_, registered_name)` and trace shapes report the correct
/// sender. `msg` is the term to deliver.
///
/// `trace_token` carries the sender's active `seq_trace` event/wire snapshot
/// after its process-local clock update. When `Some`, the daemon's drain helper
/// encodes it into the `DOP_SEND_SENDER_TT` / `DOP_SEND_TT` control
/// tuple. `None` uses the non-TT variant -- the current behaviour when
/// the sender has no active token.
///
/// OTP reference: `erts_dsig_send_msg` in `dist.c` -- `send_token` is
/// set when `have_seqtrace(SEQ_TRACE_TOKEN(sender))` is true, then the
/// `_TT` opcode is selected.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[derive(Debug, Clone)]
pub struct PendingDistSend {
    /// Routing target on the remote node.
    pub target: DistSendTarget,
    /// The caller pid (sender). Forwarded as the `From` field of the dist
    /// SEND control tuple.
    pub from: Pid,
    /// The message term being delivered.
    pub msg: dreamvm_term::OffHeapTerm,
    /// Active seq_trace token of the sender at send time, if any.
    ///
    /// Already stamped via [`Process::advance_seq_trace_for_send`] before being
    /// stored here (the same update applied to local sends).
    trace_token: Option<SeqTraceToken>,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl PendingDistSend {
    /// Park an outbound send with every payload detached from process heaps.
    ///
    /// The table queue is scheduler-owned rather than process-owned. In
    /// particular, the sending process may collect before the node driver
    /// claims this entry. The message is already typed as [`OffHeapTerm`]; this
    /// constructor applies the same ownership transfer to the sequential-trace
    /// label, the token's only arbitrary term.
    #[must_use]
    pub fn new(
        target: DistSendTarget,
        from: Pid,
        msg: dreamvm_term::OffHeapTerm,
        mut trace_token: Option<SeqTraceToken>,
    ) -> Self {
        if let Some(token) = trace_token.as_mut() {
            token.detach_label_off_heap();
        }
        Self {
            target,
            from,
            msg,
            trace_token,
        }
    }

    /// Borrow the detached sequential-trace token carried by this send.
    #[must_use]
    pub fn trace_token(&self) -> Option<&SeqTraceToken> {
        self.trace_token.as_ref()
    }

    /// Consume the queue entry into the node driver's transport fields.
    #[must_use]
    pub fn into_parts(
        self,
    ) -> (
        DistSendTarget,
        Pid,
        dreamvm_term::OffHeapTerm,
        Option<SeqTraceToken>,
    ) {
        (self.target, self.from, self.msg, self.trace_token)
    }

    /// This pending send owns a detached message and trace-token label, so it
    /// has no process-GC roots.
    ///
    /// EXHAUSTIVE DESTRUCTURE (the rootset safety property, mirroring
    /// `Signal::detach_terms`): the
    /// `let Self { .. }` pattern binds EVERY field with no `..`. Adding a new
    /// field to `PendingDistSend` fails to compile here until the author either
    /// roots it (push `&mut`) or explicitly binds it to a `_`-name -- so a
    /// new `Term` field can never silently dangle past the GC rootset.
    fn assert_detached_root_contract(&self) {
        let Self {
            target,
            from,
            msg,
            trace_token,
        } = self;
        let _: &DistSendTarget = target;
        let _: &Pid = from;
        let _: &dreamvm_term::OffHeapTerm = msg;
        let _: &Option<SeqTraceToken> = trace_token;
        let _: fn(&DistSendTarget) = DistSendTarget::assert_detached_root_contract;
        let _: fn(&SeqTraceToken) = SeqTraceToken::assert_gc_field_contract;
    }
}

/// One pending outbound `DOP_DEMONITOR_P` to a remote peer.
///
/// Produced when a remote process monitor is cancelled. The daemon drains the
/// queue, emits `DOP_DEMONITOR_P`, and removes the corresponding local-origin
/// entry from the connection's monitor table.
///
/// Mirrors the `PendingDistMonitor` queue that the setup half uses.
#[derive(Debug, Clone)]
pub struct PendingDistDemonitor {
    /// The local watcher pid (the demonitor caller).
    pub watcher: Pid,
    /// The remote target pid being demonitored.
    pub target: DistMonitorTarget,
    /// The monitor reference being cancelled.
    pub ref_: DreamRef,
}

impl PendingDistDemonitor {
    /// No collectable `Term`: this op carries only node-strings, pids, and refs.
    ///
    /// Exhaustive destructure anyway, matching the pending-send proof,
    /// for the rootset safety property. Binding every field to a `_`-name (no
    /// `..`) means adding a `Term` field here fails to compile until the author
    /// roots it, so a Term-free `Pending*` can never silently grow an unrooted
    /// term.
    fn assert_detached_root_contract(&self) {
        let Self {
            watcher,
            target,
            ref_,
        } = self;
        let _: &Pid = watcher;
        let _: &DistMonitorTarget = target;
        let _: &DreamRef = ref_;
        let _: fn(&DistMonitorTarget) = DistMonitorTarget::assert_detached_root_contract;
    }
}

/// One pending outbound `DOP_MONITOR_P` to a remote pid.
///
/// Produced by `erlang:monitor/2,3` when the target pid lives on a remote
/// node. The BIF queues the monitor intent through call-scoped
/// [`crate::ResidentOps`]; the table retains it until the daemon drains the
/// queue once per loop iteration and:
///
/// 1. Calls `DreamNode::send_monitor_p(&watcher, &target, ref_)`. The target
///    owns the peer identity used to select the connection, and the call
///    both emits the wire-level `DOP_MONITOR_P` to the peer and
///    records the local-origin monitor in the connection's
///    `local_monitors` table (so a later `DOP_MONITOR_P_EXIT` or nodedown
///    can resolve the ref back to the watcher).
/// 2. If the peer is not reachable (`send_monitor_p` returns `Ok(false)`
///    or errors), delivers an immediate `DOWN` with reason `noconnection`
///    to `watcher` locally -- matching OTP's behaviour for monitoring a
///    pid on an unreachable node.
///
/// Without this queue, `bif_monitor_2`'s remote-pid arm would have no way
/// to call into the dist substrate (the `DreamNode::send_monitor_p`
/// method is async and lives at layer 9; BIFs live at layer 6 and only
/// see ProcessTable).
///
/// OTP: `erts_dsig_send_monitor`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DistMonitorTarget {
    /// A process identity with retained provenance.
    Pid(Pid),
    /// A registered process name on a remote node.
    Name {
        /// Peer node that owns the registration.
        node: erly_symbols::Atom,
        /// Registered process name placed on the distribution wire.
        name: erly_symbols::Atom,
    },
}

impl DistMonitorTarget {
    fn assert_detached_root_contract(&self) {
        match self {
            Self::Pid(pid) => {
                let _: &Pid = pid;
            }
            Self::Name { node, name } => {
                let _: &erly_symbols::Atom = node;
                let _: &erly_symbols::Atom = name;
            }
        }
    }

    /// Node used to select the peer connection.
    #[must_use]
    pub fn node_atom(&self) -> erly_symbols::Atom {
        match self {
            Self::Pid(pid) => pid.node_atom(),
            Self::Name { node, .. } => node.clone(),
        }
    }
}

/// One pending outbound process or registered-name monitor.
#[derive(Debug, Clone)]
pub struct PendingDistMonitor {
    /// The local watcher pid (the caller of `erlang:monitor/2`).
    pub watcher: Pid,
    /// The remote pid or registered-name target, retaining its semantic role.
    pub target: DistMonitorTarget,
    /// The monitor reference. Identifies this monitor in the
    /// connection's `local_monitors` table; same ref is used by the
    /// later `DOP_MONITOR_P_EXIT` / nodedown DOWN delivery.
    pub ref_: DreamRef,
}

/// Exact remote target of an off-VM channel monitor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OffVmRemoteChannelTarget {
    /// A remote process pid.
    Pid(Pid),
    /// A registered process name on a remote node.
    Name {
        /// Peer node that owns the registration.
        node: erly_symbols::Atom,
        /// Registered process name placed on the distribution wire.
        name: erly_symbols::Atom,
    },
}

impl OffVmRemoteChannelTarget {
    fn assert_detached_root_contract(&self) {
        match self {
            Self::Pid(pid) => {
                let _: &Pid = pid;
            }
            Self::Name { node, name } => {
                let _: &erly_symbols::Atom = node;
                let _: &erly_symbols::Atom = name;
            }
        }
    }

    /// Peer node name used to select the connection.
    pub fn node_atom(&self) -> erly_symbols::Atom {
        match self {
            Self::Pid(pid) => pid.node_atom(),
            Self::Name { node, .. } => node.clone(),
        }
    }
}

/// Work performed after an off-VM remote monitor is established.
#[derive(Debug, Clone)]
pub enum OffVmRemoteAction {
    /// Wait only; the eventual monitor exit is the completion.
    MonitorOnly,
    /// Send a detached `'$gen_call'` request after monitor establishment.
    Call(dreamvm_term::OffHeapTerm),
}

impl OffVmRemoteAction {
    fn assert_detached_root_contract(&self) {
        match self {
            Self::MonitorOnly => {}
            Self::Call(request) => {
                let _: &dreamvm_term::OffHeapTerm = request;
            }
        }
    }
}

/// One off-VM channel monitor waiting for distribution establishment.
///
/// The same `ref_` is the distribution monitor ref and, for a call action, the
/// `[alias | Ref]` reply tag carried inside its request envelope.
#[derive(Debug, Clone)]
pub struct PendingOffVmRemoteChannelMonitor {
    /// Shared monitor and reply-alias reference.
    pub ref_: DreamRef,
    /// Synthetic off-VM caller pid placed in `DOP_MONITOR_P` and any request.
    pub wire_watcher: Pid,
    /// Exact pid or registered-name target.
    pub target: OffVmRemoteChannelTarget,
    /// Action performed after the monitor reaches the connection.
    pub action: OffVmRemoteAction,
}

impl PendingOffVmRemoteChannelMonitor {
    /// This record owns detached request data and has no process-GC roots.
    fn assert_detached_root_contract(&self) {
        let Self {
            ref_,
            wire_watcher,
            target,
            action,
        } = self;
        let _: &DreamRef = ref_;
        let _: &Pid = wire_watcher;
        let _: &OffVmRemoteChannelTarget = target;
        let _: &OffVmRemoteAction = action;
        let _: fn(&OffVmRemoteChannelTarget) =
            OffVmRemoteChannelTarget::assert_detached_root_contract;
        let _: fn(&OffVmRemoteAction) = OffVmRemoteAction::assert_detached_root_contract;
    }
}

/// Cleanup for a remote channel monitor whose alias was consumed locally.
///
/// The connection monitor table owns the exact wire watcher and target, so
/// cleanup only needs the peer and shared reference. The node driver removes
/// the local entry even when the wire send fails; an uncertain connection is
/// then closed so the peer cannot retain an orphaned monitor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingOffVmRemoteChannelDemonitor {
    /// Peer whose connection owns the channel monitor.
    pub target_node: NodeName,
    /// Shared monitor and reply-alias reference.
    pub ref_: DreamRef,
}

impl PendingOffVmRemoteChannelDemonitor {
    /// This record carries no process-arena terms.
    fn assert_detached_root_contract(&self) {
        let Self { target_node, ref_ } = self;
        let _: &NodeName = target_node;
        let _: &DreamRef = ref_;
    }
}

/// Connection-established half of an off-VM channel monitor.
#[derive(Debug, Clone)]
struct EstablishedOffVmRemoteChannelMonitor {
    ref_: DreamRef,
    target: OffVmRemoteChannelTarget,
}

impl EstablishedOffVmRemoteChannelMonitor {
    fn assert_detached_root_contract(&self) {
        let Self { ref_, target } = self;
        let _: &DreamRef = ref_;
        let _: &OffVmRemoteChannelTarget = target;
        let _: fn(&OffVmRemoteChannelTarget) =
            OffVmRemoteChannelTarget::assert_detached_root_contract;
    }

    fn into_demonitor(self) -> PendingOffVmRemoteChannelDemonitor {
        PendingOffVmRemoteChannelDemonitor {
            target_node: NodeName::parse(self.target.node_atom().as_str())
                .expect("an established remote channel monitor has a valid node identity"),
            ref_: self.ref_,
        }
    }
}

impl PendingDistMonitor {
    /// No collectable `Term`: node-strings, pids, refs, name atoms only.
    /// Exhaustive destructure matches the other pending-record proofs.
    fn assert_detached_root_contract(&self) {
        let Self {
            watcher,
            target,
            ref_,
        } = self;
        let _: &Pid = watcher;
        let _: &DistMonitorTarget = target;
        let _: &DreamRef = ref_;
        let _: fn(&DistMonitorTarget) = DistMonitorTarget::assert_detached_root_contract;
    }
}

/// One inbound registered-name monitor whose wire record is waiting for the
/// scheduler's authoritative name lookup.
///
/// The distribution connection reserves the reference as soon as it decodes
/// `DOP_MONITOR_P`. Once the scheduler resolves the name, the daemon binds that
/// record to the process which owned the name at monitor time. This mirrors
/// OTP's ref-keyed `orig_name_monitors`: a later demonitor must detach from the
/// original process even if the name has since been registered elsewhere.
#[derive(Debug, Clone)]
pub struct PendingDistNameMonitorBind {
    /// Peer connection which owns the inbound monitor.
    pub peer_node: NodeName,
    /// Monitor reference reserved on that connection.
    pub ref_: DreamRef,
    /// Process selected by the registered-name lookup at monitor time.
    pub target: Pid,
}

impl PendingDistNameMonitorBind {
    fn assert_detached_root_contract(&self) {
        let Self {
            peer_node,
            ref_,
            target,
        } = self;
        let _: &NodeName = peer_node;
        let _: &DreamRef = ref_;
        let _: &Pid = target;
    }
}

type SharedInboundDistNameMonitors = Arc<RwLock<HashMap<(NodeName, DreamRef), Pid>>>;

/// One pending outbound `DOP_LINK` to a remote pid.
///
/// Produced by `erlang:link/1,2` when the target pid lives on a remote node.
/// The BIF queues the link intent through call-scoped [`crate::ResidentOps`];
/// the daemon drains the table-owned queue and calls `DreamNode::send_link`,
/// which both emits the wire `{DOP_LINK, Local, Remote}` and records the
/// `(local, remote)` pair in the connection's `dist_links` table (so a later
/// reverse `DOP_EXIT` fires when the local linker exits, and a `nodedown`
/// delivers a local `noconnection` EXIT).
///
/// The BIF has ALREADY added `target` to the caller's local `links` set (the
/// local link half), so a subsequent inbound `DOP_EXIT` from the peer (remote
/// process death) propagates the EXIT locally without any further bookkeeping.
/// If the peer is unreachable at drain time, the daemon delivers an immediate
/// local `noconnection` link-exit to the linker, matching OTP's
/// `erts_proc_sig_send_link_exit_noconnection`.
///
/// OTP: `erts_dsig_send_link` (`{DOP_LINK, Local, Remote}`); the local-side
/// link entry is created via `erts_link_external_tree_lookup_create` in
/// `link_opt`.
#[derive(Debug, Clone)]
pub struct PendingDistLink {
    /// The remote node's name. Resolved at drain time against the peer pool.
    pub target_node: NodeName,
    /// The local linking process (the `link/1` caller).
    pub local: Pid,
    /// The remote process being linked to.
    pub remote: Pid,
}

impl PendingDistLink {
    /// No collectable `Term`: node-string + two pids. Exhaustive destructure --
    /// matching the other pending-record proofs.
    fn assert_detached_root_contract(&self) {
        let Self {
            target_node,
            local,
            remote,
        } = self;
        let _: &NodeName = target_node;
        let _: &Pid = local;
        let _: &Pid = remote;
    }
}

/// The target of a remote `erlang:exit/2` signal: a remote process pid, or a
/// remote process alias (a reference).
///
/// OTP `exit/2` accepts an external pid *or* an external ref (a process alias)
/// as its target (`send_exit_signal_bif`: the `is_external_pid(id) ||
/// is_external_ref(id)` arm both route through `erts_dsig_send_exit2`). The pid
/// target ships as `{DOP_EXIT2, From, ToPid, Reason}` (or its payload variant);
/// the alias target ships as a `DOP_ALTACT_SIG_SEND` exit signal whose `To` is
/// the alias ref (`ERTS_DOP_ALTACT_SIG_FLG_EXIT | ERTS_DOP_ALTACT_SIG_FLG_ALIAS`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DistExitTarget {
    /// A remote process pid -> `DOP_EXIT2`.
    Pid(Pid),
    /// A remote process alias ref -> `DOP_ALTACT_SIG_SEND` exit signal.
    Alias(DreamRef),
}

impl DistExitTarget {
    fn assert_detached_root_contract(&self) {
        match self {
            Self::Pid(pid) => {
                let _: &Pid = pid;
            }
            Self::Alias(reference) => {
                let _: &DreamRef = reference;
            }
        }
    }
}

/// One pending outbound `DOP_EXIT2` to a remote pid (or alias).
///
/// Produced by `erlang:exit/2` when the target lives on a remote node.
/// The BIF parks the exit intent here; the daemon drains the queue and calls
/// `DreamNode::send_exit2` (pid target -> `{DOP_EXIT2, From, To, Reason}`, or the
/// `DOP_PAYLOAD_EXIT2` variant when `DFLAG_EXIT_PAYLOAD` is negotiated) or
/// `DreamNode::send_exit2_alias` (alias target -> `DOP_ALTACT_SIG_SEND` exit).
/// `exit/2` is NOT link-propagated and creates no
/// local bookkeeping: the signal is one-directional, mirroring OTP's
/// `erts_dsig_send_exit2`, which `exit_2` routes through for an external pid.
/// If the peer is unreachable the signal is silently dropped (OTP `exit/2`
/// always returns `true`; remote delivery is best-effort).
///
/// OTP: `exit_2` -> `erts_dsig_send_exit2`.
#[derive(Debug)]
#[cfg_attr(not(feature = "term-heap-kernel-migration"), derive(Clone))]
pub struct PendingDistExit {
    /// The remote node's name. Resolved at drain time against the peer pool.
    pub target_node: NodeName,
    /// The signalling process (the `exit/2` caller).
    pub from: Pid,
    /// The remote process (pid) or alias (ref) receiving the exit2 signal.
    pub to: DistExitTarget,
    /// The exit reason term (in-VM form; ETF-encoded at send time).
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub reason: dreamvm_term::OffHeapTerm,
    /// Move-only selected reason consumed by the destination connection.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub reason: dreamvm_term::OwnedTerm,
    /// EEP-76 `[priority]` flag, carried verbatim onto the wire for an ALIAS
    /// target: `DreamNode::send_exit2_alias` sets `ERTS_DOP_ALTACT_SIG_FLG_PRIO`
    /// when this is `true` and the peer negotiated `DFLAG_ALTACT_SIG`. The
    /// sending node cannot verify the remote alias is an *active* priority alias
    /// (that state lives on the owning node), so the bit is passed as-is and the
    /// receiver downgrades it if not. Always `false` for a `Pid` target (a plain
    /// remote `exit/2` is never delivered priority -- the receiver ignores the
    /// prio bit for a bare EXIT signal). OTP: `erts_dsig_send_exit2`.
    pub priority: bool,
}

impl PendingDistExit {
    /// This pending exit owns a detached reason and has no process-GC roots.
    /// Exhaustive destructure matches the pending-send proof and preserves the
    /// rootset safety property (a new field fails to compile until rooted).
    fn assert_detached_root_contract(&self) {
        let Self {
            target_node,
            from,
            to,
            reason,
            priority,
        } = self;
        let _: &NodeName = target_node;
        let _: &Pid = from;
        let _: &DistExitTarget = to;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let _: &dreamvm_term::OffHeapTerm = reason;
        #[cfg(feature = "term-heap-kernel-migration")]
        let _: &dreamvm_term::OwnedTerm = reason;
        let _: &bool = priority;
        let _: fn(&DistExitTarget) = DistExitTarget::assert_detached_root_contract;
    }
}

/// One pending reverse `DOP_EXIT` (link-death) to every remote node that
/// linked to a now-dead local process.
///
/// Produced by [`ProcessTable::exit_process`] for every dying process on a
/// node that holds a distribution identity. `exit_process` runs at the
/// scheduler layer (7) and cannot reach the per-connection `dist_links` table
/// (layer 8), so it cannot tell whether this pid had a remote linker; it parks
/// the dying pid + exit reason + trace token here and the daemon drains the
/// queue and calls `DreamNode::flush_local_link_exit`, which walks each peer's
/// `dist_links`, emits `{DOP_EXIT, DeadPid, RemoteLinker, Reason}` for every
/// recorded link, and drops the entries. The flush is a no-op when no peer
/// recorded a link.
///
/// This is the LINK-death op (`DOP_EXIT`), distinct from `exit/2`'s
/// [`PendingDistExit`] (`DOP_EXIT2`). C BEAM routes outbound link-death through
/// `erts_proc_exit_handle_link` (`erl_process.c:14068`), whose
/// `ERTS_LNK_TYPE_DIST_PROC` arms call `erts_dsig_send_exit_tt`
/// (`dist.c:1715`, at `erl_process.c:14030` and `erl_process.c:14131`); that
/// emitter builds `{DOP_EXIT, Local, Remote, Reason}`. `exit/2` routes through
/// `erts_dsig_send_exit2` -> `{DOP_EXIT2, ...}`. The two ops are NOT
/// interchangeable: a peer keys the link teardown on `DOP_EXIT`.
///
/// (`erts_proc_sig_send_dist_link_exit`, `erl_proc_sig_queue.c:2694`, is the
/// *inbound* counterpart -- it queues an `ERTS_SIG_Q_OP_EXIT_LINKED` signal to
/// a local process from a decoded `DOP_EXIT`. It is not on this emit path.)
///
/// One entry per dying pid (not per link): the per-connection `dist_links`
/// table is the authoritative set of remote linkers, so the daemon resolves the
/// fan-out from `pid` + `reason` at drain time, mirroring `notify_local_exit`.
#[derive(Debug)]
#[cfg_attr(not(feature = "term-heap-kernel-migration"), derive(Clone))]
pub struct PendingDistLinkExit {
    /// The dying local process whose death must back-propagate to remote linkers.
    pub pid: Pid,
    /// The exit reason term (in-VM form; ETF-encoded at send time).
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub reason: dreamvm_term::OffHeapTerm,
    /// Move-only selected reason consumed by the destination connection.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub reason: dreamvm_term::OwnedTerm,
    /// The dying process's active sequential-trace token as the wire 5-tuple
    /// `{Flags, Label, Serial, Sender, LastCnt}`, or `None` when it had none.
    ///
    /// Already carries the serial bump [`ProcessTable::exit_process`] applies
    /// when it generates the exit signal, and is detached off-heap along with
    /// its label: the daemon encodes this AFTER the dying process's arena is
    /// gone.
    ///
    /// When `Some`, `DreamNode::flush_local_link_exit` promotes every reverse
    /// link-exit frame to the token-carrying opcode -- `DOP_EXIT_TT` (13) or
    /// `DOP_PAYLOAD_EXIT_TT` (25) -- matching `erts_dsig_send_exit_tt`'s
    /// `have_seqtrace(token)` branch. The monitor-death fan-out is NOT promoted:
    /// `erts_dsig_send_m_exit` (`dist.c:1498`) takes no token and no `_TT`
    /// monitor-exit opcode exists.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub trace_token: Option<dreamvm_term::OffHeapTerm>,
    /// Move-only selected token consumed beside the reason at the connection.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub trace_token: Option<crate::OwnedSeqTraceToken>,
}

impl PendingDistLinkExit {
    /// This pending link exit owns a detached reason and trace token, and has
    /// no process-GC roots.
    /// Exhaustive destructure matches the pending-send proof and preserves the
    /// rootset safety property (a new field fails to compile until rooted).
    fn assert_detached_root_contract(&self) {
        let Self {
            pid,
            reason,
            trace_token,
        } = self;
        let _: &Pid = pid;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let _: &dreamvm_term::OffHeapTerm = reason;
        #[cfg(feature = "term-heap-kernel-migration")]
        let _: &dreamvm_term::OwnedTerm = reason;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let _: &Option<dreamvm_term::OffHeapTerm> = trace_token;
        #[cfg(feature = "term-heap-kernel-migration")]
        let _: &Option<crate::OwnedSeqTraceToken> = trace_token;
    }
}

/// One queued inbound distribution relationship that lost to process exit.
///
/// OTP admits `DOP_LINK` and `DOP_MONITOR_P` into the target's signal queue.
/// When the target begins exiting before it handles that signal, the peer must
/// receive `noproc`, not the target's exit reason. The daemon drains these
/// exact records before the ordinary exit fanout so it can remove only the
/// not-yet-established connection-table entry.
///
/// OTP: `erts_proc_sig_handle_exit` (the queued `MONITOR` and `LINK` arms) and
/// the `DOP_LINK` / `DOP_MONITOR_P` handlers in the distribution layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PendingDistRelationshipNoproc {
    /// A remote process tried to link to the exiting local process.
    Link {
        /// The exiting local link target.
        local: Pid,
        /// The remote process that requested the link.
        remote: Pid,
    },
    /// A remote process tried to monitor the exiting local process.
    Monitor {
        /// The exiting local monitor target.
        local: Pid,
        /// The remote process that requested the monitor.
        watcher: Pid,
        /// The exact connection-owned monitor reference to retire.
        ref_: DreamRef,
    },
}

impl PendingDistRelationshipNoproc {
    fn assert_detached_root_contract(&self) {
        match self {
            Self::Link { local, remote } => {
                let _: &Pid = local;
                let _: &Pid = remote;
            }
            Self::Monitor {
                local,
                watcher,
                ref_,
            } => {
                let _: &Pid = local;
                let _: &Pid = watcher;
                let _: &DreamRef = ref_;
            }
        }
    }
}

/// One pending outbound `DOP_UNLINK_ID` to a remote pid.
///
/// Produced by `erlang:unlink/1` when the target pid lives on a remote node.
/// The BIF parks the unlink intent here (after recording the in-flight `id` in
/// the caller's `links_unlinking` map); the daemon drains the queue and calls
/// `DreamNode::send_unlink`, which emits `{DOP_UNLINK_ID, Id, Local, Remote}`
/// and removes the `(local, remote)` pair from the connection's `dist_links`
/// table. The link stays in the caller's `links` set until the matching
/// inbound `DOP_UNLINK_ID_ACK` arrives, so an exit from the peer in the
/// meantime still propagates (OTP async-unlink protocol, OTP 23.1+).
///
/// OTP: `erts_dsig_send_unlink` (`{DOP_UNLINK_ID, Id, Local, Remote}`) and
/// `unlink_1`.
#[derive(Debug, Clone)]
pub struct PendingDistUnlink {
    /// The remote node's name. Resolved at drain time against the peer pool.
    pub target_node: NodeName,
    /// The unlink sequence identifier (matches the later `UNLINK_ID_ACK`).
    pub id: u64,
    /// The local unlinking process (the `unlink/1` caller).
    pub local: Pid,
    /// The remote process being unlinked from.
    pub remote: Pid,
}

impl PendingDistUnlink {
    /// No collectable `Term`: node-string, an id, two pids. Exhaustive
    /// destructure matching the other pending-record proofs.
    fn assert_detached_root_contract(&self) {
        let Self {
            target_node,
            id,
            local,
            remote,
        } = self;
        let _: &NodeName = target_node;
        let _: &u64 = id;
        let _: &Pid = local;
        let _: &Pid = remote;
    }
}

/// One pending outbound `DOP_SPAWN_REPLY` produced by the scheduler when it
/// handles an incoming `DistEvent::SpawnRequest` via the inbox-drain path.
///
/// The scheduler cannot send wire frames directly (it is at layer 7; the dist
/// layer is at layer 8). Instead it parks the reply here; the daemon drains
/// this queue via `flush_pending_dist_spawn_req_replies` and sends each reply
/// over the appropriate peer connection.
///
/// OTP: the distribution-layer spawn-reply send path.
#[derive(Debug, Clone)]
pub struct PendingDistSpawnReply {
    /// The remote node that sent the spawn request (and must receive the reply).
    /// Retained from the peer connection that carried the spawn request.
    pub peer_node: NodeName,
    /// The requesting process on the remote node (the `to` in the SPAWN_REPLY).
    pub to: Pid,
    /// The correlation reference from the original spawn request.
    pub request_id: DreamRef,
    /// Spawn succeeded: `Some(new_child_pid)`. Failed: `None`.
    pub result: Option<Pid>,
    /// On failure: the error reason atom name.
    pub error_reason: String,
    /// Whether a link was established between the requester and the new process.
    pub link_setup: bool,
    /// Whether a monitor (remote requester -> new child) was established. The
    /// daemon inserts the connection-level `dist_monitors` entry (keyed on
    /// `request_id`) when this is `true`, mirroring the `link_setup` ->
    /// `dist_links` insert. Reply bit 1 (`ERTS_DIST_SPAWN_FLAG_MONITOR`).
    pub monitor_setup: bool,
}

impl PendingDistSpawnReply {
    /// No collectable `Term`: node-string, pids, ref, an optional pid, an
    /// error-reason `String`, and two bools. Exhaustive destructure -- see
    /// the other pending-record proofs.
    fn assert_detached_root_contract(&self) {
        let Self {
            peer_node,
            to,
            request_id,
            result,
            error_reason,
            link_setup,
            monitor_setup,
        } = self;
        let _: &NodeName = peer_node;
        let _: &Pid = to;
        let _: &DreamRef = request_id;
        let _: &Option<Pid> = result;
        let _: &String = error_reason;
        let _: &bool = link_setup;
        let _: &bool = monitor_setup;
    }
}

/// One pending outbound `DOP_SPAWN_REQUEST` to a remote node.
///
/// Produced by `erts_internal:dist_spawn_request/4` when the target node is
/// remote. The BIF queues the spawn intent through call-scoped
/// [`crate::ResidentOps`]; the daemon drains the table-owned queue and calls
/// `DreamNode::send_spawn_request`, which encodes and flushes the
/// `DOP_SPAWN_REQUEST` wire frame.
///
/// The calling process then blocks on a `receive` waiting for
/// `{spawn_reply, Ref, ok, Pid}` or `{spawn_reply, Ref, error, Reason}`.
/// The reply is delivered by the INCOMING `DOP_SPAWN_REPLY` handler in the
/// router (`collect_dist_events` / `apply_events_to_table`).
///
/// OTP: `erts_dsig_send_spawn_request` and
/// `erts_internal:dist_spawn_request/4`.
#[derive(Debug, Clone)]
pub struct PendingDistSpawnRequest {
    /// The target node name (e.g. `"node@host"`). Resolved at drain time.
    pub target_node: NodeName,
    /// The calling process pid (the spawner). The target node sends the
    /// `DOP_SPAWN_REPLY` back to this pid; it is also set as the `from` field
    /// in the request so the spawned process inherits the correct parent.
    pub from: Pid,
    /// The group-leader pid for the new process. OTP uses the caller's own
    /// group leader; `dist_spawn_request/4` passes this explicitly.
    pub group_leader: Pid,
    /// The module to spawn.
    pub module: erly_symbols::Atom,
    /// The function to spawn.
    pub function: erly_symbols::Atom,
    /// The arity (number of arguments).
    pub arity: u32,
    /// The detached argument-list term, materialized by the receiving scheduler.
    pub args: dreamvm_term::OffHeapTerm,
    /// The correlation reference. The calling process receives
    /// `{spawn_reply, Ref, ok, Pid}` once the remote side replies. This ref
    /// is generated by the BIF before queuing.
    pub request_ref: DreamRef,
    /// The wire option list, already reduced to what the target node is meant
    /// to see, detached off-heap for the daemon flush.
    ///
    /// The sender BIF strips the four initiator-local tuple forms
    /// (`{reply_tag, _}`, `{reply, _}`, `{monitor, _}`, `{link, _}`), replaces
    /// a valid `{link, LinkOpts}` / `{monitor, MonOpts}` with the bare `link` /
    /// `monitor` atom, and forwards EVERYTHING ELSE verbatim -- it does not
    /// rebuild the list from a fixed set of recognised options. Whatever the
    /// caller asked for that the sender does not itself interpret is the
    /// target's business to accept or `badopt`.
    ///
    /// OTP: `erts_internal_dist_spawn_request_4`'s option loop and list rebuild
    /// (`dist.c:5874-6062`).
    pub options: dreamvm_term::OffHeapTerm,
}

impl PendingDistSpawnRequest {
    /// This pending request owns detached arguments and has no process-GC roots.
    /// Exhaustive destructure matches the pending-send proof and preserves the
    /// rootset safety property. Every field is bound explicitly so adding a raw
    /// term forces this boundary to be reviewed.
    fn assert_detached_root_contract(&self) {
        let Self {
            target_node,
            from,
            group_leader,
            module,
            function,
            arity,
            args,
            request_ref,
            options,
        } = self;
        let _: &NodeName = target_node;
        let _: &Pid = from;
        let _: &Pid = group_leader;
        let _: &erly_symbols::Atom = module;
        let _: &erly_symbols::Atom = function;
        let _: &u32 = arity;
        let _: &dreamvm_term::OffHeapTerm = args;
        let _: &DreamRef = request_ref;
        let _: &dreamvm_term::OffHeapTerm = options;
    }
}

/// Scheduler-resolved local half of a successful distributed spawn link.
///
/// A normal reply establishes the connection-side `(requester, child)` link.
/// An abandoned link request instead sends the newly-created child a link exit
/// with reason `abandoned`, matching OTP's delayed abandoned-link cleanup.
#[derive(Debug, Clone)]
pub struct PendingDistSpawnLink {
    /// Remote peer that owns the spawned child.
    pub peer_node: NodeName,
    /// Local process that issued the spawn request.
    pub requester: Pid,
    /// Remote child returned by the successful spawn reply.
    pub child: Pid,
    /// Connection action required after the scheduler resolves the reply.
    pub outcome: DistSpawnLinkOutcome,
}

/// Scheduler-resolved local half of a successful distributed spawn monitor.
///
/// The origin-side monitor a `spawn_request/5` installs never puts a
/// `DOP_MONITOR_P` on the wire -- the target node installed its half before
/// replying -- so nothing records it in the connection's local-origin monitor
/// table as a side effect the way [`PendingDistMonitor`] does. This queue is
/// that record. Without it the node-down fan-out
/// (`DistLocalMonitorTable::entries_on_nodedown`) cannot see the monitor and
/// the watcher never receives its `noconnection` DOWN, which is what left
/// every `erpc:call` to a dying node waiting forever.
///
/// The link half of the same reply has always been recorded this way
/// ([`PendingDistSpawnLink`] with [`DistSpawnLinkOutcome::Bind`]); this is its
/// missing counterpart.
#[derive(Debug, Clone)]
pub struct PendingDistSpawnMonitor {
    /// Remote peer that owns the spawned child.
    pub peer_node: NodeName,
    /// Local process that issued the spawn request and watches the child.
    pub watcher: Pid,
    /// Remote child returned by the successful spawn reply.
    pub child: Pid,
    /// The request reference, which is also the monitor reference.
    pub ref_: DreamRef,
}

impl PendingDistSpawnMonitor {
    /// No collectable `Term`: this op carries only node-strings, pids, and refs.
    ///
    /// Exhaustive destructure anyway, matching the pending-send proof, for the
    /// rootset safety property.
    fn assert_detached_root_contract(&self) {
        let Self {
            peer_node,
            watcher,
            child,
            ref_,
        } = self;
        let _: &NodeName = peer_node;
        let _: &Pid = watcher;
        let _: &Pid = child;
        let _: &DreamRef = ref_;
    }
}

/// Connection action for a successful distributed-spawn link reply.
#[derive(Debug, Clone)]
pub enum DistSpawnLinkOutcome {
    /// Retain the confirmed initiator-side link.
    Bind,
    /// Reject the confirmed link with an ordinary link exit carrying this
    /// reason (`abandoned`, or the requester's actual process-exit reason).
    ///
    /// The daemon can claim this record after the requester's process heap has
    /// collected or disappeared. The reason therefore owns an independent
    /// graph rather than borrowing the heap that produced it.
    Exit(dreamvm_term::OffHeapTerm),
}

impl DistSpawnLinkOutcome {
    fn assert_detached_root_contract(&self) {
        match self {
            Self::Bind => {}
            Self::Exit(reason) => {
                let _: &dreamvm_term::OffHeapTerm = reason;
            }
        }
    }
}

/// Connection work produced by an initiator-side distributed-spawn reply.
#[derive(Debug, Clone)]
pub enum DistSpawnReplyAction {
    /// Tear down a monitor confirmed after its requester abandoned or exited.
    Demonitor(PendingDistDemonitor),
    /// Bind or reject a link confirmed by the reply.
    Link(PendingDistSpawnLink),
    /// Record a monitor confirmed by the reply on the connection, so the
    /// node-down fan-out can resolve it with `noconnection`.
    Monitor(PendingDistSpawnMonitor),
}

/// One initiator-side distributed-spawn reply to apply to local process state.
#[derive(Debug)]
pub struct DistSpawnReplyInput {
    /// Exact retained local requester identity.
    pub requester: Pid,
    /// Exact retained local request reference.
    pub request_ref: DreamRef,
    /// Remote spawn result. Success owns a child identity; refusal owns only
    /// its error reason, so neither state can carry the other's payload.
    pub result: DistSpawnReplyResult,
    /// Whether the peer confirms that it installed the requested link.
    pub link_confirmed: bool,
    /// Whether the peer confirms that it installed the requested monitor.
    pub monitor_confirmed: bool,
}

/// Exact accepted-or-refused result of an initiator-side distributed spawn.
#[derive(Debug)]
pub enum DistSpawnReplyResult {
    /// The remote peer accepted the request and spawned this child.
    Accepted(Pid),
    /// The remote peer refused the request with this wire-level error reason.
    Refused(String),
}

/// Process-owned result of applying one distributed-spawn reply.
#[derive(Debug, Default)]
pub struct DistSpawnReplyOutcome {
    /// Requester that received a visible reply message, if any.
    pub delivered_to: Option<Pid>,
    /// Connection work that the scheduler or direct peer driver must execute.
    pub actions: Vec<DistSpawnReplyAction>,
}

impl PendingDistSpawnLink {
    /// This transport intent contains identities and a detached exit reason,
    /// so it has no process-GC roots.
    fn assert_detached_root_contract(&self) {
        let Self {
            peer_node,
            requester,
            child,
            outcome,
        } = self;
        let _: &NodeName = peer_node;
        let _: &Pid = requester;
        let _: &Pid = child;
        let _: &DistSpawnLinkOutcome = outcome;
        let _: fn(&DistSpawnLinkOutcome) = DistSpawnLinkOutcome::assert_detached_root_contract;
    }
}

/// Cleanup retained after a spawn requester abandons or exits while its wire
/// request can still produce a successful linked/monitored child.
#[derive(Debug, Clone)]
pub struct DistSpawnCleanupState {
    /// Peer that owns the possible child and pending relationship.
    pub peer_node: NodeName,
    /// Whether a successful reply confirms a target-side link.
    pub link: bool,
    /// Whether a successful reply confirms a target-side monitor.
    pub monitor: bool,
    /// Explicit `spawn_request_abandon/1`; link cleanup uses `abandoned`.
    pub abandoned: bool,
    /// Requester process-exit reason. `None` while the requester remains alive
    /// after explicit abandonment.
    pub exit_reason: Option<dreamvm_term::OffHeapTerm>,
}

impl DistSpawnCleanupState {
    fn assert_detached_root_contract(&self) {
        let Self {
            peer_node,
            link,
            monitor,
            abandoned,
            exit_reason,
        } = self;
        let _: &NodeName = peer_node;
        let _: &bool = link;
        let _: &bool = monitor;
        let _: &bool = abandoned;
        let _: &Option<dreamvm_term::OffHeapTerm> = exit_reason;
    }
}

/// VM-shared cold registry for post-requester distributed-spawn cleanup.
///
/// A dead pid has no ordinary scheduler owner. Sharing this rare-path map lets
/// whichever scheduler receives the late reply atomically claim its cleanup
/// without keeping a false liveness entry in the process inbox directory.
struct DistSpawnCleanupRegistryState {
    entries: HashMap<(LocalPidIdentityKey, LocalRefIdentityKey), DistSpawnCleanupState>,
    scheduler_shards: usize,
    quarantined_peers: HashMap<NodeName, HashSet<usize>>,
    pending_quarantines: HashSet<NodeName>,
}

impl DistSpawnCleanupRegistryState {
    fn assert_detached_root_contract(&self) {
        let Self {
            entries,
            scheduler_shards,
            quarantined_peers,
            pending_quarantines,
        } = self;
        let _: &HashMap<(LocalPidIdentityKey, LocalRefIdentityKey), DistSpawnCleanupState> =
            entries;
        let _: &usize = scheduler_shards;
        let _: &HashMap<NodeName, HashSet<usize>> = quarantined_peers;
        let _: &HashSet<NodeName> = pending_quarantines;
        let _: fn(&DistSpawnCleanupState) = DistSpawnCleanupState::assert_detached_root_contract;
    }
}

impl Default for DistSpawnCleanupRegistryState {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
            scheduler_shards: 1,
            quarantined_peers: HashMap::new(),
            pending_quarantines: HashSet::new(),
        }
    }
}

/// Bounded VM-shared store for late distributed-spawn relationship cleanup.
pub struct DistSpawnCleanupRegistry {
    limit: DistributedSpawnCleanupLimit,
    inner: std::sync::Mutex<DistSpawnCleanupRegistryState>,
}

impl DistSpawnCleanupRegistry {
    fn assert_detached_root_contract(&self) {
        let Self { limit, inner } = self;
        let _: &DistributedSpawnCleanupLimit = limit;
        let _: &std::sync::Mutex<DistSpawnCleanupRegistryState> = inner;
        let _: fn(&DistributedSpawnCleanupLimit) =
            DistributedSpawnCleanupLimit::assert_gc_field_contract;
        let _: fn(&DistSpawnCleanupRegistryState) =
            DistSpawnCleanupRegistryState::assert_detached_root_contract;
    }

    /// Construct an empty VM registry with a checked entry budget.
    #[must_use]
    pub fn new(limit: DistributedSpawnCleanupLimit) -> Self {
        Self {
            limit,
            inner: std::sync::Mutex::new(DistSpawnCleanupRegistryState::default()),
        }
    }

    /// Return the configured VM-wide entry budget.
    #[must_use]
    pub const fn limit(&self) -> DistributedSpawnCleanupLimit {
        self.limit
    }

    /// Retire every late-reply artifact owned by a completed distribution
    /// incarnation while preserving VM topology.
    fn clear_incarnation(&self) {
        let mut state = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.entries.clear();
        state.quarantined_peers.clear();
        state.pending_quarantines.clear();
    }
}

fn release_completed_dist_spawn_quarantines(state: &mut DistSpawnCleanupRegistryState) {
    let scheduler_shards = state.scheduler_shards;
    let complete: Vec<_> = state
        .quarantined_peers
        .iter()
        .filter(|(_, homes)| homes.len() >= scheduler_shards)
        .map(|(peer, _)| peer.clone())
        .collect();
    for peer in complete {
        state.quarantined_peers.remove(&peer);
        state.pending_quarantines.remove(&peer);
    }
}

impl Default for DistSpawnCleanupRegistry {
    fn default() -> Self {
        Self::new(DistributedSpawnCleanupLimit::default())
    }
}

/// Initiator-side per-request reply state for a distributed `spawn_request`.
///
/// OTP records the reply tag, the reply-mode flags (`SPAWN_NO_SMSG` /
/// `SPAWN_NO_EMSG`), and the monitor tag on a *pending* `ERTS_MON_TYPE_DIST_PROC`
/// monitor keyed on the spawn ref at request time (`erts_monitor_create(..., tag,
/// monitor_tag)` with `monitor_oflags`). When the `DOP_SPAWN_REPLY` arrives,
/// `handle_dist_spawn_reply` patches the stored `tag` into the success/error
/// message and suppresses it per the flags; on a monitored success the eventual
/// DOWN carries the `monitor_tag`.
///
/// DREAM keeps the wire `DOP_SPAWN_REPLY` tag-free (matching OTP; the tag is a
/// purely local concern) and stores the per-ref state in the requesting
/// process's cold state instead of widening the `DistEvent::SpawnReply` event.
/// The initiating BIF (`erts_internal:dist_spawn_request/4`) records an entry;
/// the inbound-reply handlers (`dreamvm-distribution` router + `dreamvm-sched`
/// `apply_dist_events`) consume it to honour the reply mode + custom tags. This
/// matches OTP's process-owned pending monitor. Requester teardown transfers
/// sent link/monitor cleanup to the
/// VM-shared [`DistSpawnCleanupRegistry`].
///
/// The `reply_tag` / `monitor_tag` `Term`s are detached off-heap on insert (the
/// same C4 ownership-boundary discipline as [`ProcessTable::monitor_tags`]): they
/// are retained across the request/reply round trip, so they must not share the
/// initiating process's collectable arena. Off-heap terms are GC-independent and
/// therefore need no rootset entry.
#[derive(Debug, Clone)]
pub struct DistSpawnReplyState {
    /// Peer node the request was sent to; retained for exit/disconnect cleanup.
    pub peer_node: NodeName,
    /// The reply message tag (`{Tag, Ref, ok|error, Pid|Reason}`). Default
    /// `spawn_reply`; overridden by `{reply_tag, T}`. Detached off-heap.
    pub reply_tag: dreamvm_term::OffHeapTerm,
    /// `SPAWN_NO_SMSG`: suppress the SUCCESS reply (`{reply, error_only}` /
    /// `{reply, no}`).
    pub no_smsg: bool,
    /// `SPAWN_NO_EMSG`: suppress the ERROR reply (`{reply, success_only}` /
    /// `{reply, no}`).
    pub no_emsg: bool,
    /// The request included `link`; requester exit or explicit abandonment may
    /// need to reject a successful late link setup.
    pub link: bool,
    /// The `monitor` option was requested -- install the origin monitor on a
    /// confirming reply.
    pub monitor: bool,
    /// `{monitor, [{tag, T}]}` custom DOWN tag, if given. Recorded in
    /// `monitor_tags` keyed by the spawn ref when the confirming reply installs
    /// the origin monitor, so the reverse `DOP_MONITOR_P_EXIT` Down carries `T`
    /// instead of `'DOWN'`. Detached off-heap.
    pub monitor_tag: Option<dreamvm_term::OffHeapTerm>,
}

impl DistSpawnReplyState {
    pub(crate) fn assert_detached_root_contract(&self) {
        let Self {
            peer_node,
            reply_tag,
            no_smsg,
            no_emsg,
            link,
            monitor,
            monitor_tag,
        } = self;
        let _: &NodeName = peer_node;
        let _: &dreamvm_term::OffHeapTerm = reply_tag;
        let _: &bool = no_smsg;
        let _: &bool = no_emsg;
        let _: &bool = link;
        let _: &bool = monitor;
        let _: &Option<dreamvm_term::OffHeapTerm> = monitor_tag;
    }
}

/// A `Hasher` that stores a single `u64` verbatim -- an identity hash for the
/// packed local-pid key. `write_u64` is the only method the key's `Hash` ever
/// calls (the key is a `u64`), so the string/byte path is unreachable.
///
/// This exists because keying the local process table by the full
/// `erly_symbols::Pid` SipHashed the pid's node `Atom` (an `Arc<str>`) on EVERY
/// lookup (several lookups per scheduler slot, a measurable share of CPU on a
/// message-passing workload). A packed `(id, serial)` key needs no node hash
/// and no `Arc` touch, and its bits are already well-distributed (ids issue
/// monotonically), so an identity hash gives good hashbrown probing.
#[derive(Default)]
struct LocalPidHasher(u64);

impl LocalPidHasher {
    fn assert_gc_field_contract(&self) {
        let Self(state) = self;
        let _: &u64 = state;
    }
}

impl std::hash::Hasher for LocalPidHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
    #[inline]
    fn write_u64(&mut self, n: u64) {
        self.0 = n;
    }
    fn write(&mut self, _: &[u8]) {
        unreachable!("LocalPidMap keys are u64; only write_u64 is called");
    }
}

/// Private packed key used by the resident-process map.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct PackedLocalPidKey(u64);

impl PackedLocalPidKey {
    fn assert_gc_field_contract(&self) {
        let Self(key) = self;
        let _: &u64 = key;
    }

    #[inline]
    fn from_parts(id: u32, serial: u32) -> Self {
        Self((id as u64) | ((serial as u64) << 32))
    }
}

/// Cached authority for one process in an exact VM identity domain.
///
/// The packed map key alone is not authority: independently constructed VMs can
/// mint the same visible `(id, serial)` pair. This token retains the validating
/// domain so a key minted by one VM cannot address a colliding process in
/// another VM. Construction remains behind [`ProcessTable::local_pid_key`].
///
/// Process-table storage still uses an eight-byte packed key; only callers that
/// explicitly cache lookup authority retain this compact domain handle.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct LocalPidKey {
    domain: VmIdentityDomain,
    packed: PackedLocalPidKey,
}

impl LocalPidKey {
    /// Mint a compact key only after validating one PID against the VM domain.
    #[doc(hidden)]
    #[must_use]
    pub fn validated(domain: &VmIdentityDomain, pid: &Pid) -> Option<Self> {
        let (id, serial) = pid.local_parts(domain)?;
        Some(Self {
            domain: domain.clone(),
            packed: PackedLocalPidKey::from_parts(id, serial),
        })
    }

    /// Compare this capability with one validated local PID coordinate.
    #[doc(hidden)]
    #[must_use]
    pub fn matches(&self, domain: &VmIdentityDomain, pid: &Pid) -> bool {
        Self::validated(domain, pid).as_ref() == Some(self)
    }

    /// Return the validated compact coordinate for a matching VM domain.
    #[doc(hidden)]
    #[must_use]
    pub fn local_parts(&self, domain: &VmIdentityDomain) -> Option<(u32, u32)> {
        let packed = self.packed_for(domain)?;
        Some((packed.0 as u32, (packed.0 >> 32) as u32))
    }

    #[inline]
    fn packed_for(&self, domain: &VmIdentityDomain) -> Option<PackedLocalPidKey> {
        self.domain.same_vm(domain).then_some(self.packed)
    }
}

/// Classified outcome of the resident-local `Pid ! Msg` fast lane
/// ([`ProcessTable::try_deliver_local_pid_user_fast`]).
///
/// The classification lets the scheduler's slot-end wake drain enqueue a woken
/// receiver without re-entering the process table: the fast lane already holds
/// the target `Process` borrow when it appends the message, so it resolves the
/// wake there and hands back a resolved hint. This is the safe-Rust analog of
/// OTP linking the message into the receiver's queue and notifying scheduling
/// with the process pointer already in hand (`erl_message.c`), rather than
/// re-deriving the process from a pid at drain time.
#[derive(Debug)]
pub enum FastSend {
    /// A less-common semantic is in play (cross-scheduler routing, route
    /// directory, active sender seq-trace token, remote target, io-reply
    /// waiter): the caller must fall back to [`ProcessTable::deliver_send`].
    Fallback,
    /// The target is a local dead pid: BEAM silent drop, no wake.
    DeadDrop,
    /// Delivered, but the target was NOT parked in a plain `receive` (already
    /// `Runnable`/queued, a trap, or suspended). The caller records a PLAIN
    /// wake and the scheduler resolves wake-eligibility at drain time -- the
    /// pre-classification path, unchanged.
    DeliveredPlain(Pid),
    /// Delivered AND the target was parked in `receive` (`Waiting`): the table
    /// flipped it to `Runnable` under the delivery borrow and read its
    /// scheduler priority. The caller records a PREFLIPPED wake carrying
    /// `(pid, priority)`; the scheduler enqueues it with no second table lookup
    /// and no `wake_eligible` re-check.
    DeliveredPreflipped(Pid, ProcessPriority),
}

/// A Rustler NIF send that has won target-liveness admission.
///
/// The value is intentionally opaque. The interpreter may emit the sender's
/// ordinary process-trace event after preparation, then must pass it back to
/// [`ProcessTable::commit_nif_send`] exactly once. Cross-scheduler preparation
/// owns a producer reservation, so target exit waits for commit (or drop)
/// without exposing the payload before its trace.
///
/// Rustler compatibility seam. DREAM-native code should use
/// [`ProcessTable::deliver_send`] for BEAM send semantics or the public native
/// process messaging APIs.
#[doc(hidden)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub struct PreparedNifSend {
    target: Pid,
    route: PreparedNifSendRoute,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
enum PreparedNifSendRoute {
    Resident,
    Sibling {
        route: ResolvedPidRoute,
        reservation: NifSendReservation,
    },
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl PreparedNifSend {
    /// Bind one resident target after the scheduler's exact store lookup won
    /// liveness admission.
    #[doc(hidden)]
    #[must_use]
    pub fn resident(target: Pid) -> Self {
        Self {
            target,
            route: PreparedNifSendRoute::Resident,
        }
    }

    /// Return the exact resident target, or `None` for a sibling reservation.
    #[doc(hidden)]
    #[must_use]
    pub fn resident_target(&self) -> Option<&Pid> {
        matches!(&self.route, PreparedNifSendRoute::Resident).then_some(&self.target)
    }

    /// Stage the receive-side trace entry when this exact sibling reservation
    /// also targets the tracer.
    ///
    /// This exposes no route, producer, or resident authority. The scheduler's
    /// scoped resident backend uses it to preserve the existing prepare, trace,
    /// commit ordering without opening the opaque reservation.
    #[doc(hidden)]
    #[must_use]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn stage_trace(&self, tracer: &Pid, event: &Term) -> bool {
        let PreparedNifSendRoute::Sibling { reservation, .. } = &self.route else {
            return false;
        };
        if tracer != &self.target {
            return false;
        }
        reservation.stage_trace(event);
        true
    }
}

/// The live-process map, keyed by a packed local-pid `u64` instead of the full
/// `erly_symbols::Pid`.
///
/// **Why a `u64` key, not the pid.** The map holds only LOCAL processes (a
/// `Process` is a live process on THIS node), so `(id, serial)` -- packed
/// `(id << 32) | serial` -- is a collision-free identity for every entry: `id`
/// and `serial` together are the node-local uniqueness OTP's internal pid uses,
/// and one running VM instance has a single `creation`, so no two live local
/// pids share an `(id, serial)`. The node `Atom` and `creation` are therefore
/// redundant in the key -- and hashing the node `Atom` (an `Arc<str>`) was the
/// dominant per-lookup cost. Public authority APIs validate a DREAM wrapper
/// against the table's VM domain before deriving this key.
#[derive(Default)]
struct LocalPidMap {
    inner: HashMap<u64, StoredProcess, std::hash::BuildHasherDefault<LocalPidHasher>>,
    #[cfg(feature = "test-observability")]
    observation: crate::authority_observation::ResidentLookupCounters,
}

#[cfg(feature = "term-heap-kernel-migration")]
type StoredProcess = ProcessAdmission;
#[cfg(not(feature = "term-heap-kernel-migration"))]
type StoredProcess = Process;

impl LocalPidMap {
    fn assert_gc_field_contract(&self) {
        let Self {
            inner,
            #[cfg(feature = "test-observability")]
            observation,
        } = self;
        let _: &HashMap<u64, StoredProcess, std::hash::BuildHasherDefault<LocalPidHasher>> = inner;
        #[cfg(feature = "test-observability")]
        let _: &crate::authority_observation::ResidentLookupCounters = observation;
        let _: fn(&LocalPidHasher) = LocalPidHasher::assert_gc_field_contract;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let _: for<'a> fn(&'a mut Process) -> crate::process::ProcessGcRootParts<'a> =
            Process::split_gc_roots;
    }

    fn new() -> Self {
        Self::default()
    }

    #[inline]
    fn key(id: u32, serial: u32) -> u64 {
        // `id` in the LOW bits, `serial` in the high bits -- deliberately.
        // hashbrown selects the bucket from the hash's low bits, and with the
        // identity hasher the hash IS this key. `id` issues monotonically (dense,
        // high-entropy in its low bits) while `serial` is 0 until `id` wraps at
        // 2^28, so putting `id` low gives a well-spread bucket index; putting it
        // high (where hashbrown mostly ignores it) would collapse every live pid
        // into one bucket and turn every lookup into an O(n) probe.
        (id as u64) | ((serial as u64) << 32)
    }

    #[inline]
    fn get_by_key(&self, key: PackedLocalPidKey) -> Option<&Process> {
        let result = self.inner.get(&key.0).map(stored_process);
        #[cfg(feature = "test-observability")]
        self.observation.record_read(result.is_some());
        result
    }

    #[inline]
    fn get_mut_by_key(&mut self, key: PackedLocalPidKey) -> Option<&mut Process> {
        #[cfg(feature = "test-observability")]
        let observation = &self.observation;
        let result = self.inner.get_mut(&key.0).map(stored_process_mut);
        #[cfg(feature = "test-observability")]
        observation.record_writes(usize::from(result.is_some()), 1);
        result
    }

    #[inline]
    fn get_disjoint_mut(
        &mut self,
        a: PackedLocalPidKey,
        b: PackedLocalPidKey,
    ) -> [Option<&mut Process>; 2] {
        debug_assert_ne!(a, b, "duplicate PackedLocalPidKey must use get_mut_by_key");
        #[cfg(feature = "test-observability")]
        let observation = &self.observation;
        let [first, second] = self.inner.get_disjoint_mut([&a.0, &b.0]);
        let result = [
            first.map(stored_process_mut),
            second.map(stored_process_mut),
        ];
        #[cfg(feature = "test-observability")]
        observation.record_writes(result.iter().filter(|entry| entry.is_some()).count(), 2);
        result
    }

    fn insert(&mut self, key: PackedLocalPidKey, proc: StoredProcess) -> Option<StoredProcess> {
        self.inner.insert(key.0, proc)
    }

    fn try_reserve(&mut self, additional: usize) -> Result<(), std::collections::TryReserveError> {
        self.inner.try_reserve(additional)
    }

    fn remove_by_key(&mut self, key: PackedLocalPidKey) -> Option<StoredProcess> {
        self.inner.remove(&key.0)
    }

    fn len(&self) -> usize {
        self.inner.len()
    }

    fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }

    fn values_mut(&mut self) -> impl Iterator<Item = &mut Process> {
        self.inner.values_mut().map(stored_process_mut)
    }

    /// Retain the provenance-bearing PID stored by every process.
    fn pids(&self) -> impl Iterator<Item = Pid> + '_ {
        self.inner
            .values()
            .map(|process| stored_process(process).pid.clone())
    }

    /// Iterate `(Pid, &Process)`; the packed map key carries no domain.
    fn iter(&self) -> impl Iterator<Item = (Pid, &Process)> + '_ {
        self.inner.values().map(|process| {
            let process = stored_process(process);
            (process.pid.clone(), process)
        })
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn heap_observation(&self, pid: &Pid) -> Option<crate::process::ProcessHeapObservation> {
        self.inner
            .get(&Self::key(pid.id(), pid.serial()))
            .map(stored_heap_observation)
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn stored_process(stored: &StoredProcess) -> &Process {
    stored.process()
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn stored_process(stored: &StoredProcess) -> &Process {
    stored
}

#[cfg(feature = "term-heap-kernel-migration")]
fn stored_process_mut(stored: &mut StoredProcess) -> &mut Process {
    stored.process_mut()
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn stored_process_mut(stored: &mut StoredProcess) -> &mut Process {
    stored
}

#[cfg(feature = "term-heap-kernel-migration")]
fn stored_heap_observation(stored: &StoredProcess) -> crate::process::ProcessHeapObservation {
    stored.heap_observation()
}

#[derive(Default)]
struct PendingPidIndex {
    order: Vec<Pid>,
    seen: HashSet<u64, std::hash::BuildHasherDefault<LocalPidHasher>>,
}

impl PendingPidIndex {
    fn assert_gc_field_contract(&self) {
        let Self { order, seen } = self;
        let _: &Vec<Pid> = order;
        let _: &HashSet<u64, std::hash::BuildHasherDefault<LocalPidHasher>> = seen;
        let _: fn(&LocalPidHasher) = LocalPidHasher::assert_gc_field_contract;
    }

    fn publish(&mut self, pid: &Pid) {
        if self.seen.insert(LocalPidMap::key(pid.id(), pid.serial())) {
            self.order.push(pid.clone());
        }
    }

    fn is_empty(&self) -> bool {
        self.order.is_empty()
    }

    fn drain(&mut self) -> Vec<Pid> {
        self.seen.clear();
        std::mem::take(&mut self.order)
    }
}

#[derive(Default)]
struct PendingWorkIndex {
    spawn_intents: PendingPidIndex,
    introspect: PendingPidIndex,
    traps: PendingPidIndex,
}

impl PendingWorkIndex {
    fn assert_gc_field_contract(&self) {
        let Self {
            spawn_intents,
            introspect,
            traps,
        } = self;
        let _: &PendingPidIndex = spawn_intents;
        let _: &PendingPidIndex = introspect;
        let _: &PendingPidIndex = traps;
        let _: fn(&PendingPidIndex) = PendingPidIndex::assert_gc_field_contract;
    }
}

struct PreparedNativeTimer {
    dest: OffHeapTerm,
    msg: OffHeapTerm,
    deadline: u64,
    kind: dreamvm_timer::DeliveryKind,
}

impl PreparedNativeTimer {
    fn assert_detached_root_contract(&self) {
        let Self {
            dest,
            msg,
            deadline,
            kind,
        } = self;
        let _: &OffHeapTerm = dest;
        let _: &OffHeapTerm = msg;
        let _: &u64 = deadline;
        let _: &dreamvm_timer::DeliveryKind = kind;
        let _: fn(dreamvm_timer::DeliveryKind) =
            dreamvm_timer::DeliveryKind::assert_detached_root_contract;
    }
}

/// Owner-minted proof for detached scheduler state outside distribution and
/// the timer wheel.
#[doc(hidden)]
pub struct ProcessStateDetachedRootAuthority {
    _private: (),
}

impl ProcessStateDetachedRootAuthority {
    /// Retain the proof through the root-inventory boundary.
    #[doc(hidden)]
    pub fn retain(&self) {}
}

/// Owner-minted proof for detached process-table fields outside
/// [`ProcessState`].
#[doc(hidden)]
pub struct ProcessTableDetachedRootAuthority {
    _private: (),
}

impl ProcessTableDetachedRootAuthority {
    /// Retain the proof through the root-inventory boundary.
    #[doc(hidden)]
    pub fn retain(&self) {}
}

/// Owner-minted proof that outbound distribution queues retain no process-heap
/// terms.
#[doc(hidden)]
pub struct OutboundDistributionRootAuthority {
    _private: (),
}

impl OutboundDistributionRootAuthority {
    /// Retain the proof through the root-inventory boundary.
    #[doc(hidden)]
    pub fn retain(&self) {}
}

/// Zero-root authorities owned by one scheduler's resident-independent state.
#[doc(hidden)]
pub struct ProcessStateRootAuthorities {
    detached: ProcessStateDetachedRootAuthority,
    outbound_distribution: OutboundDistributionRootAuthority,
    timer_payloads: TimerRootAuthority,
}

impl ProcessStateRootAuthorities {
    /// Separate the sealed state authorities for table composition.
    #[doc(hidden)]
    pub fn into_parts(
        self,
    ) -> (
        ProcessStateDetachedRootAuthority,
        OutboundDistributionRootAuthority,
        TimerRootAuthority,
    ) {
        (
            self.detached,
            self.outbound_distribution,
            self.timer_payloads,
        )
    }
}

/// Zero-root authorities owned by one scheduler's process table and state.
#[doc(hidden)]
pub struct ProcessTableRootAuthorities {
    detached: ProcessTableDetachedRootAuthority,
    state: ProcessStateRootAuthorities,
}

/// Unforgeable identity for one scheduler-local resident table.
///
/// Sibling tables deliberately share VM and PID-directory authorities. This
/// separate token prevents a private admission reserved by one sibling from
/// being seated in another merely because both accept the same local PID.
struct ProcessTableSeatAuthority;

impl ProcessTableRootAuthorities {
    /// Separate the sealed authorities for semantic inventory classification.
    #[doc(hidden)]
    pub fn into_parts(
        self,
    ) -> (
        ProcessTableDetachedRootAuthority,
        ProcessStateRootAuthorities,
    ) {
        (self.detached, self.state)
    }
}

/// Scheduler-local process state which owns no resident or run membership.
///
/// Production scheduler kernels own this state beside their concrete resident
/// store. The standalone [`ProcessTable`] dereferences to it only to reuse
/// state-only operations in low-level composition tests. Fields remain private,
/// and no method on this type can visit, seat, close, move, or publish a
/// resident.
#[doc(hidden)]
pub struct ProcessState {
    /// Validated async process-home timers awaiting ownership transfer.
    ///
    /// These stay off the timer wheel until the arm future queues its commit
    /// immediately before returning the ref. Its drop guard removes an
    /// abandoned preparation through the ordinary cancel operation.
    prepared_native_timers: HashMap<DreamRef, PreparedNativeTimer>,

    /// One VM-local PID allocation, `+P`, generation, and publication root.
    ///
    /// OTP's default ceiling is 1,048,576 (`ERTS_DEFAULT_MAX_PROCESSES`).
    /// Fallible BEAM spawn maps exhaustion to `error:system_limit`; internal
    /// infallible wrappers panic when their established capacity assumption is
    /// violated.
    pid_directory: Arc<PidDirectory>,

    /// Term-owned identity shared by every runtime component in this VM.
    ///
    /// A retained Rustler `LocalPid` clones this compact domain handle, never a
    /// registry or process table.
    identity_domain: VmIdentityDomain,

    /// Shared atom table (needed for EXIT/DOWN message construction).
    ///
    /// Held as `Arc<AtomTable>` so the `Scheduler` and `ProcessTable` share
    /// the same atom index space. `AtomTable` uses interior mutability
    /// (`intern(&self)` takes `&self`), so the `Arc` is sufficient without
    /// any additional lock wrapper.
    atom_table: Arc<AtomTable>,

    /// Defaults applied to processes spawned by this table.
    ///
    /// Every table shard in one VM holds the same `Arc`; standalone tables and
    /// independently built VMs receive a fresh store.
    spawn_defaults: Arc<SpawnDefaultsStore>,

    /// Pending-work defaults shared by every table shard in this VM.
    pending_work_defaults: Arc<PendingWorkDefaultsStore>,

    /// Scheduler-local read cache for the rarely changed pending-work defaults.
    pending_work_defaults_cache: Cell<PendingWorkDefaultsCache>,

    /// VM-owned OS-signal subscriptions and queue. Every scheduler shard in one
    /// VM shares this handle; independent VMs receive distinct handles.
    os_signal_inbox: Arc<dreamvm_resources::os_signal_inbox::OsSignalInbox>,

    /// Reverse index of `busy_dist_port` parks: distribution controller port ->
    /// the set of local senders currently parked on it (`Process::dist_busy_ports`
    /// is the forward half).
    ///
    /// When a peer's outbound queue crosses `+zdbbl`, [`Self::suspend_on_dist_port`]
    /// parks the sending process here; when the queue drains below `+zdbbl / 2`,
    /// [`Self::resume_dist_port`] resumes EVERY sender in the port's set at once
    /// (OTP's `erts_resume_processes(get_suspended_on_de(dep))`). The
    /// set-per-port shape is what makes the resume-all-on-drain O(parked)
    /// rather than a full-table scan, and keeps the dist parks completely separate
    /// from the pid-keyed [`Process::suspenders`] (a synthetic port-derived
    /// suspender pid would collide with a real pid).
    dist_port_suspends: PortRegistryMap<PidRegistrySet>,

    /// Pending outbound distribution sends accumulated by `bif_send` /
    /// `bif_send_3` when the routed target lives on a remote node.
    ///
    /// A send to a remote pid that the local `ProcessTable::send` HashMap lookup
    /// missed would silently drop; this queue makes those routes explicit so the
    /// daemon run loop hands them to the node driver (the PG2 adapter iterates
    /// remote pids and calls `Process.send/2` on each).
    ///
    /// Drain pattern mirrors `pending_wakeups`: BIF bodies push into the
    /// queue; the scheduler drains it at slot end via
    /// [`ProcessTable::take_pending_dist_sends`]; the daemon's run loop
    /// routes each entry via `DreamNode::send` / `send_reg`.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub pending_dist_sends: Vec<PendingDistSend>,

    /// Pending outbound `DOP_MONITOR_P` requests accumulated by
    /// `bif_monitor_2` / `bif_monitor_3` when the target pid lives on a
    /// remote node.
    ///
    /// Drain pattern mirrors `pending_dist_sends`: BIF queues; daemon's
    /// run loop drains via [`ProcessTable::take_pending_dist_monitors`]
    /// and routes each entry via `DreamNode::send_monitor_p` (which both
    /// sends the wire frame and records the monitor in the connection's
    /// `local_monitors` table). If `send_monitor_p` returns `Ok(false)`
    /// (peer not connected), the daemon delivers an immediate `DOWN`
    /// with reason `noconnection` to the watcher.
    pub pending_dist_monitors: Vec<PendingDistMonitor>,

    /// Off-VM channel monitors awaiting distribution establishment.
    pub pending_off_vm_remote_channel_monitors: Vec<PendingOffVmRemoteChannelMonitor>,

    /// Off-VM channel monitors established on a live connection.
    established_off_vm_remote_channel_monitors:
        HashMap<LocalRefIdentityKey, EstablishedOffVmRemoteChannelMonitor>,

    /// Established off-VM channel monitors whose local alias was consumed and
    /// whose connection monitor must now be retired.
    pub pending_off_vm_remote_channel_demonitors: Vec<PendingOffVmRemoteChannelDemonitor>,

    /// Resolved inbound name monitors waiting to be bound into their peer
    /// connection records. Drained before local-exit fanout each daemon turn.
    pub pending_dist_name_monitor_binds: Vec<PendingDistNameMonitorBind>,

    /// Original process selected by each inbound registered-name monitor.
    /// `DOP_DEMONITOR_P` is ref-keyed in OTP and must not repeat `whereis`.
    ///
    /// The selected process may live on any scheduler, while the distribution
    /// connection and its inbox live on the coordinator. Sibling tables share
    /// this small relationship index so target exit and connection teardown can
    /// retire the same binding without sharing process records.
    inbound_dist_name_monitors: SharedInboundDistNameMonitors,

    /// Pending outbound `DOP_DEMONITOR_P` requests accumulated by
    /// `erlang:demonitor/{1,2}` when the monitor's target is a remote
    /// pid. Mirrors `pending_dist_monitors`.
    pub pending_dist_demonitors: Vec<PendingDistDemonitor>,

    /// Pending outbound `DOP_LINK` requests accumulated by `erlang:link/1,2`
    /// when the target pid lives on a remote node. The BIF has already added
    /// the local link half (`caller.links`); the daemon drains this via
    /// [`ProcessState::take_pending_dist_links`] and routes each via
    /// `DreamNode::send_link` (wire frame + connection `dist_links` insert).
    pub pending_dist_links: Vec<PendingDistLink>,

    /// Pending outbound `DOP_EXIT2` requests accumulated by `erlang:exit/2`
    /// when the target pid lives on a remote node. Mirrors
    /// `pending_dist_links`; drained via
    /// [`ProcessTable::take_pending_dist_exits`].
    pub pending_dist_exits: Vec<PendingDistExit>,

    /// Pending reverse `DOP_EXIT` (link-death) requests accumulated by
    /// [`ProcessTable::exit_process`] when a dying process has at least one
    /// remote link. Routed by the daemon through
    /// `DreamNode::flush_local_link_exit`; drained via
    /// [`ProcessState::take_pending_dist_link_exits`].
    pub pending_dist_link_exits: Vec<PendingDistLinkExit>,

    /// Exact queued remote link/monitor operations that must receive `noproc`
    /// before the dying process's established relationships receive its actual
    /// exit reason.
    pub pending_dist_relationship_noprocs: Vec<PendingDistRelationshipNoproc>,

    /// Pending outbound `DOP_UNLINK_ID` requests accumulated by
    /// `erlang:unlink/1` when the target pid lives on a remote node. The link
    /// stays in the caller's `links` set until the inbound `UNLINK_ID_ACK`
    /// arrives. Drained via [`ProcessState::take_pending_dist_unlinks`].
    pub pending_dist_unlinks: Vec<PendingDistUnlink>,

    /// Pending outbound `DOP_SPAWN_REQUEST` requests accumulated by
    /// `erts_internal:dist_spawn_request/4` when the target is a remote
    /// node. Mirrors the `pending_dist_monitors` queue pattern.
    pub pending_dist_spawn_requests: Vec<PendingDistSpawnRequest>,

    /// Successful distributed-spawn links awaiting connection-side bind or an
    /// abandoned-link cleanup exit.
    pub pending_dist_spawn_links: Vec<PendingDistSpawnLink>,

    /// Successful distributed-spawn monitors awaiting the connection-side
    /// record that makes them visible to the node-down fan-out.
    pub pending_dist_spawn_monitors: Vec<PendingDistSpawnMonitor>,

    /// VM-shared post-requester cleanup for late distributed-spawn replies.
    dist_spawn_cleanup: Arc<DistSpawnCleanupRegistry>,

    /// Pending outbound `DOP_SPAWN_REPLY` messages produced by the scheduler
    /// when it handles incoming `DistEvent::SpawnRequest` events via the
    /// inbox-drain path. The daemon drains this and sends each reply over the
    /// appropriate peer connection.
    pub pending_dist_spawn_req_replies: Vec<PendingDistSpawnReply>,

    /// Node-global process alias table (K-A chunk 5e).
    ///
    /// Maps an alias `ErlRef` to the owning `ErlPid`. Aliases are created by
    /// `erlang:alias/0,1` and by `erlang:monitor/3` with the `{alias, ...}`
    /// option (OTP 24+). When a message is sent to an alias ref (via
    /// `erlang:send` or `!`, or the OTP `[alias|Ref]` reply tag), it is delivered
    /// to the corresponding process's mailbox.
    ///
    /// # Why node-global, not per-`ProcessTable`
    ///
    /// An alias ref carries no home-scheduler encoding (unlike a pid), so a
    /// per-scheduler split would make a send to an alias resolve against the
    /// CALLER's scheduler view. At N>1 a process on scheduler B sending to an
    /// alias created on scheduler A read scheduler B's EMPTY table and dropped the
    /// message -- the Elixir `Task.async`/`Task.await` reply loss that crashed
    /// parallel protocol consolidation in `mix compile` (the 5e blocker). The
    /// table is now one shared `Arc<RwLock<AliasRegistry>>` installed into every
    /// sibling, exactly like the node-global name registry (5c). Resolution then
    /// routes the owner pid through the chunk-5d cross-scheduler send seam so a
    /// sibling-owned owner still receives the message.
    ///
    /// OTP: OTP's `erl_proc_sig_queue` alias handling; the
    /// `ERTS_ML_FLG_SPAWN_LINK` / `alias` flag in `ErtsMonLnkNode`. BEAM's alias
    /// is node-global (the owner is identified by a node-wide pid).
    ///
    /// Entries are removed when the alias is explicitly unaliased
    /// (`erlang:unalias/1`), when the monitor is demonitored with flush, or when
    /// the owner process exits.
    alias_table: SharedAliasRegistry,

    /// Local name registry: atom name -> pid-or-port.
    ///
    /// Node-global registered-name registry backing `erlang:register/2`,
    /// `erlang:whereis/1`, `erlang:unregister/1`, and `erlang:registered/0`
    /// per OTP `erts_register_name`, which accepts a pid OR a port, so values
    /// are [`RegName`], not bare pids.
    ///
    /// Distinct from `dreamvm-node::reg_names`, which handles distributed
    /// REG_SEND routing.
    ///
    /// SHARED across all sibling `ProcessTable`s in the VM (`Arc<RwLock<_>>`):
    /// BEAM's registered-name namespace is a single node-global hash table, not
    /// a per-scheduler view. A name registered by a process homed on one
    /// scheduler must be visible to a `whereis` on any other scheduler. At N=1
    /// the single table owns it outright; at N>1 `Scheduler::new_sibling`
    /// installs the primary's handle so every table reads/writes one registry
    /// under the lock. The whole register check-then-insert holds the write
    /// lock, so the read-modify-write is atomic across scheduler threads (K-A
    /// chunk 5c: the per-scheduler split was the kernel/mnesia startup-burst
    /// `{noproc}` race). Enforces the same two invariants:
    /// - A name may be held by at most one live target at a time.
    /// - A target may hold at most one registered name at a time.
    name_registry: SharedNameRegistry,

    /// Node-global set of live (created, not-yet-exited) local-node pids
    /// (K-A chunk 5f query-BIF follow-up).
    ///
    /// `erlang:is_process_alive/1` answers a node-wide question -- does this pid
    /// name a process that exists and has not exited? At N>1 the target may be
    /// placed on a sibling scheduler, so the caller's per-scheduler
    /// `processes` map has no record of it and the bare liveness read reports a
    /// false negative for a genuinely-live process. OTP's `logger_h_common:log/2`
    /// asserts `true = is_process_alive(OlpPid)` on every log event, so that false
    /// negative kills the logger handler under load at the N=CPU default.
    ///
    /// Unlike a pid (whose home is encoded so signals route cross-scheduler), this
    /// BIF is a synchronous query -- a node-global set serves the boolean answer
    /// with O(1) reads (`is_alive_observed` consults it for a sibling-owned pid)
    /// without the cross-scheduler request/reply RESUME primitive. Inserted at
    /// spawn and removed at exit. At N=1 the single table owns its own set and
    /// the answer is byte-identical. `Scheduler::new_sibling` installs the
    /// primary's handle so every table reads/writes one shared set under the lock.
    /// Per-node timer wheel backing `erlang:start_timer/3,4`,
    /// `erlang:cancel_timer/1,2`, and `erlang:read_timer/1,2`.
    ///
    /// Timer BIFs (in `dreamvm-bif-erlang`) register, cancel, and inspect
    /// timers through call-scoped [`crate::ResidentOps`]. The scheduler drives
    /// expiry by calling [`ProcessTable::expire_timers`] each
    /// slot with a fresh `now`; that method delivers `{timeout, Ref, Msg}` to
    /// each fired timer's target mailbox and queues the target in
    /// `pending_wakeups`.
    ///
    /// OTP: the C BEAM keeps a per-scheduler timer wheel and BIF-timer
    /// red-black tree. DREAM matches that sharding:
    /// under the N=CPU multi-scheduler default each `Scheduler` owns its own
    /// `ProcessTable` and therefore its own `TimerWheel` (`new_sibling` builds a
    /// fresh wheel per sibling -- it is NOT `Arc`-shared like `name_registry` /
    /// `alias_registry` / `live_set`). The wheel is single-owner per scheduler
    /// thread and takes `&mut self` throughout, so it is race-free by
    /// construction with no lock on the arm/tick path; see the thread-safety
    /// contract in `dreamvm_timer`'s module doc.
    timers: TimerWheel,

    /// Per-Scheduler loaded-module export registry.
    ///
    /// `bif_function_exported/3` consults this through call-scoped
    /// [`crate::ResidentOps`] when its native-BIF check misses. `None` means
    /// the registry was never installed (test
    /// paths that construct a bare ProcessTable + dispatch BIFs without a
    /// Scheduler); the BIF then returns `false` for non-builtin MFAs, same
    /// as if the modules genuinely weren't loaded.
    ///
    /// Replaces the prior process-wide `static` whose state leaked across
    /// `Scheduler` instances in the same OS process; production has one
    /// Scheduler per process so this only mattered in multi-Vm test runs.
    export_lookup: Option<Arc<dyn ExportLookup>>,

    /// Trace-dialect match-spec validation installed by runtime assembly.
    ///
    /// The compiler belongs to `dreamvm-ets` above this crate. Keeping only
    /// its typed function capability here lets process-aware trace BIFs
    /// validate before publication without reversing the layer DAG.
    trace_match_spec_validator: Option<TraceMatchSpecValidator>,
    trace_code_barrier: Option<TraceCodeBarrier>,

    /// This scheduler's native child-spawn seam, installed at daemon boot by
    /// `dreamvm-host-runtime`. `None` until then, and on any node that hosts no
    /// native processes, which is why `dreamvm:spawn_native` can answer `notsup`
    /// instead of hanging.
    native_spawner: Option<Arc<dyn NativeSpawner>>,

    /// This scheduler's fixed placement index, installed once at assembly.
    ///
    /// `None` in a one-scheduler runtime and in low-level composition tests.
    /// It never changes after installation: a resident admitted here stays
    /// here for its whole life.
    resident_home: Option<usize>,

    /// Cross-scheduler outbox.
    ///
    /// `None` in a one-scheduler runtime, where every local-node pid belongs to
    /// this table and [`Self::home_is_local`] only needs the node check.
    ///
    /// When present, [`Self::home_is_local`] consults it so a pid resident on a
    /// sibling scheduler reports `false`, and [`Self::try_route_cross_sched`]
    /// enqueues a [`CrossSchedSignal`] onto that sibling's inbox `Sender`.
    cross_sched: Option<CrossSchedOutbox>,

    /// The cross-scheduler addressing facade over this table's shared live-set
    /// publication shards. `None` at `+S 1`, where the resident `&mut` delivery
    /// path is authoritative and route storage stays disabled. `Some` when the
    /// scheduler set enables routes at N>1. Fresh publication and exit change
    /// liveness plus the `(home, producer)` route together.
    inbox_directory: Option<Arc<InboxDirectory>>,

    /// Optional ordinary receive-trace hook, called after a term becomes
    /// visible in a traced process's mailbox.
    receive_trace_hook: Option<ReceiveTraceHook>,

    /// Caller-thread message counters read only after this table's drive stops.
    #[cfg(feature = "test-observability")]
    message_observation: MessageCounters,

    /// Non-cloneable lifetime of this scheduler's complete process heaps.
    #[cfg(feature = "term-heap-kernel-migration")]
    term_domain_lease: SchedulerTermLease,

    /// Owner retained only by standalone process-state compositions.
    #[cfg(feature = "term-heap-kernel-migration")]
    _standalone_term_domain_owner: Option<TermDomainOwner>,

    /// Identity runtime owner retained only by standalone compositions.
    #[cfg(feature = "term-heap-kernel-migration")]
    _standalone_identity_runtime_owner: Option<VmIdentityRuntimeOwner>,
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SelectedOwnerExitReasonKind {
    Normal,
    SystemLimit,
    Kill,
    Abnormal,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedOwnerExitReasonKind {
    fn portable(self) -> Option<OwnedTerm> {
        let atom = match self {
            Self::Normal => erly_symbols::Atom::known("normal"),
            Self::SystemLimit => erly_symbols::Atom::known("system_limit"),
            Self::Kill => erly_symbols::Atom::known("killed"),
            Self::Abnormal => return None,
        };
        Some(OwnedTerm::portable_atom(atom))
    }

    fn scalar_cohort(self) -> Result<OwnedTermCohort, ()> {
        let mut terms = OwnedTermCohort::reserve_exact_storage(1).map_err(|_| ())?;
        terms.push(self.portable().ok_or(())?);
        OwnedTermCohort::from_preallocated(terms).map_err(|_| ())
    }
}

/// Exact selected source roles for one owner-exit fanout detach.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub struct SelectedOwnerExitFanoutRequest {
    roots: Vec<ExecutionWord>,
    destination_arities: Vec<NonZeroUsize>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedOwnerExitFanoutRequest {
    /// Split the preallocated source roles from their destination schema.
    #[doc(hidden)]
    pub fn into_parts(self) -> (Vec<ExecutionWord>, Vec<NonZeroUsize>) {
        (self.roots, self.destination_arities)
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedOwnerExitDestination {
    External,
    Link(Pid),
    Monitor {
        observer: Pid,
        reference: DreamRef,
        object: crate::MonitorObject,
    },
    Distribution,
    OffVm,
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedOwnerExitSnapshot {
    links: Vec<Pid>,
    monitors_in: Vec<(DreamRef, Pid, crate::MonitorObject)>,
    monitors_out: Vec<(DreamRef, OutgoingMonitorTarget)>,
    port_monitors_out: Vec<(DreamRef, PortMonitorOut)>,
    suspended_by: Vec<Pid>,
    trace: Option<PreparedResidentSeqTraceExit>,
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedOwnerExitDetached {
    external_reason: OwnedTerm,
    publications: Vec<(Pid, crate::ResidentSignalPublicationRecipe)>,
    dist_link_exit: Option<PendingDistLinkExit>,
    off_vm_reasons: Vec<OwnedTerm>,
}

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedOwnerExitPrepareCause<DetachError> {
    Storage,
    Detach(DetachError),
}

/// Typed selected owner-exit preparation failure before lifecycle mutation.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
#[doc(hidden)]
pub enum SelectedOwnerExitPrepareError<DetachError> {
    /// Exact retained role storage could not be reserved.
    Storage {
        /// Original source reason, still valid and unmodified.
        reason: ExitReason,
    },
    /// The source graph could not detach into every destination cohort.
    Detach {
        /// Original source reason, still valid and unmodified.
        reason: ExitReason,
        /// Exact lower fanout rejection.
        error: DetachError,
    },
}

#[cfg(feature = "term-heap-kernel-migration")]
impl<DetachError> SelectedOwnerExitPrepareError<DetachError> {
    /// Recover the intact reason and optional lower detach rejection.
    #[doc(hidden)]
    pub fn into_parts(self) -> (ExitReason, Option<DetachError>) {
        match self {
            Self::Storage { reason } => (reason, None),
            Self::Detach { reason, error } => (reason, Some(error)),
        }
    }
}

/// Move-only selected owner-exit effects after one successful source fanout.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub struct PreparedSelectedOwnerExit {
    pid: Pid,
    close: ResidentStateClose,
    external_reason: Option<OwnedTerm>,
    publications: Vec<(Pid, crate::ResidentSignalPublicationRecipe)>,
    dist_link_exit: Option<PendingDistLinkExit>,
    off_vm_reasons: Vec<OwnedTerm>,
    monitors_out: Vec<(DreamRef, OutgoingMonitorTarget)>,
    port_monitors_out: Vec<(DreamRef, PortMonitorOut)>,
    suspended_by: Vec<Pid>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl PreparedSelectedOwnerExit {
    /// Exact reason owner borrowed by scheduler-owned resource cleanup.
    #[doc(hidden)]
    pub fn external_reason(&self) -> &OwnedTerm {
        self.external_reason
            .as_ref()
            .expect("the prepared owner exit retains its external reason")
    }

    /// Move the external reason to a scheduler-owned terminal result.
    ///
    /// Relationship publication already owns its exact per-destination
    /// cohorts. Taking this role therefore cannot deprive a link, monitor, or
    /// distribution peer of its reason.
    #[doc(hidden)]
    pub fn take_external_reason(&mut self) -> OwnedTerm {
        self.external_reason
            .take()
            .expect("the prepared owner exit yields its external reason once")
    }

    /// Port monitor origin halves removed by scheduler-owned port state.
    #[doc(hidden)]
    pub fn port_monitors_out(&self) -> &[(DreamRef, PortMonitorOut)] {
        &self.port_monitors_out
    }
}

/// Detached-state half of one exact resident close transaction.
///
/// The scheduler obtains this only after it has prevalidated its resident and
/// attachment owners. Construction claims the exact PID-directory generation
/// while holding the shared alias lock, then performs the infallible alias and
/// name cleanup which must linearize after the close claim. The token exposes
/// no resident lookup or publication surface.
#[doc(hidden)]
pub struct ResidentStateClose {
    directory: Option<ResidentCloseClaim>,
    off_vm_callers: Vec<CompletionSender>,
}

impl ResidentStateClose {
    /// Move the exact directory authority into the scheduler's composite
    /// resident close guard.
    #[doc(hidden)]
    pub fn take_directory_claim(&mut self) -> ResidentCloseClaim {
        self.directory
            .take()
            .expect("an armed state close retains exact directory authority")
    }

    /// Notify every detached off-VM caller after resident effects are folded.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[doc(hidden)]
    pub fn notify_off_vm_callers(&mut self, reason: Term) -> std::thread::Result<()> {
        let mut first = None;
        while let Some(caller) = self.off_vm_callers.pop() {
            let notified = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                caller.server_down(reason.clone());
            }));
            if first.is_none() {
                first = notified.err();
            }
        }
        first.map_or(Ok(()), Err)
    }

    /// Number of exact selected completion reasons the close must own.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn off_vm_caller_count(&self) -> usize {
        self.off_vm_callers.len()
    }

    /// Notify every selected off-VM caller with its move-only reason owner.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn notify_off_vm_callers_owned(
        &mut self,
        mut reasons: Vec<dreamvm_term::OwnedTerm>,
    ) -> std::thread::Result<()> {
        assert_eq!(
            reasons.len(),
            self.off_vm_callers.len(),
            "selected resident close retains one reason owner per off-VM caller"
        );
        let mut first = None;
        while let Some(caller) = self.off_vm_callers.pop() {
            let reason = reasons
                .pop()
                .expect("the exact off-VM reason census remains complete");
            let notified = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                caller.server_down_owned(reason);
            }));
            if first.is_none() {
                first = notified.err();
            }
        }
        first.map_or(Ok(()), Err)
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn one_owned_role(cohort: OwnedTermCohort) -> OwnedTerm {
    assert_eq!(cohort.len(), 1, "one owner-exit role retains one term");
    cohort
        .into_terms()
        .next()
        .expect("a one-role cohort is nonempty")
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_link_exit_recipe(
    kind: SelectedOwnerExitReasonKind,
    from: Pid,
    roots: Option<OwnedTermCohort>,
    trace: Option<crate::inbox::ResidentSeqTraceMetadata>,
) -> crate::ResidentSignalPublicationRecipe {
    let result = match kind {
        SelectedOwnerExitReasonKind::Normal => crate::ResidentSignalPublicationRecipe::normal_exit(
            from, roots, trace, true, false, false,
        ),
        SelectedOwnerExitReasonKind::SystemLimit => {
            crate::ResidentSignalPublicationRecipe::system_limit_exit(
                from, roots, trace, true, false, false,
            )
        }
        SelectedOwnerExitReasonKind::Kill => crate::ResidentSignalPublicationRecipe::kill_exit(
            from, roots, trace, true, false, false,
        ),
        SelectedOwnerExitReasonKind::Abnormal => {
            crate::ResidentSignalPublicationRecipe::abnormal_exit(
                from,
                roots.expect("an abnormal exit retains its reason cohort"),
                trace,
                true,
                false,
                false,
            )
        }
    };
    result.expect("the owner-exit role schema supplies the exact recipe arity")
}

/// Prepare every selected owner-exit carrier before lifecycle mutation.
///
/// The caller supplies the source-heap fanout authority. Any typed rejection
/// returns while the process status, sequence clock, directory, aliases,
/// registered name, and every relationship half remain unchanged.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub fn prepare_selected_owner_exit<DetachError>(
    owner: &mut impl ResidentOwner,
    pid: &Pid,
    reason: ExitReason,
    generation: DirectoryGeneration,
    detach: impl FnOnce(
        &SchedulerTermLease,
        SelectedOwnerExitFanoutRequest,
    ) -> Result<OwnedTermFanout, DetachError>,
) -> Result<Option<PreparedSelectedOwnerExit>, SelectedOwnerExitPrepareError<DetachError>> {
    let exact_pid = match owner.resident_pid(pid) {
        Some(pid) => pid,
        None => return Ok(None),
    };
    let status_reason = reason.as_exit_status();
    let (kind, abnormal_reason) = match &reason {
        ExitReason::Normal => (SelectedOwnerExitReasonKind::Normal, None),
        ExitReason::SystemLimit => (SelectedOwnerExitReasonKind::SystemLimit, None),
        ExitReason::Kill => (SelectedOwnerExitReasonKind::Kill, None),
        ExitReason::Abnormal(reason) => {
            (SelectedOwnerExitReasonKind::Abnormal, Some(reason.word()))
        }
    };
    let local_node = AtomIndex::pack(owner.state().local_node().clone(), 0, 0);
    let mut snapshot = owner
        .with_resident(&exact_pid, |process| {
            let links = process
                .rare_opt()
                .map_or_else(Vec::new, |rare| rare.links.sorted_values());
            let monitors_in = process.rare_opt().map_or_else(Vec::new, |rare| {
                rare.monitors_in
                    .iter()
                    .map(|(reference, observer)| {
                        let object = rare.name_monitors_in.get(reference).map_or_else(
                            || crate::MonitorObject::Pid(exact_pid.clone()),
                            |name| crate::MonitorObject::Name {
                                name: name.clone(),
                                node: local_node.clone(),
                            },
                        );
                        (reference.clone(), observer.clone(), object)
                    })
                    .collect()
            });
            let monitors_out = process.rare_opt().map_or_else(Vec::new, |rare| {
                rare.monitors_out
                    .iter()
                    .map(|(reference, target)| (reference.clone(), target.clone()))
                    .collect()
            });
            let port_monitors_out = process.rare_opt().map_or_else(Vec::new, |rare| {
                rare.port_monitors_out
                    .iter()
                    .map(|(reference, target)| (reference.clone(), target.clone()))
                    .collect()
            });
            let suspended_by = process
                .rare_opt()
                .map_or_else(Vec::new, |rare| rare.suspenders.keys().cloned().collect());
            SelectedOwnerExitSnapshot {
                links,
                monitors_in,
                monitors_out,
                port_monitors_out,
                suspended_by,
                trace: process.prepare_resident_seq_trace_for_exit(),
            }
        })
        .expect("the exact selected resident remains present during preflight");
    let distributed = owner.state().has_distribution_identity();
    // `system_limit` is the selected containment terminal for an exhausted
    // representation bound. Keep its second preparation rootless: retaining
    // a sequence-trace label here could reproduce the same failed inverse
    // detach and turn one bounded escalation into an unfinishable retry.
    let trace_parts = if kind == SelectedOwnerExitReasonKind::SystemLimit {
        None
    } else {
        snapshot.trace.as_ref().map(|trace| trace.fanout_parts())
    };
    let mut detach = Some(detach);
    let prepared_close = owner.state_mut().prepare_selected_resident_close(
        &exact_pid,
        generation,
        false,
        |term_domain_lease, off_vm_count| {
            let publication_count = snapshot
                .links
                .len()
                .checked_add(snapshot.monitors_in.len())
                .ok_or(SelectedOwnerExitPrepareCause::Storage)?;
            let mut publications = Vec::new();
            publications
                .try_reserve_exact(publication_count)
                .map_err(|_| SelectedOwnerExitPrepareCause::Storage)?;
            let mut off_vm_reasons = Vec::new();
            off_vm_reasons
                .try_reserve_exact(off_vm_count)
                .map_err(|_| SelectedOwnerExitPrepareCause::Storage)?;

            if kind != SelectedOwnerExitReasonKind::Abnormal {
                for _ in 0..off_vm_count {
                    off_vm_reasons.push(
                        kind.portable()
                            .ok_or(SelectedOwnerExitPrepareCause::Storage)?,
                    );
                }
            }

            let mut destinations = Vec::new();
            let destination_count = if kind == SelectedOwnerExitReasonKind::Abnormal {
                1usize
                    .checked_add(snapshot.links.len())
                    .and_then(|count| count.checked_add(snapshot.monitors_in.len()))
                    .and_then(|count| count.checked_add(usize::from(distributed)))
                    .and_then(|count| count.checked_add(off_vm_count))
                    .ok_or(SelectedOwnerExitPrepareCause::Storage)?
            } else if trace_parts.is_some() {
                snapshot
                    .links
                    .len()
                    .checked_add(usize::from(distributed))
                    .ok_or(SelectedOwnerExitPrepareCause::Storage)?
            } else {
                0
            };
            destinations
                .try_reserve_exact(destination_count)
                .map_err(|_| SelectedOwnerExitPrepareCause::Storage)?;
            if kind == SelectedOwnerExitReasonKind::Abnormal {
                destinations.push(SelectedOwnerExitDestination::External);
                destinations.extend(
                    snapshot
                        .links
                        .iter()
                        .cloned()
                        .map(SelectedOwnerExitDestination::Link),
                );
                destinations.extend(snapshot.monitors_in.iter().cloned().map(
                    |(reference, observer, object)| SelectedOwnerExitDestination::Monitor {
                        observer,
                        reference,
                        object,
                    },
                ));
                if distributed {
                    destinations.push(SelectedOwnerExitDestination::Distribution);
                }
                destinations.extend(
                    std::iter::repeat_with(|| SelectedOwnerExitDestination::OffVm)
                        .take(off_vm_count),
                );
            } else if trace_parts.is_some() {
                destinations.extend(
                    snapshot
                        .links
                        .iter()
                        .cloned()
                        .map(SelectedOwnerExitDestination::Link),
                );
                if distributed {
                    destinations.push(SelectedOwnerExitDestination::Distribution);
                }
            }

            let mut roots = Vec::new();
            roots
                .try_reserve_exact(2)
                .map_err(|_| SelectedOwnerExitPrepareCause::Storage)?;
            if let Some(reason) = abnormal_reason {
                roots.push(reason);
            }
            if let Some((label, _)) = &trace_parts {
                roots.push(*label);
            }
            let mut arities = Vec::new();
            arities
                .try_reserve_exact(destinations.len())
                .map_err(|_| SelectedOwnerExitPrepareCause::Storage)?;
            for destination in &destinations {
                let arity = match (kind, destination, trace_parts.is_some()) {
                    (
                        SelectedOwnerExitReasonKind::Abnormal,
                        SelectedOwnerExitDestination::Link(_),
                        true,
                    )
                    | (
                        SelectedOwnerExitReasonKind::Abnormal,
                        SelectedOwnerExitDestination::Distribution,
                        true,
                    ) => 2,
                    _ => 1,
                };
                arities.push(NonZeroUsize::new(arity).expect("owner-exit arities are nonzero"));
            }

            let fanout = if destinations.is_empty() {
                None
            } else {
                Some(
                    detach
                        .take()
                        .expect("one owner-exit preparation calls fanout at most once")(
                        term_domain_lease,
                        SelectedOwnerExitFanoutRequest {
                            roots,
                            destination_arities: arities,
                        },
                    )
                    .map_err(SelectedOwnerExitPrepareCause::Detach)?,
                )
            };
            let mut cohorts = fanout.map(OwnedTermFanout::into_cohorts);
            let trace_metadata = trace_parts.as_ref().map(|(_, metadata)| metadata.clone());
            let mut external_reason = kind.portable();
            let mut dist_link_exit = if distributed && kind != SelectedOwnerExitReasonKind::Abnormal
            {
                Some(PendingDistLinkExit {
                    pid: exact_pid.clone(),
                    reason: kind
                        .portable()
                        .ok_or(SelectedOwnerExitPrepareCause::Storage)?,
                    trace_token: None,
                })
            } else {
                None
            };

            for destination in destinations {
                let cohort = cohorts
                    .as_mut()
                    .and_then(Iterator::next)
                    .expect("fanout returns one cohort per destination");
                match destination {
                    SelectedOwnerExitDestination::External => {
                        external_reason = Some(one_owned_role(cohort));
                    }
                    SelectedOwnerExitDestination::Link(target) => {
                        let recipe = selected_link_exit_recipe(
                            kind,
                            exact_pid.clone(),
                            Some(cohort),
                            trace_metadata.clone(),
                        );
                        publications.push((target, recipe));
                    }
                    SelectedOwnerExitDestination::Monitor {
                        observer,
                        reference,
                        object,
                    } => {
                        let recipe =
                            crate::ResidentSignalPublicationRecipe::down(reference, object, cohort)
                                .expect("a monitor destination retains one reason role");
                        publications.push((observer, recipe));
                    }
                    SelectedOwnerExitDestination::Distribution => {
                        let mut terms = cohort.into_terms();
                        let reason = if kind == SelectedOwnerExitReasonKind::Abnormal {
                            terms.next().expect("distribution retains an exit reason")
                        } else {
                            kind.portable()
                                .ok_or(SelectedOwnerExitPrepareCause::Storage)?
                        };
                        let trace_token = trace_metadata.clone().map(|metadata| {
                            crate::OwnedSeqTraceToken::new(
                                terms.next().expect("trace destination retains its label"),
                                metadata,
                            )
                        });
                        dist_link_exit = Some(PendingDistLinkExit {
                            pid: exact_pid.clone(),
                            reason,
                            trace_token,
                        });
                    }
                    SelectedOwnerExitDestination::OffVm => {
                        off_vm_reasons.push(one_owned_role(cohort));
                    }
                }
            }
            if let Some(cohorts) = cohorts.as_mut() {
                assert!(
                    cohorts.next().is_none(),
                    "fanout has no surplus destination"
                );
            }

            if kind != SelectedOwnerExitReasonKind::Abnormal && trace_parts.is_none() {
                for target in &snapshot.links {
                    publications.push((
                        target.clone(),
                        selected_link_exit_recipe(kind, exact_pid.clone(), None, None),
                    ));
                }
            }
            if kind != SelectedOwnerExitReasonKind::Abnormal {
                for (reference, observer, object) in &snapshot.monitors_in {
                    let recipe = crate::ResidentSignalPublicationRecipe::down(
                        reference.clone(),
                        object.clone(),
                        kind.scalar_cohort()
                            .map_err(|_| SelectedOwnerExitPrepareCause::Storage)?,
                    )
                    .expect("a scalar monitor reason has one exact root");
                    publications.push((observer.clone(), recipe));
                }
            }
            Ok(SelectedOwnerExitDetached {
                external_reason: external_reason
                    .expect("every owner exit retains one external cleanup reason"),
                publications,
                dist_link_exit,
                off_vm_reasons,
            })
        },
    );
    let (close, detached) = match prepared_close {
        Ok(prepared) => prepared,
        Err(SelectedOwnerExitPrepareCause::Storage) => {
            return Err(SelectedOwnerExitPrepareError::Storage { reason });
        }
        Err(SelectedOwnerExitPrepareCause::Detach(error)) => {
            return Err(SelectedOwnerExitPrepareError::Detach { reason, error });
        }
    };

    owner
        .with_resident_mut(&exact_pid, |process| {
            if let Some(trace) = snapshot.trace.take() {
                process.commit_resident_seq_trace_for_exit(trace);
            }
            process.transition_to_exiting(status_reason);
        })
        .expect("the selected resident remains seated until close commit");

    Ok(Some(PreparedSelectedOwnerExit {
        pid: exact_pid,
        close,
        external_reason: Some(detached.external_reason),
        publications: detached.publications,
        dist_link_exit: detached.dist_link_exit,
        off_vm_reasons: detached.off_vm_reasons,
        monitors_out: snapshot.monitors_out,
        port_monitors_out: snapshot.port_monitors_out,
        suspended_by: snapshot.suspended_by,
    }))
}

/// Publish one fully prepared selected owner-exit relationship transaction.
///
/// Scheduler-owned ports, sockets, ETS, and resource hooks run first while
/// borrowing [`PreparedSelectedOwnerExit::external_reason`]. This terminal
/// then retires process-owned relationship halves, stages every destination
/// recipe on its stable producer, and consumes the exact close authority.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub fn commit_selected_owner_exit(
    owner: &mut impl ResidentOwner,
    prepared: PreparedSelectedOwnerExit,
) -> ResidentRetirement {
    let PreparedSelectedOwnerExit {
        pid,
        mut close,
        external_reason: _,
        publications,
        dist_link_exit,
        off_vm_reasons,
        monitors_out,
        port_monitors_out: _,
        suspended_by,
    } = prepared;

    queue_fiber_apply_cancel(owner, &pid);
    owner
        .state()
        .inbound_dist_name_monitors
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .retain(|_, target| target != &pid);

    for (reference, target) in &monitors_out {
        if let Some(target_pid) = target.process_pid() {
            owner.with_resident_mut(target_pid, |process| {
                process.remove_incoming_monitor(reference);
            });
        }
        owner.take_monitor_tag(&pid, reference);
        if target
            .process_pid()
            .is_some_and(|target| target.local_parts(&owner.state().identity_domain).is_some())
        {
            continue;
        }
        let target = match target {
            OutgoingMonitorTarget::Pid(target) => DistMonitorTarget::Pid(target.clone()),
            OutgoingMonitorTarget::Name { name, node, .. } => DistMonitorTarget::Name {
                node: node.atom().clone(),
                name: name.atom().clone(),
            },
        };
        if !owner
            .state_mut()
            .cancel_pending_dist_monitor(&pid, &target, reference)
        {
            owner
                .state_mut()
                .pending_dist_demonitors
                .push(PendingDistDemonitor {
                    watcher: pid.clone(),
                    target,
                    ref_: reference.clone(),
                });
        }
    }

    release_suspends_by(owner, &pid);
    release_remote_suspends_by(owner, &pid);
    release_dist_parks_of(owner, &pid);
    for suspender in suspended_by {
        owner.with_resident_mut(&suspender, |process| {
            if let Some(rare) = process.rare_opt_mut() {
                rare.suspending.remove(&pid);
            }
        });
    }

    for (target, recipe) in publications {
        let _ = owner.stage_resident_signal_recipe(&target, recipe);
    }
    if let Some(pending) = dist_link_exit {
        owner.state_mut().pending_dist_link_exits.push(pending);
    }
    if let Err(payload) = close.notify_off_vm_callers_owned(off_vm_reasons) {
        std::panic::resume_unwind(payload);
    }
    ResidentRetirement {
        pid,
        directory: close.take_directory_claim(),
    }
}

/// Move-only terminal result of one common resident removal walk.
///
/// The walk owns BEAM-visible relationship and registry cleanup, but it does
/// not own either physical resident container. The caller must consume this
/// value with the exact resident authority it already holds: `ProcessTable`
/// removes its table row, while the scheduler consumes the resident's
/// `RunLease`. Keeping that last step outside [`ResidentOwner`] prevents a
/// store-backed walk from hollowing out a borrowed lease in place.
#[doc(hidden)]
#[must_use = "terminal removal must be consumed by the physical resident owner"]
pub struct ResidentRetirement {
    pid: Pid,
    directory: ResidentCloseClaim,
}

impl ResidentRetirement {
    /// Split the terminal result into its resident identity and directory
    /// publication authority.
    #[doc(hidden)]
    pub fn into_parts(self) -> (Pid, ResidentCloseClaim) {
        (self.pid, self.directory)
    }
}

impl ProcessState {
    /// Stage one selected resident signal after the concrete owner proved the
    /// target is not resident on its own scheduler.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn stage_nonresident_signal_recipe(
        &self,
        target: &Pid,
        recipe: crate::ResidentSignalPublicationRecipe,
    ) -> bool {
        let Some(outbox) = self.cross_sched.as_ref() else {
            return false;
        };
        let Ok(route) = self.pid_directory.resolve_route(target) else {
            return false;
        };
        let Some(home) = outbox.staged_wake_home(&route) else {
            return false;
        };
        if !route.producer().stage_resident_signal_recipe(recipe) {
            return false;
        }
        outbox.record_activity();
        outbox.record_delivery_stage();
        assert!(
            outbox.post_routed_wake(home, route),
            "an admitted resident signal lost its exact-route lane"
        );
        true
    }

    /// Install the VM-shared late-spawn cleanup registry on this scheduler's
    /// resident-independent state.
    pub fn install_dist_spawn_cleanup_registry(&mut self, registry: Arc<DistSpawnCleanupRegistry>) {
        self.dist_spawn_cleanup = registry;
    }

    /// Share this scheduler's VM-wide late-spawn cleanup registry.
    #[doc(hidden)]
    #[must_use]
    pub fn dist_spawn_cleanup_registry(&self) -> Arc<DistSpawnCleanupRegistry> {
        Arc::clone(&self.dist_spawn_cleanup)
    }

    /// Set how many scheduler homes must apply node-down before quarantine
    /// ends.
    #[doc(hidden)]
    pub fn set_dist_spawn_cleanup_scheduler_shards(&self, scheduler_shards: usize) {
        assert!(scheduler_shards > 0, "a VM must have a scheduler home");
        let mut registry = self
            .dist_spawn_cleanup
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(
            registry.entries.is_empty()
                && registry.quarantined_peers.is_empty()
                && registry.pending_quarantines.is_empty(),
            "distributed-spawn cleanup topology must be configured before use"
        );
        registry.scheduler_shards = scheduler_shards;
    }

    /// Retire cleanup owned by a connection that went down before replying.
    pub fn drop_dist_spawn_cleanup_for_node(&self, node: &NodeName) {
        let scheduler_home = self.scheduler_home().unwrap_or(0);
        let mut registry = self
            .dist_spawn_cleanup
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        registry.entries.retain(|_, state| &state.peer_node != node);
        if let Some(homes) = registry.quarantined_peers.get_mut(node) {
            homes.insert(scheduler_home);
        }
        release_completed_dist_spawn_quarantines(&mut registry);
    }

    /// Claim the detached-state half of one exact scheduler resident close.
    ///
    /// Callers must prevalidate the complete resident and attachment
    /// transaction first. Acquiring the directory claim is the last fallible
    /// operation. Once it succeeds, alias and name cleanup are infallible and
    /// the returned token must be completed by the scheduler's armed guard.
    #[doc(hidden)]
    pub fn claim_resident_close(
        &mut self,
        pid: &Pid,
        generation: DirectoryGeneration,
        vm_halt: bool,
    ) -> Option<ResidentStateClose> {
        let mut aliases = self
            .alias_table
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let claim = if vm_halt {
            self.pid_directory
                .claim_resident_close_for_vm_halt(pid, generation)?
        } else {
            self.pid_directory.claim_resident_close(pid, generation)?
        };
        let off_vm_callers = aliases.take_channel_monitors(pid);
        aliases.remove_owned_by(pid);
        drop(aliases);
        self.name_registry
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .unregister_id(&RegisteredId::Pid(pid.clone()));
        Some(ResidentStateClose {
            directory: Some(claim),
            off_vm_callers,
        })
    }

    /// Preflight selected reason ownership before claiming resident close.
    ///
    /// The alias write lock freezes the exact off-VM caller census while the
    /// supplied closure detaches one owner per caller. A typed preparation
    /// rejection returns before directory, alias, or name mutation. Once the
    /// closure succeeds, the scheduler's previously validated exact directory
    /// generation makes the close claim an invariant, not a recoverable miss.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn prepare_selected_resident_close<Prepared, PrepareError>(
        &mut self,
        pid: &Pid,
        generation: DirectoryGeneration,
        vm_halt: bool,
        prepare: impl FnOnce(&SchedulerTermLease, usize) -> Result<Prepared, PrepareError>,
    ) -> Result<(ResidentStateClose, Prepared), PrepareError> {
        let mut aliases = self
            .alias_table
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let prepared = prepare(&self.term_domain_lease, aliases.channel_monitor_count(pid))?;
        let claim = if vm_halt {
            self.pid_directory
                .claim_resident_close_for_vm_halt(pid, generation)
        } else {
            self.pid_directory.claim_resident_close(pid, generation)
        }
        .expect("a prevalidated selected resident retains exact close authority");
        let off_vm_callers = aliases.take_channel_monitors(pid);
        aliases.remove_owned_by(pid);
        drop(aliases);
        self.name_registry
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .unregister_id(&RegisteredId::Pid(pid.clone()));
        Ok((
            ResidentStateClose {
                directory: Some(claim),
                off_vm_callers,
            },
            prepared,
        ))
    }

    /// Reserve one sibling-owned NIF send after the resident store proved an
    /// exact physical miss.
    #[doc(hidden)]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn prepare_nonresident_nif_send(&self, target: &Pid) -> Option<PreparedNifSend> {
        target.local_parts(&self.identity_domain)?;
        self.inbox_directory.as_ref()?;
        let outbox = self.cross_sched.as_ref()?;
        outbox.routed_senders.as_ref()?;
        let route = self.pid_directory.resolve_route(target).ok()?;
        if matches!(route.state(), ResolvedPidRouteState::Moving { .. }) {
            return None;
        }
        let reservation = route.producer().reserve_nif_send()?;
        Some(PreparedNifSend {
            target: target.clone(),
            route: PreparedNifSendRoute::Sibling { route, reservation },
        })
    }

    /// Commit the sibling half of one prepared NIF send and post its paired
    /// exact-route wake.
    #[doc(hidden)]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn commit_nonresident_nif_send(&self, prepared: PreparedNifSend, message: &Term) {
        let PreparedNifSendRoute::Sibling { route, reservation } = prepared.route else {
            panic!("a resident NIF admission cannot enter the sibling commit");
        };
        reservation.commit(message, MsgToken::Undefined, false);
        let outbox = self
            .cross_sched
            .as_ref()
            .expect("a prepared sibling NIF send retains its outbox");
        outbox.record_activity();
        outbox.record_delivery_stage();
        let home = outbox
            .staged_wake_home(&route)
            .expect("a prepared NIF route is not Moving");
        assert!(
            outbox.post_routed_wake(home, route),
            "a prepared sibling NIF send lost its exact-route lane"
        );
    }

    /// Construct scheduler state with exact VM-wide runtime limits and no
    /// resident owner.
    #[doc(hidden)]
    pub fn new_with_runtime_limits(
        atom_table: Arc<AtomTable>,
        spawn_defaults: Arc<SpawnDefaultsStore>,
        pending_work_defaults: Arc<PendingWorkDefaultsStore>,
        process_limit: crate::ProcessLimit,
    ) -> Self {
        let pid_gen = Arc::new(PidGenerator::new());
        let identity_domain = VmIdentityDomain::new();
        let pid_directory =
            PidDirectory::new(identity_domain.clone(), pid_gen, process_limit.get());
        #[cfg(feature = "term-heap-kernel-migration")]
        {
            let identity_runtime_owner = VmIdentityRuntimeOwner::new(identity_domain.clone());
            let (term_domain_owner, term_domain_lease) = identity_runtime_owner
                .claim_term_domain_owner()
                .expect("a standalone process state claims one fresh term domain");
            Self::with_pid_directory_and_term_domain(
                pid_directory,
                atom_table,
                spawn_defaults,
                pending_work_defaults,
                identity_domain,
                term_domain_lease,
                Some(term_domain_owner),
                Some(identity_runtime_owner),
            )
        }
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        {
            Self::with_pid_directory_and_defaults_in_domain(
                pid_directory,
                atom_table,
                spawn_defaults,
                pending_work_defaults,
                identity_domain,
            )
        }
    }

    /// Construct scheduler state inside one already-owned VM and term domain.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn new_with_runtime_limits_in_term_domain(
        atom_table: Arc<AtomTable>,
        spawn_defaults: Arc<SpawnDefaultsStore>,
        pending_work_defaults: Arc<PendingWorkDefaultsStore>,
        process_limit: crate::ProcessLimit,
        identity_domain: VmIdentityDomain,
        term_domain_lease: SchedulerTermLease,
    ) -> Self {
        let pid_directory = PidDirectory::new(
            identity_domain.clone(),
            Arc::new(PidGenerator::new()),
            process_limit.get(),
        );
        Self::with_pid_directory_and_term_domain(
            pid_directory,
            atom_table,
            spawn_defaults,
            pending_work_defaults,
            identity_domain,
            term_domain_lease,
            None,
            None,
        )
    }

    /// Construct sibling scheduler state under one established PID directory.
    #[doc(hidden)]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn with_pid_directory_and_defaults_in_domain(
        pid_directory: Arc<PidDirectory>,
        atom_table: Arc<AtomTable>,
        spawn_defaults: Arc<SpawnDefaultsStore>,
        pending_work_defaults: Arc<PendingWorkDefaultsStore>,
        identity_domain: VmIdentityDomain,
    ) -> Self {
        Self::with_pid_directory_and_term_domain(
            pid_directory,
            atom_table,
            spawn_defaults,
            pending_work_defaults,
            identity_domain,
        )
    }

    /// Construct sibling scheduler state under one exact term-domain lease.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn with_pid_directory_and_defaults_in_domain(
        pid_directory: Arc<PidDirectory>,
        atom_table: Arc<AtomTable>,
        spawn_defaults: Arc<SpawnDefaultsStore>,
        pending_work_defaults: Arc<PendingWorkDefaultsStore>,
        identity_domain: VmIdentityDomain,
        term_domain_lease: SchedulerTermLease,
    ) -> Self {
        Self::with_pid_directory_and_term_domain(
            pid_directory,
            atom_table,
            spawn_defaults,
            pending_work_defaults,
            identity_domain,
            term_domain_lease,
            None,
            None,
        )
    }

    fn with_pid_directory_and_term_domain(
        pid_directory: Arc<PidDirectory>,
        atom_table: Arc<AtomTable>,
        spawn_defaults: Arc<SpawnDefaultsStore>,
        pending_work_defaults: Arc<PendingWorkDefaultsStore>,
        identity_domain: VmIdentityDomain,
        #[cfg(feature = "term-heap-kernel-migration")] term_domain_lease: SchedulerTermLease,
        #[cfg(feature = "term-heap-kernel-migration")] standalone_term_domain_owner: Option<
            TermDomainOwner,
        >,
        #[cfg(feature = "term-heap-kernel-migration")] standalone_identity_runtime_owner: Option<
            VmIdentityRuntimeOwner,
        >,
    ) -> Self {
        assert!(
            pid_directory.belongs_to_vm(&identity_domain),
            "process state and its PID directory must share one VM identity"
        );
        #[cfg(feature = "term-heap-kernel-migration")]
        assert!(
            term_domain_lease.belongs_to_vm(&identity_domain),
            "process state and its scheduler term lease must share one VM identity"
        );
        let timers = TimerWheel::new_in_domain(identity_domain.clone());
        let dist_port_suspends = PortRegistryMap::new(identity_domain.clone());
        Self {
            prepared_native_timers: HashMap::new(),
            pid_directory,
            identity_domain: identity_domain.clone(),
            atom_table,
            spawn_defaults,
            pending_work_defaults,
            pending_work_defaults_cache: Cell::new(PendingWorkDefaultsCache::default()),
            os_signal_inbox: Arc::new(dreamvm_resources::os_signal_inbox::OsSignalInbox::new(
                identity_domain.clone(),
            )),
            dist_port_suspends,
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            pending_dist_sends: Vec::new(),
            pending_dist_monitors: Vec::new(),
            pending_off_vm_remote_channel_monitors: Vec::new(),
            established_off_vm_remote_channel_monitors: HashMap::new(),
            pending_off_vm_remote_channel_demonitors: Vec::new(),
            pending_dist_name_monitor_binds: Vec::new(),
            inbound_dist_name_monitors: Arc::new(RwLock::new(HashMap::new())),
            pending_dist_demonitors: Vec::new(),
            pending_dist_links: Vec::new(),
            pending_dist_exits: Vec::new(),
            pending_dist_link_exits: Vec::new(),
            pending_dist_relationship_noprocs: Vec::new(),
            pending_dist_unlinks: Vec::new(),
            pending_dist_spawn_requests: Vec::new(),
            pending_dist_spawn_links: Vec::new(),
            pending_dist_spawn_monitors: Vec::new(),
            dist_spawn_cleanup: Arc::new(DistSpawnCleanupRegistry::default()),
            pending_dist_spawn_req_replies: Vec::new(),
            alias_table: crate::alias_registry::new_shared(identity_domain),
            name_registry: crate::name_registry::new_shared(),
            timers,
            export_lookup: Some(Arc::new(EmptyExportLookup)),
            trace_match_spec_validator: None,
            trace_code_barrier: None,
            native_spawner: None,
            resident_home: None,
            cross_sched: None,
            inbox_directory: None,
            receive_trace_hook: None,
            #[cfg(feature = "test-observability")]
            message_observation: MessageCounters::default(),
            #[cfg(feature = "term-heap-kernel-migration")]
            term_domain_lease,
            #[cfg(feature = "term-heap-kernel-migration")]
            _standalone_term_domain_owner: standalone_term_domain_owner,
            #[cfg(feature = "term-heap-kernel-migration")]
            _standalone_identity_runtime_owner: standalone_identity_runtime_owner,
        }
    }

    /// Borrow the exact scheduler term-domain lease for process construction
    /// and stopped heap operations.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn term_domain_lease(&self) -> &SchedulerTermLease {
        &self.term_domain_lease
    }

    /// Return this state's canonical VM identity domain.
    #[doc(hidden)]
    #[must_use]
    pub fn identity_domain(&self) -> &VmIdentityDomain {
        &self.identity_domain
    }

    /// Return this state's canonical PID directory.
    #[doc(hidden)]
    #[must_use]
    pub fn pid_directory_handle(&self) -> Arc<PidDirectory> {
        Arc::clone(&self.pid_directory)
    }

    /// Observe the shared `+P` release epoch without acquiring admission.
    #[doc(hidden)]
    #[must_use]
    pub fn process_capacity_epoch(&self) -> u64 {
        self.pid_directory.process_capacity_epoch()
    }

    /// Configure this scheduler's final physical home before any resident
    /// admission.
    ///
    /// The initial routed producer is installed separately because topology
    /// assembly owns the complete sender vector. This method binds even a
    /// route-less one-scheduler resident to an unconditional physical home.
    #[doc(hidden)]
    pub fn configure_resident_home(&mut self, home: usize) {
        assert!(
            self.resident_home.replace(home).is_none(),
            "a scheduler resident home is configured exactly once"
        );
    }

    /// Return the configured physical resident home.
    #[doc(hidden)]
    #[must_use]
    pub fn resident_home(&self) -> Option<usize> {
        self.resident_home
    }

    /// Install the shared cross-scheduler inbox directory (the decoupled-delivery
    /// path). The `Environment` creates ONE `Arc<InboxDirectory>` and installs
    /// a clone into every sibling state at N>1, so a sender on any scheduler can
    /// resolve a receiver's `Arc<InboxProducer>` without `&mut` on the owning
    /// state. Not installed at `+S 1` (the resident path is authoritative; no
    /// population cost). The directory must use this state's exact live-set
    /// backing. Must be called before spawning into this state; scheduler-set
    /// assembly explicitly seeds routes for any process created earlier.
    ///
    /// # Panics
    ///
    /// Panics when `directory` does not use this state's exact live-set
    /// backing, or when a directory is already installed. Scheduler assembly
    /// must wire both facades from one VM handle, exactly once.
    #[doc(hidden)]
    pub fn install_inbox_directory(&mut self, directory: Arc<InboxDirectory>) {
        let live_set = self.pid_directory.live_set();
        assert!(
            directory.shares_live_set(&live_set),
            "an inbox directory must share this state's live publication backing"
        );
        assert!(
            self.inbox_directory.replace(directory).is_none(),
            "a process state installs one routed-ingress directory"
        );
    }

    /// Capture the narrow identity and registered-name services.
    #[doc(hidden)]
    #[must_use]
    pub fn process_services(&self) -> ProcessServices {
        ProcessServices::new(
            self.identity_domain.clone(),
            Arc::clone(&self.name_registry),
        )
    }

    /// Borrow the canonical atom table.
    #[doc(hidden)]
    #[must_use]
    pub fn atom_table(&self) -> &AtomTable {
        &self.atom_table
    }

    /// Clone the canonical atom-table handle.
    #[doc(hidden)]
    #[must_use]
    pub fn arc_atom_table(&self) -> Arc<AtomTable> {
        Arc::clone(&self.atom_table)
    }

    #[doc(hidden)]
    pub fn spawn_defaults(&self) -> &SpawnDefaultsStore {
        &self.spawn_defaults
    }

    /// Round and replace the VM default binary virtual-heap size.
    #[doc(hidden)]
    pub fn replace_default_min_bin_vheap_size(&self, value: usize) -> usize {
        let rounded = dreamvm_gc::next_bin_vheap_size_with_floor(value, 0);
        self.spawn_defaults
            .with_mut(|defaults| std::mem::replace(&mut defaults.min_bin_vheap_size, rounded))
    }

    #[doc(hidden)]
    pub fn pending_work_defaults(&self) -> &PendingWorkDefaultsStore {
        &self.pending_work_defaults
    }

    #[doc(hidden)]
    pub fn pending_work_defaults_store(&self) -> Arc<PendingWorkDefaultsStore> {
        Arc::clone(&self.pending_work_defaults)
    }

    #[doc(hidden)]
    pub fn set_dist_spawn_cleanup_limit(&mut self, limit: DistributedSpawnCleanupLimit) {
        let registry = self
            .dist_spawn_cleanup
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(
            registry.entries.is_empty()
                && registry.quarantined_peers.is_empty()
                && registry.pending_quarantines.is_empty(),
            "distributed-spawn cleanup limit must be configured before use"
        );
        drop(registry);
        self.dist_spawn_cleanup = Arc::new(DistSpawnCleanupRegistry::new(limit));
    }

    /// Number of retained cleanup records (tests and diagnostics).
    #[must_use]
    pub fn dist_spawn_cleanup_len(&self) -> usize {
        self.dist_spawn_cleanup
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entries
            .len()
    }

    /// Retain detached distributed-spawn cleanup after requester teardown.
    #[doc(hidden)]
    pub fn record_dist_spawn_cleanup(
        &self,
        requester: Pid,
        request_ref: DreamRef,
        state: DistSpawnCleanupState,
    ) -> bool {
        if requester.local_parts(&self.identity_domain).is_none()
            || request_ref.local_parts(&self.identity_domain).is_none()
        {
            return false;
        }
        let Some(requester_key) = requester.exact_local_identity_key() else {
            return false;
        };
        let Some(request_ref_key) = request_ref.exact_local_identity_key() else {
            return false;
        };
        let mut registry = self
            .dist_spawn_cleanup
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let key = (requester_key, request_ref_key);
        if let Some(existing) = registry.entries.get_mut(&key) {
            *existing = state;
            return true;
        }
        if registry.quarantined_peers.contains_key(&state.peer_node)
            || registry.entries.len() >= self.dist_spawn_cleanup.limit().get() as usize
        {
            registry
                .quarantined_peers
                .entry(state.peer_node.clone())
                .or_default();
            registry.pending_quarantines.insert(state.peer_node);
            return false;
        }
        registry.entries.insert(key, state);
        true
    }

    #[doc(hidden)]
    pub fn set_export_lookup(&mut self, lookup: Arc<dyn ExportLookup>) {
        self.export_lookup = Some(lookup);
    }

    #[doc(hidden)]
    pub fn export_lookup(&self) -> Option<&Arc<dyn ExportLookup>> {
        self.export_lookup.as_ref()
    }

    /// Install the sole trace-dialect match-spec compiler capability.
    #[doc(hidden)]
    pub fn set_trace_match_spec_validator(&mut self, validator: TraceMatchSpecValidator) {
        self.trace_match_spec_validator = Some(validator);
    }

    /// Return the installed trace-dialect match-spec compiler capability.
    #[doc(hidden)]
    #[must_use]
    pub fn trace_match_spec_validator(&self) -> Option<TraceMatchSpecValidator> {
        self.trace_match_spec_validator
    }

    /// Install the post-publication trace code barrier (the VM's
    /// code-generation bump). Installed by the layer-7 scheduler alongside the
    /// match-spec compiler capability; see
    /// [`dreamvm_bif_traits::TraceCodeBarrier`].
    #[doc(hidden)]
    pub fn set_trace_code_barrier(&mut self, barrier: TraceCodeBarrier) {
        self.trace_code_barrier = Some(barrier);
    }

    /// Return the installed post-publication trace code barrier.
    #[doc(hidden)]
    #[must_use]
    pub fn trace_code_barrier(&self) -> Option<TraceCodeBarrier> {
        self.trace_code_barrier.clone()
    }

    #[doc(hidden)]
    pub fn set_native_spawner(&mut self, spawner: Arc<dyn NativeSpawner>) {
        self.native_spawner = Some(spawner);
    }

    #[doc(hidden)]
    pub fn native_spawner(&self) -> Option<&Arc<dyn NativeSpawner>> {
        self.native_spawner.as_ref()
    }

    #[doc(hidden)]
    pub fn set_receive_trace_hook(&mut self, hook: ReceiveTraceHook) {
        self.receive_trace_hook = Some(hook);
    }

    /// Return the installed receive-trace hook as a copyable operation.
    ///
    /// The scheduler invokes it only after restoring any withdrawn peer body,
    /// so the hook's nested resident-operation scope observes coherent
    /// membership and cannot reenter a live visitor borrow.
    #[doc(hidden)]
    pub fn receive_trace_hook(&self) -> Option<ReceiveTraceHook> {
        self.receive_trace_hook
    }

    #[doc(hidden)]
    pub fn set_os_signal_inbox(
        &mut self,
        inbox: Arc<dreamvm_resources::os_signal_inbox::OsSignalInbox>,
    ) {
        self.os_signal_inbox = inbox;
    }

    #[doc(hidden)]
    pub fn name_registry_handle(&self) -> SharedNameRegistry {
        Arc::clone(&self.name_registry)
    }

    #[doc(hidden)]
    pub fn set_name_registry(&mut self, registry: SharedNameRegistry) {
        self.name_registry = registry;
    }

    #[doc(hidden)]
    pub fn share_inbound_dist_name_monitors_with(&mut self, other: &Self) {
        self.inbound_dist_name_monitors = Arc::clone(&other.inbound_dist_name_monitors);
    }

    #[doc(hidden)]
    pub fn alias_registry_handle(&self) -> SharedAliasRegistry {
        Arc::clone(&self.alias_table)
    }

    #[doc(hidden)]
    pub fn set_alias_registry(&mut self, registry: SharedAliasRegistry) {
        self.alias_table = registry;
    }

    #[doc(hidden)]
    pub fn cross_sched_home(&self) -> Option<usize> {
        self.cross_sched.as_ref().map(|outbox| outbox.home)
    }

    #[doc(hidden)]
    pub fn set_max_processes(&self, limit: u32) -> bool {
        self.pid_directory.set_limit(limit)
    }

    #[doc(hidden)]
    pub fn max_processes(&self) -> u32 {
        self.pid_directory.limit()
    }

    /// Register one admitted child while retaining the exact collision owner.
    ///
    /// `observed_alive` is the whole liveness question, and the caller must
    /// answer it because this half cannot. Consulting the PID directory's live
    /// set here would be weaker, not merely different: a pid leaves the live
    /// set only at the exit walk's close, so a resident that is already
    /// `Exiting`, or that holds a queued fatal exit, is still in it. OTP
    /// refuses a registration on such a process (`erts_register_name` sets
    /// `c_p->fvalue = am_notalive`), which is what the resident-owning caller
    /// answers with `is_alive_observed`. The parameter exists so that an owner
    /// rebinding this operation has to supply that answer rather than silently
    /// inherit a weaker check.
    #[doc(hidden)]
    pub fn register_child_name(
        &mut self,
        name: AtomIndex,
        pid: Pid,
        observed_alive: bool,
    ) -> Result<(), NameRegistrationFailure> {
        let mut registry = self
            .name_registry
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !observed_alive {
            return Err(NameRegistrationFailure {
                reason: NameRegError::ProcessNotAlive,
                existing: None,
            });
        }
        registry
            .register_capturing_owner(name, RegisteredId::Pid(pid))
            .map_err(|(reason, existing)| NameRegistrationFailure {
                reason,
                existing: existing.map(|owner| match owner {
                    RegisteredId::Pid(pid) => RegName::Pid(pid),
                    RegisteredId::Port(port) => RegName::Port(port),
                }),
            })
    }

    /// Reserve one private parentless process for active publication.
    #[doc(hidden)]
    pub fn reserve_direct_process(
        &mut self,
        opts: SpawnOpts,
        resident_home: usize,
    ) -> Result<ReservedProcess, SpawnLimitError> {
        self.reserve_private_process(opts, PublicationPhase::Active, resident_home)
    }

    /// Reserve one private child process for PendingSpawn publication.
    #[doc(hidden)]
    pub fn reserve_child_process(
        &mut self,
        opts: SpawnOpts,
        resident_home: usize,
    ) -> Result<ReservedProcess, SpawnLimitError> {
        self.reserve_private_process(opts, PublicationPhase::PendingSpawn, resident_home)
    }

    /// Bind an already minted fresh PID reservation to one concrete runtime
    /// resident candidate.
    ///
    /// The file-device service is the sole non-process host that mints its PID
    /// before the scheduler seats the mailbox. Publication remains armed and
    /// private until the scheduler's concrete ResidentStore transaction.
    #[doc(hidden)]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn bind_fresh_runtime_process(
        &mut self,
        process: Process,
        reservation: FreshPidReservation,
        resident_home: usize,
    ) -> Result<ReservedProcess, SpawnLimitError> {
        self.bind_fresh_runtime_process_inner(process, reservation, resident_home)
    }

    /// Bind one migration admission seat to a fresh runtime reservation.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn bind_fresh_runtime_process(
        &mut self,
        process: ProcessAdmission,
        reservation: FreshPidReservation,
        resident_home: usize,
    ) -> Result<ReservedProcess, SpawnLimitError> {
        self.bind_fresh_runtime_process_inner(process, reservation, resident_home)
    }

    fn bind_fresh_runtime_process_inner(
        &mut self,
        process: StoredProcess,
        mut reservation: FreshPidReservation,
        resident_home: usize,
    ) -> Result<ReservedProcess, SpawnLimitError> {
        match self.resident_home {
            Some(configured) if configured != resident_home => return Err(SpawnLimitError),
            Some(_) => {}
            None => self.configure_resident_home(resident_home),
        }
        if !reservation.belongs_to(&self.pid_directory)
            || reservation.pid() != &stored_process(&process).pid
            || stored_process(&process).status != ProcessStatus::Created
        {
            return Err(SpawnLimitError);
        }
        let route = self
            .inbox_directory
            .as_ref()
            .map(|_| (resident_home, stored_process(&process).inbox.producer()));
        let routed_home = route.as_ref().map(|(home, _)| *home);
        let producer = route.as_ref().map(|(_, producer)| Arc::clone(producer));
        let route_epoch = route.as_ref().map(|_| RouteEpoch::INITIAL);
        let generation = reservation
            .prepare_publication(route, PublicationPhase::Active)
            .map_err(|_| SpawnLimitError)?;
        let directory = reservation.directory_handle();
        Ok(ReservedProcess {
            process,
            reservation,
            directory,
            generation,
            resident_home,
            routed_home,
            route_epoch,
            producer,
            publication_phase: PublicationPhase::Active,
            table_seat_authority: None,
        })
    }

    fn reserve_private_process(
        &mut self,
        opts: SpawnOpts,
        publication_phase: PublicationPhase,
        resident_home: usize,
    ) -> Result<ReservedProcess, SpawnLimitError> {
        match self.resident_home {
            Some(configured) => assert_eq!(
                configured, resident_home,
                "resident admission uses this scheduler's configured physical home"
            ),
            None => self.configure_resident_home(resident_home),
        }
        let mut reservation = self
            .pid_directory
            .reserve_fresh()
            .map_err(|_| SpawnLimitError)?;
        let pid = reservation.pid().clone();
        let defaults = self.spawn_defaults.get();
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let process =
            Process::new_with_defaults(self.identity_domain.clone(), pid, opts, &defaults);
        #[cfg(feature = "term-heap-kernel-migration")]
        let process = Process::new_with_defaults_in_term_domain(
            self.identity_domain.clone(),
            pid,
            opts,
            &defaults,
            &self.term_domain_lease,
        )
        .map_err(|_| SpawnLimitError)?;
        debug_assert_eq!(stored_process(&process).status, ProcessStatus::Created);
        debug_assert!(stored_process(&process).spawn_intent.is_none());

        let route = self
            .inbox_directory
            .as_ref()
            .map(|_| (resident_home, stored_process(&process).inbox.producer()));
        let routed_home = route.as_ref().map(|(home, _)| *home);
        let producer = route.as_ref().map(|(_, producer)| Arc::clone(producer));
        let route_epoch = route.as_ref().map(|_| RouteEpoch::INITIAL);
        let generation = reservation
            .prepare_publication(route, publication_phase)
            .map_err(|_| SpawnLimitError)?;
        let directory = reservation.directory_handle();

        Ok(ReservedProcess {
            process,
            reservation,
            directory,
            generation,
            resident_home,
            routed_home,
            route_epoch,
            producer,
            publication_phase,
            table_seat_authority: None,
        })
    }

    #[doc(hidden)]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn queue_dist_send(&mut self, pending: PendingDistSend) {
        self.pending_dist_sends.push(pending);
    }

    #[doc(hidden)]
    pub fn queue_dist_spawn_request(&mut self, request: PendingDistSpawnRequest) {
        self.pending_dist_spawn_requests.push(request);
    }

    #[doc(hidden)]
    pub fn cancel_queued_dist_spawn_request(
        &mut self,
        requester: &Pid,
        request_ref: &DreamRef,
    ) -> bool {
        let before = self.pending_dist_spawn_requests.len();
        self.pending_dist_spawn_requests
            .retain(|request| request.request_ref != *request_ref || request.from != *requester);
        self.pending_dist_spawn_requests.len() != before
    }

    #[doc(hidden)]
    pub fn queue_dist_monitor(&mut self, pending: PendingDistMonitor) {
        self.pending_dist_monitors.push(pending);
    }

    #[doc(hidden)]
    pub fn queue_dist_demonitor(&mut self, pending: PendingDistDemonitor) {
        self.pending_dist_demonitors.push(pending);
    }

    #[doc(hidden)]
    pub fn queue_dist_link(&mut self, pending: PendingDistLink) {
        self.pending_dist_links.push(pending);
    }

    #[doc(hidden)]
    pub fn queue_dist_unlink(&mut self, pending: PendingDistUnlink) {
        self.pending_dist_unlinks.push(pending);
    }

    #[doc(hidden)]
    pub fn queue_dist_exit(&mut self, pending: PendingDistExit) {
        self.pending_dist_exits.push(pending);
    }

    #[doc(hidden)]
    pub fn queue_dist_relationship_noproc(&mut self, pending: PendingDistRelationshipNoproc) {
        self.pending_dist_relationship_noprocs.push(pending);
    }

    #[doc(hidden)]
    pub fn queue_dist_spawn_link(&mut self, pending: PendingDistSpawnLink) {
        self.pending_dist_spawn_links.push(pending);
    }

    #[doc(hidden)]
    pub fn queue_dist_spawn_monitor(&mut self, pending: PendingDistSpawnMonitor) {
        self.pending_dist_spawn_monitors.push(pending);
    }

    #[doc(hidden)]
    pub fn queue_dist_spawn_reply(&mut self, pending: PendingDistSpawnReply) {
        self.pending_dist_spawn_req_replies.push(pending);
    }

    #[doc(hidden)]
    pub fn holds_pending_distribution_for(&self, pid: &Pid) -> bool {
        self.pending_dist_links
            .iter()
            .any(|entry| entry.local == *pid)
            || self
                .pending_dist_unlinks
                .iter()
                .any(|entry| entry.local == *pid)
            || self
                .pending_dist_monitors
                .iter()
                .any(|entry| entry.watcher == *pid)
            || self
                .pending_dist_demonitors
                .iter()
                .any(|entry| entry.watcher == *pid)
            || self
                .pending_dist_spawn_requests
                .iter()
                .any(|entry| entry.from == *pid)
            || self
                .pending_dist_spawn_links
                .iter()
                .any(|entry| entry.requester == *pid)
            || self
                .pending_dist_spawn_req_replies
                .iter()
                .any(|entry| entry.result.as_ref() == Some(pid))
    }

    /// Observe outbound sends awaiting distribution transport.
    #[doc(hidden)]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn pending_dist_sends(&self) -> &[PendingDistSend] {
        &self.pending_dist_sends
    }

    /// Observe monitor requests awaiting distribution transport.
    #[doc(hidden)]
    pub fn pending_dist_monitors(&self) -> &[PendingDistMonitor] {
        &self.pending_dist_monitors
    }

    /// Observe demonitor requests awaiting distribution transport.
    #[doc(hidden)]
    pub fn pending_dist_demonitors(&self) -> &[PendingDistDemonitor] {
        &self.pending_dist_demonitors
    }

    /// Observe link requests awaiting distribution transport.
    #[doc(hidden)]
    pub fn pending_dist_links(&self) -> &[PendingDistLink] {
        &self.pending_dist_links
    }

    /// Observe unlink requests awaiting distribution transport.
    #[doc(hidden)]
    pub fn pending_dist_unlinks(&self) -> &[PendingDistUnlink] {
        &self.pending_dist_unlinks
    }

    /// Observe distributed-spawn link outcomes awaiting transport.
    #[doc(hidden)]
    pub fn pending_dist_spawn_links(&self) -> &[PendingDistSpawnLink] {
        &self.pending_dist_spawn_links
    }

    /// Drain outbound sends awaiting distribution transport.
    #[doc(hidden)]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn take_pending_dist_sends(&mut self) -> Vec<PendingDistSend> {
        std::mem::take(&mut self.pending_dist_sends)
    }

    /// Drain monitor requests awaiting distribution transport.
    #[doc(hidden)]
    pub fn take_pending_dist_monitors(&mut self) -> Vec<PendingDistMonitor> {
        std::mem::take(&mut self.pending_dist_monitors)
    }

    /// Drain demonitor requests awaiting distribution transport.
    #[doc(hidden)]
    pub fn take_pending_dist_demonitors(&mut self) -> Vec<PendingDistDemonitor> {
        std::mem::take(&mut self.pending_dist_demonitors)
    }

    /// Drain exit requests awaiting distribution transport.
    #[doc(hidden)]
    pub fn take_pending_dist_exits(&mut self) -> Vec<PendingDistExit> {
        std::mem::take(&mut self.pending_dist_exits)
    }

    /// Drain off-VM channel monitors awaiting distribution establishment.
    pub fn take_pending_off_vm_remote_channel_monitors(
        &mut self,
    ) -> Vec<PendingOffVmRemoteChannelMonitor> {
        std::mem::take(&mut self.pending_off_vm_remote_channel_monitors)
    }

    /// Drain established channel monitors whose alias was consumed locally.
    pub fn take_pending_off_vm_remote_channel_demonitors(
        &mut self,
    ) -> Vec<PendingOffVmRemoteChannelDemonitor> {
        std::mem::take(&mut self.pending_off_vm_remote_channel_demonitors)
    }

    /// Whether the exact VM-local channel alias is still live.
    ///
    /// Visible reference fields are not authority. A reference from another VM
    /// identity domain, including an [`DreamRef::external`] value with identical
    /// fields, cannot address this VM's channel registry.
    pub fn has_channel_alias(&self, alias: &DreamRef) -> bool {
        if alias.local_parts(&self.identity_domain).is_none() {
            return false;
        }
        self.alias_table
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains_channel(alias)
    }

    /// Mark a remote channel monitor established on its connection.
    pub fn establish_off_vm_remote_channel_monitor(
        &mut self,
        monitor: &PendingOffVmRemoteChannelMonitor,
    ) -> bool {
        if monitor.ref_.local_parts(&self.identity_domain).is_none() {
            return false;
        }
        let Some(key) = monitor.ref_.exact_local_identity_key() else {
            return false;
        };
        self.established_off_vm_remote_channel_monitors.insert(
            key,
            EstablishedOffVmRemoteChannelMonitor {
                ref_: monitor.ref_.clone(),
                target: monitor.target.clone(),
            },
        );
        true
    }

    /// Forget established state after a failed request send.
    pub fn forget_established_off_vm_remote_channel_monitor(&mut self, ref_: &DreamRef) {
        if ref_.local_parts(&self.identity_domain).is_none() {
            return;
        }
        if let Some(key) = ref_.exact_local_identity_key() {
            self.established_off_vm_remote_channel_monitors.remove(&key);
        }
    }

    /// Drain resolved inbound registered-name monitor bindings for the daemon.
    pub fn take_pending_dist_name_monitor_binds(&mut self) -> Vec<PendingDistNameMonitorBind> {
        let pending = std::mem::take(&mut self.pending_dist_name_monitor_binds);
        let monitors = self
            .inbound_dist_name_monitors
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        pending
            .into_iter()
            .filter(|entry| {
                monitors
                    .get(&(entry.peer_node.clone(), entry.ref_.clone()))
                    .is_some_and(|target| target == &entry.target)
            })
            .collect()
    }

    /// Drain accumulated `PendingDistLink` entries. Daemon-side counterpart to
    /// `take_pending_dist_monitors`: each entry is routed through
    /// `DreamNode::send_link` to emit `DOP_LINK` on the wire and record the
    /// `(local, remote)` pair in the connection's `dist_links` table (driving
    /// the reverse `DOP_EXIT` on local exit / `noconnection` on nodedown).
    pub fn take_pending_dist_links(&mut self) -> Vec<PendingDistLink> {
        std::mem::take(&mut self.pending_dist_links)
    }

    /// Drain accumulated `PendingDistUnlink` entries. Daemon-side counterpart:
    /// each entry is routed through `DreamNode::send_unlink` to emit
    /// `DOP_UNLINK_ID` on the wire and remove the `(local, remote)` pair from
    /// the connection's `dist_links` table.
    pub fn take_pending_dist_unlinks(&mut self) -> Vec<PendingDistUnlink> {
        std::mem::take(&mut self.pending_dist_unlinks)
    }

    /// Drain accumulated `PendingDistLinkExit` entries. Daemon-side counterpart:
    /// each entry is routed through `DreamNode::flush_local_link_exit`, which
    /// walks every peer's `dist_links` for the dead pid and emits the reverse
    /// `{DOP_EXIT, DeadPid, RemoteLinker, Reason}` (link-death op), then drops
    /// the entries. The local link half was already torn down by
    /// [`ProcessTable::exit_process`].
    pub fn take_pending_dist_link_exits(&mut self) -> Vec<PendingDistLinkExit> {
        std::mem::take(&mut self.pending_dist_link_exits)
    }

    /// Drain queued inbound distribution relationships that must receive an
    /// exact `noproc` response before the ordinary local-exit fanout.
    pub fn take_pending_dist_relationship_noprocs(&mut self) -> Vec<PendingDistRelationshipNoproc> {
        std::mem::take(&mut self.pending_dist_relationship_noprocs)
    }

    /// Drain accumulated `PendingDistSpawnRequest` entries. Daemon-side
    /// counterpart: each entry is routed through
    /// `DreamNode::send_spawn_request` to emit `DOP_SPAWN_REQUEST` on
    /// the wire. The calling process blocks on `receive` awaiting the
    /// `{spawn_reply, Ref, ok, Pid}` / `{spawn_reply, Ref, error, Reason}`
    /// reply delivered by the incoming `DOP_SPAWN_REPLY` handler.
    pub fn take_pending_dist_spawn_requests(&mut self) -> Vec<PendingDistSpawnRequest> {
        std::mem::take(&mut self.pending_dist_spawn_requests)
    }

    /// Drain successful distributed-spawn link outcomes awaiting daemon-side
    /// connection bookkeeping or abandoned-link cleanup.
    pub fn take_pending_dist_spawn_links(&mut self) -> Vec<PendingDistSpawnLink> {
        std::mem::take(&mut self.pending_dist_spawn_links)
    }

    /// Drain successful distributed-spawn monitors awaiting the daemon-side
    /// connection record the node-down fan-out reads.
    pub fn take_pending_dist_spawn_monitors(&mut self) -> Vec<PendingDistSpawnMonitor> {
        std::mem::take(&mut self.pending_dist_spawn_monitors)
    }

    /// Drain accumulated `PendingDistSpawnReply` entries produced by the
    /// scheduler when it handles incoming `DistEvent::SpawnRequest` events.
    /// The daemon flushes these as `DOP_SPAWN_REPLY` frames to the appropriate
    /// peer connection.
    pub fn take_pending_dist_spawn_req_replies(&mut self) -> Vec<PendingDistSpawnReply> {
        std::mem::take(&mut self.pending_dist_spawn_req_replies)
    }

    /// Drain peers whose next unretained cleanup requires connection teardown.
    ///
    /// The quarantine itself remains armed until node-down cleanup calls
    /// [`Self::drop_dist_spawn_cleanup_for_node`]. This prevents work produced
    /// before the disconnect event is applied from reopening the leak window.
    pub fn take_dist_spawn_cleanup_quarantines(&self) -> Vec<NodeName> {
        let mut registry = self
            .dist_spawn_cleanup
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        registry.pending_quarantines.drain().collect()
    }

    /// Whether `node` must remain disconnected until node-down cleanup lands.
    #[must_use]
    pub fn dist_spawn_cleanup_peer_quarantined(&self, node: &NodeName) -> bool {
        self.dist_spawn_cleanup
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .quarantined_peers
            .contains_key(node)
    }

    /// Snapshot peers held disconnected until every scheduler applies node-down.
    #[doc(hidden)]
    #[must_use]
    pub fn dist_spawn_cleanup_quarantined_peers(&self) -> Vec<NodeName> {
        self.dist_spawn_cleanup
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .quarantined_peers
            .keys()
            .cloned()
            .collect()
    }

    /// Read the newest parked exit trace token for one exact local process.
    #[doc(hidden)]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn pending_dist_exit_trace_token(&self, pid: &Pid) -> Option<OffHeapTerm> {
        self.pending_dist_link_exits
            .iter()
            .rev()
            .find(|entry| &entry.pid == pid)
            .and_then(|entry| entry.trace_token.clone())
    }

    /// Remove duplicate remote demonitor work owned by one exiting watcher.
    #[doc(hidden)]
    pub fn discard_pending_dist_demonitors_for(&mut self, watcher: Option<&Pid>) {
        self.pending_dist_demonitors
            .retain(|entry| watcher != Some(&entry.watcher));
    }

    /// Whether an off-VM channel monitor still awaits transport publication.
    #[doc(hidden)]
    pub fn has_pending_off_vm_remote_channel_monitors(&self) -> bool {
        !self.pending_off_vm_remote_channel_monitors.is_empty()
    }

    /// Mint an ordinary reference in this VM identity domain.
    #[doc(hidden)]
    pub fn mint_ref(&self) -> DreamRef {
        process_services::mint_ref(&self.identity_domain)
    }

    /// Mint a magic-marked reference in this VM identity domain.
    #[doc(hidden)]
    pub fn mint_magic_ref(&self) -> DreamRef {
        process_services::mint_magic_ref(&self.identity_domain)
    }

    /// Return the VM identity retained by native local-PID handles.
    #[doc(hidden)]
    pub fn local_pid_domain(&self) -> LocalPidDomain {
        process_services::local_pid_domain(&self.identity_domain)
    }

    /// Return the VM domain's current wire-visible node atom.
    #[doc(hidden)]
    pub fn local_node(&self) -> erly_symbols::Atom {
        process_services::local_node(&self.identity_domain)
    }

    /// Emit the state-owned diagnostic event for one BEAM send attempt.
    #[doc(hidden)]
    pub fn trace_send(&self, caller: &Pid, destination: &Term) {
        trace_send(caller, destination, &self.local_node());
    }

    /// Return whether `node` is this VM's current wire-visible identity.
    #[doc(hidden)]
    pub fn is_local_node(&self, node: &erly_symbols::Atom) -> bool {
        process_services::is_local_node(&self.identity_domain, node)
    }

    /// Cancel one monitor setup which has not left this scheduler yet.
    ///
    /// Once a worker has handed the entry to its distribution coordinator the
    /// queue no longer contains it; watcher cleanup must then enqueue the
    /// matching demonitor behind the published setup instead.
    fn cancel_pending_dist_monitor(
        &mut self,
        watcher: &Pid,
        target: &DistMonitorTarget,
        ref_: &DreamRef,
    ) -> bool {
        let before = self.pending_dist_monitors.len();
        self.pending_dist_monitors.retain(|monitor| {
            !(monitor.watcher == *watcher && monitor.target == *target && monitor.ref_ == *ref_)
        });
        self.pending_dist_monitors.len() != before
    }

    /// Cancel a distributed gen_call that has not reached the daemon yet.
    /// Returns `true` when the matching monitor was still pending and removes
    /// both that monitor and its correlated request send. Once the monitor has
    /// drained, the caller must use the ordinary distributed demonitor path.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn cancel_pending_dist_gen_call(
        &mut self,
        caller: &Pid,
        server: &FiberCallTarget,
        reply_ref: &DreamRef,
    ) -> bool {
        let before = self.pending_dist_monitors.len();
        self.pending_dist_monitors.retain(|monitor| {
            let target_matches = match (&monitor.target, server) {
                (DistMonitorTarget::Pid(target), FiberCallTarget::Pid(pid)) => target == pid,
                (
                    DistMonitorTarget::Name {
                        node: target_node,
                        name: target_name,
                    },
                    FiberCallTarget::RemoteName { name, node },
                ) => target_node == node.atom() && target_name == name.atom(),
                _ => false,
            };
            !(monitor.watcher == *caller && target_matches && monitor.ref_ == *reply_ref)
        });
        let removed = self.pending_dist_monitors.len() != before;
        if removed {
            self.pending_dist_sends
                .retain(|send| !pending_gen_call_matches(send, caller, server, reply_ref));
        }
        removed
    }

    /// Retain a PID only when its provenance belongs to this VM.
    #[doc(hidden)]
    pub fn canonical_local_pid(&self, pid: &Pid) -> Option<Pid> {
        process_services::canonical_local_pid(&self.identity_domain, pid)
    }

    /// Return whether this VM currently has a distribution identity.
    #[doc(hidden)]
    pub fn has_distribution_identity(&self) -> bool {
        self.local_node().as_str() != NON_DISTRIBUTED_NODE
    }

    /// Clone the canonical PID generator.
    #[doc(hidden)]
    pub fn arc_pid_gen(&self) -> Arc<PidGenerator> {
        self.pid_directory.identity_allocator()
    }

    /// Clone the canonical live PID set.
    #[doc(hidden)]
    pub fn live_set_handle(&self) -> SharedLiveSet {
        self.pid_directory.live_set()
    }

    /// Snapshot node-wide live PID addresses without granting resident access.
    #[doc(hidden)]
    pub fn live_pids(&self) -> Vec<Pid> {
        self.pid_directory.live_set().snapshot()
    }

    /// Resolve a fiber timer destination against this VM identity.
    #[doc(hidden)]
    pub fn normalize_fiber_timer_dest(&self, dest: &Term) -> Result<Term, SendError> {
        match dest.view() {
            ReprView::Pid(pid) if pid.local_parts(&self.identity_domain).is_some() => {
                Ok(dest.clone())
            }
            ReprView::Atom(_) => Ok(dest.clone()),
            ReprView::Tuple(elements) if elements.len() == 2 => {
                match (elements[0].view(), elements[1].view()) {
                    (ReprView::Atom(_), ReprView::Atom(node))
                        if self.is_local_node(node.atom()) =>
                    {
                        Ok(elements[0].clone())
                    }
                    _ => Err(SendError::BadTarget),
                }
            }
            _ => Err(SendError::BadTarget),
        }
    }

    /// Return the name registered by one PID.
    #[doc(hidden)]
    pub fn registered_name(&self, pid: &Pid) -> Option<erly_symbols::Atom> {
        process_services::registered_name(&self.identity_domain, &self.name_registry, pid)
    }

    /// Register a port under one name.
    #[doc(hidden)]
    pub fn register_port(&mut self, name: AtomIndex, port: DreamPort) -> Result<(), NameRegError> {
        process_services::register_port(&self.identity_domain, &self.name_registry, name, port)
    }

    /// Remove one registered name.
    #[doc(hidden)]
    pub fn unregister_name(&mut self, name: &AtomIndex) -> bool {
        process_services::unregister_name(&self.name_registry, name)
    }

    /// Resolve one registered name.
    #[doc(hidden)]
    pub fn whereis_name(&self, name: &AtomIndex) -> Option<RegName> {
        process_services::whereis_name(&self.name_registry, name)
    }

    /// Return the name registered by one PID.
    #[doc(hidden)]
    pub fn name_of_pid(&self, pid: &Pid) -> Option<AtomIndex> {
        process_services::name_of_pid(&self.identity_domain, &self.name_registry, pid)
    }

    /// Return the name registered by one port.
    #[doc(hidden)]
    pub fn name_of_port(&self, port: &DreamPort) -> Option<AtomIndex> {
        process_services::name_of_port(&self.identity_domain, &self.name_registry, port)
    }

    /// Remove the name registered by one port.
    #[doc(hidden)]
    pub fn unregister_port(&mut self, port: &DreamPort) -> Option<AtomIndex> {
        process_services::unregister_port(&self.identity_domain, &self.name_registry, port)
    }

    /// Snapshot all currently registered names.
    #[doc(hidden)]
    pub fn registered_names(&self) -> Vec<AtomIndex> {
        process_services::registered_names(&self.name_registry)
    }

    /// Snapshot exact process-name pairs under one registry read lock.
    #[doc(hidden)]
    pub fn registered_process_names(&self) -> Vec<(Pid, AtomIndex)> {
        self.name_registry
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .process_names()
    }

    /// Snapshot all currently registered atoms.
    #[doc(hidden)]
    pub fn registered_atoms(&self) -> Vec<erly_symbols::Atom> {
        process_services::registered_atoms(&self.name_registry)
    }

    /// Record one local process alias.
    #[doc(hidden)]
    pub fn insert_alias(&mut self, alias: DreamRef, owner: Pid) -> bool {
        if alias.local_parts(&self.identity_domain).is_none()
            || owner.local_parts(&self.identity_domain).is_none()
        {
            return false;
        }
        self.alias_table
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(alias, owner);
        #[cfg(feature = "test-observability")]
        self.message_observation.record_alias_registration();
        true
    }

    /// Record one channel alias.
    #[doc(hidden)]
    pub fn insert_channel_alias(&mut self, alias: DreamRef, sender: CompletionSender) -> bool {
        if alias.local_parts(&self.identity_domain).is_none() {
            return false;
        }
        self.alias_table
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert_channel(alias, sender);
        true
    }

    /// Record one monitored channel alias while the target remains live.
    #[doc(hidden)]
    pub fn insert_monitored_channel_alias(
        &mut self,
        alias: DreamRef,
        target: Pid,
        sender: CompletionSender,
    ) -> Result<(), CompletionSender> {
        if alias.local_parts(&self.identity_domain).is_none()
            || target.local_parts(&self.identity_domain).is_none()
        {
            return Err(sender);
        }
        let mut aliases = self
            .alias_table
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !self.pid_directory.live_set().contains(&target) {
            return Err(sender);
        }
        aliases.insert_monitored_channel(alias, target, sender);
        Ok(())
    }

    /// Record one priority alias.
    #[doc(hidden)]
    pub fn insert_priority_alias(&mut self, alias: DreamRef, owner: Pid) -> bool {
        if alias.local_parts(&self.identity_domain).is_none()
            || owner.local_parts(&self.identity_domain).is_none()
        {
            return false;
        }
        self.alias_table
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert_priority(alias, owner);
        #[cfg(feature = "test-observability")]
        self.message_observation.record_alias_registration();
        true
    }

    /// Whether `alias` is a live *priority alias* (EEP-76). Consulted on the
    /// `erlang:send/3 [priority]` path: a message is delivered with priority only
    /// when the option is set AND the destination is an active priority alias.
    #[doc(hidden)]
    pub fn is_priority_alias(&self, alias: &DreamRef) -> bool {
        alias.local_parts(&self.identity_domain).is_some()
            && self
                .alias_table
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_priority(alias)
    }

    /// Resolve one local process alias.
    #[doc(hidden)]
    pub fn resolve_alias(&self, alias: &DreamRef) -> Option<Pid> {
        alias.local_parts(&self.identity_domain)?;
        self.alias_table
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(alias)
    }

    /// Remove one local process alias.
    #[doc(hidden)]
    pub fn remove_alias(&mut self, alias: &DreamRef) -> Option<Pid> {
        alias.local_parts(&self.identity_domain)?;
        let removed = self
            .alias_table
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(alias);
        if dreamvm_resources::alias_trace::enabled() {
            dreamvm_resources::alias_trace::record_deactivate(alias, removed.is_some());
        }
        #[cfg(feature = "test-observability")]
        if removed.is_some() {
            self.message_observation.record_alias_removal();
        }
        removed
    }

    /// Take one channel alias and schedule its exact remote demonitor cleanup.
    #[doc(hidden)]
    pub fn take_channel_alias(&mut self, alias: &DreamRef) -> Option<CompletionSender> {
        alias.local_parts(&self.identity_domain)?;
        let sender = self
            .alias_table
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take_channel(alias);
        if sender.is_some() {
            self.cancel_pending_off_vm_remote_channel_monitor(alias);
            if let Some(established) = alias
                .exact_local_identity_key()
                .and_then(|key| self.established_off_vm_remote_channel_monitors.remove(&key))
            {
                self.pending_off_vm_remote_channel_demonitors
                    .push(established.into_demonitor());
            }
        }
        sender
    }

    /// Complete a channel call from remote monitor exit or node-down.
    ///
    /// Unlike reply/cancellation cleanup, a terminal monitor event does not
    /// emit `DOP_DEMONITOR_P`: the remote monitor is already gone.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[doc(hidden)]
    pub fn complete_channel_alias_server_down(&mut self, alias: &DreamRef, reason: Term) -> bool {
        if alias.local_parts(&self.identity_domain).is_none() {
            return false;
        }
        self.cancel_pending_off_vm_remote_channel_monitor(alias);
        if let Some(key) = alias.exact_local_identity_key() {
            self.established_off_vm_remote_channel_monitors.remove(&key);
        }
        let sender = self
            .alias_table
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take_channel(alias);
        sender.is_some_and(|sender| {
            sender.server_down(reason);
            true
        })
    }

    /// Complete one selected channel call with an exact owned reason.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn complete_channel_alias_server_down_owned(
        &mut self,
        alias: &DreamRef,
        reason: dreamvm_term::OwnedTerm,
    ) -> bool {
        if alias.local_parts(&self.identity_domain).is_none() {
            return false;
        }
        self.cancel_pending_off_vm_remote_channel_monitor(alias);
        if let Some(key) = alias.exact_local_identity_key() {
            self.established_off_vm_remote_channel_monitors.remove(&key);
        }
        let sender = self
            .alias_table
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take_channel(alias);
        sender.is_some_and(|sender| {
            sender.server_down_owned(reason);
            true
        })
    }

    fn cancel_pending_off_vm_remote_channel_monitor(&mut self, ref_: &DreamRef) -> bool {
        let before = self.pending_off_vm_remote_channel_monitors.len();
        self.pending_off_vm_remote_channel_monitors
            .retain(|monitor| &monitor.ref_ != ref_);
        self.pending_off_vm_remote_channel_monitors.len() != before
    }

    /// Record one native signal subscription.
    #[doc(hidden)]
    pub fn subscribe_signal(&mut self, pid: Pid, sig_name: &str) {
        self.os_signal_inbox.subscribe(pid, sig_name);
    }

    /// Return whether signal watchers remain to arm.
    #[doc(hidden)]
    pub fn has_pending_signal_arms(&self) -> bool {
        self.os_signal_inbox.has_pending_arms()
    }

    /// Drain pending signal-arm requests.
    #[doc(hidden)]
    pub fn take_pending_signal_arms(&mut self) -> Vec<String> {
        self.os_signal_inbox.take_pending_arms()
    }

    /// Snapshot subscribers for one native signal.
    #[doc(hidden)]
    pub fn signal_subscribers_for(&self, sig_name: &str) -> Vec<Pid> {
        self.os_signal_inbox.subscribers_for(sig_name)
    }

    /// Remove one dead signal subscriber.
    #[doc(hidden)]
    pub fn prune_signal_subscriber(&mut self, sig_name: &str, pid: &Pid) {
        self.os_signal_inbox.prune_subscriber(sig_name, pid);
    }

    /// Queue one off-VM remote channel monitor for distribution transport.
    #[doc(hidden)]
    pub fn queue_off_vm_remote_channel_monitor(
        &mut self,
        monitor: PendingOffVmRemoteChannelMonitor,
    ) {
        self.pending_off_vm_remote_channel_monitors.push(monitor);
    }

    /// Bind one inbound registered-name monitor to its exact local target.
    #[doc(hidden)]
    pub fn bind_inbound_dist_name_monitor(
        &mut self,
        peer_node: NodeName,
        ref_: DreamRef,
        target: Pid,
    ) {
        self.inbound_dist_name_monitors
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert((peer_node.clone(), ref_.clone()), target.clone());
        self.pending_dist_name_monitor_binds
            .push(PendingDistNameMonitorBind {
                peer_node,
                ref_,
                target,
            });
    }

    /// Return the process originally selected by a registered-name monitor.
    ///
    /// This consumes the binding because an inbound demonitor retires the
    /// monitor regardless of whether the name still exists or who owns it now.
    #[doc(hidden)]
    pub fn cancel_inbound_dist_name_monitor(
        &mut self,
        peer_node: &NodeName,
        ref_: &DreamRef,
    ) -> Option<Pid> {
        let target = self
            .inbound_dist_name_monitors
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&(peer_node.clone(), ref_.clone()));
        self.pending_dist_name_monitor_binds
            .retain(|entry| &entry.peer_node != peer_node || &entry.ref_ != ref_);
        target
    }

    /// Cancel every inbound registered-name monitor for one peer.
    ///
    /// The scheduler-local pending binds are scrubbed BEFORE the shared
    /// inbound index, so no window exists in which this owner still holds a
    /// bind whose shared entry has already gone. The opposite order is also
    /// safe (`take_pending_dist_name_monitor_binds` filters a bind against the
    /// shared index), but only one of the two is the owner's order and this is
    /// it.
    #[doc(hidden)]
    pub fn cancel_inbound_dist_name_monitors_for_peer(
        &mut self,
        peer_node: &NodeName,
    ) -> Vec<(DreamRef, Pid)> {
        self.pending_dist_name_monitor_binds
            .retain(|entry| &entry.peer_node != peer_node);
        let mut index = self
            .inbound_dist_name_monitors
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let keys: Vec<_> = index
            .keys()
            .filter(|(node, _)| node == peer_node)
            .cloned()
            .collect();
        keys.into_iter()
            .filter_map(|key| index.remove(&key).map(|pid| (key.1, pid)))
            .collect()
    }

    /// Remove every detached outbound record from a retired dist incarnation.
    #[doc(hidden)]
    pub fn clear_pending_distribution_incarnation(&mut self) {
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        self.pending_dist_sends.clear();
        self.pending_dist_monitors.clear();
        self.pending_off_vm_remote_channel_monitors.clear();
        self.established_off_vm_remote_channel_monitors.clear();
        self.pending_off_vm_remote_channel_demonitors.clear();
        self.pending_dist_name_monitor_binds.clear();
        self.inbound_dist_name_monitors
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
        self.pending_dist_demonitors.clear();
        self.pending_dist_links.clear();
        self.pending_dist_exits.clear();
        self.pending_dist_link_exits.clear();
        self.pending_dist_relationship_noprocs.clear();
        self.pending_dist_unlinks.clear();
        self.pending_dist_spawn_requests.clear();
        self.pending_dist_spawn_links.clear();
        self.pending_dist_spawn_monitors.clear();
        self.dist_spawn_cleanup.clear_incarnation();
        self.pending_dist_spawn_req_replies.clear();
    }

    /// Re-intern a packed atom through this VM's atom table.
    #[doc(hidden)]
    pub fn intern_for_dist(&self, atom: &AtomIndex) -> AtomIndex {
        self.atom_table
            .intern(atom.atom().as_str())
            .unwrap_or_else(|_| atom.clone())
    }

    /// Intern one canonical atom through this VM's atom table.
    #[doc(hidden)]
    pub fn intern_atom_for_dist(&self, atom: &erly_symbols::Atom) -> AtomIndex {
        self.atom_table
            .intern(atom.as_str())
            .unwrap_or_else(|_| AtomIndex::pack(atom.clone(), 0, 0))
    }

    /// Re-resolve one exact route observation through this VM directory.
    #[doc(hidden)]
    pub fn re_resolve_pid_route(&self, route: &ResolvedPidRoute) -> crate::PidRouteRelation {
        self.pid_directory.re_resolve_route(route)
    }

    /// Snapshot routed source activity counters.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn cross_scheduler_activity_observation(
        &self,
    ) -> Option<dreamvm_resources::cross_sched::CrossSchedulerActivitySnapshot> {
        self.cross_sched
            .as_ref()?
            .activity
            .as_ref()
            .map(|activity| activity.observation())
    }

    /// Consume routed source activity counters after every sibling stops.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn take_cross_scheduler_activity_observation(
        &self,
    ) -> Option<dreamvm_resources::cross_sched::CrossSchedulerActivitySnapshot> {
        self.cross_sched
            .as_ref()?
            .activity
            .as_ref()
            .map(|activity| activity.take_observation())
    }

    /// Snapshot state-owned message-path counters after the owner stops.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn message_observation(&self) -> MessageSnapshot {
        self.message_observation.snapshot()
    }

    /// Take and reset state-owned message-path counters after the owner stops.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn take_message_observation(&mut self) -> MessageSnapshot {
        self.message_observation.take()
    }

    /// Snapshot route-authority counters owned by resident-independent state.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn route_authority_observation(
        &self,
    ) -> crate::authority_observation::ProcessAuthoritySnapshot {
        let mut snapshot = crate::authority_observation::ProcessAuthoritySnapshot::default();
        if let Some(outbox) = &self.cross_sched {
            snapshot.merge_from(outbox.authority_observation.snapshot());
        }
        snapshot
    }

    /// Take route-authority counters owned by resident-independent state.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn take_route_authority_observation(
        &mut self,
    ) -> crate::authority_observation::ProcessAuthoritySnapshot {
        let mut snapshot = crate::authority_observation::ProcessAuthoritySnapshot::default();
        if let Some(outbox) = &self.cross_sched {
            snapshot.merge_from(outbox.authority_observation.take());
        }
        snapshot
    }

    /// Record one selective-receive candidate observation.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn record_selective_receive_scan(&mut self, found: bool) {
        self.message_observation
            .record_selective_receive_scan(found);
    }

    /// Record one selective-receive removal.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn record_selective_receive_removal(&mut self) {
        self.message_observation.record_selective_receive_removal();
    }

    /// Record one completed local monitor setup.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn record_monitor_setup(&mut self) {
        self.message_observation.record_monitor_setup();
    }

    /// Record one accepted local demonitor operation.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn record_demonitor(&mut self) {
        self.message_observation.record_demonitor();
    }

    /// Record one resident mailbox enqueue and its exact copy work.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn record_resident_mailbox_admission(
        &mut self,
        state: MailboxTargetState,
        copied_token_label: bool,
    ) {
        self.message_observation.record_mailbox_enqueue(state);
        self.message_observation.record_payload_copy();
        if copied_token_label {
            self.message_observation.record_token_label_copy();
        }
    }

    /// Record one successful local resident delivery independently of its
    /// mailbox or I/O-reply storage shape.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn record_resident_delivery(&mut self) {
        self.message_observation
            .record_local_delivery(LocalDeliveryOutcome::ResidentAdmission);
    }

    /// Record one accepted handoff to the target scheduler's ingress.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn record_transfer_delivery(&mut self) {
        self.message_observation
            .record_local_delivery(LocalDeliveryOutcome::TransferHandoff);
    }

    /// Record one resident or dead process-alias signal admission.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn record_resident_alias_delivery(&mut self, admitted: bool) {
        self.message_observation.record_alias_stage(if admitted {
            AliasStageOutcome::Resident
        } else {
            AliasStageOutcome::DeadDrop
        });
    }

    /// Record one message intercepted by a pending I/O reply slot.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn record_io_reply_intercept(&mut self) {
        self.message_observation.record_off_heap_detach();
        self.message_observation.record_io_reply_intercept();
    }

    /// Record the resident result of one local fast send.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn record_fast_resident_delivery(&mut self, state: MailboxTargetState) {
        self.message_observation
            .record_local_delivery(LocalDeliveryOutcome::ResidentAdmission);
        self.message_observation.record_mailbox_enqueue(state);
        self.message_observation.record_payload_copy();
    }

    /// Record a dead local fast-send target.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn record_fast_dead_delivery(&mut self) {
        self.message_observation
            .record_local_delivery(LocalDeliveryOutcome::DeadTargetDrop);
    }

    /// Install this scheduler's raw cross-scheduler control outbox.
    #[doc(hidden)]
    pub fn install_cross_sched_outbox(
        &mut self,
        home: usize,
        senders: Vec<CrossSchedSender>,
        home_of: Box<dyn Fn(&Pid) -> usize + Send + Sync>,
    ) {
        assert!(home < senders.len(), "scheduler home must name one sender");
        match self.resident_home {
            Some(configured) => assert_eq!(
                configured, home,
                "scheduler routing must match its configured resident home"
            ),
            None => self.configure_resident_home(home),
        }
        self.cross_sched = Some(CrossSchedOutbox {
            home,
            senders,
            routed_senders: None,
            placement_home: None,
            home_of,
            wake_home: None,
            activity: None,
            #[cfg(feature = "test-observability")]
            authority_observation: crate::authority_observation::RouteWakeCounters::default(),
        });
        // Stamp this scheduler's home into every timer ref this wheel mints, so a
        // cross-scheduler `cancel_timer` / `read_timer` can recover the arming
        // scheduler from the ref and route access to the wheel that holds the
        // timer. At N=1 no
        // outbox is ever installed, so the wheel keeps `arming_home == None` and
        // the mint shape stays byte-identical.
        self.timers.set_arming_home(home);
    }

    /// Install the exact-route transport used only by staged-delivery wakes.
    ///
    /// Scheduler coordination continues to use the raw cross-scheduler lane
    /// until its later typed cutover. Delivery never falls back to that lane:
    /// without this matching vector, a resident miss is not admitted.
    #[doc(hidden)]
    pub fn install_routed_cross_sched_outbox(
        &mut self,
        senders: Vec<RoutedCrossSchedSender>,
        placement_home: PlacementHomeResolver,
    ) {
        let outbox = self
            .cross_sched
            .as_mut()
            .expect("the raw scheduler-control outbox must be installed first");
        assert_eq!(
            senders.len(),
            outbox.senders.len(),
            "raw and exact-route scheduler topology must match"
        );
        outbox.routed_senders = Some(senders);
        outbox.placement_home = Some(placement_home);
    }

    /// Install the VM-wide cross-scheduler activity tracker.
    ///
    /// Reference scheduler-set fixtures install one shared tracker in every
    /// standalone table. Each table writes only its home cell. Bare
    /// process-table tests leave it absent.
    #[doc(hidden)]
    pub fn install_cross_sched_activity(&mut self, activity: Arc<CrossSchedulerActivity>) {
        if let Some(outbox) = &mut self.cross_sched {
            outbox.activity = Some(activity);
        }
    }

    /// Return whether exact routed ingress is configured.
    #[doc(hidden)]
    pub fn inbox_directory_installed(&self) -> bool {
        self.inbox_directory.is_some()
    }

    /// Resolve the current directory home for one live PID.
    #[doc(hidden)]
    pub fn inbox_owner(&self, pid: &Pid) -> Option<usize> {
        self.inbox_directory.as_ref()?;
        match self.pid_directory.resolve_route(pid).ok()?.state() {
            ResolvedPidRouteState::PendingSpawn { home }
            | ResolvedPidRouteState::Active { home }
            | ResolvedPidRouteState::Moving { source: home, .. } => Some(home),
        }
    }

    /// Return this scheduler's routed home when N is greater than one.
    #[doc(hidden)]
    pub fn scheduler_home(&self) -> Option<usize> {
        self.cross_sched.as_ref().map(|outbox| outbox.home)
    }

    /// Return whether a cross-scheduler outbox is installed.
    #[doc(hidden)]
    pub fn cross_sched_installed(&self) -> bool {
        self.cross_sched.is_some()
    }

    /// Install the cross-scheduler wake poke.
    #[doc(hidden)]
    pub fn set_cross_sched_waker(&mut self, wake_home: Box<dyn Fn(usize) + Send + Sync>) {
        self.cross_sched
            .as_mut()
            .expect("the scheduler outbox is installed before its waker")
            .wake_home = Some(wake_home);
    }

    /// Return whether a cross-scheduler outbox is installed.
    #[doc(hidden)]
    pub fn has_cross_sched_outbox(&self) -> bool {
        self.cross_sched.is_some()
    }

    /// Resolve a local PID's configured placement home.
    #[doc(hidden)]
    pub fn resolve_home(&self, target: &Pid) -> Option<usize> {
        let outbox = self.cross_sched.as_ref()?;
        target.local_parts(&self.identity_domain)?;
        Some((outbox.home_of)(target))
    }

    /// Repost one already-classified exact routed record.
    #[doc(hidden)]
    pub fn repost_routed_pid_signal(&self, home: usize, routed: crate::RoutedPidSignal) -> bool {
        let Some(outbox) = &self.cross_sched else {
            return false;
        };
        outbox.record_activity();
        let posted = outbox.post_routed_signal(home, routed);
        #[cfg(feature = "test-observability")]
        if posted {
            outbox.authority_observation.record_exact_wake_repost();
        }
        posted
    }

    /// Route one scheduler-owned control record to an exact home.
    #[doc(hidden)]
    pub fn route_control_to_home(&self, home: usize, signal: CrossSchedSignal) -> bool {
        let Some(outbox) = &self.cross_sched else {
            return false;
        };
        let Some(sender) = outbox.senders.get(home) else {
            return false;
        };
        outbox.record_activity();
        sender.send(signal);
        if let Some(wake) = &outbox.wake_home {
            wake(home);
        }
        true
    }

    /// Borrow the detached per-scheduler timer wheel mutably.
    #[doc(hidden)]
    pub fn timers_mut(&mut self) -> &mut TimerWheel {
        &mut self.timers
    }

    /// Borrow the detached per-scheduler timer wheel.
    #[doc(hidden)]
    pub fn timers(&self) -> &TimerWheel {
        &self.timers
    }

    /// Remove and return every scheduler-local timer due at `now`.
    ///
    /// This operation owns only detached timer-wheel state. The concrete
    /// scheduler applies each fired record through its exact resident store.
    #[doc(hidden)]
    pub fn take_expired_timers(&mut self, now: u64) -> Vec<dreamvm_timer::FiredTimer> {
        self.timers.expire(now)
    }

    /// Arm one payload-free scheduler-owned deadline against a resident.
    ///
    /// The three scheduler deadlines -- a `receive ... after`, a native
    /// mailbox await, and a fiber wake -- deliver no term at all: expiry acts
    /// on the resident directly. The wheel still needs a destination and a
    /// payload, so the pid goes in the destination slot and the payload is the
    /// placeholder every one of those expiry branches ignores. Both terms are
    /// immediates, so the off-heap detach the wheel requires is a word copy.
    ///
    /// Arming precedes retaining the ref on the resident, so a resident that
    /// vanished in between leaves a lazy wheel tombstone rather than a
    /// retained ref for a timer that was never armed.
    #[doc(hidden)]
    pub fn arm_resident_deadline(
        &mut self,
        resident: &Pid,
        deadline: u64,
        kind: dreamvm_timer::DeliveryKind,
    ) -> DreamRef {
        debug_assert!(
            matches!(
                kind,
                dreamvm_timer::DeliveryKind::ReceiveTimeout
                    | dreamvm_timer::DeliveryKind::AwaitTimeout
                    | dreamvm_timer::DeliveryKind::FiberWake
            ),
            "a resident deadline carries no payload and delivers no message"
        );
        self.timers.start_abs(
            deadline,
            OffHeapTerm::detach(&Term::pid(resident.clone())),
            OffHeapTerm::detach(&Term::nil()),
            kind,
        )
    }

    /// Wrap one fired timer payload as `{timeout, Ref, Msg}`.
    ///
    /// `erlang:start_timer` wraps; `erlang:send_after` delivers the bare term.
    ///
    /// # Panics
    ///
    /// Panics if interning the static atom `timeout` fails, which needs the
    /// VM's atom table to be at capacity.
    #[doc(hidden)]
    pub fn timeout_tuple(&self, timer_ref: DreamRef, msg: Term) -> Term {
        let timeout_atom = self
            .atom_table
            .intern("timeout")
            .expect("interning the static atom \"timeout\" must succeed");
        Term::tuple(vec![
            Term::atom_indexed(timeout_atom),
            Term::reference(timer_ref),
            msg,
        ])
    }

    /// Narrow one PID to this VM's identity domain.
    #[doc(hidden)]
    pub fn project_local_pid(&self, pid: &Pid) -> Option<Pid> {
        pid.local_parts(&self.identity_domain)?;
        Some(pid.clone())
    }

    /// Count one armed `receive ... after` deadline.
    #[doc(hidden)]
    pub fn record_receive_timer_arm(&mut self) {
        #[cfg(feature = "test-observability")]
        self.message_observation.record_receive_timer_arm();
    }

    fn validate_native_timer_destination(&self, dest: &Term) -> Result<(), SendError> {
        match dest.view() {
            ReprView::Pid(pid) if pid.local_parts(&self.identity_domain).is_some() => Ok(()),
            ReprView::Atom(_) => Ok(()),
            _ => Err(SendError::BadTarget),
        }
    }

    /// Arm a native one-shot timer owned by the executing process, the
    /// substrate op backing `Env::start_timer` / `Env::send_after`.
    ///
    /// Validates `dest` (a local pid, or an atom naming a locally registered
    /// process, resolved to a live process at FIRE time; a remote pid or any
    /// other term is [`SendError::BadTarget`], which the caller maps to
    /// `badarg` -- OTP `setup_bif_timer`'s arm-time
    /// `is_not_internal_pid && is_not_atom` guard), detaches `dest`/`msg`
    /// off-heap so they outlive the caller's slot GC, and registers the timer
    /// in THIS scheduler's wheel `delay_ms` after the shared monotonic clock.
    /// `wrapped` selects the fire-time shape: `{timeout, Ref, Msg}` (`true`,
    /// the `erlang:start_timer/3` shape) or the bare `Msg` (`false`, the
    /// `erlang:send_after/3` shape). Returns the freshly-minted timer `Ref`.
    ///
    /// A fired timer is an ORDINARY message: it flows through the same
    /// [`Self::expire_timers`] delivery seam every send uses -- no new event
    /// variant, no separate delivery path. This shares the wheel and the whole
    /// fire path with the `erlang:start_timer` / `send_after` BIFs verbatim;
    /// the only thing new here is the ARM entry point for native callers.
    ///
    /// The off-heap detach is unskippable: the wheel is node-wide storage
    /// outliving this slot's GC, and a raw arena `Term` would dangle after the
    /// caller's next minor collection.
    ///
    /// # Errors
    ///
    /// Returns [`SendError::BadTarget`] when `dest` is a remote pid, or any
    /// term that is neither a local pid nor an atom, so the caller can raise
    /// `badarg`.
    #[doc(hidden)]
    pub fn arm_native_timer(
        &mut self,
        dest: &Term,
        delay_ms: u64,
        msg: Term,
        wrapped: bool,
    ) -> Result<DreamRef, SendError> {
        self.validate_native_timer_destination(dest)?;
        let kind = if wrapped {
            dreamvm_timer::DeliveryKind::Wrapped
        } else {
            dreamvm_timer::DeliveryKind::Bare
        };
        Ok(self.timers.start(
            dreamvm_timer::now_ms(),
            delay_ms,
            OffHeapTerm::detach(dest),
            OffHeapTerm::detach(&msg),
            kind,
        ))
    }

    /// Arm a native one-shot timer at an ABSOLUTE monotonic-millisecond
    /// `deadline`, the substrate op behind the `{abs, true}` option of
    /// `erlang:start_timer/4` and `erlang:send_after/4`.
    ///
    /// Identical destination validation, off-heap detach, and wheel semantics
    /// as [`Self::arm_native_timer`]; only the deadline interpretation
    /// differs. `deadline` is on the same clock [`dreamvm_timer::now_ms`]
    /// reads, which is what `erlang:monotonic_time(millisecond)` reports. A
    /// deadline already in the past fires at the next expiry sweep, matching
    /// OTP's clamp of a past-due absolute timeout to "immediately."
    ///
    /// # Errors
    ///
    /// Returns [`SendError::BadTarget`] when `dest` is a remote pid, or any
    /// term that is neither a local pid nor an atom, so the caller can raise
    /// `badarg`.
    #[doc(hidden)]
    pub fn arm_native_timer_abs(
        &mut self,
        dest: &Term,
        deadline: u64,
        msg: Term,
        wrapped: bool,
    ) -> Result<DreamRef, SendError> {
        self.validate_native_timer_destination(dest)?;
        let kind = if wrapped {
            dreamvm_timer::DeliveryKind::Wrapped
        } else {
            dreamvm_timer::DeliveryKind::Bare
        };
        Ok(self.timers.start_abs(
            deadline,
            OffHeapTerm::detach(dest),
            OffHeapTerm::detach(&msg),
            kind,
        ))
    }

    /// Arm a native one-shot timer keyed by a **caller-supplied** `timer_ref`,
    /// rather than a freshly-minted one. This is the scheduler-side operation
    /// used by Rust process timers and scheduler-owned fibers.
    ///
    /// Identical validation, off-heap detach, and wheel semantics as
    /// [`Self::arm_native_timer`], except that the wheel is keyed by the exact
    /// `timer_ref` the caller already retained. A later
    /// [`Self::access_native_timer`] call uses the same key for read or
    /// cancellation.
    ///
    /// # Errors
    ///
    /// Returns [`SendError::BadTarget`] when `dest` is a remote pid, or any
    /// term that is neither a local pid nor an atom, so the caller can raise
    /// `badarg`. Also returns it when `timer_ref` does not carry this VM's
    /// identity-domain local parts
    /// ([`TimerRefError::ForeignIdentity`](dreamvm_timer::TimerRefError::ForeignIdentity)
    /// from the wheel), collapsed into the same opaque `SendError` rather
    /// than widening this function's error type for that one case.
    #[doc(hidden)]
    pub fn arm_native_timer_with_ref(
        &mut self,
        timer_ref: DreamRef,
        dest: &Term,
        delay_ms: u64,
        msg: Term,
        wrapped: bool,
    ) -> Result<(), SendError> {
        self.validate_native_timer_destination(dest)?;
        let kind = if wrapped {
            dreamvm_timer::DeliveryKind::Wrapped
        } else {
            dreamvm_timer::DeliveryKind::Bare
        };
        self.timers
            .start_with_ref(
                timer_ref,
                dreamvm_timer::now_ms(),
                delay_ms,
                OffHeapTerm::detach(dest),
                OffHeapTerm::detach(&msg),
                kind,
            )
            .map_err(|_| SendError::BadTarget)
    }

    /// Validate and retain a caller-keyed timer without making it live.
    ///
    /// Async process homes use this as the prepare half of handle ownership
    /// transfer. [`Self::commit_prepared_native_timer`] publishes it only after
    /// the caller resumes and is ready to return the ref.
    #[doc(hidden)]
    pub fn prepare_native_timer_with_ref(
        &mut self,
        timer_ref: DreamRef,
        dest: &Term,
        delay_ms: u64,
        msg: Term,
        wrapped: bool,
    ) -> Result<(), SendError> {
        if timer_ref.local_parts(&self.identity_domain).is_none() {
            return Err(SendError::BadTarget);
        }
        self.validate_native_timer_destination(dest)?;
        let kind = if wrapped {
            dreamvm_timer::DeliveryKind::Wrapped
        } else {
            dreamvm_timer::DeliveryKind::Bare
        };
        self.prepared_native_timers.insert(
            timer_ref,
            PreparedNativeTimer {
                dest: OffHeapTerm::detach(dest),
                msg: OffHeapTerm::detach(&msg),
                deadline: dreamvm_timer::now_ms().saturating_add(delay_ms),
                kind,
            },
        );
        Ok(())
    }

    /// Publish a prepared async timer to the live wheel.
    #[doc(hidden)]
    pub fn commit_prepared_native_timer(&mut self, timer_ref: &DreamRef) -> bool {
        if timer_ref.local_parts(&self.identity_domain).is_none() {
            return false;
        }
        let Some(prepared) = self.prepared_native_timers.remove(timer_ref) else {
            return false;
        };
        let now = dreamvm_timer::now_ms();
        self.timers
            .start_with_ref(
                timer_ref.clone(),
                now,
                prepared.deadline.saturating_sub(now),
                prepared.dest,
                prepared.msg,
                prepared.kind,
            )
            .is_ok()
    }

    /// Read or cancel one native timer.
    #[doc(hidden)]
    pub fn access_native_timer(&mut self, timer_ref: &DreamRef, cancel: bool) -> Option<u64> {
        timer_ref.local_parts(&self.identity_domain)?;
        let now = dreamvm_timer::now_ms();
        if cancel {
            if let Some(prepared) = self.prepared_native_timers.remove(timer_ref) {
                return Some(prepared.deadline.saturating_sub(now));
            }
            self.timers.cancel(timer_ref, now)
        } else {
            self.timers.read(timer_ref, now)
        }
    }

    /// Return whether this wheel has a due timer.
    #[doc(hidden)]
    pub fn has_due_timer(&self) -> bool {
        self.timers
            .peek_earliest_deadline()
            .is_some_and(|deadline| deadline <= dreamvm_timer::now_ms())
    }

    /// Return the soonest live timer deadline.
    #[doc(hidden)]
    pub fn next_timer_deadline(&mut self) -> Option<u64> {
        self.timers.next_deadline()
    }

    /// Cancel one exact receive timer reference in this wheel.
    #[doc(hidden)]
    pub fn cancel_receive_timer_ref(&mut self, timer_ref: &DreamRef) {
        self.timers.cancel(timer_ref, 0);
        #[cfg(feature = "test-observability")]
        self.message_observation.record_receive_timer_cancellation();
    }

    /// The VM's scheduler count, as `{scheduler, N}` is range-checked against.
    ///
    /// OTP compares against the global `erts_no_schedulers`. DREAM's equivalent
    /// is the number of sibling scheduler inboxes wired into this table; a
    /// one-scheduler runtime installs no cross-scheduler outbox at all, which
    /// is exactly `erts_no_schedulers == 1`.
    fn scheduler_count(&self) -> usize {
        self.cross_sched.as_ref().map_or(1, |o| o.senders.len())
    }
    /// Parse and validate the `Opts` list of an inbound `DOP_SPAWN_REQUEST`.
    ///
    /// The receiver accepts a CLOSED set and rejects everything else -- it does
    /// not skip options it does not understand. The accepted forms are the bare
    /// atoms `link` and `monitor`, and the two-tuples `{priority, _}`,
    /// `{async_dist, _}`, `{message_queue_data, _}`, `{min_heap_size, _}`,
    /// `{max_heap_size, _}`, `{min_bin_vheap_size, _}`, `{fullsweep_after, _}`,
    /// `{scheduler, _}`, `{link, LinkOpts}` and `{monitor, MonOpts}`, each with
    /// its own value grammar.
    ///
    /// `{reply, _}` and `{reply_tag, _}` are deliberately NOT accepted: they
    /// govern what the *initiator* delivers to itself locally and have no
    /// meaning at the target. OTP calls the shared parser from `dist.c` with
    /// `tag = NULL, message_opt = 0` precisely so both are rejected
    /// (`erl_process.c:12370-12395`), which is why the sender strips them from
    /// the list before it reaches the wire.
    ///
    /// An improper list is a bad option, not a framing fault: the parser
    /// returns `1` (`erl_process.c:12425-12427`) and `dist.c` folds every
    /// non-zero return into `am_badopt`.
    ///
    /// # Errors
    ///
    /// Returns [`BadSpawnOpt`] when the list is improper or contains an element
    /// outside the accepted set, including an accepted key carrying a value
    /// outside its own grammar (`{priority, sideways}`, `{scheduler, 99}` on a
    /// VM with fewer schedulers, `{min_heap_size, -1}`).
    ///
    /// # OTP citation
    ///
    /// `erts_parse_spawn_opts` (`erts/emulator/beam/erl_process.c:12222-12434`),
    /// called from `dist.c:2930`.
    pub fn parse_dist_spawn_opts(&self, opts: &Term) -> Result<DistSpawnOptions, BadSpawnOpt> {
        let mut out = DistSpawnOptions::default();
        let mut cur = opts;
        loop {
            let (head, tail) = match cur.view() {
                ReprView::Nil => break,
                ReprView::Cons(head, tail) => (head, tail),
                // Improper list: `erts_parse_spawn_opts` returns 1, which
                // `dist.c` maps to `badopt` like every other non-zero return.
                _ => return Err(BadSpawnOpt),
            };
            self.read_one_dist_spawn_opt(head, &mut out)?;
            cur = tail;
        }

        // Post-loop consistency check (`erl_process.c:12429-12431`): a finite
        // max_heap_size below the effective min_heap_size is a bad option. OTP
        // compares against the *clamped* min, so a `{min_heap_size, N}` below
        // `H_MIN_SIZE` still floors at `H_MIN_SIZE`.
        let effective_min = out
            .spawn_opts
            .min_heap_size
            .unwrap_or(0)
            .max(self.spawn_defaults.get().min_heap_size);
        if let Some(max) = out.spawn_opts.max_heap_size
            && max < effective_min
        {
            return Err(BadSpawnOpt);
        }
        Ok(out)
    }
    /// Read one element of a `DOP_SPAWN_REQUEST` option list into `out`.
    fn read_one_dist_spawn_opt(
        &self,
        opt: &Term,
        out: &mut DistSpawnOptions,
    ) -> Result<(), BadSpawnOpt> {
        if term_is_atom(opt, "link") {
            out.link = true;
            return Ok(());
        }
        if term_is_atom(opt, "monitor") {
            out.monitor = true;
            return Ok(());
        }
        // Everything else must be a two-tuple: OTP rejects a tuple of any other
        // arity (`*tp2 != make_arityval(2)` -> `result = -1`) and every
        // non-tuple, non-`link`/`monitor` term through the final `else` arm.
        let ReprView::Tuple(elems) = opt.view() else {
            return Err(BadSpawnOpt);
        };
        if elems.len() != 2 {
            return Err(BadSpawnOpt);
        }
        let (key, val) = (&elems[0], &elems[1]);
        let so = &mut out.spawn_opts;

        if term_is_atom(key, "priority") {
            so.priority = Some(if term_is_atom(val, "max") {
                ProcessPriority::Max
            } else if term_is_atom(val, "high") {
                ProcessPriority::High
            } else if term_is_atom(val, "normal") {
                ProcessPriority::Normal
            } else if term_is_atom(val, "low") {
                ProcessPriority::Low
            } else {
                return Err(BadSpawnOpt);
            });
        } else if term_is_atom(key, "async_dist") {
            so.async_dist = Some(if term_is_atom(val, "true") {
                true
            } else if term_is_atom(val, "false") {
                false
            } else {
                return Err(BadSpawnOpt);
            });
        } else if term_is_atom(key, "message_queue_data") {
            so.message_queue_data_off_heap = Some(if term_is_atom(val, "off_heap") {
                true
            } else if term_is_atom(val, "on_heap") {
                false
            } else {
                return Err(BadSpawnOpt);
            });
        } else if term_is_atom(key, "min_heap_size") {
            // OTP guards this arm on `is_small(val)`, so a bignum or non-integer
            // falls through to the final reject rather than being clamped.
            let ReprView::Int(n) = val.view() else {
                return Err(BadSpawnOpt);
            };
            if n < 0 {
                return Err(BadSpawnOpt);
            }
            so.min_heap_size = Some(n as usize);
        } else if term_is_atom(key, "max_heap_size") {
            read_max_heap_size(val, so)?;
        } else if term_is_atom(key, "min_bin_vheap_size") {
            let ReprView::Int(n) = val.view() else {
                return Err(BadSpawnOpt);
            };
            if n < 0 {
                return Err(BadSpawnOpt);
            }
            so.min_bin_vheap_size = Some(n as usize);
        } else if term_is_atom(key, "fullsweep_after") {
            let ReprView::Int(n) = val.view() else {
                return Err(BadSpawnOpt);
            };
            if n < 0 {
                return Err(BadSpawnOpt);
            }
            so.fullsweep_after = Some(n as u32);
        } else if term_is_atom(key, "scheduler") {
            // `scheduler < 0 || erts_no_schedulers < scheduler` is a bad option;
            // `0` means "no binding". DREAM applies scheduler placement above
            // this layer, so the id is validated and dropped -- the same
            // treatment `erlang:spawn_opt/4` already gives it locally.
            let ReprView::Int(n) = val.view() else {
                return Err(BadSpawnOpt);
            };
            let n = usize::try_from(n).map_err(|_| BadSpawnOpt)?;
            if n > self.scheduler_count() {
                return Err(BadSpawnOpt);
            }
        } else if term_is_atom(key, "link") {
            validate_link_opts(val)?;
            out.link = true;
        } else if term_is_atom(key, "monitor") {
            validate_monitor_opts(val)?;
            out.monitor = true;
        } else {
            // Includes `{reply, _}` and `{reply_tag, _}`, which are initiator-
            // local and rejected over distribution.
            return Err(BadSpawnOpt);
        }
        Ok(())
    }

    /// Atomically claim retained cleanup for a late reply.
    pub fn take_dist_spawn_cleanup(
        &self,
        requester: &Pid,
        request_ref: &DreamRef,
    ) -> Option<DistSpawnCleanupState> {
        requester.local_parts(&self.identity_domain)?;
        request_ref.local_parts(&self.identity_domain)?;
        let key = (
            requester.exact_local_identity_key()?,
            request_ref.exact_local_identity_key()?,
        );
        self.dist_spawn_cleanup
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entries
            .remove(&key)
    }

    /// Record that `sender` is parked on the busy distribution port.
    ///
    /// The reverse index only. The sender's own forward set and its suspended
    /// status are resident state, so the owner writes those through a visit.
    #[doc(hidden)]
    pub fn park_sender_on_dist_port(&mut self, sender: &Pid, dist_port: &DreamPort) {
        if let Some(parked) = self.dist_port_suspends.get_mut(dist_port) {
            parked.insert(sender.clone());
            return;
        }
        let mut parked = PidRegistrySet::new(self.identity_domain.clone());
        parked.insert(sender.clone());
        self.dist_port_suspends.insert(dist_port.clone(), parked);
    }

    /// Consume every sender parked on one distribution port.
    ///
    /// The whole set at once, because a down-crossing resumes all of them and
    /// leaves the port with no parked senders at all.
    #[doc(hidden)]
    pub fn take_dist_port_parked(&mut self, dist_port: &DreamPort) -> Vec<Pid> {
        self.dist_port_suspends
            .remove(dist_port)
            .map(|mut parked| parked.drain().collect())
            .unwrap_or_default()
    }
}

/// The process registry and lifecycle coordinator for one scheduler.
///
/// Resident records are keyed by a packed local pid key. Node-wide identity and
/// registries are shared explicitly with sibling tables; the process records
/// themselves remain owned by this table until exit.
pub struct ProcessTable {
    /// All live processes, keyed by a packed local-pid `u64` (see [`LocalPidMap`]).
    processes: LocalPidMap,
    /// Resident processes with explicit pending-work constraints.
    ///
    /// This preserves the unbounded-default O(1) scheduler fast path without
    /// copying VM defaults into every process.
    pending_work_limited_processes: HashSet<PackedLocalPidKey>,
    /// Exact scheduler-local seating authority for private admissions.
    table_seat_authority: Arc<ProcessTableSeatAuthority>,
    /// Pending wakeups accumulated by process BIF shims and monitor notifications.
    ///
    /// Signal-triggered and message-arrival wakeups share this buffer.
    ///
    /// Process BIF shims (the `ProcessBifFn` function pointers in
    /// `dreamvm-bif-erlang`) cannot accept a `&mut Vec<ErlPid>` directly
    /// because the `ProcessBifFn` type only carries `(caller, args, table)`.
    /// Instead, shims that produce wakeups push into this buffer.
    /// The interpreter drains it into `ProcessBifCtx::signal_wakeups` after
    /// each process-BIF dispatch (see `dreamvm-interp`'s `CallExt` arm).
    ///
    /// OTP: `erts_proc_notify_new_sig` is called after enqueueing a signal to
    /// wake a Waiting process. We approximate this by stashing the PID here so
    /// the scheduler can publish its resident-store wake at the end of the
    /// time-slot.
    pub pending_wakeups: Vec<Pid>,

    /// Transient BEAM runners abandoned when their owning fiber exits.
    ///
    /// The standalone reference table discovers ownership while it still has
    /// the fiber's park state. Its harness drains this queue at the next slot
    /// boundary because only the scheduler owns apply-result routes.
    pending_fiber_apply_cancels: Vec<Pid>,

    /// PIDs that may have scheduler-side pending work.
    ///
    /// OTP wakes schedulers by publishing process signals at the mutation site;
    /// it does not rediscover rare work by scanning every process each slice.
    /// This index gives DREAM the same shape for spawn intents, async traps,
    /// and parked introspection requests.
    pending_work: PendingWorkIndex,

    /// Custom monitor DOWN tags (OTP 24+ `monitor/3` `{tag, T}` option):
    /// `monitor_ref -> Tag`. When a monitor fires, its DOWN message uses `Tag`
    /// as its first element (`{Tag, Ref, process|port, Object, Reason}`) instead
    /// of the default `'DOWN'` atom. Absent ref -> default `'DOWN'`. The tag is
    /// retained from `monitor/3` until the monitor fires or is demonitored, so
    /// it is detached off-heap on insert (it must not share the monitoring
    /// process's collectable arena -- the ownership-boundary discipline).
    ///
    /// Table-level (keyed by ref) rather than a field on `Signal::Down`, because
    /// the codebase deliberately does not widen the `Down` signal (a cross-crate
    /// ripple through every producer/consumer); every DOWN-build site has the
    /// `ProcessTable` and looks the tag up here.
    ///
    /// OTP: `ErtsMonitorDataExtended` `u.refc` and the `tag` term; the
    /// `erts_monitor_opts` `am_tag` option.
    pub monitor_tags: HashMap<DreamRef, OffHeapTerm>,

    /// One-shot signal that the currently-running process called an explicit
    /// self-GC BIF (`erlang:garbage_collect/0` or
    /// `erts_internal:garbage_collect/1`) during this slot.
    ///
    /// The BIF also arms the target's per-process GC request (which
    /// the slot-boundary GC trigger consumes). This scalar exists so the
    /// interpreter's dispatch loop can detect the request *cheaply* (a single
    /// bool read, no per-pid `HashMap` lookup) immediately after the BIF
    /// returns and yield the slot RIGHT THEN -- before the following
    /// `deallocate` / `return` opcodes drop the caller's Y-stack frame.
    ///
    /// Yielding here makes the slot-boundary GC run with the caller's live
    /// X-registers and Y-stack intact as roots, so frame-rooted heap data is
    /// retained, matching OTP's `erts_garbage_collect(BIF_P, 0, NULL, 0)`,
    /// which collects SYNCHRONOUSLY in the BIF body with the caller's current
    /// stack/registers as the root set (`erts_internal_garbage_collect_1`).
    ///
    /// Drained by `dreamvm-interp` via [`ProcessTable::take_pending_self_gc`]
    /// after each instruction; the interp then returns `InterpError::Yielded`.
    /// Only self-GC sets this. A remote `erlang:garbage_collect/1` runs OTP's
    /// Erlang wrapper, which queues a system task and waits for the target-owned
    /// collection result.
    pub pending_self_gc: bool,

    /// One-shot yield requested by a system-task signal drained inside the
    /// running slot. The target must reach its scheduler-owned serve boundary
    /// before executing further BEAM code.
    pub pending_self_system_task: bool,

    /// One-shot: the running process just queued a self-targeted exit signal
    /// (`exit(self(), Reason)`) and must drain its own signal queue before the
    /// next instruction.
    ///
    /// OTP applies a self-targeted exit signal SYNCHRONOUSLY inside the
    /// `exit/2` BIF (`erl_proc_sig_send_exit` for an `op == EXIT` signal to
    /// self forces the process exiting; the `exit2_suicide` path). DREAM
    /// otherwise drains signals only at receive / yield / termination
    /// boundaries, so straight-line code after `exit(self(), normal)` would
    /// keep running until the next boundary -- observably diverging from OTP,
    /// where the process dies at the call. `do_exit_2` arms this flag for the
    /// self case; `dreamvm-interp` drains self-signals immediately after the
    /// instruction (mirroring [`ProcessTable::pending_self_gc`]), so the
    /// suicide takes effect before any following opcode runs.
    ///
    /// Drained via [`ProcessTable::take_pending_self_signal_drain`].
    pub pending_self_signal_drain: bool,
    state: ProcessState,
}

impl std::ops::Deref for ProcessTable {
    type Target = ProcessState;

    fn deref(&self) -> &Self::Target {
        &self.state
    }
}

impl std::ops::DerefMut for ProcessTable {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.state
    }
}

/// The standalone table is one physical owner of the exit walk.
///
/// Every method here forwards to the inherent operation that already carries
/// the table's semantics; none re-derives one. That is what makes the walk
/// safe to move onto this seam a method at a time: the body changes owner,
/// the behaviour does not.
impl crate::ResidentOwner for ProcessTable {
    fn state(&self) -> &ProcessState {
        &self.state
    }

    fn state_mut(&mut self) -> &mut ProcessState {
        &mut self.state
    }

    fn with_resident<R>(&self, pid: &Pid, visit: impl FnOnce(&Process) -> R) -> Option<R> {
        self.get(pid).map(visit)
    }

    fn with_resident_mut<R>(
        &mut self,
        pid: &Pid,
        visit: impl FnOnce(&mut Process) -> R,
    ) -> Option<R> {
        self.get_mut(pid).map(visit)
    }

    fn contains(&self, pid: &Pid) -> bool {
        self.get(pid).is_some()
    }

    fn resident_pid(&self, pid: &Pid) -> Option<Pid> {
        self.get(pid).map(|process| process.pid.clone())
    }

    fn queue_wakeup(&mut self, pid: Pid) {
        self.pending_wakeups.push(pid);
    }

    fn queue_fiber_apply_cancel(&mut self, runner: Pid) {
        self.pending_fiber_apply_cancels.push(runner);
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn stage_resident_signal_recipe(
        &mut self,
        target: &Pid,
        recipe: crate::ResidentSignalPublicationRecipe,
    ) -> bool {
        if let Some(producer) = self.get(target).map(|process| process.inbox.producer()) {
            if !producer.stage_resident_signal_recipe(recipe) {
                return false;
            }
            self.pending_wakeups.push(target.clone());
            return true;
        }
        self.state.stage_nonresident_signal_recipe(target, recipe)
    }

    fn take_monitor_tag(&mut self, observer: &Pid, monitor_ref: &DreamRef) -> Option<OffHeapTerm> {
        // One scheduler-global map: the ref alone identifies the tag, so the
        // observer is only the owner a resident-store owner needs.
        let _ = observer;
        self.monitor_tags.remove(monitor_ref)
    }

    fn home_is_local(&self, target: &Pid) -> bool {
        Self::home_is_local(self, target)
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn try_route_cross_sched(&self, signal: CrossSchedSignal) -> bool {
        Self::try_route_cross_sched(self, signal)
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn deliver_send(
        &mut self,
        caller: &Pid,
        to: &Term,
        msg: &Term,
        wake_target_on_success: bool,
    ) -> Result<Option<Pid>, SendError> {
        Self::deliver_send(self, caller, to, msg, wake_target_on_success)
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn ingest(&mut self, pid: &Pid) {
        Self::ingest(self, pid);
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn close_inbox_and_ingest(&mut self, pid: &Pid) -> bool {
        Self::close_inbox_and_ingest(self, pid)
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn trace_message_enqueued(&mut self, target: &Pid, msg: &Term) {
        Self::trace_message_enqueued(self, target, msg);
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn route_or_deliver_introspect_reply(
        &self,
        requester: &Pid,
        req_ref: &DreamRef,
        result: Term,
        cell: &dreamvm_resources::cross_sched::IntrospectReply,
    ) {
        Self::route_or_deliver_introspect_reply(self, requester, req_ref, result, cell);
    }

    fn install_pending_trap(&mut self, pid: &Pid, future: TrapFuture) -> bool {
        Self::install_pending_trap(self, pid, future)
    }

    fn publish_spawn_intent(&mut self, pid: &Pid) {
        Self::publish_spawn_intent(self, pid);
    }

    fn pids_with_pending_traps(&mut self) -> Vec<Pid> {
        Self::pids_with_pending_traps(self)
    }

    fn pids_with_pending_introspect(&mut self) -> Vec<Pid> {
        Self::pids_with_pending_introspect(self)
    }

    fn pids_with_spawn_intents(&mut self) -> Vec<Pid> {
        Self::pids_with_spawn_intents(self)
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn route_local_delivery(
        &mut self,
        target: Pid,
        message: &Term,
        token: MsgToken,
        wake_target: bool,
        priority: bool,
    ) -> Option<Pid> {
        self.deliver_to_local_pid_routed(target, message, token, wake_target, priority)
    }

    fn publish_pending_trap(&mut self, pid: &Pid) -> bool {
        if Self::get(self, pid).is_none() {
            return false;
        }
        Self::publish_pending_trap(self, pid);
        true
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn admit_boundary_beam_child(
        &mut self,
        opts: SpawnOpts,
        intent: SpawnIntent,
    ) -> Result<Pid, SpawnLimitError> {
        Self::try_spawn_beam(self, opts, intent)
    }

    fn insert_monitor_tag_of(&mut self, observer: &Pid, monitor_ref: DreamRef, tag: OffHeapTerm) {
        // One scheduler-global map: the ref alone identifies the tag, so the
        // observer is only the owner a resident-store owner needs.
        let _ = observer;
        self.monitor_tags.insert(monitor_ref, tag);
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn deliver_external(&mut self, target: &Pid, msg: Term) -> bool {
        Self::deliver_external(self, target, msg)
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn deliver_off_vm_send(&mut self, target: &Pid, message: &Term) -> bool {
        Self::deliver_off_vm_send(self, target, message)
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn send_msg_token_prio(
        &mut self,
        target: &Pid,
        msg: &Term,
        token: MsgToken,
        priority: bool,
    ) -> bool {
        Self::send_msg_token_prio(self, target, msg, token, priority)
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn deliver_external_user(&mut self, target: &Pid, msg: Term, wire_token: Option<Term>) -> bool {
        Self::deliver_external_user(self, target, msg, wire_token)
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn deliver_external_alias(
        &mut self,
        alias: &DreamRef,
        msg: Term,
        wire_token: Option<Term>,
        priority: bool,
    ) -> bool {
        Self::deliver_external_alias(self, alias, msg, wire_token, priority)
    }

    fn monitor_by_name(&mut self, observer: &Pid, name: &AtomIndex, monitor_ref: DreamRef) -> bool {
        Self::monitor_by_name(self, observer, name, monitor_ref)
    }
}

impl ProcessTable {
    /// Consume the common removal walk's terminal result through this table's
    /// concrete storage authority.
    fn complete_resident_retirement(&mut self, retirement: ResidentRetirement) {
        let (pid, closing) = retirement.into_parts();
        let pid_key = self
            .packed_local_pid_key(&pid)
            .expect("a retiring resident retains this VM's PID authority");
        if let Some(process) = self.processes.get_mut_by_key(pid_key) {
            process.transition_to_exited();
        }
        self.pending_work_limited_processes.remove(&pid_key);
        let retired = self
            .processes
            .remove_by_key(pid_key)
            .expect("a retiring resident remains seated until cleanup");
        if let Err(payload) = drop_resident_then_finish_close(
            retired,
            closing,
            "resident cleanup completes its exact PID close",
        ) {
            std::panic::resume_unwind(payload);
        }
    }
}

fn drop_resident_then_finish_close(
    process: StoredProcess,
    closing: ResidentCloseClaim,
    invariant: &'static str,
) -> std::thread::Result<()> {
    // The directory is already Closing and its producer rejects new work, but
    // cleanup is not complete while any process-owned destructor remains.
    // Contain a destructor panic long enough to publish Dead and release +P,
    // then let the caller resume it after the lifecycle obligation is settled.
    let dropped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(process)));
    assert!(closing.finish(), "{invariant}");
    dropped
}

impl Drop for ProcessTable {
    fn drop(&mut self) {
        // Directory entries, rather than table cardinality, own +P. Teardown
        // closes only records still resident in this table; an in-flight record
        // remains owned by the VM directory until its transfer settles or the
        // whole directory is dropped.
        let resident: Vec<_> = self
            .processes
            .iter()
            .map(|(_, process)| process.pid.clone())
            .collect();
        let mut first_panic = None;
        for pid in resident {
            if let Some(key) = self.packed_local_pid_key(&pid)
                && let Some(process) = self.processes.get_mut_by_key(key)
            {
                process.transition_to_exiting(ExitStatusReason { is_normal: true });
            }
            let closing = self.pid_directory.begin_close_for_vm_halt(&pid);
            if let Some(key) = self.packed_local_pid_key(&pid) {
                self.pending_work_limited_processes.remove(&key);
                if let Some(process) = self.processes.remove_by_key(key) {
                    let closing = ResidentCloseClaim::from_closing(
                        closing.expect("a teardown resident retains exact close authority"),
                    );
                    let dropped = drop_resident_then_finish_close(
                        process,
                        closing,
                        "VM teardown completes its exact PID close",
                    );
                    if first_panic.is_none() {
                        first_panic = dropped.err();
                    }
                    continue;
                }
            }
            if let Some(closing) = closing {
                assert!(
                    closing.finish(),
                    "VM teardown completes its exact PID close"
                );
            }
        }
        if let Some(payload) = first_panic {
            std::panic::resume_unwind(payload);
        }
    }
}

/// Publication phase bound into one scheduler-owned resident admission.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RuntimeResidentPhase {
    Active,
    PendingSpawn,
}

impl From<PublicationPhase> for RuntimeResidentPhase {
    fn from(phase: PublicationPhase) -> Self {
        match phase {
            PublicationPhase::Active => Self::Active,
            PublicationPhase::PendingSpawn => Self::PendingSpawn,
        }
    }
}

/// One move-only process candidate for the concrete scheduler resident store.
///
/// This type is an unavoidable L6/L7 ownership bridge. It is not a resident
/// wrapper: the scheduler consumes it into the real `ResidentBody`, which owns
/// the enclosed [`Process`] directly. Its private stamps are duplicated only
/// in the matching [`RuntimePidPublication`] capability.
#[doc(hidden)]
#[must_use = "dropping a runtime resident candidate publishes no process"]
pub struct RuntimeResidentCandidate {
    process: StoredProcess,
    directory: Arc<PidDirectory>,
    generation: DirectoryGeneration,
    phase: RuntimeResidentPhase,
    resident_home: usize,
    routed_home: Option<usize>,
    route_epoch: Option<RouteEpoch>,
    producer: Option<Arc<crate::inbox::InboxProducer>>,
}

impl RuntimeResidentCandidate {
    #[doc(hidden)]
    pub fn pid(&self) -> &Pid {
        &stored_process(&self.process).pid
    }

    #[doc(hidden)]
    pub fn directory_generation(&self) -> DirectoryGeneration {
        self.generation
    }

    #[doc(hidden)]
    pub fn phase(&self) -> RuntimeResidentPhase {
        self.phase
    }

    #[doc(hidden)]
    pub fn resident_home(&self) -> usize {
        self.resident_home
    }

    #[doc(hidden)]
    pub fn routed_home(&self) -> Option<usize> {
        self.routed_home
    }

    #[doc(hidden)]
    pub fn route_epoch(&self) -> Option<RouteEpoch> {
        self.route_epoch
    }

    #[doc(hidden)]
    pub fn priority(&self) -> ProcessPriority {
        stored_process(&self.process).flags.priority
    }

    #[doc(hidden)]
    pub fn has_pending_work_limits(&self) -> bool {
        !stored_process(&self.process)
            .pending_work_limits()
            .is_empty()
    }

    #[doc(hidden)]
    pub fn belongs_to_directory(&self, directory: &Arc<PidDirectory>) -> bool {
        Arc::ptr_eq(&self.directory, directory)
    }

    /// Preflight and configure one concrete BEAM child admission.
    ///
    /// The child half stays private in this candidate. The returned parent
    /// mutation has retained link capacity but changes no parent semantics
    /// until the scheduler has installed the concrete resident seat.
    #[doc(hidden)]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn prepare_beam_child(
        &mut self,
        parent: &mut Process,
        linked: bool,
    ) -> Result<PreparedSpawnParent, SpawnLimitError> {
        assert_eq!(
            self.phase,
            RuntimeResidentPhase::PendingSpawn,
            "a BEAM child uses one pending-spawn publication"
        );
        if linked {
            stored_process_mut(&mut self.process)
                .rare_mut()
                .links
                .try_reserve(1)
                .map_err(|_| SpawnLimitError)?;
        }
        let prepared = parent
            .prepare_spawn_parent(&stored_process(&self.process).pid, linked)
            .map_err(|_| SpawnLimitError)?;
        prepared.configure_child(stored_process_mut(&mut self.process));
        Ok(prepared)
    }

    /// Consume the real process only when paired with its exact publication.
    ///
    /// A workspace source guard restricts this layer-boundary operation to the
    /// concrete scheduler resident transaction.
    #[doc(hidden)]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn into_process(
        self,
        publication: &RuntimePidPublication,
    ) -> Result<Process, RuntimeAdmissionMismatch> {
        if publication.matches_candidate(&self) {
            Ok(self.process)
        } else {
            Err(RuntimeAdmissionMismatch)
        }
    }

    /// Consume the physical process seat only when paired with its publication.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn into_process_parts(
        self,
        publication: &RuntimePidPublication,
    ) -> Result<(Process, dreamvm_gc::ProcessHeap), RuntimeAdmissionMismatch> {
        if publication.matches_candidate(&self) {
            Ok(self.process.into_parts())
        } else {
            Err(RuntimeAdmissionMismatch)
        }
    }
}

/// Move-only final PID-directory publication for one concrete resident seat.
///
/// The capability remains armed when publication fails. This lets the L7
/// transaction undo its resident and attachment seats before this token drops
/// the private directory cell and restores `+P`.
#[doc(hidden)]
#[must_use = "dropping a runtime publication restores its private PID reservation"]
pub struct RuntimePidPublication {
    reservation: FreshPidReservation,
    directory: Arc<PidDirectory>,
    pid: Pid,
    generation: DirectoryGeneration,
    phase: RuntimeResidentPhase,
    resident_home: usize,
    routed_home: Option<usize>,
    route_epoch: Option<RouteEpoch>,
    producer: Option<Arc<crate::inbox::InboxProducer>>,
}

impl RuntimePidPublication {
    fn matches_candidate(&self, candidate: &RuntimeResidentCandidate) -> bool {
        let process_producer_matches = match &candidate.producer {
            None => true,
            Some(producer) => Arc::ptr_eq(
                producer,
                &stored_process(&candidate.process).inbox.producer(),
            ),
        };
        Arc::ptr_eq(&self.directory, &candidate.directory)
            && self.pid == stored_process(&candidate.process).pid
            && self.generation == candidate.generation
            && self.phase == candidate.phase
            && self.resident_home == candidate.resident_home
            && self.routed_home == candidate.routed_home
            && self.route_epoch == candidate.route_epoch
            && match (&self.producer, &candidate.producer) {
                (None, None) => true,
                (Some(left), Some(right)) => Arc::ptr_eq(left, right),
                _ => false,
            }
            && process_producer_matches
    }

    #[doc(hidden)]
    pub fn matches(
        &self,
        candidate: &RuntimeResidentCandidate,
        directory: &Arc<PidDirectory>,
        home: usize,
    ) -> bool {
        let route_shape_matches = match (self.routed_home, self.route_epoch, self.producer.as_ref())
        {
            (None, None, None) => true,
            (Some(routed), Some(_), Some(_)) => routed == self.resident_home,
            _ => false,
        };
        self.matches_candidate(candidate)
            && Arc::ptr_eq(&self.directory, directory)
            && self.resident_home == home
            && route_shape_matches
    }

    #[doc(hidden)]
    pub fn phase(&self) -> RuntimeResidentPhase {
        self.phase
    }

    /// Attempt the final directory publication.
    ///
    /// This is the sole source-guarded L6/L7 publication call. False leaves
    /// this token armed so concrete L7 rollback completes first.
    #[doc(hidden)]
    pub fn try_publish(&mut self) -> bool {
        self.reservation.try_publish()
    }

    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn corrupt_private_publication_for_test(&self) {
        self.directory
            .live_set()
            .set_arrival_control_raw(&self.pid, 0);
    }
}

#[doc(hidden)]
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub struct RuntimeAdmissionMismatch;

/// A fresh parentless process whose fallible publication work is complete.
///
/// This move-only token is the process-table half of direct BEAM admission. It
/// retains exclusive access to one exact table, the VM-wide `+P` reservation,
/// and one private generation-stamped directory cell. The process record stays
/// private and [`ProcessStatus::Created`] while the scheduler prepares its
/// execution task. Dropping the token returns the admission slot and publishes
/// no resident, live, route, or pending-work state.
///
/// [`Self::publish`] begins an operationally infallible tail: every map insert
/// has retained capacity and the directory cell is already reserved. It
/// deliberately returns no `Result`, so a caller cannot start publication and
/// then recover through a partially visible state.
#[doc(hidden)]
#[must_use = "dropping a reserved process returns admission and publishes nothing"]
pub struct ReservedProcess {
    process: StoredProcess,
    reservation: FreshPidReservation,
    directory: Arc<PidDirectory>,
    generation: DirectoryGeneration,
    resident_home: usize,
    routed_home: Option<usize>,
    route_epoch: Option<RouteEpoch>,
    producer: Option<Arc<crate::inbox::InboxProducer>>,
    publication_phase: PublicationPhase,
    table_seat_authority: Option<Arc<ProcessTableSeatAuthority>>,
}

impl ReservedProcess {
    /// The exact VM-domain pid owned by this still-private candidate.
    pub fn pid(&self) -> &Pid {
        &stored_process(&self.process).pid
    }

    /// Run one prepublication operation under this process's exact term scope.
    ///
    /// The higher-ranked callback prevents the scope or any owner borrow from
    /// escaping the still-private admission. This is the construction seam
    /// used to initialize resident execution holders before the process and
    /// task publish together.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn with_initial_term_scope<R>(
        &mut self,
        run: impl for<'scope> FnOnce(dreamvm_gc::ProcessTermScope<'scope>) -> R,
    ) -> R {
        self.process.heap.with_term_scope(run)
    }

    /// Configure an exact native child before its first shared publication.
    #[doc(hidden)]
    pub fn prepare_native_child(
        &mut self,
        tracker: Option<crate::PendingMessageTracker>,
        trap_exit: bool,
        native_type: &'static str,
    ) {
        let process = stored_process_mut(&mut self.process);
        process.flags.message_queue_data_off_heap = true;
        process.flags.trap_exit = trap_exit;
        if let Some(tracker) = tracker {
            process.install_pending_message_tracker(tracker);
        }
        process.initial_call = Some((
            AtomIndex::pack(erly_symbols::Atom::known("dreamvm_native"), 0, 0),
            AtomIndex::pack(erly_symbols::Atom::known(native_type), 0, 0),
            0,
        ));
    }

    /// Mark one still-private native fiber pending its owner activation.
    ///
    /// This retains the admission's `Created` status. The exact fiber
    /// attachment and resident are published together in `PendingSpawn`;
    /// owner activation selects `TrapWaiting` only after the caller has
    /// received the pending child.
    #[doc(hidden)]
    pub fn prepare_pending_native_fiber(&mut self) {
        let process = stored_process_mut(&mut self.process);
        process.flags.message_queue_data_off_heap = true;
        process.flags.is_fiber = true;
    }

    /// Mark one still-private interpreter admission as a BEAM fiber.
    #[doc(hidden)]
    pub fn prepare_beam_fiber(&mut self) {
        let process = stored_process_mut(&mut self.process);
        process.flags.message_queue_data_off_heap = true;
        process.flags.is_fiber = true;
    }

    /// Configure the embedded BEAM boot driver before its first publication.
    ///
    /// The optional values preserve boot's two graceful fallbacks: a fixed
    /// initial-call atom that could not be interned stays absent, and boot
    /// before the `user` server exists keeps the process's self group-leader
    /// fallback. Pinned residency keeps the driver on its initial scheduler,
    /// so no process-local placement flag is needed here.
    #[doc(hidden)]
    pub fn prepare_boot_driver(
        &mut self,
        initial_call: Option<(AtomIndex, AtomIndex)>,
        group_leader: Option<Pid>,
    ) {
        let process = stored_process_mut(&mut self.process);
        process.initial_call = initial_call.map(|(module, function)| (module, function, 2));
        process.group_leader = group_leader;
    }

    /// Exact private directory generation retained by this admission.
    #[doc(hidden)]
    #[must_use]
    pub fn directory_generation(&self) -> DirectoryGeneration {
        self.generation
    }

    /// Split an unbound reservation into the one concrete runtime admission.
    ///
    /// The returned candidate and publication carry matching private stamps.
    /// A reservation already bound to a standalone `ProcessTable` cannot cross
    /// this production boundary.
    #[doc(hidden)]
    pub fn into_runtime_admission(
        self,
    ) -> Result<(RuntimeResidentCandidate, RuntimePidPublication), RuntimeAdmissionMismatch> {
        if self.table_seat_authority.is_some() {
            return Err(RuntimeAdmissionMismatch);
        }
        let Self {
            process,
            reservation,
            directory,
            generation,
            resident_home,
            routed_home,
            route_epoch,
            producer,
            publication_phase,
            table_seat_authority: _,
        } = self;
        let pid = stored_process(&process).pid.clone();
        let phase = RuntimeResidentPhase::from(publication_phase);
        let candidate = RuntimeResidentCandidate {
            process,
            directory: Arc::clone(&directory),
            generation,
            phase,
            resident_home,
            routed_home,
            route_epoch,
            producer: producer.as_ref().map(Arc::clone),
        };
        let publication = RuntimePidPublication {
            reservation,
            directory,
            pid,
            generation,
            phase,
            resident_home,
            routed_home,
            route_epoch,
            producer,
        };
        Ok((candidate, publication))
    }

    fn bind_table_seat(&mut self, authority: Arc<ProcessTableSeatAuthority>) {
        assert!(
            self.table_seat_authority.replace(authority).is_none(),
            "one private process binds at most one standalone table seat"
        );
    }

    /// Seat and publish the prepared process after its execution owner is ready.
    ///
    /// This method has no fallible branch. The caller must finish every typed
    /// preparation before entering it.
    ///
    /// # Panics
    ///
    /// Panics if internal ownership was corrupted and the fresh pid already has
    /// a resident or pending-limit entry, carries a spawn intent, or stopped
    /// being private and `Created` while this token retained the exact table.
    pub fn publish(self, table: &mut ProcessTable) -> Pid {
        assert!(
            self.table_seat_authority
                .as_ref()
                .is_some_and(|authority| Arc::ptr_eq(authority, &table.table_seat_authority)),
            "a reserved process can publish only into its exact source table"
        );
        let key = table
            .packed_local_pid_key(self.pid())
            .expect("a reserved process belongs to its source table VM");
        assert!(
            table.processes.get_by_key(key).is_none(),
            "a freshly reserved pid cannot replace a resident process"
        );
        let Self {
            mut process,
            mut reservation,
            directory: _,
            generation: _,
            resident_home: _,
            routed_home: _,
            route_epoch: _,
            producer: _,
            publication_phase,
            table_seat_authority: _,
        } = self;
        // A standalone reservation stays `Created` and intent-free until it
        // publishes. Runtime Store admission owns any execution-specific
        // status transition.
        debug_assert_eq!(
            stored_process(&process).status,
            ProcessStatus::Created,
            "a reserved process publishes from its private Created status"
        );
        debug_assert!(
            stored_process(&process).spawn_intent.is_none(),
            "a reserved process carries no spawn intent before publication"
        );
        stored_process_mut(&mut process).status = match publication_phase {
            PublicationPhase::Active => ProcessStatus::Runnable,
            PublicationPhase::PendingSpawn => ProcessStatus::Created,
        };
        let pid = stored_process(&process).pid.clone();
        let tracks_pending_limits = !stored_process(&process).pending_work_limits().is_empty();
        let replaced = table.processes.insert(key, process);
        assert!(
            replaced.is_none(),
            "a freshly reserved pid cannot replace a resident process"
        );
        if tracks_pending_limits {
            let inserted = table.pending_work_limited_processes.insert(key);
            assert!(
                inserted,
                "a fresh direct process has no pending-limit entry"
            );
        }
        if !reservation.try_publish() {
            let _ = table.processes.remove_by_key(key);
            table.pending_work_limited_processes.remove(&key);
        }
        pid
    }
}

/// How the standalone reference process table reaches sibling inboxes.
///
/// A reference [`ProcessTable`] is per scheduler. A send or signal whose target
/// pid belongs to a different table cannot touch that table directly. The
/// outbox carries one [`Sender`] per scheduler plus a resolver from target pid
/// to home id. The sibling reference harness drains the signal under its own
/// mutable table authority. Production schedulers instead route into their
/// Store-backed owners.
///
/// A one-scheduler runtime installs no outbox. The resolver is held as a boxed
/// function so placement policy and layer-7 scheduler
/// identities stay out of this crate. The outbox speaks in flat home indices
/// (`0..senders.len()`), and the scheduler supplies the resolver and senders.
pub struct CrossSchedOutbox {
    /// This table's own home index (`0`-based). A target whose resolved home
    /// equals `home` is self-owned and stays on the local fast path.
    home: usize,
    /// One inbox sender per scheduler, indexed by home id. `senders[home]` is
    /// this scheduler's own inbox (never used by the routing fast path -- a
    /// self-owned target never enqueues).
    senders: Vec<CrossSchedSender>,
    /// Exact-route lane for staged-delivery wakes. This is installed with the
    /// shared PID route directory in production multi-scheduler sets. The raw
    /// lane above remains temporarily for scheduler coordination only.
    routed_senders: Option<Vec<RoutedCrossSchedSender>>,
    /// Static initial-placement override consulted after physical resident
    /// absence while the exact route directory remains authoritative.
    placement_home: Option<PlacementHomeResolver>,
    /// Resolve a target pid to its scheduler index.
    home_of: Box<dyn Fn(&Pid) -> usize + Send + Sync>,
    /// Wake the scheduler at the given home index after a signal is routed onto
    /// its inbox (multi-scheduler R6 wakeup). Type-erased so this layer holds no
    /// tokio dependency: the scheduler (L7) installs a closure that pokes the
    /// destination's `sched_inbox_notify`. `None` when no waker was installed
    /// (the R2 routing unit test, which polls the inbox directly), in which case
    /// the destination still drains within one bounded `park_for_io` interval.
    ///
    /// Without this poke a cross-scheduler send only became visible at the
    /// receiver's next bounded park expiry. The serving-IO chain (an acceptor
    /// handing a connection to a handler/supervisor process on a sibling) makes
    /// many such hops per request, so the per-hop park latency compounded into a
    /// stall under load (the multi-scheduler inbound-IO bug).
    wake_home: Option<Box<dyn Fn(usize) + Send + Sync>>,
    /// Per-source generations advanced whenever this table routes work to a
    /// sibling. This table owns the cell selected by `home`, so concurrent
    /// scheduler routes do not contend on one cache line. Quiescence fences
    /// snapshot every cell to detect causal work sent back to a scheduler that
    /// already reached the prior round.
    activity: Option<Arc<CrossSchedulerActivity>>,
    /// Caller-thread route counters, absent from ordinary builds.
    #[cfg(feature = "test-observability")]
    authority_observation: crate::authority_observation::RouteWakeCounters,
}

impl std::fmt::Debug for CrossSchedOutbox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CrossSchedOutbox")
            .field("home", &self.home)
            .field("siblings", &self.senders.len())
            .finish_non_exhaustive()
    }
}

impl CrossSchedOutbox {
    fn assert_detached_root_contract(&self) {
        let Self {
            home,
            senders,
            routed_senders,
            placement_home,
            home_of,
            wake_home,
            activity,
            #[cfg(feature = "test-observability")]
            authority_observation,
        } = self;
        let _: &usize = home;
        let _: &Vec<CrossSchedSender> = senders;
        let _: &Option<Vec<RoutedCrossSchedSender>> = routed_senders;
        let _: &Option<PlacementHomeResolver> = placement_home;
        let _: *const Box<dyn Fn(&Pid) -> usize + Send + Sync> = home_of;
        let _: &Option<Box<dyn Fn(usize) + Send + Sync>> = wake_home;
        let _: &Option<Arc<CrossSchedulerActivity>> = activity;
        #[cfg(feature = "test-observability")]
        let _: &crate::authority_observation::RouteWakeCounters = authority_observation;
        let _: fn(&CrossSchedSignal) = CrossSchedSignal::assert_detached_root_contract;
    }

    #[inline]
    fn record_activity(&self) {
        if let Some(activity) = &self.activity {
            activity.record(self.home);
        }
    }

    #[inline]
    fn record_delivery_stage(&self) {
        #[cfg(feature = "test-observability")]
        self.authority_observation.record_delivery_stage();
    }

    #[inline]
    fn post_routed_wake(&self, home: usize, route: ResolvedPidRoute) -> bool {
        let target = route.key().pid().clone();
        let routed = crate::RoutedPidSignal::new(route, CrossSchedSignal::Wake { target })
            .expect("a wake must retain its resolved route target");
        let posted = self.post_routed_signal(home, routed);
        #[cfg(feature = "test-observability")]
        if posted {
            self.authority_observation.record_exact_wake_post();
        }
        posted
    }

    #[inline]
    fn post_routed_signal(&self, home: usize, routed: crate::RoutedPidSignal) -> bool {
        let Some(senders) = &self.routed_senders else {
            return false;
        };
        let Some(sender) = senders.get(home) else {
            return false;
        };
        sender.send(routed);
        if let Some(wake) = &self.wake_home {
            wake(home);
        }
        true
    }

    fn staged_wake_home(&self, route: &ResolvedPidRoute) -> Option<usize> {
        self.placement_home
            .as_ref()
            .and_then(|resolve| resolve(route.key().pid()))
            .or_else(|| match route.state() {
                ResolvedPidRouteState::PendingSpawn { home }
                | ResolvedPidRouteState::Active { home } => Some(home),
                ResolvedPidRouteState::Moving { .. } => None,
            })
    }
}

impl ProcessState {
    /// Stage one process-alias signal after the resident store proved that the
    /// exact owner is not local to this scheduler.
    #[doc(hidden)]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn try_stage_nonresident_alias(
        &mut self,
        owner: Pid,
        alias: DreamRef,
        message: Term,
        token: MsgToken,
        priority: bool,
    ) -> bool {
        let Some(outbox) = self.cross_sched.as_ref() else {
            #[cfg(feature = "test-observability")]
            self.message_observation
                .record_alias_stage(AliasStageOutcome::DeadDrop);
            return false;
        };
        if outbox.routed_senders.is_none() {
            #[cfg(feature = "test-observability")]
            self.message_observation
                .record_alias_stage(AliasStageOutcome::DeadDrop);
            return false;
        }
        let Ok(route) = self.pid_directory.resolve_route(&owner) else {
            #[cfg(feature = "test-observability")]
            self.message_observation
                .record_alias_stage(AliasStageOutcome::DeadDrop);
            return false;
        };
        if matches!(route.state(), ResolvedPidRouteState::Moving { .. }) {
            #[cfg(feature = "test-observability")]
            self.message_observation
                .record_alias_stage(AliasStageOutcome::DeadDrop);
            return false;
        }
        let home = outbox
            .staged_wake_home(&route)
            .expect("an admitted alias route is not Moving");
        #[cfg(feature = "unsafe-arena")]
        let transient = message.copy_into(&mut dreamvm_term::Arena::off_heap());
        #[cfg(not(feature = "unsafe-arena"))]
        let transient = message;
        if dreamvm_resources::alias_trace::enabled() {
            dreamvm_resources::alias_trace::record_stage(
                &alias,
                u32::MAX,
                "absent",
                home as i64,
                "staged-producer",
            );
        }
        outbox.record_activity();
        if !route.producer().try_stage_signal(Signal::AliasMsg {
            alias,
            msg: transient,
            token,
            priority,
        }) {
            #[cfg(feature = "test-observability")]
            self.message_observation
                .record_alias_stage(AliasStageOutcome::DeadDrop);
            return false;
        }
        #[cfg(feature = "test-observability")]
        self.message_observation
            .record_alias_stage(AliasStageOutcome::Transfer);
        outbox.record_delivery_stage();
        assert!(
            outbox.post_routed_wake(home, route),
            "an admitted alias delivery lost its exact-route lane"
        );
        true
    }

    /// Route one signal only after the scheduler-local resident store proved an
    /// exact physical miss.
    ///
    /// This state-only half deliberately cannot inspect resident storage. The
    /// concrete scheduler callback owns the residency-first decision and calls
    /// this operation only for the absent branch.
    #[doc(hidden)]
    /// Resolve the scheduler that owns coordination for a local pid.
    ///
    /// A generation-stamped `PendingSpawn` or `Active` PID-directory row wins
    /// because admission publishes it before a BEAM child pid escapes. Static
    /// placement can follow at the spawn-intent drain tail. When no such live
    /// row exists, coordination falls back to the installed static/base
    /// placement policy so dead-pid protocols and bare routing compositions
    /// retain their prior behavior. The inactive moving precursor is excluded:
    /// fixed residency has no production consumer for its source/destination
    /// transition.
    ///
    /// This differs deliberately from [`Self::resolve_home`], which exposes
    /// placement policy alone so admission can decide whether to publish an
    /// override.
    #[doc(hidden)]
    pub fn coordination_owner_home(&self, pid: &Pid) -> Option<usize> {
        let outbox = self.cross_sched.as_ref()?;
        pid.local_parts(&self.identity_domain)?;
        match self.pid_directory.resolve_route(pid) {
            Ok(route) => match route.state() {
                ResolvedPidRouteState::PendingSpawn { home }
                | ResolvedPidRouteState::Active { home } => Some(home),
                ResolvedPidRouteState::Moving { .. } => None,
            },
            Err(PidMigrationError::NotLive | PidMigrationError::RoutesDisabled) => {
                Some((outbox.home_of)(pid))
            }
            Err(
                PidMigrationError::ForeignPid
                | PidMigrationError::MissingRoute
                | PidMigrationError::NotActive
                | PidMigrationError::StaleGeneration
                | PidMigrationError::StaleEpoch
                | PidMigrationError::StaleSource
                | PidMigrationError::StaleDestination
                | PidMigrationError::SameDestination
                | PidMigrationError::HomeOutOfRange
                | PidMigrationError::RouteEpochExhausted
                | PidMigrationError::CorruptState,
            ) => None,
        }
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn try_route_nonresident_cross_sched(&self, signal: CrossSchedSignal) -> bool {
        self.route_nonresident_cross_sched(signal).handled()
    }

    /// Stage one ready-link to the exact parent generation observed when a
    /// native child request was issued.
    ///
    /// The scheduler-local resident owner reserves the child's link-set seat
    /// before calling this state-only half. This method revalidates the pinned
    /// route, admits the reverse link through that generation's producer, and
    /// posts the matching routed wake. It returns the exact parent PID only
    /// after the sibling half is irrevocably admitted.
    #[doc(hidden)]
    pub fn stage_exact_ready_link(
        &self,
        child: &Pid,
        observed_parent: ResolvedPidRoute,
    ) -> Option<Pid> {
        let parent = observed_parent.key().pid().clone();
        if child == &parent
            || child.local_parts(&self.identity_domain).is_none()
            || parent.local_parts(&self.identity_domain).is_none()
        {
            return None;
        }
        let current_parent = match self.re_resolve_pid_route(&observed_parent) {
            crate::PidRouteRelation::Current => observed_parent,
            crate::PidRouteRelation::Superseded { current } => current,
            crate::PidRouteRelation::NotLive
            | crate::PidRouteRelation::StaleGeneration
            | crate::PidRouteRelation::StaleProducer
            | crate::PidRouteRelation::FutureEpoch
            | crate::PidRouteRelation::CorruptTransition
            | crate::PidRouteRelation::UnexpectedMoving => return None,
        };
        if !matches!(current_parent.state(), ResolvedPidRouteState::Active { .. }) {
            return None;
        }
        let outbox = self.cross_sched.as_ref()?;
        outbox.routed_senders.as_ref()?;
        let wake_home = outbox
            .staged_wake_home(&current_parent)
            .expect("an exact Active ready-link route has a wake home");
        if !current_parent
            .producer()
            .stage_relationship_signal(Signal::Link {
                from: child.clone(),
            })
        {
            return None;
        }
        outbox.record_activity();
        outbox.record_delivery_stage();
        assert!(
            outbox.post_routed_wake(wake_home, current_parent),
            "an admitted ready link lost its exact-route wake lane"
        );
        Some(parent)
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn route_nonresident_cross_sched(&self, signal: CrossSchedSignal) -> CrossSchedRouteOutcome {
        let Some(outbox) = &self.cross_sched else {
            return CrossSchedRouteOutcome::NotRouted;
        };
        let target = signal.target();
        if target.local_parts(&self.identity_domain).is_none() {
            return CrossSchedRouteOutcome::NotRouted;
        }
        if is_cross_sched_delivery(&signal) {
            outbox.record_activity();
            return self.deliver_nonresident_via_producer(outbox, &signal);
        }
        // Coordination acts on scheduler-owned process state, so it follows the
        // live directory row rather than static placement: a `PendingSpawn`
        // publishes its exact home before the override, and a sibling must
        // forward to that owner instead of answering against an absent local
        // record. A live row with no selected fixed owner is consumed
        // fail-closed rather than routed by placement.
        let Some(home) = self.coordination_owner_home(target) else {
            return CrossSchedRouteOutcome::HandledWithoutTransfer;
        };
        if home == outbox.home {
            return CrossSchedRouteOutcome::NotRouted;
        }
        outbox.record_activity();
        outbox.senders[home].send(signal);
        if let Some(wake) = &outbox.wake_home {
            wake(home);
        }
        CrossSchedRouteOutcome::TransferHandoff
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn deliver_nonresident_via_producer(
        &self,
        outbox: &CrossSchedOutbox,
        signal: &CrossSchedSignal,
    ) -> CrossSchedRouteOutcome {
        let target = signal.target().clone();
        if target.local_parts(&self.identity_domain).is_none() || outbox.routed_senders.is_none() {
            return CrossSchedRouteOutcome::NotRouted;
        }
        let route = match self.pid_directory.resolve_route(&target) {
            Ok(route) if !matches!(route.state(), ResolvedPidRouteState::Moving { .. }) => route,
            Ok(_) => return CrossSchedRouteOutcome::NotRouted,
            Err(PidMigrationError::NotLive) => {
                if let CrossSchedSignal::Monitor {
                    from,
                    mref,
                    target: watched,
                    registered_name,
                } = signal
                {
                    let object = match registered_name {
                        Some(name) => crate::MonitorObject::Name {
                            name: name.clone(),
                            node: AtomIndex::pack(self.local_node(), 0, 0),
                        },
                        None => crate::MonitorObject::Pid(watched.clone()),
                    };
                    return if self.deliver_nonresident_noproc_down(
                        outbox,
                        from.clone(),
                        mref.clone(),
                        object,
                    ) {
                        CrossSchedRouteOutcome::HandledWithoutTransfer
                    } else {
                        CrossSchedRouteOutcome::NotRouted
                    };
                }
                return CrossSchedRouteOutcome::NotRouted;
            }
            Err(_) => return CrossSchedRouteOutcome::NotRouted,
        };
        let producer = route.producer();
        match signal {
            CrossSchedSignal::Send {
                msg,
                token,
                priority,
                ..
            } => {
                if !producer.stage_detached_message_token(
                    msg.clone(),
                    MsgToken::from_staged(token.clone()),
                    *priority,
                ) {
                    return CrossSchedRouteOutcome::HandledWithoutTransfer;
                }
            }
            CrossSchedSignal::Exit {
                from,
                reason,
                link_exit,
                priority,
                ..
            } => {
                if !producer.stage_detached_signal(StagedSignal::exit_detached(
                    from.clone(),
                    reason.clone(),
                    *link_exit,
                    *priority,
                )) {
                    return CrossSchedRouteOutcome::HandledWithoutTransfer;
                }
            }
            CrossSchedSignal::Link { from, .. } => {
                if !producer.stage_relationship_signal(Signal::Link { from: from.clone() }) {
                    return CrossSchedRouteOutcome::NotRouted;
                }
            }
            CrossSchedSignal::Unlink { from, id, .. } => {
                if !producer.stage_relationship_signal(Signal::Unlink {
                    from: from.clone(),
                    id: *id,
                }) {
                    return CrossSchedRouteOutcome::NotRouted;
                }
            }
            CrossSchedSignal::UnlinkAck { from, id, .. } => {
                if !producer.stage_relationship_signal(Signal::UnlinkAck {
                    from: from.clone(),
                    id: *id,
                }) {
                    return CrossSchedRouteOutcome::NotRouted;
                }
            }
            CrossSchedSignal::Monitor {
                from,
                mref,
                registered_name,
                ..
            } => {
                if !producer.stage_relationship_signal(Signal::Monitor {
                    ref_id: mref.clone(),
                    by: from.clone(),
                    registered_name: registered_name.clone(),
                }) {
                    let object = match registered_name {
                        Some(name) => crate::MonitorObject::Name {
                            name: name.clone(),
                            node: AtomIndex::pack(self.local_node(), 0, 0),
                        },
                        None => crate::MonitorObject::Pid(target.clone()),
                    };
                    return if self.deliver_nonresident_noproc_down(
                        outbox,
                        from.clone(),
                        mref.clone(),
                        object,
                    ) {
                        CrossSchedRouteOutcome::HandledWithoutTransfer
                    } else {
                        CrossSchedRouteOutcome::NotRouted
                    };
                }
            }
            CrossSchedSignal::Demonitor { mref, .. } => {
                if !producer.stage_relationship_signal(Signal::Demonitor {
                    ref_id: mref.clone(),
                }) {
                    return CrossSchedRouteOutcome::NotRouted;
                }
            }
            CrossSchedSignal::MonitorDown {
                mref,
                object,
                reason,
                ..
            } => {
                if !producer.stage_detached_signal(StagedSignal::down_detached(
                    mref.clone(),
                    object.clone().into(),
                    reason.clone(),
                )) {
                    return CrossSchedRouteOutcome::HandledWithoutTransfer;
                }
            }
            CrossSchedSignal::GroupLeader { group_leader, .. } => {
                if !producer.try_stage_signal(Signal::SetGroupLeader {
                    new_leader: group_leader.clone(),
                }) {
                    return CrossSchedRouteOutcome::NotRouted;
                }
            }
            CrossSchedSignal::SystemTask {
                requester,
                request_id,
                task,
                ..
            } => {
                let kind = match task {
                    dreamvm_resources::CrossSchedSystemTask::GarbageCollect { major } => {
                        SystemTaskKind::GarbageCollect {
                            mode: if *major {
                                crate::GcRequest::Major
                            } else {
                                crate::GcRequest::Minor
                            },
                        }
                    }
                    dreamvm_resources::CrossSchedSystemTask::CheckProcessCode { module } => {
                        SystemTaskKind::CheckProcessCode {
                            module: module.clone(),
                        }
                    }
                };
                if !producer.stage_detached_signal(StagedSignal::system_task_detached(
                    request_id.clone(),
                    requester.clone(),
                    kind,
                )) {
                    return CrossSchedRouteOutcome::NotRouted;
                }
            }
            other => unreachable!("non-delivery signal staged into a producer: {other:?}"),
        }
        outbox.record_delivery_stage();
        #[cfg(feature = "fault-inject")]
        dreamvm_resources::fault_inject::point(
            dreamvm_resources::fault_inject::Point::AfterStageBeforeWake,
        );
        let wake_home = outbox
            .staged_wake_home(&route)
            .expect("an admitted delivery route is not Moving");
        assert!(
            outbox.post_routed_wake(wake_home, route),
            "an admitted delivery lost its exact-route lane"
        );
        CrossSchedRouteOutcome::TransferHandoff
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn deliver_nonresident_noproc_down(
        &self,
        outbox: &CrossSchedOutbox,
        watcher: Pid,
        mref: DreamRef,
        object: crate::MonitorObject,
    ) -> bool {
        if watcher.local_parts(&self.identity_domain).is_none() {
            return false;
        }
        let Ok(route) = self.pid_directory.resolve_route(&watcher) else {
            return false;
        };
        if matches!(route.state(), ResolvedPidRouteState::Moving { .. }) {
            return false;
        }
        let noproc = Term::atom_indexed(self.atom_table.intern("noproc").expect("atom table cap"));
        if !route.producer().try_stage_signal(Signal::Down {
            ref_id: mref,
            object,
            reason: noproc,
        }) {
            return false;
        }
        outbox.record_delivery_stage();
        let wake_home = outbox
            .staged_wake_home(&route)
            .expect("an admitted DOWN route is not Moving");
        assert!(
            outbox.post_routed_wake(wake_home, route),
            "an admitted noproc DOWN lost its exact-route lane"
        );
        true
    }

    /// Mint the resident-independent state's zero-root authorities.
    ///
    /// This performs no queue or timer traversal. The exhaustive destructure
    /// keeps every state field in one compile-time ownership classification;
    /// adding a field stops compilation until it is classified as detached,
    /// identity-only, or promoted into the mutable root schema.
    #[doc(hidden)]
    pub fn gc_root_authorities(&self) -> ProcessStateRootAuthorities {
        let Self {
            prepared_native_timers,
            pid_directory,
            identity_domain,
            atom_table,
            spawn_defaults,
            pending_work_defaults,
            pending_work_defaults_cache,
            os_signal_inbox,
            dist_port_suspends,
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            pending_dist_sends,
            pending_dist_monitors,
            pending_off_vm_remote_channel_monitors,
            established_off_vm_remote_channel_monitors,
            pending_off_vm_remote_channel_demonitors,
            pending_dist_name_monitor_binds,
            inbound_dist_name_monitors,
            pending_dist_demonitors,
            pending_dist_links,
            pending_dist_exits,
            pending_dist_link_exits,
            pending_dist_relationship_noprocs,
            pending_dist_unlinks,
            pending_dist_spawn_requests,
            pending_dist_spawn_links,
            pending_dist_spawn_monitors,
            dist_spawn_cleanup,
            pending_dist_spawn_req_replies,
            alias_table,
            name_registry,
            timers,
            export_lookup,
            trace_match_spec_validator,
            trace_code_barrier,
            native_spawner,
            resident_home,
            cross_sched,
            inbox_directory,
            receive_trace_hook,
            #[cfg(feature = "test-observability")]
            message_observation,
            #[cfg(feature = "term-heap-kernel-migration")]
            term_domain_lease,
            #[cfg(feature = "term-heap-kernel-migration")]
            _standalone_term_domain_owner,
            #[cfg(feature = "term-heap-kernel-migration")]
            _standalone_identity_runtime_owner,
        } = self;
        let _: &HashMap<DreamRef, PreparedNativeTimer> = prepared_native_timers;
        let _: &Arc<PidDirectory> = pid_directory;
        let _: &VmIdentityDomain = identity_domain;
        let _: &Arc<AtomTable> = atom_table;
        let _: &Arc<SpawnDefaultsStore> = spawn_defaults;
        let _: &Arc<PendingWorkDefaultsStore> = pending_work_defaults;
        let _: &Cell<PendingWorkDefaultsCache> = pending_work_defaults_cache;
        let _: &Arc<dreamvm_resources::os_signal_inbox::OsSignalInbox> = os_signal_inbox;
        let _: &PortRegistryMap<PidRegistrySet> = dist_port_suspends;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let _: &Vec<PendingDistSend> = pending_dist_sends;
        let _: &Vec<PendingDistMonitor> = pending_dist_monitors;
        let _: &Vec<PendingOffVmRemoteChannelMonitor> = pending_off_vm_remote_channel_monitors;
        let _: &HashMap<LocalRefIdentityKey, EstablishedOffVmRemoteChannelMonitor> =
            established_off_vm_remote_channel_monitors;
        let _: &Vec<PendingOffVmRemoteChannelDemonitor> = pending_off_vm_remote_channel_demonitors;
        let _: &Vec<PendingDistNameMonitorBind> = pending_dist_name_monitor_binds;
        let _: &SharedInboundDistNameMonitors = inbound_dist_name_monitors;
        let _: &Vec<PendingDistDemonitor> = pending_dist_demonitors;
        let _: &Vec<PendingDistLink> = pending_dist_links;
        let _: &Vec<PendingDistExit> = pending_dist_exits;
        let _: &Vec<PendingDistLinkExit> = pending_dist_link_exits;
        let _: &Vec<PendingDistRelationshipNoproc> = pending_dist_relationship_noprocs;
        let _: &Vec<PendingDistUnlink> = pending_dist_unlinks;
        let _: &Vec<PendingDistSpawnRequest> = pending_dist_spawn_requests;
        let _: &Vec<PendingDistSpawnLink> = pending_dist_spawn_links;
        let _: &Vec<PendingDistSpawnMonitor> = pending_dist_spawn_monitors;
        let _: &Arc<DistSpawnCleanupRegistry> = dist_spawn_cleanup;
        let _: &Vec<PendingDistSpawnReply> = pending_dist_spawn_req_replies;
        let _: &SharedAliasRegistry = alias_table;
        let _: &SharedNameRegistry = name_registry;
        let _: &TimerWheel = timers;
        let _: &Option<Arc<dyn ExportLookup>> = export_lookup;
        let _: &Option<TraceMatchSpecValidator> = trace_match_spec_validator;
        let _: &Option<TraceCodeBarrier> = trace_code_barrier;
        let _: &Option<Arc<dyn NativeSpawner>> = native_spawner;
        let _: &Option<usize> = resident_home;
        let _: &Option<CrossSchedOutbox> = cross_sched;
        let _: &Option<Arc<InboxDirectory>> = inbox_directory;
        let _: &Option<ReceiveTraceHook> = receive_trace_hook;
        #[cfg(feature = "test-observability")]
        let _: &MessageCounters = message_observation;
        #[cfg(feature = "term-heap-kernel-migration")]
        let _: &SchedulerTermLease = term_domain_lease;
        #[cfg(feature = "term-heap-kernel-migration")]
        let _: &Option<TermDomainOwner> = _standalone_term_domain_owner;
        #[cfg(feature = "term-heap-kernel-migration")]
        let _: &Option<VmIdentityRuntimeOwner> = _standalone_identity_runtime_owner;

        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let _: fn(&PendingDistSend) = PendingDistSend::assert_detached_root_contract;
        let _: fn(&PendingDistDemonitor) = PendingDistDemonitor::assert_detached_root_contract;
        let _: fn(&PendingDistMonitor) = PendingDistMonitor::assert_detached_root_contract;
        let _: fn(&PendingOffVmRemoteChannelMonitor) =
            PendingOffVmRemoteChannelMonitor::assert_detached_root_contract;
        let _: fn(&EstablishedOffVmRemoteChannelMonitor) =
            EstablishedOffVmRemoteChannelMonitor::assert_detached_root_contract;
        let _: fn(&PendingOffVmRemoteChannelDemonitor) =
            PendingOffVmRemoteChannelDemonitor::assert_detached_root_contract;
        let _: fn(&PendingDistNameMonitorBind) =
            PendingDistNameMonitorBind::assert_detached_root_contract;
        let _: fn(&PendingDistLink) = PendingDistLink::assert_detached_root_contract;
        let _: fn(&PendingDistExit) = PendingDistExit::assert_detached_root_contract;
        let _: fn(&PendingDistLinkExit) = PendingDistLinkExit::assert_detached_root_contract;
        let _: fn(&PendingDistRelationshipNoproc) =
            PendingDistRelationshipNoproc::assert_detached_root_contract;
        let _: fn(&PendingDistUnlink) = PendingDistUnlink::assert_detached_root_contract;
        let _: fn(&PendingDistSpawnRequest) =
            PendingDistSpawnRequest::assert_detached_root_contract;
        let _: fn(&PendingDistSpawnLink) = PendingDistSpawnLink::assert_detached_root_contract;
        let _: fn(&PendingDistSpawnMonitor) =
            PendingDistSpawnMonitor::assert_detached_root_contract;
        let _: fn(&PendingDistSpawnReply) = PendingDistSpawnReply::assert_detached_root_contract;
        let _: fn(&DistSpawnCleanupState) = DistSpawnCleanupState::assert_detached_root_contract;
        let _: fn(&DistSpawnReplyState) = DistSpawnReplyState::assert_detached_root_contract;
        let _: fn(&PreparedNativeTimer) = PreparedNativeTimer::assert_detached_root_contract;
        let _: fn(&PidDirectory) = PidDirectory::assert_detached_root_contract;
        let _: fn(&AtomTable) = AtomTable::assert_gc_field_contract;
        let _: fn(&SpawnDefaultsStore) = SpawnDefaultsStore::assert_gc_field_contract;
        let _: fn(&PendingWorkDefaultsStore) = PendingWorkDefaultsStore::assert_gc_field_contract;
        let _: fn(&PendingWorkDefaultsCache) = PendingWorkDefaultsCache::assert_gc_field_contract;
        let _: fn(&dreamvm_resources::os_signal_inbox::OsSignalInbox) =
            dreamvm_resources::os_signal_inbox::OsSignalInbox::assert_detached_root_contract;
        let _: fn(&PortRegistryMap<PidRegistrySet>) =
            PortRegistryMap::<PidRegistrySet>::assert_gc_storage_contract;
        let _: fn(&PidRegistrySet) = PidRegistrySet::assert_gc_field_contract;
        let _: fn(&DistSpawnCleanupRegistry) =
            DistSpawnCleanupRegistry::assert_detached_root_contract;
        let _: fn(&crate::alias_registry::AliasRegistry) =
            crate::alias_registry::AliasRegistry::assert_detached_root_contract;
        let _: fn(&crate::name_registry::NameRegistry) =
            crate::name_registry::NameRegistry::assert_gc_field_contract;
        let _: fn(&CrossSchedOutbox) = CrossSchedOutbox::assert_detached_root_contract;
        let _: fn(&InboxDirectory) = InboxDirectory::assert_detached_root_contract;
        #[cfg(feature = "test-observability")]
        let _: fn(&MessageCounters) = MessageCounters::assert_gc_field_contract;

        ProcessStateRootAuthorities {
            detached: ProcessStateDetachedRootAuthority { _private: () },
            outbound_distribution: OutboundDistributionRootAuthority { _private: () },
            timer_payloads: timers.gc_root_authority(),
        }
    }
}

impl ProcessTable {
    /// Create an empty process table with a local PID generator.
    ///
    /// `atom_table` is an `Arc<AtomTable>` shared with the `Scheduler` so
    /// atom indices interned by either party refer to the same underlying
    /// table and compare correctly.
    ///
    /// `export_lookup` is pre-populated with an `EmptyExportLookup` so bare
    /// test paths that never call [`Self::set_export_lookup`] still have a
    /// working registry to query (returning `false` for every non-builtin MFA,
    /// the same observable behaviour as the previous `None` sentinel).
    /// `Scheduler::new` overwrites the default with the live registry before
    /// any BEAM code runs.
    /// The OTP default for `+P` (`ERTS_DEFAULT_MAX_PROCESSES`).
    pub const DEFAULT_MAX_PROCESSES: u32 = crate::ProcessLimit::DEFAULT.get();

    /// Create an empty process table with one coherent local identity domain.
    pub fn new(atom_table: Arc<AtomTable>) -> Self {
        Self::new_with_defaults(
            atom_table,
            Arc::new(SpawnDefaultsStore::new()),
            Arc::new(PendingWorkDefaultsStore::new()),
        )
    }

    /// Create an empty table inside an established VM identity domain.
    #[doc(hidden)]
    pub fn new_in_domain(atom_table: Arc<AtomTable>, domain: VmIdentityDomain) -> Self {
        let pid_gen = Arc::new(PidGenerator::new());
        Self::with_arc_pid_gen_and_defaults_in_domain(
            pid_gen,
            atom_table,
            Arc::new(SpawnDefaultsStore::new()),
            Arc::new(PendingWorkDefaultsStore::new()),
            domain,
        )
    }

    /// Create an empty process table with an explicit VM-owned defaults store.
    pub fn new_with_spawn_defaults(
        atom_table: Arc<AtomTable>,
        spawn_defaults: Arc<SpawnDefaultsStore>,
    ) -> Self {
        Self::new_with_defaults(
            atom_table,
            spawn_defaults,
            Arc::new(PendingWorkDefaultsStore::new()),
        )
    }

    /// Create an empty table with both VM-owned default stores.
    pub fn new_with_defaults(
        atom_table: Arc<AtomTable>,
        spawn_defaults: Arc<SpawnDefaultsStore>,
        pending_work_defaults: Arc<PendingWorkDefaultsStore>,
    ) -> Self {
        Self::new_with_runtime_limits(
            atom_table,
            spawn_defaults,
            pending_work_defaults,
            crate::ProcessLimit::default(),
        )
    }

    /// Create an empty table with exact initial VM-wide runtime limits.
    #[doc(hidden)]
    pub fn new_with_runtime_limits(
        atom_table: Arc<AtomTable>,
        spawn_defaults: Arc<SpawnDefaultsStore>,
        pending_work_defaults: Arc<PendingWorkDefaultsStore>,
        process_limit: crate::ProcessLimit,
    ) -> Self {
        let pid_gen = Arc::new(PidGenerator::new());
        let domain = VmIdentityDomain::new();
        let pid_directory = PidDirectory::new(domain.clone(), pid_gen, process_limit.get());
        Self::with_pid_directory_and_defaults_in_domain(
            pid_directory,
            atom_table,
            spawn_defaults,
            pending_work_defaults,
            domain,
        )
    }

    /// Install the scheduler's ordinary receive-trace implementation.
    pub fn set_receive_trace_hook(&mut self, hook: ReceiveTraceHook) {
        self.receive_trace_hook = Some(hook);
    }

    /// Snapshot this table's message-path counters after its drive loop stops.
    ///
    /// The counters belong to this table's caller thread. Runtime owners merge
    /// sibling snapshots only after joining or otherwise stopping every table
    /// owner. A transfer handoff is producer admission, not delivery completion.
    #[cfg(feature = "test-observability")]
    pub fn message_observation(&self) -> MessageSnapshot {
        self.message_observation.snapshot()
    }

    /// Take and reset this stopped table's message-path counters.
    #[cfg(feature = "test-observability")]
    pub fn take_message_observation(&mut self) -> MessageSnapshot {
        self.message_observation.take()
    }

    /// Snapshot this stopped table's physical lookup and route-authority work.
    #[cfg(feature = "test-observability")]
    pub fn authority_observation(&self) -> crate::authority_observation::ProcessAuthoritySnapshot {
        let mut snapshot = self.processes.observation.snapshot();
        if let Some(outbox) = &self.cross_sched {
            snapshot.merge_from(outbox.authority_observation.snapshot());
        }
        snapshot
    }

    /// Take and reset this stopped table's physical authority counters.
    #[cfg(feature = "test-observability")]
    pub fn take_authority_observation(
        &mut self,
    ) -> crate::authority_observation::ProcessAuthoritySnapshot {
        let mut snapshot = self.processes.observation.take();
        if let Some(outbox) = &self.cross_sched {
            snapshot.merge_from(outbox.authority_observation.take());
        }
        snapshot
    }

    /// Snapshot the VM-shared source activity counters after all siblings stop.
    #[cfg(feature = "test-observability")]
    pub fn cross_scheduler_activity_observation(
        &self,
    ) -> Option<dreamvm_resources::cross_sched::CrossSchedulerActivitySnapshot> {
        self.cross_sched
            .as_ref()?
            .activity
            .as_ref()
            .map(|activity| activity.observation())
    }

    /// Take shared source activity counters after all siblings stop.
    #[cfg(feature = "test-observability")]
    pub fn take_cross_scheduler_activity_observation(
        &self,
    ) -> Option<dreamvm_resources::cross_sched::CrossSchedulerActivitySnapshot> {
        self.cross_sched
            .as_ref()?
            .activity
            .as_ref()
            .map(|activity| activity.take_observation())
    }

    /// Record one interpreter or JIT selective-receive candidate peek.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn record_selective_receive_scan(&mut self, found: bool) {
        self.message_observation
            .record_selective_receive_scan(found);
    }

    /// Record one message removed by interpreter or JIT selective receive.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn record_selective_receive_removal(&mut self) {
        self.message_observation.record_selective_receive_removal();
    }

    /// Notify the installed trace implementation that `msg` became visible in
    /// `target`'s mailbox. Delivery paths that fold signals directly into an
    /// inbox use this after releasing their process borrow.
    #[doc(hidden)]
    pub fn trace_message_enqueued(&mut self, target: &Pid, msg: &Term) {
        if let Some(prepared) = self.prepare_receive_trace(target) {
            // The resident table hit is the authority proof for this
            // source-erased delivery key.
            prepared.invoke(&mut crate::ResidentOps::bind(self, None), msg);
        }
    }

    pub(crate) fn prepare_receive_trace(
        &self,
        target: &Pid,
    ) -> Option<crate::resident_ops::PreparedReceiveTrace> {
        let hook = self.receive_trace_hook?;
        let target = self.get(target)?.pid.clone();
        Some(crate::resident_ops::PreparedReceiveTrace::new(hook, target))
    }

    /// Create a table with shared PID state inside an established VM domain.
    #[doc(hidden)]
    pub fn with_arc_pid_gen_in_domain(
        pid_gen: Arc<PidGenerator>,
        atom_table: Arc<AtomTable>,
        domain: VmIdentityDomain,
    ) -> Self {
        Self::with_arc_pid_gen_and_defaults_in_domain(
            pid_gen,
            atom_table,
            Arc::new(SpawnDefaultsStore::new()),
            Arc::new(PendingWorkDefaultsStore::new()),
            domain,
        )
    }

    /// Create a table inside an already-established VM identity domain.
    #[doc(hidden)]
    pub fn with_arc_pid_gen_and_defaults_in_domain(
        pid_gen: Arc<PidGenerator>,
        atom_table: Arc<AtomTable>,
        spawn_defaults: Arc<SpawnDefaultsStore>,
        pending_work_defaults: Arc<PendingWorkDefaultsStore>,
        identity_domain: VmIdentityDomain,
    ) -> Self {
        let pid_directory = PidDirectory::new(
            identity_domain.clone(),
            pid_gen,
            Self::DEFAULT_MAX_PROCESSES,
        );
        Self::with_pid_directory_and_defaults_in_domain(
            pid_directory,
            atom_table,
            spawn_defaults,
            pending_work_defaults,
            identity_domain,
        )
    }

    /// Create an empty sibling table under an existing VM PID-directory root.
    #[doc(hidden)]
    pub fn with_pid_directory_in_domain(
        pid_directory: Arc<PidDirectory>,
        atom_table: Arc<AtomTable>,
        identity_domain: VmIdentityDomain,
    ) -> Self {
        Self::with_pid_directory_and_defaults_in_domain(
            pid_directory,
            atom_table,
            Arc::new(SpawnDefaultsStore::new()),
            Arc::new(PendingWorkDefaultsStore::new()),
            identity_domain,
        )
    }

    /// Create a sibling table under an existing VM PID-directory root.
    #[doc(hidden)]
    pub fn with_pid_directory_and_defaults_in_domain(
        pid_directory: Arc<PidDirectory>,
        atom_table: Arc<AtomTable>,
        spawn_defaults: Arc<SpawnDefaultsStore>,
        pending_work_defaults: Arc<PendingWorkDefaultsStore>,
        identity_domain: VmIdentityDomain,
    ) -> Self {
        assert!(
            pid_directory.belongs_to_vm(&identity_domain),
            "a process table and PID directory must share one VM identity"
        );
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let state = ProcessState::with_pid_directory_and_defaults_in_domain(
            pid_directory,
            atom_table,
            spawn_defaults,
            pending_work_defaults,
            identity_domain,
        );
        #[cfg(feature = "term-heap-kernel-migration")]
        let state = {
            let identity_runtime_owner = VmIdentityRuntimeOwner::new(identity_domain.clone());
            let (term_domain_owner, term_domain_lease) = identity_runtime_owner
                .claim_term_domain_owner()
                .expect("a standalone process table claims one fresh term domain");
            ProcessState::with_pid_directory_and_term_domain(
                pid_directory,
                atom_table,
                spawn_defaults,
                pending_work_defaults,
                identity_domain,
                term_domain_lease,
                Some(term_domain_owner),
                Some(identity_runtime_owner),
            )
        };
        Self {
            processes: LocalPidMap::new(),
            pending_work_limited_processes: HashSet::new(),
            table_seat_authority: Arc::new(ProcessTableSeatAuthority),
            pending_wakeups: Vec::new(),
            pending_fiber_apply_cancels: Vec::new(),
            pending_work: PendingWorkIndex::default(),
            monitor_tags: HashMap::new(),
            pending_self_gc: false,
            pending_self_system_task: false,
            pending_self_signal_drain: false,
            state,
        }
    }

    /// Set the maximum process count (from `+P` / `configure_vm_flags`).
    ///
    /// Must be called before the first `try_spawn`; changing it after processes
    /// exist is safe but the limit takes effect on the next spawn attempt.
    pub fn set_max_processes(&self, limit: u32) {
        let _ = self.pid_directory.set_limit(limit);
    }

    /// The configured process limit.
    pub fn max_processes(&self) -> u32 {
        self.pid_directory.limit()
    }

    /// Current VM-wide `+P` admission count for fault-injection assertions.
    ///
    /// This is not a process-discovery API. It exists only in fault-injection
    /// builds so scheduler transaction tests can prove an abandoned private
    /// candidate returns exactly the slot it reserved.
    #[cfg(feature = "fault-inject")]
    #[doc(hidden)]
    pub fn fault_inject_admitted_process_count(&self) -> u32 {
        self.pid_directory.admitted_count()
    }

    /// Return this VM's exact joined PID-directory root.
    #[doc(hidden)]
    pub fn pid_directory_handle(&self) -> Arc<PidDirectory> {
        Arc::clone(&self.pid_directory)
    }

    /// Re-resolve an exact route observation through this table's VM directory.
    #[doc(hidden)]
    #[must_use]
    pub fn re_resolve_pid_route(&self, route: &ResolvedPidRoute) -> crate::PidRouteRelation {
        self.pid_directory.re_resolve_route(route)
    }

    /// Return the VM identity shared by this table's runtime siblings.
    #[doc(hidden)]
    #[must_use]
    pub fn identity_domain(&self) -> &VmIdentityDomain {
        &self.identity_domain
    }

    /// Capture the narrow identity and name-registry services for this VM.
    ///
    /// Runtime assembly calls this once after sibling tables have joined the
    /// canonical node-global registry, then roots the returned handle beside
    /// the process table. Per-slot contexts borrow that rooted handle rather
    /// than cloning shared handles on every dispatch.
    #[doc(hidden)]
    #[must_use]
    pub fn process_services(&self) -> ProcessServices {
        ProcessServices::new(
            self.identity_domain.clone(),
            Arc::clone(&self.name_registry),
        )
    }

    /// Return the provenance-bearing PID stored for a resident process.
    ///
    /// Source-erased visible fields are not accepted as lookup authority. The
    /// supplied wrapper must already belong to this VM identity domain.
    #[doc(hidden)]
    pub fn resident_pid(&self, pid: &Pid) -> Option<Pid> {
        self.get(pid).map(|process| process.pid.clone())
    }

    /// Recover a resident wrapper from a typed key minted by this process
    /// table. The key carries the validation proof; raw canonical IDs never
    /// cross this seam.
    #[doc(hidden)]
    pub fn resident_pid_by_local_key(&self, key: &LocalPidKey) -> Option<Pid> {
        let packed = key.packed_for(&self.identity_domain)?;
        self.processes
            .get_by_key(packed)
            .map(|process| process.pid.clone())
    }

    /// Mint an ordinary reference in this table's VM identity domain.
    #[doc(hidden)]
    pub fn mint_ref(&self) -> DreamRef {
        process_services::mint_ref(&self.identity_domain)
    }

    /// Mint a magic-marked reference in this table's VM identity domain.
    #[doc(hidden)]
    pub fn mint_magic_ref(&self) -> DreamRef {
        process_services::mint_magic_ref(&self.identity_domain)
    }

    /// Return the VM identity retained by Rustler local-pid handles.
    ///
    /// Compatibility vocabulary over [`Self::identity_domain`]. Runtime
    /// assembly should use the canonical accessor.
    #[doc(hidden)]
    #[must_use]
    pub fn local_pid_domain(&self) -> LocalPidDomain {
        process_services::local_pid_domain(&self.identity_domain)
    }

    /// Install the per-Scheduler export-lookup hook. Called by
    /// `Scheduler::new` after constructing the table; the BIF body
    /// `bif_function_exported/3` reads through this Arc when the
    /// native-BIF + builtin checks miss.
    pub fn set_export_lookup(&mut self, lookup: Arc<dyn ExportLookup>) {
        self.export_lookup = Some(lookup);
    }

    /// The installed export-lookup hook, if any.
    pub fn export_lookup(&self) -> Option<&Arc<dyn ExportLookup>> {
        self.export_lookup.as_ref()
    }

    /// Install this scheduler's native child-spawn seam (the reachability
    /// unblock). The layer-7 scheduler delegates here from its capability
    /// installer; higher runtime layers do not receive this storage surface.
    ///
    /// Per-table (not a process-wide static) for the same reason the export hook
    /// is: the `SpawnChildRequest` sender belongs to ONE scheduler, and a BIF
    /// must push to the scheduler it is running on. It also keeps two VMs in one
    /// test process from spawning into each other.
    #[doc(hidden)]
    pub fn set_native_spawner(&mut self, spawner: Arc<dyn NativeSpawner>) {
        self.native_spawner = Some(spawner);
    }

    /// The installed native child-spawn seam, if any. `None` on a node that
    /// hosts no native processes.
    pub fn native_spawner(&self) -> Option<&Arc<dyn NativeSpawner>> {
        self.native_spawner.as_ref()
    }

    /// Drain pending signal wakeups accumulated by BIF shims.
    ///
    /// Called by `dreamvm-interp` after each process-BIF dispatch to merge
    /// shim-produced wakeups into `ProcessBifCtx::signal_wakeups`.
    pub fn take_pending_wakeups(&mut self) -> Vec<Pid> {
        std::mem::take(&mut self.pending_wakeups)
    }

    /// Drain transient apply runners abandoned by fibers that exited.
    pub fn take_pending_fiber_apply_cancels(&mut self) -> Vec<Pid> {
        std::mem::take(&mut self.pending_fiber_apply_cancels)
    }

    /// Install the VM-owned OS-signal state used by this table shard.
    pub fn set_os_signal_inbox(
        &mut self,
        inbox: Arc<dreamvm_resources::os_signal_inbox::OsSignalInbox>,
    ) {
        self.os_signal_inbox = inbox;
    }

    /// Record a native process's `Env::trap_signal` subscription.
    pub fn subscribe_signal(&mut self, pid: Pid, sig_name: &str) {
        self.os_signal_inbox.subscribe(pid, sig_name);
    }

    /// Whether the scheduler has OS-signal watchers to arm. A `true` result
    /// keeps the ordinary slot boundary active so the arm is serviced.
    pub fn has_pending_signal_arms(&self) -> bool {
        self.os_signal_inbox.has_pending_arms()
    }

    /// Take the pending signal-arm requests (the scheduler arms each watcher).
    pub fn take_pending_signal_arms(&mut self) -> Vec<String> {
        self.os_signal_inbox.take_pending_arms()
    }

    /// The native pids subscribed to `sig_name`, for the signal drain
    /// fan-out. Empty when no native process trapped the signal.
    pub fn signal_subscribers_for(&self, sig_name: &str) -> Vec<Pid> {
        self.os_signal_inbox.subscribers_for(sig_name)
    }

    /// Drop `pid` from `sig_name`'s subscriber list after a failed delivery (a
    /// dead subscriber).
    pub fn prune_signal_subscriber(&mut self, sig_name: &str, pid: &Pid) {
        self.os_signal_inbox.prune_subscriber(sig_name, pid);
    }

    /// Return a drained wakeups buffer to `pending_wakeups` so its heap
    /// allocation is reused next slot, instead of reallocating from zero on
    /// every non-empty slot (the steady state under message/signal traffic:
    /// [`Self::take_pending_wakeups`] hands the buffer away and leaves the field
    /// empty with no capacity).
    ///
    /// `buf` must already be drained (the caller consumed the entries via
    /// `drain`). If the field accumulated fresh wakeups while the caller was
    /// processing the drained ones, those are kept and `buf` is dropped instead
    /// -- so no wakeup is ever lost or reordered.
    pub fn restore_wakeups_buffer(&mut self, buf: Vec<Pid>) {
        debug_assert!(buf.is_empty(), "restore expects an already-drained buffer");
        if self.pending_wakeups.is_empty() {
            self.pending_wakeups = buf;
        }
    }

    /// Consume the one-shot self-GC request flag set by an explicit
    /// `erlang:garbage_collect/0` or `erts_internal:garbage_collect/1` BIF
    /// during this slot.
    ///
    /// Returns `true` exactly once per request and clears the flag. The
    /// interpreter calls this after each instruction; on `true` it yields the
    /// slot immediately so the slot-boundary GC collects with the caller's
    /// live frame intact (see [`ProcessTable::pending_self_gc`]).
    pub fn take_pending_self_gc(&mut self) -> bool {
        std::mem::replace(&mut self.pending_self_gc, false)
    }

    /// Consume the system-task immediate-yield request.
    pub fn take_pending_self_system_task(&mut self) -> bool {
        std::mem::replace(&mut self.pending_self_system_task, false)
    }

    /// Consume the one-shot "drain my own signal queue now" request armed by
    /// `do_exit_2` for a self-targeted `exit(self(), Reason)`.
    ///
    /// Returns `true` exactly once per request and clears the flag. The
    /// interpreter calls this after each instruction; on `true` it drains the
    /// running process's signals immediately so a self-exit takes effect
    /// before the following opcode runs (see
    /// [`ProcessTable::pending_self_signal_drain`]).
    pub fn take_pending_self_signal_drain(&mut self) -> bool {
        std::mem::replace(&mut self.pending_self_signal_drain, false)
    }

    /// Drop every scheduler-owned outbound artifact from the old distribution
    /// incarnation.
    ///
    /// The dynamic owner first gives the old node coordinator one final chance
    /// to flush ordinary work. It calls this only after task and worker ingress
    /// is fenced and peers have been reported down, so anything still present
    /// cannot be delivered and must never become input to a later same-name
    /// incarnation.
    #[doc(hidden)]
    pub fn clear_pending_distribution_incarnation(&mut self) {
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        self.pending_dist_sends.clear();
        self.pending_dist_monitors.clear();
        self.pending_off_vm_remote_channel_monitors.clear();
        self.established_off_vm_remote_channel_monitors.clear();
        self.pending_off_vm_remote_channel_demonitors.clear();
        self.pending_dist_name_monitor_binds.clear();
        self.inbound_dist_name_monitors
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
        self.pending_dist_demonitors.clear();
        self.pending_dist_links.clear();
        self.pending_dist_exits.clear();
        self.pending_dist_link_exits.clear();
        self.pending_dist_relationship_noprocs.clear();
        self.pending_dist_unlinks.clear();
        self.pending_dist_spawn_requests.clear();
        self.pending_dist_spawn_links.clear();
        self.pending_dist_spawn_monitors.clear();
        self.dist_spawn_cleanup.clear_incarnation();
        self.pending_dist_spawn_req_replies.clear();
    }

    /// Compose this table's zero-root proof with its state authorities.
    ///
    /// The table destructure intentionally stops at the nested state field.
    /// [`ProcessState::gc_root_authorities`] owns that field classification, so
    /// neither owner can silently cover the other's future fields.
    #[doc(hidden)]
    pub fn gc_root_authorities(&self) -> ProcessTableRootAuthorities {
        let Self {
            processes,
            pending_work_limited_processes,
            table_seat_authority,
            pending_wakeups,
            pending_fiber_apply_cancels,
            pending_work,
            monitor_tags,
            pending_self_gc,
            pending_self_system_task,
            pending_self_signal_drain,
            state,
        } = self;
        let _: &LocalPidMap = processes;
        let _: &HashSet<PackedLocalPidKey> = pending_work_limited_processes;
        let _: &Arc<ProcessTableSeatAuthority> = table_seat_authority;
        let _: &Vec<Pid> = pending_wakeups;
        let _: &Vec<Pid> = pending_fiber_apply_cancels;
        let _: &PendingWorkIndex = pending_work;
        let _: &bool = pending_self_gc;
        let _: &bool = pending_self_system_task;
        let _: &bool = pending_self_signal_drain;
        let _: &HashMap<DreamRef, dreamvm_term::OffHeapTerm> = monitor_tags;
        let _: &ProcessState = state;

        let _: fn(&LocalPidMap) = LocalPidMap::assert_gc_field_contract;
        let _: fn(&PackedLocalPidKey) = PackedLocalPidKey::assert_gc_field_contract;
        let _: fn(&PendingWorkIndex) = PendingWorkIndex::assert_gc_field_contract;

        ProcessTableRootAuthorities {
            detached: ProcessTableDetachedRootAuthority { _private: () },
            state: state.gc_root_authorities(),
        }
    }

    /// Queue one off-VM channel monitor for distribution establishment.
    pub fn queue_off_vm_remote_channel_monitor(
        &mut self,
        monitor: PendingOffVmRemoteChannelMonitor,
    ) {
        self.pending_off_vm_remote_channel_monitors.push(monitor);
    }

    fn cancel_pending_off_vm_remote_channel_monitor(&mut self, ref_: &DreamRef) -> bool {
        let before = self.pending_off_vm_remote_channel_monitors.len();
        self.pending_off_vm_remote_channel_monitors
            .retain(|monitor| &monitor.ref_ != ref_);
        self.pending_off_vm_remote_channel_monitors.len() != before
    }

    /// Remember which process an inbound registered-name monitor selected and
    /// queue the corresponding connection-table bind.
    pub fn bind_inbound_dist_name_monitor(
        &mut self,
        peer_node: NodeName,
        ref_: DreamRef,
        target: Pid,
    ) {
        self.inbound_dist_name_monitors
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert((peer_node.clone(), ref_.clone()), target.clone());
        self.pending_dist_name_monitor_binds
            .push(PendingDistNameMonitorBind {
                peer_node,
                ref_,
                target,
            });
    }

    /// Remember which process an inbound registered-name monitor selected.
    ///
    /// Compatibility routing uses this form because its caller owns the peer
    /// connection and can bind the connection table directly. Scheduler-side
    /// routing uses [`Self::bind_inbound_dist_name_monitor`] to queue that
    /// second step for the daemon.
    pub fn remember_inbound_dist_name_monitor(
        &mut self,
        peer_node: NodeName,
        ref_: DreamRef,
        target: Pid,
    ) {
        self.inbound_dist_name_monitors
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert((peer_node, ref_), target);
    }

    /// Snapshot resident process links whose remote half belongs to `node`.
    ///
    /// A distributed-spawn reply installs its process-owned link before the
    /// daemon can bind the connection record. A same-cycle nodedown therefore
    /// uses this snapshot as a backstop so that confirmed links still receive
    /// `noconnection` even when the connection snapshot was taken first.
    pub fn remote_link_pairs(&self, node: &str) -> Vec<(Pid, Pid)> {
        let mut pairs = Vec::new();
        for (local, process) in self.processes.iter() {
            let Some(rare) = process.rare_opt() else {
                continue;
            };
            for remote in rare.links.sorted_values() {
                if remote.to_erly().node().as_str() == node {
                    pairs.push((local.clone(), remote));
                }
            }
        }
        pairs
    }

    /// Record one pending distributed-spawn reply on its requesting process.
    ///
    /// Process teardown transfers any sent link/monitor cleanup into the
    /// VM-shared cold registry. Returns
    /// `false` when the requester is no longer resident.
    pub fn record_dist_spawn_reply_state(
        &mut self,
        requester: &Pid,
        request_ref: DreamRef,
        state: DistSpawnReplyState,
    ) -> bool {
        let Some(process) = self.get_mut(requester) else {
            return false;
        };
        process
            .rare_mut()
            .dist_spawn_reply_state
            .insert(request_ref, state);
        true
    }

    /// Consume one requesting process's pending distributed-spawn reply state.
    pub fn take_dist_spawn_reply_state(
        &mut self,
        requester: &Pid,
        request_ref: &DreamRef,
    ) -> Option<DistSpawnReplyState> {
        self.get_mut(requester)?
            .rare_opt_mut()?
            .dist_spawn_reply_state
            .remove(request_ref)
    }

    /// Whether the requester still owns pending reply state for this ref.
    #[must_use]
    pub fn has_dist_spawn_reply_state(&self, requester: &Pid, request_ref: &DreamRef) -> bool {
        self.get(requester)
            .and_then(Process::rare_opt)
            .is_some_and(|rare| rare.dist_spawn_reply_state.contains_key(request_ref))
    }

    /// Install the VM-shared late-spawn cleanup registry on a scheduler table.
    pub fn install_dist_spawn_cleanup_registry(&mut self, registry: Arc<DistSpawnCleanupRegistry>) {
        self.dist_spawn_cleanup = registry;
    }

    /// Share this table's VM-wide late-spawn cleanup registry with a sibling.
    #[doc(hidden)]
    #[must_use]
    pub fn dist_spawn_cleanup_registry(&self) -> Arc<DistSpawnCleanupRegistry> {
        Arc::clone(&self.dist_spawn_cleanup)
    }

    /// Set how many scheduler homes must apply node-down before quarantine ends.
    #[doc(hidden)]
    pub fn set_dist_spawn_cleanup_scheduler_shards(&self, scheduler_shards: usize) {
        assert!(scheduler_shards > 0, "a VM must have a scheduler home");
        let mut registry = self
            .dist_spawn_cleanup
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(
            registry.entries.is_empty()
                && registry.quarantined_peers.is_empty()
                && registry.pending_quarantines.is_empty(),
            "distributed-spawn cleanup topology must be configured before use"
        );
        registry.scheduler_shards = scheduler_shards;
    }

    /// Replace the empty cleanup registry with one using `limit`.
    ///
    /// Runtime assembly calls this before scheduler siblings are wired or BEAM
    /// work begins. Reconfiguring a live registry would split ownership, so it
    /// is an assembly-time operation rather than a mutable runtime policy.
    #[doc(hidden)]
    pub fn set_dist_spawn_cleanup_limit(&mut self, limit: DistributedSpawnCleanupLimit) {
        let registry = self
            .dist_spawn_cleanup
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(
            registry.entries.is_empty()
                && registry.quarantined_peers.is_empty()
                && registry.pending_quarantines.is_empty(),
            "distributed-spawn cleanup limit must be configured before use"
        );
        drop(registry);
        self.dist_spawn_cleanup = Arc::new(DistSpawnCleanupRegistry::new(limit));
    }

    /// Return the configured VM-wide late-spawn cleanup budget.
    #[must_use]
    pub fn dist_spawn_cleanup_limit(&self) -> DistributedSpawnCleanupLimit {
        self.dist_spawn_cleanup.limit()
    }

    /// Apply one initiator-side distributed-spawn reply.
    ///
    /// See [`crate::ResidentOwner::apply_dist_spawn_reply`], which owns the
    /// body and documents its arms.
    ///
    /// # Panics
    ///
    /// Never in practice; the seam's documentation carries the two invariants.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn apply_dist_spawn_reply(&mut self, reply: DistSpawnReplyInput) -> DistSpawnReplyOutcome {
        // The body lives on the owner seam, so both physical owners run it.
        crate::ResidentOwner::apply_dist_spawn_reply(self, reply)
    }

    /// Retire cleanup owned by a connection that went down before replying.
    pub fn drop_dist_spawn_cleanup_for_node(&self, node: &NodeName) {
        let scheduler_home = self.scheduler_home().unwrap_or(0);
        let mut registry = self
            .dist_spawn_cleanup
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        registry.entries.retain(|_, state| &state.peer_node != node);
        if let Some(homes) = registry.quarantined_peers.get_mut(node) {
            homes.insert(scheduler_home);
        }
        release_completed_dist_spawn_quarantines(&mut registry);
    }

    /// Claim a pending quarantine for one direct connection driver.
    #[must_use]
    pub fn take_dist_spawn_cleanup_quarantine(&self, node: &NodeName) -> bool {
        self.dist_spawn_cleanup
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pending_quarantines
            .remove(node)
    }

    /// Number of retained cleanup records (tests and diagnostics).
    #[must_use]
    pub fn dist_spawn_cleanup_len(&self) -> usize {
        self.dist_spawn_cleanup
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entries
            .len()
    }

    /// Resolve every live request pending on a disconnected peer as
    /// `{Tag, Ref, error, noconnection}` and retire its reply state.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn resolve_dist_spawn_nodedown(&mut self, node: &NodeName) {
        self.pending_dist_spawn_requests
            .retain(|request| &request.target_node != node);
        let mut pending = Vec::new();
        for (_, process) in self.processes.iter() {
            let Some(rare) = process.rare_opt() else {
                continue;
            };
            for (request_ref, state) in rare.dist_spawn_reply_state.iter() {
                if &state.peer_node == node {
                    pending.push((process.pid.clone(), request_ref.clone()));
                }
            }
        }
        let reply_atoms = self
            .atom_table
            .intern("error")
            .and_then(|error| {
                self.atom_table
                    .intern("noconnection")
                    .map(|noconnection| (error, noconnection))
            })
            .ok();
        for (requester, request_ref) in pending {
            let Some(state) = self.take_dist_spawn_reply_state(&requester, &request_ref) else {
                continue;
            };
            if state.no_emsg {
                continue;
            }
            let Some((error, noconnection)) = reply_atoms.as_ref() else {
                // Resource exhaustion may prevent constructing the local error
                // message, but the dead connection can never reply. Retire the
                // request state unconditionally so later process exit cannot
                // recreate relationship cleanup for an already-applied node-down.
                continue;
            };
            let message = Term::tuple(vec![
                state.reply_tag.into_term(),
                Term::reference(request_ref),
                Term::atom_indexed(error.clone()),
                Term::atom_indexed(noconnection.clone()),
            ]);
            if self.deliver_external(&requester, message) {
                self.pending_wakeups.push(requester);
            }
        }
    }

    /// Whether retained post-requester cleanup exists (tests/diagnostics).
    #[must_use]
    pub fn has_dist_spawn_cleanup(&self, requester: &Pid, request_ref: &DreamRef) -> bool {
        if requester.local_parts(&self.identity_domain).is_none()
            || request_ref.local_parts(&self.identity_domain).is_none()
        {
            return false;
        }
        let Some(pid_key) = requester.exact_local_identity_key() else {
            return false;
        };
        let Some(ref_key) = request_ref.exact_local_identity_key() else {
            return false;
        };
        self.dist_spawn_cleanup
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entries
            .contains_key(&(pid_key, ref_key))
    }

    /// The atom name a pid is registered under, if any.
    ///
    /// Returns `None` for unregistered pids. Used by diagnostic traces
    /// (the `exit_to` family at `DREAM_LOG=dreamvm_*::exit_to=trace`)
    /// that want to surface a human-readable label for a target process.
    pub fn registered_name(&self, pid: &Pid) -> Option<erly_symbols::Atom> {
        process_services::registered_name(&self.identity_domain, &self.name_registry, pid)
    }

    /// The shared `AtomTable` this table was constructed with.
    ///
    /// `bif_send` consults it to map the local node's atom name into an
    /// `AtomIndex` for the `{Name, Node}` send-target form. Other call
    /// sites already hold their own `Arc<AtomTable>`; call-scoped resident
    /// operations project this shared reference without exposing the table.
    pub fn atom_table(&self) -> &AtomTable {
        &self.atom_table
    }

    /// Clone the shared atom table for work that can outlive a scheduler slot.
    #[must_use]
    pub fn arc_atom_table(&self) -> Arc<AtomTable> {
        Arc::clone(&self.atom_table)
    }

    /// The VM-owned defaults used by subsequent spawns on this table.
    pub fn spawn_defaults(&self) -> &SpawnDefaultsStore {
        &self.spawn_defaults
    }

    /// The VM-owned defaults used to resolve effective pending-work limits.
    pub fn pending_work_defaults(&self) -> &PendingWorkDefaultsStore {
        &self.pending_work_defaults
    }

    /// Clone the store shared by sibling process tables in this VM.
    #[must_use]
    pub fn pending_work_defaults_store(&self) -> Arc<PendingWorkDefaultsStore> {
        Arc::clone(&self.pending_work_defaults)
    }

    /// Resolve one resident process's effective pending-work limits.
    #[must_use]
    pub fn effective_pending_work_limits(&self, pid: &Pid) -> Option<PendingWorkLimits> {
        let process = self.get(pid)?;
        Some(
            self.pending_work_defaults
                .effective(process.pending_work_limits()),
        )
    }

    /// Resolve one effective finite pending-work limit for a local process.
    ///
    /// The scheduler calls this for a pid it is already driving. The common
    /// inherit-only path reads the shared defaults and checks the small
    /// constrained-process key set without probing the process map. A process
    /// lookup is needed only when this pid actually carries local constraints.
    #[must_use]
    pub fn effective_pending_work_limit(
        &self,
        pid: &Pid,
        kind: PendingWorkKind,
    ) -> Option<PendingWorkLimit> {
        let defaults = self
            .pending_work_defaults
            .get_cached(&self.pending_work_defaults_cache);
        let inherited = match kind {
            PendingWorkKind::PendingMessages => defaults.pending_messages(),
            PendingWorkKind::PendingSignals => defaults.pending_signals(),
        };
        if self.pending_work_limited_processes.is_empty() {
            return inherited;
        }

        let key = self.packed_local_pid_key(pid)?;
        if !self.pending_work_limited_processes.contains(&key) {
            return inherited;
        }

        let process = self.processes.get_by_key(key)?;
        let effective = defaults.tightened_with(process.pending_work_limits());
        match kind {
            PendingWorkKind::PendingMessages => effective.pending_messages(),
            PendingWorkKind::PendingSignals => effective.pending_signals(),
        }
    }

    /// Return whether any resident process has explicit pending-work constraints.
    #[must_use]
    pub fn has_pending_work_limited_processes(&self) -> bool {
        !self.pending_work_limited_processes.is_empty()
    }

    /// Iterate only resident processes with explicit pending-work constraints.
    ///
    /// Scheduler enforcement uses this candidate set when both VM defaults
    /// are unbounded, keeping work proportional to explicitly limited
    /// processes instead of all resident processes.
    pub fn pending_work_limited_pids(&self) -> impl Iterator<Item = Pid> + '_ {
        self.pending_work_limited_processes
            .iter()
            .filter_map(|key| {
                self.processes
                    .get_by_key(*key)
                    .map(|process| process.pid.clone())
            })
    }

    /// Re-intern an atom through this table so its packed index resolves via
    /// [`AtomTable::by_index`].
    ///
    /// An `AtomIndex` reaching the dist-send queue carries a process-global
    /// atom-registry index (an immediate atom), which is NOT a valid index for
    /// any per-runtime scheduler `AtomTable`, while its canonical
    /// `erly_symbols::Atom` identity is intact (e.g. `node(RemotePid)` builds
    /// its node atom via `Term::atom`). The daemon's outbound dist flush resolves
    /// queued atoms with `by_index` (a per-table lookup), so a registry index
    /// silently drops. Interning by the canonical atom's name (insert-or-return)
    /// yields this table's index for the same identity.
    ///
    /// On the (practically unreachable) intern failure -- the atom table is at
    /// its hard cap -- the original `AtomIndex` is returned unchanged; the
    /// caller's send then drops at flush exactly as it did before, which is the
    /// correct degrade (a full atom table is a separate, louder failure).
    pub fn intern_for_dist(&self, idx: &AtomIndex) -> AtomIndex {
        self.atom_table
            .intern(idx.atom().as_str())
            .unwrap_or_else(|_| idx.clone())
    }

    /// Intern a raw node/name atom (e.g. an `erly_symbols::Atom` carried by a
    /// host-runtime `SendDest::RemoteName`) through this table, returning a
    /// table-resolvable [`AtomIndex`]. The host path holds only the canonical
    /// `Atom`, so it cannot pre-pack a valid index; this resolves it once at
    /// the dist-routing chokepoint. Same rationale as [`Self::intern_for_dist`].
    pub fn intern_atom_for_dist(&self, atom: &erly_symbols::Atom) -> AtomIndex {
        self.atom_table
            .intern(atom.as_str())
            .unwrap_or_else(|_| AtomIndex::pack(atom.clone(), 0, 0))
    }

    /// Reserve Rustler's normal-call `enif_send(env, pid, NULL, message)`.
    ///
    /// This is intentionally not the BEAM `!` path. ERTS reports failure when
    /// the concrete local target is gone or the current sender is exiting, and
    /// its null message-environment branch attaches `am_undefined`: preserve a
    /// receiver's current sequence token without advancing the sender token or
    /// emitting a sequence-trace SEND event. A successful reservation keeps a
    /// sibling target's exit cleanup behind the later commit, allowing the
    /// ordinary process-trace event to be emitted first without holding the
    /// producer mutex (the tracer may equal the receiver).
    ///
    /// Rustler compatibility seam. Native code should use
    /// [`Self::deliver_send`] for BEAM send semantics or the public native
    /// process messaging APIs.
    #[doc(hidden)]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn prepare_nif_send(&mut self, caller: &Pid, target: &Pid) -> Option<PreparedNifSend> {
        let caller_can_send = self.get(caller).is_some_and(|process| {
            !matches!(
                process.status,
                ProcessStatus::Exiting(_) | ProcessStatus::Exited
            )
        });
        if !caller_can_send || target.local_parts(&self.identity_domain).is_none() {
            return None;
        }

        let exact_target = target.clone();
        let target_key = self.packed_local_pid_key(&exact_target)?;

        if self.processes.get_by_key(target_key).is_some() {
            if matches!(
                self.processes
                    .get_by_key(target_key)
                    .map(|process| &process.status),
                Some(ProcessStatus::Exiting(_) | ProcessStatus::Exited)
            ) {
                return None;
            }
            if self.inbox_directory.is_some() {
                self.ingest(&exact_target);
            }
            return Some(PreparedNifSend {
                target: exact_target,
                route: PreparedNifSendRoute::Resident,
            });
        }

        // A sibling-owned target is admitted directly through its stable inbox
        // producer. The producer lock serializes admission with exit closure,
        // giving this operation the boolean result ordinary routed sends do not
        // need. A missing directory entry is already-dead, not a handled drop.
        self.inbox_directory.as_ref()?;
        let outbox = self.cross_sched.as_ref()?;
        outbox.routed_senders.as_ref()?;
        let route = self.pid_directory.resolve_route(&exact_target).ok()?;
        if matches!(route.state(), ResolvedPidRouteState::Moving { .. }) {
            return None;
        }
        let reservation = route.producer().reserve_nif_send()?;
        Some(PreparedNifSend {
            target: exact_target,
            route: PreparedNifSendRoute::Sibling { route, reservation },
        })
    }

    /// Reserve a send from a process-independent native callback.
    ///
    /// OTP resource destructors run in a no-process NIF environment. Their
    /// `enif_send` therefore has no caller-liveness check and no sender trace,
    /// while retaining the same exact target-liveness admission as a normal
    /// NIF send. The later [`Self::commit_nif_send`] supplies the undefined
    /// sequence token used by both paths.
    ///
    /// Rustler compatibility seam. This is intentionally distinct from both
    /// BEAM send and process-bound [`Self::prepare_nif_send`].
    #[doc(hidden)]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn prepare_nif_callback_send(&mut self, target: &Pid) -> Option<PreparedNifSend> {
        target.local_parts(&self.identity_domain)?;
        let exact_target = target.clone();
        let target_key = self.packed_local_pid_key(&exact_target)?;
        if self.processes.get_by_key(target_key).is_some() {
            if matches!(
                self.processes
                    .get_by_key(target_key)
                    .map(|process| &process.status),
                Some(ProcessStatus::Exiting(_) | ProcessStatus::Exited)
            ) {
                return None;
            }
            if self.inbox_directory.is_some() {
                self.ingest(&exact_target);
            }
            return Some(PreparedNifSend {
                target: exact_target,
                route: PreparedNifSendRoute::Resident,
            });
        }

        self.inbox_directory.as_ref()?;
        let outbox = self.cross_sched.as_ref()?;
        outbox.routed_senders.as_ref()?;
        let route = self.pid_directory.resolve_route(&exact_target).ok()?;
        if matches!(route.state(), ResolvedPidRouteState::Moving { .. }) {
            return None;
        }
        let reservation = route.producer().reserve_nif_send()?;
        Some(PreparedNifSend {
            target: exact_target,
            route: PreparedNifSendRoute::Sibling { route, reservation },
        })
    }

    /// Stage a prepared NIF send's process-trace event when its sibling target
    /// is also the process tracer.
    ///
    /// Returns `true` only for that exact route. The reservation already won
    /// liveness admission, so its private trace door remains valid if target
    /// exit closes generic producer admission before the payload commit. Other
    /// tracers must use ordinary routed delivery and remain subject to closure.
    /// The later [`Self::commit_nif_send`] posts the single wake covering both
    /// staged entries.
    ///
    /// Rustler compatibility seam. Only the Rustler send adapter and tracing
    /// plumbing should stage this event; native callers should use ordinary
    /// send and trace paths.
    #[doc(hidden)]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn stage_prepared_nif_send_trace(
        &self,
        prepared: &PreparedNifSend,
        tracer: &Pid,
        event: &Term,
    ) -> bool {
        let PreparedNifSendRoute::Sibling { reservation, .. } = &prepared.route else {
            return false;
        };
        if tracer != &prepared.target {
            return false;
        }
        reservation.stage_trace(event);
        true
    }

    /// Publish and wake a previously admitted NIF send.
    ///
    /// This is infallible with respect to target liveness: resident ownership
    /// cannot change between prepare and commit on this scheduler thread, while
    /// the sibling reservation makes exit wait until its payload is staged.
    ///
    /// Rustler compatibility seam. Native code should use
    /// [`Self::deliver_send`] for BEAM send semantics or the public native
    /// process messaging APIs.
    #[doc(hidden)]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn commit_nif_send(&mut self, prepared: PreparedNifSend, msg: &Term) {
        match prepared.route {
            PreparedNifSendRoute::Resident => {
                let delivered =
                    self.send_msg_token_prio(&prepared.target, msg, MsgToken::Undefined, false);
                debug_assert!(delivered, "prepared resident NIF target disappeared");
                self.pending_wakeups.push(prepared.target);
            }
            PreparedNifSendRoute::Sibling { route, reservation } => {
                reservation.commit(msg, MsgToken::Undefined, false);
                let outbox = self
                    .cross_sched
                    .as_ref()
                    .expect("prepared sibling NIF send lost its outbox");
                outbox.record_activity();
                outbox.record_delivery_stage();
                // The route and reservation came from one coherent arrival-cell
                // read. Consult the static non-base placement hint only after
                // the resident miss already proven by preparation.
                let home = outbox
                    .staged_wake_home(&route)
                    .expect("prepared NIF route is not Moving");
                assert!(
                    outbox.post_routed_wake(home, route),
                    "prepared sibling NIF send lost its exact-route lane"
                );
            }
        }
    }

    /// Resolve a send target and route the message.
    ///
    /// Single source of truth for the `erlang:send/{2,3}` BIFs and the
    /// `!` operator (`Instruction::Send` in `dreamvm-interp`). Handles the
    /// four target shapes BEAM recognises:
    ///
    /// - `Repr::Pid(p)`: local pid via the in-table mailbox; remote pid
    ///   via the pending outbound-send queue
    ///   (`take_pending_dist_sends`).
    /// - `Repr::Atom(name)`: bare-atom = local registered name (the
    ///   `{Name, Node}` tuple covers the remote case).
    /// - `Repr::Tuple(Box::new([Atom, Atom]))`: `{Name, Node}`. Local node routes
    ///   via the registry; remote node enqueues a REG_SEND.
    /// - `Repr::Ref(r)`: process alias (local only).
    ///
    /// Returns `Ok(())` on a successful resolution (including silently-
    /// dropped sends to dead pids, unregistered names, demonitored
    /// aliases, or unreachable peers, all matching BEAM no-error
    /// semantics). Returns `Err(SendError::BadTarget)` for badly-shaped
    /// targets so the caller can raise `badarg` (different exception
    /// shapes are needed in different sites; keeping the error opaque
    /// here avoids threading the `Exception` type into
    /// `dreamvm-process`).
    ///
    /// `wake_target_on_success`: when `true` (the BIF path), push the
    /// resolved target onto [`Self::pending_wakeups`] so the scheduler
    /// re-runs a parked receive. When `false` (the `!` operator path),
    /// the caller (`op_send` in `dreamvm-interp`) records the wake on
    /// its own `ctx.wakeups` mirror -- the same shape with a different
    /// drain.
    ///
    /// # Errors
    ///
    /// Returns [`SendError::BadTarget`] when `to` is none of the four
    /// recognised send-target shapes (pid, bare atom, `{Name, Node}` tuple,
    /// or process-alias ref), so the caller can raise `badarg`.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn deliver_send(
        &mut self,
        caller: &Pid,
        to: &Term,
        msg: &Term,
        wake_target_on_success: bool,
    ) -> Result<Option<Pid>, SendError> {
        self.deliver_send_prio(caller, to, msg, wake_target_on_success, false)
    }

    /// Fast lane for the common `Pid ! Msg` resident-local USER send.
    ///
    /// Returns a [`FastSend`] classifying the outcome so the scheduler drains the
    /// wake without re-entering this table:
    ///
    /// - [`FastSend::Fallback`] -- the caller must use [`Self::deliver_send`]
    ///   because a less common semantic is in play: cross-scheduler routing,
    ///   route-directory delivery, an active sender seq-trace token, a remote
    ///   target, or an io-reply waiter that needs the trap-slot intercept.
    /// - [`FastSend::DeadDrop`] -- a local dead pid (BEAM silent drop).
    /// - [`FastSend::DeliveredPlain`] -- delivered to a target that was NOT
    ///   parked in a plain `receive`; the scheduler resolves wake-eligibility at
    ///   drain time (the unchanged pre-classification path).
    /// - [`FastSend::DeliveredPreflipped`] -- delivered to a `Waiting` receiver,
    ///   which is flipped to `Runnable` here (under the borrow that appended the
    ///   message) with its scheduler priority read out, so the drain enqueues it
    ///   with no second table lookup.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn try_deliver_local_pid_user_fast(
        &mut self,
        caller: &Pid,
        target: &Pid,
        msg: &Term,
    ) -> FastSend {
        if self.cross_sched.is_some() || self.inbox_directory.is_some() {
            return FastSend::Fallback;
        }
        if self.get(caller).is_none() || target.local_parts(&self.identity_domain).is_none() {
            return FastSend::Fallback;
        }
        if self
            .get(caller)
            .and_then(|p| p.flags.seq_trace_token.as_ref())
            .is_some()
        {
            return FastSend::Fallback;
        }

        let exact_target = target.clone();
        let Some(target_key) = self.packed_local_pid_key(&exact_target) else {
            return FastSend::Fallback;
        };
        let Some(proc) = self.processes.get_mut_by_key(target_key) else {
            #[cfg(feature = "test-observability")]
            self.message_observation
                .record_local_delivery(LocalDeliveryOutcome::DeadTargetDrop);
            return FastSend::DeadDrop;
        };
        if proc
            .rare_opt()
            .is_some_and(|r| !r.io_reply_waiters.is_empty())
        {
            return FastSend::Fallback;
        }
        let trace_receive = proc.flags.trace_flags != 0;
        #[cfg(feature = "test-observability")]
        let mailbox_target_state = MailboxTargetState::from_process(proc);
        proc.push_msg_token_ref(msg, MsgToken::from_user_send(None));
        // Classified wake hint (ADR 0022 pt4 single-visibility-point applies: this
        // arm runs ONLY on the resident, same-scheduler fast lane -- the
        // guards above bail on cross_sched / inbox_directory / seq-trace, so no
        // staged-before-visible ordering is at stake). A receiver parked in a
        // plain `receive` (`Waiting`) is flipped to `Runnable` HERE, under the
        // borrow that just appended its message, and its scheduler priority read
        // out, so the slot-end wake drain enqueues it without re-deriving the
        // process (OTP hands the scheduler a resolved seat with the pointer in
        // hand; this is the safe-Rust analog). Only a plain `receive` park reaches
        // `Waiting`, so a preflipped target always has a BEAM Task for the drain to
        // seat. Every other status -- already Runnable/queued, a trap
        // (`TrapWaiting`, whose mailbox-eligibility rule the drain owns), suspended
        // -- takes the plain path where the drain's `wake_eligible` check is
        // authoritative and unchanged.
        let preflipped = if matches!(proc.status, ProcessStatus::Waiting) {
            proc.status = ProcessStatus::Runnable;
            Some(proc.flags.priority)
        } else {
            None
        };
        #[cfg(feature = "test-observability")]
        {
            self.message_observation
                .record_local_delivery(LocalDeliveryOutcome::ResidentAdmission);
            self.message_observation
                .record_mailbox_enqueue(mailbox_target_state);
            self.message_observation.record_payload_copy();
        }
        if trace_receive {
            self.trace_message_enqueued(&exact_target, msg);
        }
        if let Some(priority) = preflipped {
            FastSend::DeliveredPreflipped(exact_target, priority)
        } else {
            FastSend::DeliveredPlain(exact_target)
        }
    }

    /// Priority-aware form of [`Self::deliver_send`] (EEP-76). `priority` carries
    /// the `erlang:send/3 [priority]` option down to the resolver. It takes effect
    /// only in the alias (`Repr::Ref`) arm, and only when the ref resolves to an
    /// active *priority alias* -- matching OTP, where "both the priority alias and
    /// the `priority` option need to be passed" for a message to be accepted as a
    /// priority message (a `[priority]` send to a pid / plain alias is an ordinary
    /// message). Every other arm ignores it.
    ///
    /// # Errors
    ///
    /// Returns [`SendError::BadTarget`] when `to` is a tuple whose two
    /// fields are not both atoms, or is any shape outside the four
    /// recognised send targets (pid, bare atom, `{Name, Node}` tuple, or
    /// alias ref), so the caller can raise `badarg`.
    ///
    /// # Panics
    ///
    /// Panics if `caller` has no entry in this process table. This function
    /// is invoked only from the BIF / `!`-operator dispatch path for the
    /// currently-executing process, which is by construction resident in
    /// its own scheduler's table for the duration of the call.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn deliver_send_prio(
        &mut self,
        caller: &Pid,
        to: &Term,
        msg: &Term,
        wake_target_on_success: bool,
        priority: bool,
    ) -> Result<Option<Pid>, SendError> {
        trace_send(caller, to, &self.local_node());

        // Extract and update the sender's seq_trace token *before* delivering
        // the message. OTP does this in `erts_send_message` -> `seq_trace_update_serial`
        // (`erl_message.c:753`): the sender's serial is incremented, then a copy of
        // the updated token is embedded in the message envelope.
        //
        // The same token is forwarded for remote sends via `PendingDistSend::trace_token`
        // so the daemon's flush helper can emit `DOP_SEND_SENDER_TT` / `DOP_SEND_TT`
        // instead of the non-TT variants.
        //
        // OTP reference: `erts_dsig_send_msg` in `dist.c` -- `send_token` is set
        // when `have_seqtrace(SEQ_TRACE_TOKEN(sender))` is true.
        let sender_dream_pid = self
            .get(caller)
            .map(|process| process.pid.clone())
            .expect("the executing sender must be resident in this process table");
        let sender_token: Option<SeqTraceToken> = self
            .get_mut(caller)
            .and_then(Process::advance_seq_trace_for_send);

        match to.view() {
            ReprView::Pid(p) => {
                if p.local_parts(&self.identity_domain).is_some() {
                    // Route to the home scheduler when the target is
                    // sibling-owned, else deliver locally.
                    // A plain USER `!` / `send` RESETS the receiver's active
                    // seq_trace token when the sender is tokenless (OTP
                    // `erts_send_message` attaches `NIL`), so map the sender's
                    // `Option` token through `from_user_send` (`None` -> `Nil`).
                    Ok(self.deliver_to_local_pid_routed(
                        p.clone(),
                        msg,
                        MsgToken::from_user_send(sender_token),
                        wake_target_on_success,
                        // A `[priority]` send to a *pid* is an ordinary message:
                        // priority requires an active priority alias (OTP).
                        false,
                    ))
                } else {
                    self.pending_dist_sends.push(PendingDistSend::new(
                        DistSendTarget::Pid(p.clone()),
                        sender_dream_pid.clone(),
                        detach_remote_msg(msg),
                        sender_token,
                    ));
                    Ok(None)
                }
            }
            ReprView::Atom(name_idx) => {
                // A registered name resolves via the node-global registry (shared
                // across schedulers since chunk 5c), so the resolved pid may be
                // owned by a SIBLING scheduler. Route it through the chunk-5d seam
                // rather than a bare local lookup -- a bare lookup missed the
                // sibling-owned pid and returned `Ok(None)`, which the `!` / BIF
                // site maps to `badarg` for an atom target (the
                // `erlang:send(mnesia_tm, _) -> badarg` +S4/+S8 crash).
                if let Some(RegName::Pid(target_pid)) = self.whereis_name(name_idx) {
                    // USER send to a registered name -> reset on tokenless.
                    return Ok(self.deliver_to_local_pid_routed(
                        target_pid,
                        msg,
                        MsgToken::from_user_send(sender_token),
                        wake_target_on_success,
                        false,
                    ));
                }
                Ok(None)
            }
            ReprView::Tuple(fields) if fields.len() == 2 => {
                let (ReprView::Atom(name_idx), ReprView::Atom(node_idx)) =
                    (fields[0].view(), fields[1].view())
                else {
                    return Err(SendError::BadTarget);
                };
                // Compare canonical atom identity, not table-local indexes. A
                // host/fiber term may carry an AtomIndex created outside this
                // table even though it names this exact node.
                if node_idx.atom() == &self.local_node() {
                    // Local `{Name, Node}`: resolve via the node-global registry and
                    // route to the home scheduler if the pid is sibling-owned (the
                    // same chunk-5d seam as the bare-atom arm above).
                    if let Some(RegName::Pid(target_pid)) = self.whereis_name(name_idx) {
                        // USER send to a local `{Name, Node}` -> reset on tokenless.
                        return Ok(self.deliver_to_local_pid_routed(
                            target_pid,
                            msg,
                            MsgToken::from_user_send(sender_token),
                            wake_target_on_success,
                            false,
                        ));
                    }
                } else {
                    // Re-intern both atoms through this table so the queued
                    // `DistSendTarget::RegName` carries table-resolvable indexes.
                    //
                    // A `{Name, Node}` target atom can reach here carrying a
                    // process-global atom-registry index (immediate atoms, task
                    // #40), which is not a valid index for any per-runtime
                    // scheduler `AtomTable` -- e.g. `node(RemotePid)` produces its
                    // node atom via `Term::atom`. The canonical `erly_symbols::Atom`
                    // identity is intact (routing + equality above are correct),
                    // but the daemon's outbound flush resolves the queued atoms
                    // with `AtomTable::by_index` (a per-table lookup), which
                    // silently drops a registry index. Re-interning by name yields
                    // this table's index for the same canonical atom (intern is
                    // insert-or-return). This is the exact break that prevented
                    // OTP `global`'s nodeup locker exchange from completing: the
                    // locker's `gen_server:cast({global_name_server,
                    // node(HisTheLocker)}, {lock_set, ...})` dropped at flush
                    // because `node(HisTheLocker)`'s node atom was untabled.
                    let name = self.intern_for_dist(name_idx);
                    let node = self.intern_for_dist(node_idx);
                    self.pending_dist_sends.push(PendingDistSend::new(
                        DistSendTarget::RegName { name, node },
                        sender_dream_pid.clone(),
                        detach_remote_msg(msg),
                        sender_token,
                    ));
                }
                Ok(None)
            }
            ReprView::Ref(r) => {
                // Provenance, not visible node fields, decides whether a
                // reference can address this VM's local alias registries. An
                // Internal ref remains local across the identity domain's
                // atomic node/creation lifecycle. An External ref remains
                // external even when its projected node text resembles this
                // VM, and therefore routes via DOP_ALIAS_SEND.
                //
                // Without this, a `gen_server:call` reply (an alias-ref send to
                // the caller's `[alias|Ref]` tag, OTP 24+) was misrouted to the
                // dist queue against `nonode@nohost` on every distributed node
                // -- the reply vanished and the call timed out (the
                // `application_controller`/`ct_run` boot blocker B-CT-AC).
                //
                // OTP citation: `erts_dsig_send_msg` selects DOP_ALIAS_SEND
                // (`is_external_ref(remote)`) when the target is an alias ref
                // whose node differs from `erts_this_node`; a local ref
                // carries `erts_this_node` and never takes that branch.
                if r.local_parts(&self.identity_domain).is_none() {
                    // Remote alias: queue an outbound alias send. The daemon
                    // flush emits DOP_ALTACT_SIG_SEND with the PRIO flag when
                    // `priority` is set and the peer negotiated
                    // DFLAG_ALTACT_SIG (EEP-76), else DOP_ALIAS_SEND. `priority`
                    // is the raw `[priority]` option: the remote alias's
                    // priority-alias state lives on the OWNING node, so we
                    // cannot (and per OTP must not) gate it locally on
                    // `is_priority_alias` -- the receiver downgrades it.
                    //
                    // The sender's active token rides along exactly as it does
                    // for the `{Name, Node}` arm above: `erts_dsig_send_msg`
                    // computes `send_token` once and picks
                    // `DOP_ALIAS_SEND_TT` over `DOP_ALIAS_SEND` from it, or
                    // sets `ERTS_DOP_ALTACT_SIG_FLG_TOKEN` on the op-37 form.
                    // The flush decides the opcode from this field's presence.
                    self.pending_dist_sends.push(PendingDistSend::new(
                        DistSendTarget::AliasRef {
                            alias: r.clone(),
                            priority,
                        },
                        sender_dream_pid.clone(),
                        detach_remote_msg(msg),
                        sender_token,
                    ));
                    return Ok(None);
                }
                // Local aliases live in a node-global table shared by every
                // scheduler. The resolved owner may reside on a sibling, so route
                // through `deliver_to_local_pid_routed` rather than pushing into
                // this scheduler's process table directly. At N=1 the same helper
                // reduces to local `send_with_token` delivery.
                if let Some(owner_pid) = self.resolve_alias(r) {
                    let owner_key = owner_pid.to_erly();
                    // Record every routing of a reply to this alias, including a
                    // second delivery attempt that a per-ref timeline would miss
                    // once the first was consumed.
                    if dreamvm_resources::alias_trace::enabled() {
                        dreamvm_resources::alias_trace::record_exit_event(
                            "resolve",
                            r,
                            &format!("-> owner={owner_key}"),
                        );
                    }
                    // EEP-76: the message is a priority message only when the
                    // `[priority]` option was passed AND this ref is an active
                    // priority alias. Otherwise it is delivered as ordinary.
                    let is_prio = priority && self.is_priority_alias(r);
                    // RECEIVER-SIDE alias model (OTP `handle_altact_msg`,
                    // `erl_proc_sig_queue.c:6012`): the sender resolves the alias
                    // ONLY to find the owner to route to; it does NOT commit the
                    // message. Instead it enqueues a `Signal::AliasMsg` into the
                    // owner's arrival-ordered inbox, and the owner's drain re-checks
                    // the alias state at conversion -- so a monitor DOWN drained
                    // first (which deactivates a `{alias, demonitor}` alias, #173)
                    // drops the later reply signal exactly as OTP does under the
                    // receiver-side reorder. USER alias-ref send (gen_server
                    // reply / Task.await) -> reset on tokenless.
                    return Ok(self.deliver_alias_msg_routed(
                        owner_pid,
                        r.clone(),
                        // The alias reply lands as a queued `Signal::AliasMsg`,
                        // which owns its term (`push_signal` detaches it off-heap
                        // for cross-thread drain), so this arm materializes an
                        // owned copy. Neutral vs the pre-borrow path -- the clone
                        // that used to sit at the `op_send` / BIF caller simply
                        // moves here; the pid-delivery arms above shed it.
                        msg.clone(),
                        MsgToken::from_user_send(sender_token),
                        wake_target_on_success,
                        is_prio,
                    ));
                }
                // R1 (v0.8): the ref is not a live *process* alias. It may be a
                // *channel* alias -- the off-VM `call`/`eval` reply route -- so
                // hand the (off-heap-copied) reply term to the waiting caller's
                // channel and unregister. Taking the sender IS the unregister, so
                // a late second reply falls through to the silent drop below. The
                // Pid micro-path above is untouched: this cold arm only runs once
                // `resolve_alias` has already answered "no live pid alias".
                if let Some(sender) = self.take_channel_alias(r) {
                    sender.send(detach_remote_msg(msg).into_term());
                    return Ok(None);
                }
                // Genuinely unregistered (a deactivated reply tag, or a spent
                // channel alias): BEAM drops a reply to a dead alias silently.
                Ok(None)
            }
            _ => Err(SendError::BadTarget),
        }
    }

    /// Deliver `msg` to a resolved local-node `target` PID.
    ///
    /// The single seam every local-node `deliver_send` arm funnels through once
    /// it has a concrete pid (a bare `Pid` target, or a registered name / local
    /// `{Name, Node}` resolved via the node-global registry). It mirrors the
    /// `op_send` / `route_send` PID routing: a physically resident target takes
    /// the direct `send_with_token` fast path without a shared lookup. A
    /// sibling-owned target resolves once, stages through that
    /// route's producer, and posts the paired exact wake.
    ///
    /// Returns `Some(target)` when the message was delivered locally OR routed to
    /// a sibling (both are "the send found its target"), so the BIF / `!` site does
    /// NOT raise `badarg` for a registered name whose process lives on a sibling.
    /// Returns `None` only when the target is genuinely gone (dead PID), BEAM's
    /// silent drop for a Pid, the `badarg`-raising miss for a bare-atom name.
    ///
    /// At N=1 every local PID is resident in this table, so this is the bare
    /// `send_with_token` path.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn deliver_to_local_pid_routed(
        &mut self,
        target: Pid,
        msg: &Term,
        token: MsgToken,
        wake_target_on_success: bool,
        priority: bool,
    ) -> Option<Pid> {
        let target_pid = target.clone();
        let Some(target_key) = self.packed_local_pid_key(&target) else {
            #[cfg(feature = "test-observability")]
            self.message_observation
                .record_local_delivery(LocalDeliveryOutcome::DeadTargetDrop);
            return None;
        };
        // Physical residency is the complete same-owner fast-path test. Do not
        // consult the shared directory or placement override when the exact
        // resident is here. Only a resident miss resolves one coherent route and
        // stages through the producer selected by that same observation.
        if self.processes.get_by_key(target_key).is_none() {
            #[cfg(feature = "test-observability")]
            {
                self.message_observation.record_off_heap_detach();
                if matches!(&token, MsgToken::Token(_)) {
                    self.message_observation.record_off_heap_detach();
                }
            }
            let transfer = CrossSchedSignal::Send {
                target: target_pid.clone(),
                msg: dreamvm_term::OffHeapTerm::detach(msg),
                // Carry the sender's three-state token across the scheduler seam
                // in the layer-4 transport shape, so a tokenless USER send RESETS
                // (and an active one INSTALLS) the sibling receiver exactly as the
                // resident branch below does -- not the prior tokenless PRESERVE.
                token: token.clone().into_staged(&target_pid),
                priority,
            };
            match self.route_cross_sched(transfer) {
                CrossSchedRouteOutcome::TransferHandoff => {
                    // The receiving scheduler wakes its own target on drain;
                    // nothing enters this table's pending wakeups.
                    #[cfg(feature = "test-observability")]
                    self.message_observation
                        .record_local_delivery(LocalDeliveryOutcome::TransferHandoff);
                    return Some(target);
                }
                CrossSchedRouteOutcome::HandledWithoutTransfer => {
                    #[cfg(feature = "test-observability")]
                    self.message_observation
                        .record_local_delivery(LocalDeliveryOutcome::DeadTargetDrop);
                    // BEAM PID send reports success after target resolution even
                    // when close wins admission and the payload is dropped.
                    return Some(target);
                }
                CrossSchedRouteOutcome::NotRouted => {}
            }
            #[cfg(feature = "test-observability")]
            self.message_observation
                .record_local_delivery(LocalDeliveryOutcome::DeadTargetDrop);
            return None;
        }
        // ADR 0022 point 4 (single visibility point) -- the resident direct push
        // must observe the SAME ordered queue every other sender does. Before the
        // local push, fold any cross-scheduler entries already staged in this
        // target's stable producer, so the new local message lands
        // strictly AFTER them.
        //
        // WHY: without this fold, a sender that resolved this target
        // cross-scheduler (staged into the producer, not yet ingested) and then
        // takes the local resident path would have its later same-scheduler send
        // direct-pushed ahead of the earlier staged one. The
        // next `ingest` folds the older entry behind the newer, reordering that
        // sender's stream. That is the dual-path hazard ADR 0022's "no second
        // delivery path" rule prevents. It would break per-sender FIFO across
        // delivery routes.
        //
        // Gated on a directory being installed: at `+S 1` the producer slot
        // remains uninitialized (`inbox_directory` is `None`), so this is
        // skipped and the path stays byte-identical. At N>1 an uninitialized
        // slot also bypasses `InboxProducer::take_staged`; once initialized, an
        // empty producer performs one Acquire load and avoids its mutex. The
        // mutex is touched only when a cross-scheduler entry is genuinely in
        // flight. `ingest` is a no-op when the target is absent (dead), so the
        // OTP dead-pid drop below is unaffected.
        if self.inbox_directory.is_some() {
            self.ingest(&target);
        }
        // Self-owned (or N=1): deliver into the local mailbox or signal queue.
        // The exact staged route above carries the same EEP-76 priority bit, so
        // both branches preserve the selected priority prefix.
        if self.send_msg_token_prio(&target, msg, token, priority) {
            if wake_target_on_success {
                self.pending_wakeups.push(target.clone());
            }
            #[cfg(feature = "test-observability")]
            self.message_observation
                .record_local_delivery(LocalDeliveryOutcome::ResidentAdmission);
            Some(target)
        } else {
            #[cfg(feature = "test-observability")]
            self.message_observation
                .record_local_delivery(LocalDeliveryOutcome::DeadTargetDrop);
            None
        }
    }

    /// Enqueue a [`Signal::AliasMsg`] to a resolved local-node alias `owner`,
    /// routed to whichever scheduler currently owns it, the receiver-side
    /// alias-message delivery seam.
    ///
    /// This is the alias-tagged sibling of [`Self::deliver_to_local_pid_routed`]:
    /// a resident owner takes the direct-push path (fold the stable producer
    /// first, then `push_signal`); a sibling-owned owner
    /// stages the signal DIRECTLY into that owner's producer (the single
    /// visibility point of decoupled delivery) and posts an exact-route `Wake`
    /// retaining the producer observation. It funnels through the producer,
    /// not the raw per-scheduler channel, so the alias
    /// reply signal and the monitor DOWN (which rides the same producer at N>1,
    /// staged as `Signal::Down` by `deliver_cross_sched_via_producer`) share ONE
    /// arrival-ordered queue, the property the receiver-side convert-or-drop
    /// relies on to reproduce OTP's DOWN-then-reply drop under a route reorder.
    ///
    /// The alias-active check is DEFERRED to the owner's drain (the interp
    /// `Signal::AliasMsg` arm re-runs `resolve_alias`); this method does NOT
    /// re-check activity, matching OTP's send path, which routes to the owner and
    /// lets the receiver decide.
    ///
    /// Returns `Some(owner)` when the signal was enqueued (resident or staged),
    /// `None` when the owner is genuinely gone, absent from this table and the
    /// exact directory. At N=1 every owner
    /// is resident, so this is a bare `push_signal`.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn deliver_alias_msg_routed(
        &mut self,
        owner: Pid,
        alias: DreamRef,
        msg: Term,
        token: MsgToken,
        wake_target_on_success: bool,
        priority: bool,
    ) -> Option<Pid> {
        debug_assert!(
            owner.local_parts(&self.identity_domain).is_some(),
            "alias routing requires an owner from this VM identity domain"
        );
        let exact_owner = owner;
        let Some(owner_key) = self.packed_local_pid_key(&exact_owner) else {
            #[cfg(feature = "test-observability")]
            self.message_observation
                .record_alias_stage(AliasStageOutcome::DeadDrop);
            return None;
        };
        // Not resident in this table means the owner is sibling-owned. Stage the
        // AliasMsg into its stable producer via the directory
        // (the single visibility point, ordered with the DOWN), then Wake its
        // current home. The producer entry is published at spawn for every live
        // process at N>1, so directory absence is the liveness oracle: no entry ->
        // genuinely dead -> drop (OTP dead-target no-op). At N=1 the directory is
        // never installed, so this branch is never taken.
        if self.processes.get_by_key(owner_key).is_none() {
            let Some(outbox) = self.state.cross_sched.as_ref() else {
                #[cfg(feature = "test-observability")]
                self.message_observation
                    .record_alias_stage(AliasStageOutcome::DeadDrop);
                return None;
            };
            let Some(_) = outbox.routed_senders.as_ref() else {
                #[cfg(feature = "test-observability")]
                self.message_observation
                    .record_alias_stage(AliasStageOutcome::DeadDrop);
                return None;
            };
            if let Ok(route) = self.pid_directory.resolve_route(&exact_owner)
                && !matches!(route.state(), ResolvedPidRouteState::Moving { .. })
            {
                let home = outbox
                    .staged_wake_home(&route)
                    .expect("an admitted alias route is not Moving");
                // The signal crosses a scheduler thread that GCs independently:
                // detach the message term off-heap so it is heap-independent (the
                // same contract `deliver_to_local_pid_routed`'s staged transient
                // honours). `push_signal`'s `detach_terms` runs only on the
                // resident path, so detach explicitly here.
                #[cfg(feature = "unsafe-arena")]
                let transient = msg.copy_into(&mut dreamvm_term::Arena::off_heap());
                #[cfg(not(feature = "unsafe-arena"))]
                let transient = msg.clone();
                #[cfg(feature = "test-observability")]
                self.state
                    .message_observation
                    .record_alias_stage(AliasStageOutcome::Transfer);
                #[cfg(all(feature = "test-observability", feature = "unsafe-arena"))]
                self.state
                    .message_observation
                    .record_alias_signal_detach(msg.heap_word_size());
                if dreamvm_resources::alias_trace::enabled() {
                    dreamvm_resources::alias_trace::record_stage(
                        &alias,
                        u32::MAX,
                        "absent",
                        home as i64,
                        "staged-producer",
                    );
                }
                outbox.record_activity();
                if route.producer().try_stage_signal(Signal::AliasMsg {
                    alias,
                    msg: transient,
                    token,
                    priority,
                }) {
                    outbox.record_delivery_stage();
                    // The temporary override is placement-only and is consulted
                    // only after the physical resident miss above. The exact
                    // route observation still travels with the wake.
                    assert!(
                        outbox.post_routed_wake(home, route),
                        "an admitted alias delivery lost its exact-route lane"
                    );
                    return Some(exact_owner);
                }
            }
            // Absent from this table and the directory: the owner is dead. Drop.
            #[cfg(feature = "test-observability")]
            self.message_observation
                .record_alias_stage(AliasStageOutcome::DeadDrop);
            return None;
        }
        // Resident owner. ADR 0022 point 4 (single visibility point): fold any
        // cross-scheduler entries already staged in this owner's producer BEFORE
        // the resident signal push, so the AliasMsg lands strictly AFTER them in
        // one ordered queue -- keeping the reply signal in per-sender arrival order
        // behind an earlier still-staged message/signal across a co-residency flip.
        // N>1-gated (`+S 1` never stages, so this is skipped and byte-identical).
        if self.inbox_directory.is_some() {
            self.ingest(&exact_owner);
        }
        #[cfg(all(feature = "test-observability", feature = "unsafe-arena"))]
        let msg_words = msg.heap_word_size();
        let admitted = if let Some(proc) = self.processes.get_mut_by_key(owner_key) {
            if dreamvm_resources::alias_trace::enabled() {
                let status = match proc.status {
                    ProcessStatus::Waiting => "Waiting",
                    ProcessStatus::Runnable => "Runnable",
                    ProcessStatus::Running => "Running",
                    ProcessStatus::Created => "Created",
                    ProcessStatus::TrapWaiting => "TrapWaiting",
                    _ => "other",
                };
                dreamvm_resources::alias_trace::record_stage(
                    &alias,
                    u32::MAX,
                    status,
                    -1,
                    "resident",
                );
            }
            // `push_signal` detaches the message term off-heap (idempotent).
            proc.push_signal(Signal::AliasMsg {
                alias,
                msg,
                token,
                priority,
            });
            if wake_target_on_success {
                self.pending_wakeups.push(exact_owner.clone());
            }
            Some(exact_owner)
        } else {
            None
        };
        #[cfg(feature = "test-observability")]
        if admitted.is_some() {
            self.message_observation
                .record_alias_stage(AliasStageOutcome::Resident);
        } else {
            self.message_observation
                .record_alias_stage(AliasStageOutcome::DeadDrop);
        }
        #[cfg(all(feature = "test-observability", feature = "unsafe-arena"))]
        if admitted.is_some() {
            self.message_observation
                .record_alias_signal_detach(msg_words);
        }
        admitted
    }

    /// The VM domain's current wire-visible node atom.
    pub fn local_node(&self) -> erly_symbols::Atom {
        process_services::local_node(&self.identity_domain)
    }

    /// Whether `node` is the VM domain's current wire-visible identity.
    pub fn is_local_node(&self, node: &erly_symbols::Atom) -> bool {
        process_services::is_local_node(&self.identity_domain, node)
    }

    /// Resolve a fiber timer destination against this VM's live node identity.
    ///
    /// Native fibers accept the same typed destination shape as their send and
    /// call methods. Timers remain local-only, so a local `{Name, Node}` is
    /// lowered to `Name` before it reaches the ordinary timer wheel while a
    /// remote pid or node-qualified name is rejected.
    #[doc(hidden)]
    pub fn normalize_fiber_timer_dest(&self, dest: &Term) -> Result<Term, SendError> {
        match dest.view() {
            ReprView::Pid(pid) if pid.local_parts(&self.identity_domain).is_some() => {
                Ok(dest.clone())
            }
            ReprView::Atom(_) => Ok(dest.clone()),
            ReprView::Tuple(elements) if elements.len() == 2 => {
                match (elements[0].view(), elements[1].view()) {
                    (ReprView::Atom(_), ReprView::Atom(node))
                        if self.is_local_node(node.atom()) =>
                    {
                        Ok(elements[0].clone())
                    }
                    _ => Err(SendError::BadTarget),
                }
            }
            _ => Err(SendError::BadTarget),
        }
    }

    /// Retain a pid only when its opaque provenance belongs to this VM.
    ///
    /// Distribution ingress classifies source-erased wire values before this
    /// seam. Matching visible node/id/serial fields never recover authority.
    pub fn canonical_local_pid(&self, pid: &Pid) -> Option<Pid> {
        process_services::canonical_local_pid(&self.identity_domain, pid)
    }

    /// Whether this table has a node identity that can route distribution work.
    ///
    /// The shared domain changes from `nonode@nohost` only after the runtime
    /// owner activates a distribution incarnation.
    pub fn has_distribution_identity(&self) -> bool {
        self.local_node().as_str() != NON_DISTRIBUTED_NODE
    }

    /// Return a clone of the `Arc<PidGenerator>` for callers that need to mint
    /// pids from the SAME counter this table spawns from.
    ///
    /// The in-process erly host seam (`dreamvm-node-substrate`'s
    /// `DreamSubstrateTx`) feeds its `local_pid` ops from this so a host's
    /// self-pid can never collide with a table-spawned pid.
    /// Mirrors [`Self`]'s `Arc<AtomTable>` sharing and the scheduler's
    /// `arc_atom_table()` / `arc_pid_gen()` accessors.
    pub fn arc_pid_gen(&self) -> Arc<PidGenerator> {
        self.pid_directory.identity_allocator()
    }

    /// Whether `target` is owned by this scheduler's table.
    ///
    /// A physically resident target is local even before a newly spawned
    /// process's residency override is published. For a nonresident live pid,
    /// the exact generation-stamped PID-directory route decides which sibling
    /// owns it. Only a pid without a live route falls back to the installed
    /// static/base placement resolver. Remote-node pids always return `false`;
    /// distribution handles them on a separate path.
    ///
    /// With no cross-scheduler outbox, the runtime has one scheduler and every
    /// local-node pid is local. Callers use [`Self::try_route_cross_sched`] when
    /// this method reports a sibling-owned target.
    pub fn home_is_local(&self, target: &Pid) -> bool {
        if target.local_parts(&self.identity_domain).is_none() {
            return false; // remote-node pid: not owned by any local scheduler.
        }
        match &self.cross_sched {
            // N=1: one scheduler owns every local-node pid.
            None => true,
            // N>1 (or the R2 test): a physically resident pid is self-owned.
            // A sibling must consult the exact live route before the placement
            // resolver because PendingSpawn publication precedes the static
            // override. This closes the same-slot spawn race for raw control
            // traffic as well as ordinary delivery. Closed or otherwise
            // unpublished pids retain the static/base fallback used by dead-pid
            // protocol handling and bare routing tests.
            Some(outbox) => {
                self.contains(target) || self.coordination_owner_home(target) == Some(outbox.home)
            }
        }
    }

    /// Install the exact-route transport used only by staged-delivery wakes.
    ///
    /// Scheduler coordination continues to use the raw cross-scheduler lane
    /// until its later typed cutover. Delivery never falls back to that lane:
    /// without this matching vector, a resident miss is not admitted.
    #[doc(hidden)]
    pub fn install_routed_cross_sched_outbox(
        &mut self,
        senders: Vec<RoutedCrossSchedSender>,
        placement_home: PlacementHomeResolver,
    ) {
        let outbox = self
            .cross_sched
            .as_mut()
            .expect("the raw scheduler-control outbox must be installed first");
        assert_eq!(
            senders.len(),
            outbox.senders.len(),
            "raw and exact-route scheduler topology must match"
        );
        outbox.routed_senders = Some(senders);
        outbox.placement_home = Some(placement_home);
    }

    /// Install the VM-wide cross-scheduler activity tracker.
    ///
    /// Production scheduler-set construction installs one shared tracker in
    /// every `ProcessState`. This standalone `ProcessTable` wrapper composes the
    /// same state for reference and test use; bare table tests leave it absent.
    pub fn install_cross_sched_activity(&mut self, activity: Arc<CrossSchedulerActivity>) {
        if let Some(outbox) = &mut self.cross_sched {
            outbox.activity = Some(activity);
        }
    }

    /// Install the shared cross-scheduler inbox directory (the decoupled-delivery
    /// path). The `Environment` creates ONE `Arc<InboxDirectory>` and installs
    /// a clone into every sibling table at N>1, so a sender on any scheduler can
    /// resolve a receiver's `Arc<InboxProducer>` without `&mut` on the owning
    /// table. Not installed at `+S 1` (the resident path is authoritative; no
    /// population cost). The directory must use this table's exact live-set
    /// backing. Must be called before spawning into this table; scheduler-set
    /// assembly explicitly seeds routes for any process created earlier.
    ///
    /// # Panics
    ///
    /// Panics when `directory` does not use this table's exact live-set
    /// backing. Scheduler assembly must wire both facades from one VM handle.
    pub fn install_inbox_directory(&mut self, directory: Arc<InboxDirectory>) {
        ProcessState::install_inbox_directory(&mut self.state, directory);
    }

    /// Whether a cross-scheduler inbox directory is installed (N>1). Callers on
    /// the resident signal-delivery path (the link/unlink/monitor/exit BIFs) use
    /// this to gate the decoupled-delivery ingest-before-push fold: at `+S 1` no producer is
    /// ever staged into, so the fold is skipped and the path stays byte-identical.
    #[inline]
    pub fn inbox_directory_installed(&self) -> bool {
        self.inbox_directory.is_some()
    }

    /// Owning scheduler for a live local pid, according to the stable inbox
    /// directory.
    pub fn inbox_owner(&self, pid: &Pid) -> Option<usize> {
        self.inbox_directory.as_ref()?;
        match self.pid_directory.resolve_route(pid).ok()?.state() {
            ResolvedPidRouteState::PendingSpawn { home }
            | ResolvedPidRouteState::Active { home }
            | ResolvedPidRouteState::Moving { source: home, .. } => Some(home),
        }
    }

    /// This table's scheduler-home index when it belongs to a scheduler set.
    pub fn scheduler_home(&self) -> Option<usize> {
        self.cross_sched.as_ref().map(|outbox| outbox.home)
    }

    /// Whether cross-scheduler delivery is active (multi-scheduler N > 1).
    #[inline]
    pub fn cross_sched_installed(&self) -> bool {
        self.cross_sched.is_some()
    }

    /// Install the cross-scheduler wakeup poke (multi-scheduler R6).
    ///
    /// `wake_home(home)` wakes the scheduler at `home` so a parked sibling drains
    /// a freshly-routed signal promptly instead of waiting out its bounded park.
    /// The scheduler (L7) supplies a closure that pokes the destination's
    /// `sched_inbox_notify`; this layer stays tokio-free. Must be called after
    /// [`ProcessState::install_cross_sched_outbox`]; a no-op (and warning in debug) if no
    /// outbox is installed.
    pub fn set_cross_sched_waker(&mut self, wake_home: Box<dyn Fn(usize) + Send + Sync>) {
        match &mut self.cross_sched {
            Some(outbox) => outbox.wake_home = Some(wake_home),
            None => debug_assert!(
                false,
                "set_cross_sched_waker called before install_cross_sched_outbox"
            ),
        }
    }

    /// Whether a cross-scheduler outbox is installed (multi-scheduler R6 / R2
    /// test). `true` only at N>1 (or in the R2 routing test). The scheduler uses
    /// this to decide whether its idle park must also wake on the cross-scheduler
    /// inbox notify (a sibling may route a signal to it); at N=1 no outbox exists
    /// and the park stays on the pre-R6 port-only wake.
    pub fn has_cross_sched_outbox(&self) -> bool {
        self.cross_sched.is_some()
    }

    /// This table's own `0`-based home-scheduler index, or `None` at N=1 (no
    /// outbox installed).
    pub fn cross_sched_home(&self) -> Option<usize> {
        self.cross_sched.as_ref().map(|outbox| outbox.home)
    }

    /// Resolve `target`'s `0`-based home-scheduler index via the installed
    /// resolver, or `None` at N=1 / for a remote-node pid (multi-scheduler M3).
    ///
    /// Unlike [`Self::home_is_local`] (a yes/no self-ownership predicate), this
    /// returns the destination selected by placement policy, not the exact live
    /// PID-directory owner used by coordination routing. The resolver is the
    /// override-wrapped pure `pid.id() % N`, so a freshly spawned child without
    /// an override still resolves to its pure home. Admission uses that result
    /// to decide whether it must publish a static override. Returns `None` for a
    /// remote-node pid (it routes via the dist queue, not a sibling) and at N=1
    /// (no sibling exists).
    pub fn resolve_home(&self, target: &Pid) -> Option<usize> {
        let outbox = self.cross_sched.as_ref()?;
        target.local_parts(&self.identity_domain)?;
        Some((outbox.home_of)(target))
    }

    /// Route `signal` to its target's home scheduler inbox if the target is
    /// owned by a *sibling* scheduler (multi-scheduler R2).
    ///
    /// Returns `true` when the sibling route handled the signal, including a
    /// monitor whose closed target actually received an immediate `noproc` DOWN
    /// on its local watcher route. An external watcher cannot consume that
    /// local transfer, so failed monitor admission returns `false` and lets the
    /// distribution owner emit its typed remote `noproc` reply. Also returns
    /// `false` when the target is self-owned, no outbox is installed, or the
    /// operation's caller must observe failed admission. That includes Link,
    /// Unlink, UnlinkAck, Demonitor, GroupLeader, and SystemTask. Callers then
    /// run their exact dead-target or source-cleanup behavior.
    ///
    /// This is the single point cross-scheduler delivery leaves this table.
    /// Delivery variants stage through one exact route and send only the paired
    /// typed wake; coordination records use the raw scheduler lane. At N=1 no
    /// outbox is installed, so this always returns `false` and the send stays on
    /// the resident path.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn try_route_cross_sched(&self, signal: CrossSchedSignal) -> bool {
        self.route_cross_sched(signal).handled()
    }

    /// Repost one already-classified exact PID record to a scheduler home.
    ///
    /// This does not resolve, restamp, stage, or otherwise reinterpret the
    /// record. The scheduler receiver may call it only after classifying the
    /// carried observation against the current arrival cell.
    #[doc(hidden)]
    pub fn repost_routed_pid_signal(&self, home: usize, routed: crate::RoutedPidSignal) -> bool {
        let Some(outbox) = &self.cross_sched else {
            return false;
        };
        outbox.record_activity();
        let posted = outbox.post_routed_signal(home, routed);
        #[cfg(feature = "test-observability")]
        if posted {
            outbox.authority_observation.record_exact_wake_repost();
        }
        posted
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn route_cross_sched(&self, signal: CrossSchedSignal) -> CrossSchedRouteOutcome {
        let Some(outbox) = &self.cross_sched else {
            return CrossSchedRouteOutcome::NotRouted;
        };
        let exact_target = signal.target();
        let Some(target) = self.project_local_pid(exact_target) else {
            return CrossSchedRouteOutcome::NotRouted;
        };
        // Physically resident here: do NOT route away (mirrors the residency-first
        // check in `home_is_local`). Closes the spawn-then-send race -- a freshly-
        // spawned child whose override is not yet published lives here and must be
        // delivered locally, not routed to the sibling its pure-resolver home names.
        if self.contains(&target) {
            return CrossSchedRouteOutcome::NotRouted;
        }
        // ADR 0022 splits DELIVERY from PLACEMENT. A delivery signal, one that
        // ends up in the target's `Inbox` as a message or a
        // drained signal (Send/Exit/Link/Unlink/UnlinkAck/Monitor/Demonitor/
        // MonitorDown/GroupLeader), is decoupled. It is staged directly into the
        // receiver's stable `InboxProducer`, one ordered queue which preserves
        // per-sender FIFO across scheduler homes, then a
        // payload-free exact-route `Wake` is posted using that observation plus
        // any static placement override. A coordination signal
        // (Introspect / CheckProcessCode) acts on the scheduler/table,
        // not a mailbox, so it rides the surviving raw per-scheduler inbox.
        if is_cross_sched_delivery(&signal) {
            outbox.record_activity();
            return self.deliver_cross_sched_via_producer(outbox, &signal);
        }
        // Raw coordination acts on scheduler-owned process state. PendingSpawn
        // publishes its exact directory home before the static override, so a
        // concurrently running pure-home sibling must forward to that live
        // owner instead of answering against an absent local record. Only a pid
        // without a live fixed route uses the placement fallback.
        let Some(home) = self.coordination_owner_home(exact_target) else {
            // The inactive movement precursor has a live row but no selected
            // fixed coordination owner. Consume the raw record fail-closed
            // instead of routing by placement or applying it on this sibling.
            return CrossSchedRouteOutcome::HandledWithoutTransfer;
        };
        if home == outbox.home {
            return CrossSchedRouteOutcome::NotRouted;
        }
        // Coordination signal (or no directory installed in the R2 routing unit
        // test drives the outbox without a directory): the per-scheduler inbox,
        // drained at the owning scheduler's next slot boundary. Enqueue-then-poke
        // so a woken sibling sees the signal already present. `wake_home` is
        // `None` only in that R2 test, which polls the inbox directly.
        outbox.record_activity();
        outbox.senders[home].send(signal);
        if let Some(wake) = &outbox.wake_home {
            wake(home);
        }
        CrossSchedRouteOutcome::TransferHandoff
    }

    /// Deliver a sibling-owned DELIVERY signal by the decoupled path:
    /// stage it into the receiver's stable producer, then post a
    /// payload-free exact-route [`CrossSchedSignal::Wake`] using the observed
    /// placement home so the receiver can re-resolve,
    /// ingest the producer, and schedule the target.
    ///
    /// The caller has already confirmed the target is sibling-owned and the
    /// signal is a delivery signal ([`is_cross_sched_delivery`]). The signal's
    /// heap terms are already off-heap-detached by the transport contract (the
    /// same one the per-scheduler-inbox path relied on, because the terms cross a
    /// sibling thread that GCs independently), so staging them into the producer
    /// needs no further detach. This helper borrows the move-only envelope and
    /// clones only those detached identity, term, and operation fields that the
    /// producer takes into ownership.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn deliver_cross_sched_via_producer(
        &self,
        outbox: &CrossSchedOutbox,
        signal: &CrossSchedSignal,
    ) -> CrossSchedRouteOutcome {
        let target = signal.target().clone();
        let Some(_) = self.project_local_pid(&target) else {
            return CrossSchedRouteOutcome::NotRouted;
        };
        if outbox.routed_senders.is_none() {
            return CrossSchedRouteOutcome::NotRouted;
        }
        let route = match self.pid_directory.resolve_route(&target) {
            Ok(route) if !matches!(route.state(), ResolvedPidRouteState::Moving { .. }) => route,
            Ok(_) => return CrossSchedRouteOutcome::NotRouted,
            Err(PidMigrationError::NotLive) => {
                // Dead target: directory absence is the liveness oracle (the directory
                // holds every live process). A `Monitor` of a dead pid delivers an
                // immediate `noproc` DOWN to the watcher (OTP's inline noproc DOWN);
                // every other delivery signal to a dead pid is the OTP dead-process
                // no-op (drop), matching the old drain arms, which no-op'd when
                // `get_mut(target)` missed.
                if let CrossSchedSignal::Monitor {
                    from,
                    mref,
                    target: watched,
                    registered_name,
                } = signal
                {
                    let object = match registered_name {
                        Some(name) => crate::MonitorObject::Name {
                            name: name.clone(),
                            node: AtomIndex::pack(self.local_node(), 0, 0),
                        },
                        None => crate::MonitorObject::Pid(watched.clone()),
                    };
                    return if self.deliver_noproc_down(outbox, from.clone(), mref.clone(), object) {
                        CrossSchedRouteOutcome::HandledWithoutTransfer
                    } else {
                        CrossSchedRouteOutcome::NotRouted
                    };
                }
                return CrossSchedRouteOutcome::NotRouted;
            }
            // Missing routes, corrupt state, and every stale/future authority
            // error are not evidence of death. Fail closed without staging or
            // redirecting the record.
            Err(_) => return CrossSchedRouteOutcome::NotRouted,
        };
        let producer = route.producer();
        match signal {
            CrossSchedSignal::Send {
                msg,
                token,
                priority,
                ..
            } => {
                // Reconstruct the sender's three-state token from the layer-4
                // transport shape and stage it verbatim, so a tokenless USER send
                // RESETS (and an active one INSTALLS) the receiver's active token
                // -- the prior tokenless `None` collapsed to PRESERVE, dropping the
                // reset across the seam. EEP-76: a priority-alias send stages into
                // the receiver's priority prefix (via the `priority` flag), not the
                // tail; ordinary sends (`priority == false`) tail-append as before.
                if !producer.stage_detached_message_token(
                    msg.clone(),
                    MsgToken::from_staged(token.clone()),
                    *priority,
                ) {
                    return CrossSchedRouteOutcome::HandledWithoutTransfer;
                }
            }
            CrossSchedSignal::Exit {
                from,
                reason,
                link_exit,
                priority,
                ..
            } => {
                if !producer.stage_detached_signal(StagedSignal::exit_detached(
                    from.clone(),
                    reason.clone(),
                    *link_exit,
                    *priority,
                )) {
                    return CrossSchedRouteOutcome::HandledWithoutTransfer;
                }
            }
            CrossSchedSignal::Link { from, .. } => {
                if !producer.stage_relationship_signal(Signal::Link { from: from.clone() }) {
                    return CrossSchedRouteOutcome::NotRouted;
                }
            }
            CrossSchedSignal::Unlink { from, id, .. } => {
                if !producer.stage_relationship_signal(Signal::Unlink {
                    from: from.clone(),
                    id: *id,
                }) {
                    return CrossSchedRouteOutcome::NotRouted;
                }
            }
            CrossSchedSignal::UnlinkAck { from, id, .. } => {
                if !producer.stage_relationship_signal(Signal::UnlinkAck {
                    from: from.clone(),
                    id: *id,
                }) {
                    return CrossSchedRouteOutcome::NotRouted;
                }
            }
            CrossSchedSignal::Monitor {
                from,
                mref,
                registered_name,
                ..
            } => {
                if !producer.stage_relationship_signal(Signal::Monitor {
                    ref_id: mref.clone(),
                    by: from.clone(),
                    registered_name: registered_name.clone(),
                }) {
                    let object = match registered_name {
                        Some(name) => crate::MonitorObject::Name {
                            name: name.clone(),
                            node: AtomIndex::pack(self.local_node(), 0, 0),
                        },
                        None => crate::MonitorObject::Pid(target),
                    };
                    return if self.deliver_noproc_down(outbox, from.clone(), mref.clone(), object) {
                        CrossSchedRouteOutcome::HandledWithoutTransfer
                    } else {
                        CrossSchedRouteOutcome::NotRouted
                    };
                }
            }
            CrossSchedSignal::Demonitor { mref, .. } => {
                if !producer.stage_relationship_signal(Signal::Demonitor {
                    ref_id: mref.clone(),
                }) {
                    return CrossSchedRouteOutcome::NotRouted;
                }
            }
            CrossSchedSignal::MonitorDown {
                mref,
                object,
                reason,
                ..
            } => {
                if !producer.stage_detached_signal(StagedSignal::down_detached(
                    mref.clone(),
                    object.clone().into(),
                    reason.clone(),
                )) {
                    return CrossSchedRouteOutcome::HandledWithoutTransfer;
                }
            }
            CrossSchedSignal::GroupLeader { group_leader, .. } => {
                if !producer.try_stage_signal(Signal::SetGroupLeader {
                    new_leader: group_leader.clone(),
                }) {
                    return CrossSchedRouteOutcome::NotRouted;
                }
            }
            CrossSchedSignal::SystemTask {
                requester,
                request_id,
                task,
                ..
            } => {
                let kind = match task {
                    dreamvm_resources::CrossSchedSystemTask::GarbageCollect { major } => {
                        SystemTaskKind::GarbageCollect {
                            mode: if *major {
                                crate::GcRequest::Major
                            } else {
                                crate::GcRequest::Minor
                            },
                        }
                    }
                    dreamvm_resources::CrossSchedSystemTask::CheckProcessCode { module } => {
                        SystemTaskKind::CheckProcessCode {
                            module: module.clone(),
                        }
                    }
                };
                if !producer.stage_detached_signal(StagedSignal::system_task_detached(
                    request_id.clone(),
                    requester.clone(),
                    kind,
                )) {
                    return CrossSchedRouteOutcome::NotRouted;
                }
            }
            // is_cross_sched_delivery gates this arm to the delivery variants only.
            other => unreachable!("non-delivery signal staged into a producer: {other:?}"),
        }
        outbox.record_delivery_stage();
        // Fault-injection seam (test-only, compiled out in the default build via the
        // `fault-inject` feature): stretch the gap between the producer stage and the
        // wake post to exercise a stale route observation.
        #[cfg(feature = "fault-inject")]
        dreamvm_resources::fault_inject::point(
            dreamvm_resources::fault_inject::Point::AfterStageBeforeWake,
        );
        // The static placement override is a placement hint only. It is consulted
        // after the resident miss above; the wake itself retains the
        // exact route observation that selected `producer`.
        let wake_home = outbox
            .staged_wake_home(&route)
            .expect("an admitted delivery route is not Moving");
        assert!(
            outbox.post_routed_wake(wake_home, route),
            "an admitted delivery lost its exact-route lane"
        );
        CrossSchedRouteOutcome::TransferHandoff
    }

    /// Deliver an immediate `noproc` DOWN to `watcher` for a `Monitor` of a pid
    /// that is already dead (absent from the directory). Mirrors the old drain
    /// arm's dead-target branch, but resolves the watcher through the producer
    /// path -- the watcher is alive (it just issued the monitor), so it is in the
    /// directory; stage the `Signal::Down` + `Wake` its home. `noproc` is an
    /// immediate atom (no process-local heap), so it crosses without detaching.
    /// Returns whether that local transfer was admitted and paired with a wake.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn deliver_noproc_down(
        &self,
        outbox: &CrossSchedOutbox,
        watcher: Pid,
        mref: dreamvm_term::Ref,
        object: crate::MonitorObject,
    ) -> bool {
        let Some(_) = self.project_local_pid(&watcher) else {
            return false;
        };
        let Ok(route) = self.pid_directory.resolve_route(&watcher) else {
            return false;
        };
        if matches!(route.state(), ResolvedPidRouteState::Moving { .. }) {
            return false;
        };
        let noproc =
            Term::atom_indexed(self.atom_table().intern("noproc").expect("atom table cap"));
        if route.producer().try_stage_signal(Signal::Down {
            ref_id: mref,
            object,
            reason: noproc,
        }) {
            outbox.record_delivery_stage();
            let watcher_home = if self.contains(&watcher) {
                outbox.home
            } else {
                outbox
                    .staged_wake_home(&route)
                    .expect("an admitted DOWN route is not Moving")
            };
            assert!(
                outbox.post_routed_wake(watcher_home, route),
                "an admitted noproc DOWN lost its exact-route lane"
            );
            true
        } else {
            false
        }
    }

    /// Fold `pid`'s staged cross-scheduler entries into its `Inbox`, routing each
    /// so the decoupled-delivery path preserves the owning-scheduler-only
    /// semantics the old cross-scheduler drain arms ran inline. This is the
    /// CONSUMER end of decoupled delivery: the owning scheduler is the single
    /// consumer of the stable producer.
    ///
    /// - A staged `{io_reply, Ref, Reply}` message hits the `io_reply_waiters`
    ///   trap-slot intercept (via [`Self::send_with_token`]) instead of the
    ///   mailbox. The intercept needs `&mut` table state (`demonitor`,
    ///   `pending_dist_demonitors`), so it MUST run HERE on the owning scheduler,
    ///   not at the sender's stage point: this is why the intercept moved from
    ///   send-time to ingest-time.
    /// - Every other message pushes in arrival order.
    /// - Signals fold verbatim (arrival-ordered against the messages).
    ///
    /// Called at every point a process is about to observe its inbox (the interp
    /// signal drain) and when a `Wake` hint schedules it. With an initialized
    /// producer, the empty path performs one Acquire load and avoids the producer
    /// mutex. At `+S 1`, the producer slot remains uninitialized, so
    /// `Inbox::take_staged` bypasses `InboxProducer::take_staged` entirely.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn ingest(&mut self, pid: &Pid) {
        let staged = match self.get(pid) {
            Some(proc) => proc.inbox.take_staged(),
            None => return,
        };
        self.fold_staged(pid, staged);
    }

    /// Close relationship admission, then fold every delivery admitted first.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub(crate) fn close_inbox_and_ingest(&mut self, pid: &Pid) -> bool {
        let staged = match self.get(pid) {
            Some(proc) => proc.inbox.close_and_take_staged(),
            None => return false,
        };
        self.fold_staged(pid, staged);
        true
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn fold_staged(&mut self, pid: &Pid, staged: Vec<StagedEntry>) -> bool {
        let ingested = !staged.is_empty();
        for entry in staged {
            match entry {
                StagedEntry::Message {
                    term,
                    token,
                    priority,
                } => {
                    // send_msg_token_prio runs the io_reply intercept and
                    // otherwise pushes to the mailbox (front prefix when
                    // `priority`, else tail) -- arrival order is preserved
                    // because we route the taken buffer in its recorded order.
                    // The staged three-state `MsgToken` is forwarded verbatim (a
                    // cross-scheduler staging buffer only ever holds the
                    // `Undefined` / `Token` subset -- the `Nil` reset state
                    // collapsed to `None` at stage time via
                    // `into_installable_boxed` -- so this preserves that subset
                    // exactly). `priority` carries the EEP-76 flag across the
                    // scheduler seam (residual: a priority-alias send resolving to
                    // a sibling now stays priority instead of collapsing to
                    // ordinary).
                    self.send_msg_token_prio(pid, &term, token.into_token(), priority);
                }
                StagedEntry::Signal(signal) => {
                    if let Some(proc) = self.get_mut(pid) {
                        proc.inbox.push_signal((*signal).into_signal());
                    }
                }
            }
        }
        ingested
    }

    /// Ingest staged cross-scheduler entries for a cached local process key.
    ///
    /// This is the current-process receive fast lane. Empty ingests avoid the
    /// `ErlPid` node check and full-key recomputation while preserving the same
    /// routed message semantics as [`Self::ingest`] whenever staged work exists.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn ingest_by_local_key(&mut self, key: &LocalPidKey) {
        let Some(packed) = key.packed_for(&self.identity_domain) else {
            return;
        };
        let (pid, staged) = match self.processes.get_by_key(packed) {
            Some(proc) => {
                let staged = proc.inbox.take_staged();
                if staged.is_empty() {
                    return;
                }
                (proc.pid.clone(), staged)
            }
            None => return,
        };
        for entry in staged {
            match entry {
                StagedEntry::Message {
                    term,
                    token,
                    priority,
                } => {
                    self.send_msg_token_prio(&pid, &term, token.into_token(), priority);
                }
                StagedEntry::Signal(signal) => {
                    if let Some(proc) = self.processes.get_mut_by_key(packed) {
                        proc.inbox.push_signal((*signal).into_signal());
                    }
                }
            }
        }
    }

    /// Combined [`Self::ingest_by_local_key`] + signal check.
    ///
    /// Folds staged cross-scheduler entries and returns `true` if the process
    /// has pending signals after the fold. In the common case (no staged
    /// entries), this is a single read-only table lookup that also checks
    /// the signal queue, saving a separate lookup.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn ingest_by_local_key_and_check(&mut self, key: &LocalPidKey) -> bool {
        let Some(packed) = key.packed_for(&self.identity_domain) else {
            return false;
        };
        let (pid, staged) = match self.processes.get_by_key(packed) {
            Some(proc) => {
                let staged = proc.inbox.take_staged();
                if staged.is_empty() {
                    return proc.has_pending_signals();
                }
                (proc.pid.clone(), staged)
            }
            None => return false,
        };
        for entry in staged {
            match entry {
                StagedEntry::Message {
                    term,
                    token,
                    priority,
                } => {
                    self.send_msg_token_prio(&pid, &term, token.into_token(), priority);
                }
                StagedEntry::Signal(signal) => {
                    if let Some(proc) = self.processes.get_mut_by_key(packed) {
                        proc.inbox.push_signal((*signal).into_signal());
                    }
                }
            }
        }
        self.processes
            .get_by_key(packed)
            .is_some_and(|p| p.has_pending_signals())
    }

    /// Combined [`Self::ingest`] + signal check, the full-pid variant.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn ingest_and_check(&mut self, pid: &Pid) -> bool {
        let Some(key) = self.packed_local_pid_key(pid) else {
            return false;
        };
        let local_key = LocalPidKey {
            domain: self.identity_domain.clone(),
            packed: key,
        };
        self.ingest_by_local_key_and_check(&local_key)
    }
    /// poll-cell or the cross-scheduler reply route (the N>1 request/reply RESUME
    /// leg, K-A 5f).
    ///
    /// Called by every introspection serve point (the interp's
    /// `serve_pending_introspect`, the scheduler's off-slot serve, and the
    /// task-less reaper) AFTER it has built the reply term for a parked
    /// `PendingIntrospect`. There are two delivery paths, picked by where the
    /// requester is homed:
    ///
    /// - **Requester self-owned (every N=1 case + a same-scheduler N>1 pair).**
    ///   The trapped requester polls the request's in-process `IntrospectReply`
    ///   poll-cell; fill it directly via `cell.deliver(result)`. Byte-identical to
    ///   the pre-5f path -- at N=1 no outbox is installed, so this arm is always
    ///   taken.
    ///
    /// - **Requester sibling-owned (N>1, cross-scheduler request).** The requester
    ///   traps on a `introspect_reply_waiters[req_ref]` slot on ITS OWN scheduler
    ///   (the local poll-cell here is unobservable to it across threads). Route a
    ///   [`CrossSchedSignal::IntrospectReply`] to the requester's home inbox; that
    ///   scheduler's drain fills the requester's slot and wakes it. The
    ///   `result` term must already be off-heap-detached by the caller (the serve
    ///   point does this ahead of the target's GC), so it survives the inbox hop.
    ///
    /// The `result` is `clone`d only on the cross-scheduler path (the inbox needs
    /// an owned value); the local path moves it into the cell.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn route_or_deliver_introspect_reply(
        &self,
        requester: &Pid,
        req_ref: &dreamvm_term::Ref,
        result: Term,
        cell: &dreamvm_resources::cross_sched::IntrospectReply,
    ) {
        // Self-owned requester (every N=1 case): the in-process poll-cell is the
        // transport. `home_is_local` is the pure node check at N=1 (no outbox), so
        // this is always taken there -- byte-identical.
        if self.home_is_local(requester) {
            cell.deliver(result);
            return;
        }
        // Sibling-owned requester: route the reply back to its home scheduler so
        // its trapped BIF resumes. If the route fails (no outbox -- cannot happen
        // when `home_is_local` is false -- or a remote-node requester, which never
        // originates a local cross-scheduler introspect), fall back to the cell so
        // the reply is not lost.
        let signal = CrossSchedSignal::IntrospectReply {
            target: requester.clone(),
            req_ref: req_ref.clone(),
            result: dreamvm_term::OffHeapTerm::detach(&result),
        };
        if !self.try_route_cross_sched(signal) {
            cell.deliver(result);
        }
    }

    /// Route scheduler control directly to a specific scheduler's inbox by home
    /// index.
    ///
    /// Unlike [`Self::try_route_cross_sched`], which resolves the destination
    /// from a signal's target pid, scheduler-local controls such as
    /// `AccessTimer` name the owning home directly. Returns `false` when no
    /// outbox is installed or the home is out of range.
    ///
    /// Pokes the destination's `wake_home` waker after enqueuing through the same
    /// always-installed wakeup edge [`Self::try_route_cross_sched`] uses.
    pub(crate) fn route_control_to_home(&self, home: usize, signal: CrossSchedSignal) -> bool {
        self.state.route_control_to_home(home, signal)
    }

    /// Install a newly minted runtime-helper process at an existing pid.
    ///
    /// This acquires a fresh VM-wide admission slot and publishes the process
    /// only after admission succeeds.
    #[doc(hidden)]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn try_install_process(&mut self, process: Process) -> Result<(), SpawnLimitError> {
        self.try_install_process_inner(process)
    }

    /// Install one migration process seat at an existing pid.
    #[doc(hidden)]
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn try_install_process(
        &mut self,
        process: ProcessAdmission,
    ) -> Result<(), SpawnLimitError> {
        self.try_install_process_inner(process)
    }

    fn try_install_process_inner(&mut self, process: StoredProcess) -> Result<(), SpawnLimitError> {
        let reservation = self
            .pid_directory
            .reserve_existing(stored_process(&process).pid.clone())
            .map_err(|_| SpawnLimitError)?;
        self.install_reserved_process_inner(process, reservation);
        Ok(())
    }

    /// Install a runtime-helper process whose VM slot was reserved before its
    /// pid became observable.
    #[doc(hidden)]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn install_reserved_process(&mut self, process: Process, reservation: FreshPidReservation) {
        self.install_reserved_process_inner(process, reservation);
    }

    /// Install one migration process seat under an existing reservation.
    #[doc(hidden)]
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn install_reserved_process(
        &mut self,
        process: ProcessAdmission,
        reservation: FreshPidReservation,
    ) {
        self.install_reserved_process_inner(process, reservation);
    }

    fn install_reserved_process_inner(
        &mut self,
        process: StoredProcess,
        mut reservation: FreshPidReservation,
    ) {
        let pid = stored_process(&process).pid.clone();
        let key = self
            .packed_local_pid_key(&pid)
            .expect("an installed process must retain this VM's PID authority");
        assert!(
            self.processes.get_by_key(key).is_none(),
            "an installed process cannot replace a resident process"
        );
        assert!(reservation.belongs_to(&self.pid_directory));
        assert_eq!(reservation.pid(), &pid);
        let route = self.inbox_directory.as_ref().map(|_| {
            let home = self
                .cross_sched_home()
                .expect("an installed inbox directory requires a scheduler home");
            (home, stored_process(&process).inbox.producer())
        });
        reservation
            .prepare_publication(route, PublicationPhase::Active)
            .unwrap_or_else(|error| {
                panic!("a reserved process requires a fresh publication slot: {error:?}")
            });
        if !stored_process(&process).pending_work_limits().is_empty() {
            self.pending_work_limited_processes.insert(key);
        }
        self.processes.insert(key, process);
        reservation.publish();
    }

    /// Whether `pid` has a live `Process` record in this table.
    ///
    /// This named alias keeps scheduler routing code explicit about checking
    /// physical residency rather than node-wide liveness.
    pub fn owns(&self, pid: &Pid) -> bool {
        self.contains(pid)
    }

    // -----------------------------------------------------------------------
    // Spawn
    // -----------------------------------------------------------------------

    /// Prepare a parentless ordinary process without publishing its pid.
    ///
    /// This is the narrow process-side foundation used by direct scheduler
    /// admission. It is intentionally not the BEAM `spawn` path: a BEAM child
    /// whose executable payload is not ready must use the already-published
    /// [`SpawnIntent`] protocol instead.
    ///
    /// Exact resident-map and conditional pending-limit capacity is retained
    /// before the joined directory reserves `+P`, mints a nonwrapping pid, and
    /// installs its private generation cell. The returned [`ReservedProcess`]
    /// keeps that move-only reservation while the scheduler constructs the
    /// interpreter task. A failed later preparation can drop the token to
    /// restore admission and remove the private cell without making the minted
    /// pid discoverable.
    /// PID numbers themselves are monotonic and are not reused after an
    /// abandoned private candidate.
    ///
    /// # Errors
    ///
    /// Returns [`SpawnLimitError`] when capacity cannot be retained or the
    /// VM-wide `+P` limit has been reached. No pid is externally visible and no
    /// admission slot remains consumed on error.
    ///
    #[doc(hidden)]
    pub fn reserve_direct_process(
        &mut self,
        opts: SpawnOpts,
    ) -> Result<ReservedProcess, SpawnLimitError> {
        self.reserve_private_process(opts, PublicationPhase::Active)
    }

    /// Reserve one exact host child without publishing it as active.
    ///
    /// The child transaction publishes this candidate as `PendingSpawn` only
    /// after its execution payload is prepared, then activates the same
    /// directory generation after its scheduler attachment is seated.
    #[doc(hidden)]
    pub fn reserve_child_process(
        &mut self,
        opts: SpawnOpts,
    ) -> Result<ReservedProcess, SpawnLimitError> {
        self.reserve_private_process(opts, PublicationPhase::PendingSpawn)
    }

    /// Retain resident capacity and this table's seat before admitting a pid.
    ///
    /// RESIDENT-AWARE: the state method of the same name reserves the `+P` seat
    /// and builds the process, and nothing more. This owner wraps it with three
    /// things only a resident owner can supply, which is why both public
    /// reservers here take one argument fewer than their state counterparts:
    /// the resident map and pending-work-limited set are grown BEFORE `+P`
    /// admission so a retained seat cannot be stranded by a later allocation
    /// failure; the physical resident home is derived from this owner's own
    /// routing rather than named by the caller; and the reservation is bound to
    /// this table's unforgeable seat authority, so a sibling cannot seat it.
    ///
    /// A store-backed owner owes all three: arena and limited-set capacity, its
    /// configured home, and its own seating authority.
    fn reserve_private_process(
        &mut self,
        opts: SpawnOpts,
        publication_phase: PublicationPhase,
    ) -> Result<ReservedProcess, SpawnLimitError> {
        let has_pending_work_limits = !opts.pending_work_limits.is_empty();
        self.processes.try_reserve(1).map_err(|_| SpawnLimitError)?;
        if has_pending_work_limits {
            self.pending_work_limited_processes
                .try_reserve(1)
                .map_err(|_| SpawnLimitError)?;
        }

        // Capacity is already retained, so +P admission cannot be stranded by
        // a later typed resident-map allocation.
        let resident_home = self.cross_sched_home().unwrap_or(0);
        let mut reserved =
            self.state
                .reserve_private_process(opts, publication_phase, resident_home)?;
        reserved.bind_table_seat(Arc::clone(&self.table_seat_authority));
        Ok(reserved)
    }

    /// Activate one exact direct child after its scheduler attachment is seated.
    #[doc(hidden)]
    pub fn activate_child_process(
        &mut self,
        pid: &Pid,
        generation: DirectoryGeneration,
        active_status: ProcessStatus,
    ) -> Result<(), PidActivationError> {
        let key = self
            .packed_local_pid_key(pid)
            .ok_or(PidActivationError::ForeignPid)?;
        let activation = self
            .state
            .pid_directory
            .prepare_pending_spawn_activation(pid, generation)?;
        let process = self
            .processes
            .get_mut_by_key(key)
            .ok_or(PidActivationError::NotLive)?;
        if process.status != ProcessStatus::Created {
            return Err(PidActivationError::NotPendingSpawn);
        }
        assert!(
            matches!(
                active_status,
                ProcessStatus::Runnable | ProcessStatus::TrapWaiting
            ),
            "a direct child activates only as a native host or parked fiber"
        );
        process.status = active_status;
        activation.publish();
        Ok(())
    }

    /// Spawn a new process with default options.
    ///
    /// Returns the new process's canonical PID. The process starts in
    /// `Runnable` state (ready for the scheduler to pick up).
    ///
    /// **Internal-use only.** This convenience panics when the process limit is
    /// reached. BEAM code paths must use [`Self::try_spawn`] so they can map the
    /// typed error correctly.
    ///
    /// # Spawn steps
    ///
    /// 1. Issue a new PID from the generator.
    /// 2. Allocate the `Process` struct with empty heap, mailbox, links,
    ///    and monitors.
    /// 3. Insert into the process table.
    /// 4. Set status to `Runnable`.
    ///
    /// OTP citation: `erl_process.c::create_process` -- the PID counter is
    /// incremented, a new PCB is allocated, and the process is enqueued on
    /// the run queue.
    ///
    /// # Panics
    ///
    /// Panics when the `+P` process limit is reached ([`SpawnLimitError`]).
    /// Use [`Self::try_spawn`] to handle that case instead of crashing.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn spawn(&mut self, opts: SpawnOpts) -> Pid {
        self.spawn_impl(None, opts, false, InitialExecution::Runnable)
            .expect("ProcessTable::spawn: +P process limit reached; use try_spawn to handle SpawnLimitError")
    }

    /// Spawn a new process, enforcing the `+P` limit.
    ///
    /// Returns [`SpawnLimitError`] when the table is full. The BIF layer maps
    /// it to `error:system_limit`.
    ///
    /// OTP: `bif.c::spawn_3` checks the return value of `create_process`
    /// (`erl_process.c`) and raises `EXC_SYSTEM_LIMIT` on failure.
    ///
    /// # Errors
    ///
    /// Returns [`SpawnLimitError`] when the `+P` process limit is reached.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn try_spawn(&mut self, opts: SpawnOpts) -> Result<Pid, SpawnLimitError> {
        self.spawn_impl(None, opts, false, InitialExecution::Runnable)
    }

    /// Admit a BEAM child with its pending execution payload already owned by
    /// the process record.
    ///
    /// The child is published as [`ProcessStatus::Created`]. The scheduler's
    /// spawn-intent drain consumes `intent`, installs the sole executable task,
    /// and transitions the child to [`ProcessStatus::Runnable`].
    ///
    /// # Errors
    ///
    /// Returns [`SpawnLimitError`] when the `+P` process limit is reached.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn try_spawn_beam(
        &mut self,
        opts: SpawnOpts,
        intent: SpawnIntent,
    ) -> Result<Pid, SpawnLimitError> {
        self.spawn_impl(None, opts, false, InitialExecution::PendingSpawn(intent))
    }

    /// Spawn a new process with `parent` recorded as the spawner, WITHOUT
    /// linking. Enforces the `+P` limit.
    ///
    /// This is the path for plain `spawn/1,3` and the no-link `spawn_opt`
    /// forms: OTP's `erl_create_process` always records the spawning
    /// process and copies its group leader into the child
    /// (`so->group_leader` defaults to `parent->group_leader`) regardless
    /// of the link flag. A spawn path that drops the parent silently
    /// breaks GL inheritance -- every child becomes its own GL via
    /// `group_leader/0`'s self-fallback, and io_requests from the process
    /// tree are sent to the requesting process itself instead of the
    /// group / user_drv stack (the `dreamvm erl` shell hung on exactly
    /// this).
    ///
    /// OTP: `erl_create_process` (group-leader copy) and `spawn_3`.
    ///
    /// # Errors
    ///
    /// Returns [`SpawnLimitError`] when the `+P` process limit is reached.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn try_spawn_from(
        &mut self,
        parent_pid: &Pid,
        opts: SpawnOpts,
    ) -> Result<Pid, SpawnLimitError> {
        self.spawn_impl(
            Some(parent_pid.clone()),
            opts,
            false,
            InitialExecution::Runnable,
        )
    }

    /// Admit an unlinked BEAM child while recording its local spawner.
    ///
    /// Group-leader and sequential-trace inheritance match
    /// [`Self::try_spawn_from`], but the child remains
    /// [`ProcessStatus::Created`] until the scheduler consumes `intent`.
    ///
    /// # Errors
    ///
    /// Returns [`SpawnLimitError`] when the `+P` process limit is reached.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn try_spawn_beam_from(
        &mut self,
        parent_pid: &Pid,
        opts: SpawnOpts,
        intent: SpawnIntent,
    ) -> Result<Pid, SpawnLimitError> {
        self.spawn_impl(
            Some(parent_pid.clone()),
            opts,
            false,
            InitialExecution::PendingSpawn(intent),
        )
    }

    /// Spawn a new process and atomically link it to `parent`.
    ///
    /// The link is established before either process runs, closing the
    /// spawn-link race that bare `spawn` + `link` has.
    ///
    /// # Panics
    ///
    /// Panics when the `+P` process limit is reached. Use [`Self::try_spawn_link`]
    /// to handle [`SpawnLimitError`].
    ///
    /// OTP: `erlang:spawn_link/1,3` internally calls `erts_internal:create_process`
    /// with the `link` flag set so the link is established atomically at PCB
    /// creation time.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn spawn_link(&mut self, parent_pid: &Pid, opts: SpawnOpts) -> Option<Pid> {
        self.resident_pid(parent_pid)?;
        let child_pid = self
            .spawn_impl(
                Some(parent_pid.clone()),
                opts,
                true,
                InitialExecution::Runnable,
            )
            .expect("ProcessTable::spawn_link: +P process limit reached; use try_spawn_link to handle SpawnLimitError");
        Some(child_pid)
    }

    /// Spawn a new process and link it to `parent`, enforcing the `+P` limit.
    ///
    /// Returns `Ok(Some(pid))` on success, `Ok(None)` when the parent is not
    /// in the table (programmer error), and [`SpawnLimitError`] when the `+P`
    /// process limit is reached.
    ///
    /// # Errors
    ///
    /// Returns [`SpawnLimitError`] when the `+P` process limit is reached.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn try_spawn_link(
        &mut self,
        parent_pid: &Pid,
        opts: SpawnOpts,
    ) -> Result<Option<Pid>, SpawnLimitError> {
        if self.resident_pid(parent_pid).is_none() {
            return Ok(None);
        }
        let child_pid = self.spawn_impl(
            Some(parent_pid.clone()),
            opts,
            true,
            InitialExecution::Runnable,
        )?;
        Ok(Some(child_pid))
    }

    /// Admit a linked BEAM child with its pending execution payload installed
    /// before the child is published.
    ///
    /// Returns `Ok(Some(pid))` on success, `Ok(None)` when `parent_pid` is not
    /// resident, and [`SpawnLimitError`] when the `+P` process limit is reached.
    /// The child remains [`ProcessStatus::Created`] until the scheduler consumes
    /// `intent`.
    ///
    /// # Errors
    ///
    /// Returns [`SpawnLimitError`] when the `+P` process limit is reached.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn try_spawn_beam_link(
        &mut self,
        parent_pid: &Pid,
        opts: SpawnOpts,
        intent: SpawnIntent,
    ) -> Result<Option<Pid>, SpawnLimitError> {
        if self.resident_pid(parent_pid).is_none() {
            return Ok(None);
        }
        let child_pid = self.spawn_impl(
            Some(parent_pid.clone()),
            opts,
            true,
            InitialExecution::PendingSpawn(intent),
        )?;
        Ok(Some(child_pid))
    }

    /// Apply an inbound `DOP_SPAWN_REQUEST` from a remote node: spawn the child
    /// locally, record the MFA spawn intent + the wire-supplied group leader,
    /// and -- when the request carried the link option -- record the remote
    /// parent in the child's link set so the reverse `DOP_EXIT` fires on the
    /// child's death.
    ///
    /// This is the transport-neutral application step shared by both
    /// SPAWN_REQUEST adapters (the distribution single-peer path and the sched
    /// inbox-drain path). It does **not** flush the wire reply; the caller maps
    /// the returned [`DistSpawnOutcome`] to its own reply shape and is also
    /// responsible for inserting the `(child, remote_parent)` pair into the
    /// per-connection `dist_links` table when `link_setup` is `true` (that
    /// table lives in the dist layer, which the process table cannot reach).
    ///
    /// # Why a remote parent is not required in the local table
    ///
    /// The requester pid is on the *remote* node, so it is never in this
    /// node's process table. [`Self::try_spawn_link`] requires the parent
    /// locally and would return `Ok(None)` for a remote pid, rejecting every
    /// remote spawn-link. OTP instead creates the child unconditionally and
    /// records an external (`ERTS_LNK_TYPE_DIST_PROC`) link to the remote
    /// parent. We mirror that: spawn with no local parent, set the wire group
    /// leader, then insert the remote pid into the child's link set.
    ///
    /// # OTP citation
    ///
    /// `erl_create_process`: on `SPO_LINK` it calls
    /// `erts_link_external_create(ERTS_LNK_TYPE_DIST_PROC, child_id,
    /// parent_id)`, inserts into the child's link tree (`ERTS_P_LINKS(p)`) and
    /// the dist link table (`erts_link_dist_insert`), then replies with
    /// `dsflags |= ERTS_DIST_SPAWN_FLAG_LINK`.
    /// `dist.c case DOP_SPAWN_REQUEST` sets `so.parent_id = from` (the remote
    /// pid) and `so.group_leader = gl` from the wire (~2983-2999).
    ///
    /// # Monitor option
    ///
    /// When the request carries the `monitor` option, the remote requester
    /// monitors the new local child. OTP records this as an
    /// `ERTS_MON_TYPE_DIST_PROC` monitor keyed on the spawn ref, inserted into
    /// the child's `ERTS_P_MONITORS` (target side) AND the connection's monitor
    /// table. We mirror the target side: record
    /// `monitors_in[request_ref] = remote_watcher` so the child's exit walk
    /// emits a DOWN for the remote watcher. The caller inserts the parallel
    /// connection-level `dist_monitors` entry (which the process table cannot
    /// reach) that turns that DOWN into a `DOP_MONITOR_P_EXIT` on the wire,
    /// exactly the `dist_links` parallel for the link option.
    ///
    /// # Option validation
    ///
    /// `options` is the wire `Opts` list, validated here by
    /// [`ProcessState::parse_dist_spawn_opts`] BEFORE any child is created. A list
    /// outside the accepted set returns [`DistSpawnOutcome::BadOpt`] and
    /// spawns nothing; the caller answers `badopt` and keeps the connection.
    ///
    /// # Panics
    ///
    /// Never in practice: the final re-lookup of `child` (to read back its
    /// canonical pid) runs synchronously right after this same call spawned
    /// it, with no intervening yield or exit path that could remove it from
    /// this table.
    #[allow(clippy::too_many_arguments)]
    #[allow(clippy::too_many_arguments)]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn apply_dist_spawn_request(
        &mut self,
        remote_parent: &Pid,
        request_ref: &DreamRef,
        group_leader: Pid,
        module: AtomIndex,
        function: AtomIndex,
        args: Vec<Term>,
        options: &Term,
    ) -> DistSpawnOutcome {
        // The body lives on the owner seam, so both physical owners run it.
        crate::ResidentOwner::apply_dist_spawn_request(
            self,
            remote_parent,
            request_ref,
            group_leader,
            module,
            function,
            args,
            options,
        )
    }

    /// Internal spawn: issues PID, creates process, optionally links to parent.
    ///
    /// Returns a typed error before allocating a pid or publishing state.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn spawn_impl(
        &mut self,
        parent: Option<Pid>,
        opts: SpawnOpts,
        link_to_parent: bool,
        initial_execution: InitialExecution,
    ) -> Result<Pid, SpawnLimitError> {
        // Check the +P cap before allocating a PID.
        // OTP source: `bif.c::spawn_3` checks `create_process` return value;
        // `erl_process.c::create_process` returns NULL when `erts_max_processes`
        // is hit.
        let mut reservation = self
            .pid_directory
            .reserve_fresh()
            .map_err(|_| SpawnLimitError)?;

        let has_pending_work_limits = !opts.pending_work_limits.is_empty();
        let pid = reservation.pid().clone();
        let (id, serial) = pid
            .local_parts(&self.identity_domain)
            .expect("a PID-directory reservation belongs to this VM");
        let local_key = PackedLocalPidKey::from_parts(id, serial);
        let defaults = self.spawn_defaults.get();
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let mut process =
            Process::new_with_defaults(self.identity_domain.clone(), pid.clone(), opts, &defaults);
        #[cfg(feature = "term-heap-kernel-migration")]
        let mut process = Process::new_with_defaults_in_term_domain(
            self.identity_domain.clone(),
            pid.clone(),
            opts,
            &defaults,
            &self.term_domain_lease,
        )
        .map_err(|_| SpawnLimitError)?;
        let pending_spawn = {
            let process = stored_process_mut(&mut process);
            process.parent = parent.clone();
            match initial_execution {
                InitialExecution::Runnable => {
                    process.status = ProcessStatus::Runnable;
                    false
                }
                InitialExecution::PendingSpawn(intent) => {
                    process.status = ProcessStatus::Created;
                    process.spawn_intent = Some(intent);
                    true
                }
            }
        };

        if link_to_parent && let Some(ref p_pid) = parent {
            // Add the link from child to parent before inserting.
            stored_process_mut(&mut process)
                .rare_mut()
                .links
                .insert(p_pid.clone());
        }

        // Configure the already-private directory cell before installing local
        // state. Neither liveness nor routing is visible until the complete
        // local process state is ready.
        let route = self.inbox_directory.as_ref().map(|_| {
            let home = self
                .cross_sched_home()
                .expect("an installed inbox directory requires a scheduler home");
            (home, stored_process(&process).inbox.producer())
        });
        reservation
            .prepare_publication(
                route,
                if pending_spawn {
                    PublicationPhase::PendingSpawn
                } else {
                    PublicationPhase::Active
                },
            )
            .map_err(|_| SpawnLimitError)?;

        self.processes.insert(local_key, process);
        if pending_spawn {
            self.pending_work.spawn_intents.publish(&pid);
        }
        if has_pending_work_limits {
            self.pending_work_limited_processes.insert(local_key);
        }

        // Inherit group leader from the parent at spawn time
        // (`erl_create_process` in OTP sets `child->group_leader =
        // parent->group_leader`). A child whose parent has no GL set
        // inherits the parent's *own* pid as GL -- per `group_leader/0`'s
        // self()-fallback semantics, that's the value the parent itself
        // observes. Without this inheritance every spawned process would
        // self-report as its own GL, breaking i/o redirection in a process
        // tree (Phoenix endpoint workers all inherit the endpoint's GL so
        // `io:format` lands at the right port).
        if let Some(ref p_pid) = parent {
            let inherited = self
                .get(p_pid)
                .and_then(|p| p.group_leader.clone())
                .or_else(|| self.get(p_pid).map(|process| process.pid.clone()));
            if let Some(child_proc) = self.processes.get_mut_by_key(local_key) {
                child_proc.group_leader = inherited;
            }
        }

        // Inherit the parent's active seq_trace token at spawn.
        //
        // OTP `erl_create_process` (erl_process.c ~12790): when the parent holds
        // an active token (`have_seqtrace(SEQ_TRACE_TOKEN(parent))`) it bumps the
        // PARENT's serial (`seq_trace_update_serial(parent)`) and copies the
        // parent's now-bumped token into the child (`SEQ_TRACE_TOKEN(child) =
        // copy_struct(token)`). The child therefore runs under an inherited token
        // whose `From` is the parent and whose serial reflects the spawn; a
        // tokenless parent leaves the child tokenless. This is what lets a
        // spawn_link child's later exit carry a token the trapping parent can
        // install (see `exit_process`) -- without it the child is tokenless and a
        // trapping parent that installs the child's exit token would see `[]`.
        //
        // The child's copy detaches its label off-heap: the label lives in the
        // PARENT's arena, so a bare clone would dangle once the parent GCs (the
        // same C4 escape a sent token's label takes in `copy_message_home`).
        if let Some(ref p_pid) = parent {
            let inherited_token: Option<SeqTraceToken> = self.get_mut(p_pid).and_then(|process| {
                process.advance_seq_trace_for_send().map(|mut token| {
                    token.detach_label_off_heap();
                    token
                })
            });
            if let Some(tok) = inherited_token
                && let Some(child_proc) = self.processes.get_mut_by_key(local_key)
            {
                child_proc.inherit_seq_trace_token(tok);
            }
        }

        // Link the parent to the child (back-link).
        // v0.2 invariant: ProcessTable mutation is single-threaded; the
        // two-step link establishment (child.links first, then parent.links)
        // is atomic from the caller's perspective. v0.3 multi-thread access
        // must wrap both steps in a single critical section.
        if link_to_parent
            && let Some(ref p_pid) = parent
            && let Some(parent_proc) = self.get_mut(p_pid)
        {
            parent_proc.rare_mut().links.insert(pid.clone());
        }

        // This is the only fresh-spawn visibility point. Both inserts were
        // reserved and are now infallible under the retained shard guard. A
        // one-scheduler table publishes membership only; a scheduler set
        // publishes membership and its stable-producer route together.
        reservation.publish();

        Ok(pid)
    }

    // NOTE: spawn_impl's return type is intentionally Result<Pid, SpawnLimitError>
    // (not Option) because `spawn` and `spawn_link` need to distinguish the
    // "limit hit" case from the "parent not found" case.

    // -----------------------------------------------------------------------
    // Process table access
    // -----------------------------------------------------------------------

    /// Look up a process by PID.
    ///
    /// The wrapper must retain Internal provenance for this exact VM.
    pub fn get(&self, pid: &Pid) -> Option<&Process> {
        self.processes.get_by_key(self.packed_local_pid_key(pid)?)
    }

    /// Return cached lookup authority for an exact VM-local pid.
    ///
    /// The token retains this table's identity domain. A token from another VM
    /// is rejected even when its visible `(id, serial)` fields collide.
    pub fn local_pid_key(&self, pid: &Pid) -> Option<LocalPidKey> {
        Some(LocalPidKey {
            domain: self.identity_domain.clone(),
            packed: self.packed_local_pid_key(pid)?,
        })
    }

    #[inline]
    fn packed_local_pid_key(&self, pid: &Pid) -> Option<PackedLocalPidKey> {
        let (id, serial) = pid.local_parts(&self.identity_domain)?;
        Some(PackedLocalPidKey::from_parts(id, serial))
    }

    /// Look up a process by a cached local pid key.
    pub fn get_by_local_key(&self, key: &LocalPidKey) -> Option<&Process> {
        self.processes
            .get_by_key(key.packed_for(&self.identity_domain)?)
    }

    /// Mutable lookup after exact VM-domain validation.
    pub fn get_mut(&mut self, pid: &Pid) -> Option<&mut Process> {
        let key = self.packed_local_pid_key(pid)?;
        self.processes.get_mut_by_key(key)
    }

    /// Mutable lookup by a cached local pid key.
    pub fn get_mut_by_local_key(&mut self, key: &LocalPidKey) -> Option<&mut Process> {
        let packed = key.packed_for(&self.identity_domain)?;
        self.processes.get_mut_by_key(packed)
    }

    /// Whether an exact VM-local PID is registered in the table.
    pub fn contains(&self, pid: &Pid) -> bool {
        self.get(pid).is_some()
    }

    // -----------------------------------------------------------------------
    // Per-suspender suspend / resume (erlang:suspend_process/1,2,
    // resume_process/1)
    // -----------------------------------------------------------------------

    /// Record a suspend of `target` by `suspender`, maintaining the per-caller
    /// nested count and the symmetric origin/target bookkeeping.
    ///
    /// Increments `suspender`'s count on `target`. The first suspend (total
    /// `0 -> 1`) transitions `target` to [`ProcessStatus::Suspended`], holding
    /// it off the run queue; later increments only bump the count. Returns the
    /// target's new total suspend count.
    ///
    /// Callers must already have verified `target` is alive and `suspender !=
    /// target` (both `badarg` at the BIF layer). OTP layers
    /// `ERTS_PSFLG_SUSPENDED` over the run state, and
    /// `erts_process_state2status` reports it ahead of `waiting`. DREAM folds
    /// that projection into one status, so the transition covers a plain
    /// [`ProcessStatus::Waiting`] receive as well as `Created`, `Runnable`, and
    /// `Running`. Messages still enter the mailbox, but `Suspended` is not wake
    /// eligible and they cannot publish a run-queue seat until the last resume.
    ///
    /// `TrapWaiting` and `Hibernated` remain outside this projection. Each has
    /// a distinct continuation protocol that cannot safely be reconstructed by
    /// the ordinary `Suspended -> Runnable` resume edge.
    ///
    /// OTP also pauses the process receive timer and BIF timers on the first
    /// active suspend, then restores each saved remaining duration on the last
    /// resume. DREAM does not yet preserve those paused durations. This method
    /// therefore supplies exact plain parked-receive holds, not timed-receive
    /// suspension parity.
    ///
    /// OTP: `erts_internal_suspend_process_2` (origin monitor insert/increment +
    /// `suspend_process`).
    pub fn suspend_target(&mut self, suspender: &Pid, target: &Pid) -> u32 {
        let total = {
            let Some(proc) = self.get_mut(target) else {
                return 0;
            };
            let total = proc.add_suspender(suspender.clone());
            if total == 1
                && matches!(
                    proc.status,
                    ProcessStatus::Created
                        | ProcessStatus::Runnable
                        | ProcessStatus::Running
                        | ProcessStatus::Waiting
                )
            {
                proc.status = ProcessStatus::Suspended;
            }
            total
        };
        // Origin half: remember that `suspender` is suspending `target`.
        if let Some(origin) = self.get_mut(suspender) {
            origin.rare_mut().suspending.insert(target.clone());
        }
        total
    }

    /// Record a resume of `target` by `suspender`, returning `Some(new_total)`
    /// or `None` if `suspender` was not currently suspending `target`.
    ///
    /// `None` is the BIF layer's `badarg` signal ("no previous suspend" --
    /// OTP's `resume_process_1` errors when the caller has no suspend monitor
    /// on the target). Decrements `suspender`'s count; when the target's total
    /// reaches `0` the process is transitioned back to [`ProcessStatus::Runnable`]
    /// and pushed onto [`Self::pending_wakeups`] so the scheduler re-enqueues
    /// it. While other suspenders remain, the target stays suspended.
    ///
    /// OTP: `resume_process_1`
    /// (origin monitor decrement; delete + resume at zero).
    pub fn resume_target(&mut self, suspender: &Pid, target: &Pid) -> Option<u32> {
        let (total, fully_clear) = {
            let proc = self.get_mut(target)?;
            let total = proc.remove_suspender(suspender)?;
            // Only return the target to the run queue when NO hold remains: a
            // process still parked on a busy distribution port (`dist_busy_ports`)
            // stays suspended even after its last `suspend_process` suspender
            // resumes it. `has_suspend_hold` folds both kinds.
            let fully_clear = total == 0 && !proc.has_suspend_hold();
            if fully_clear && proc.status == ProcessStatus::Suspended {
                proc.status = ProcessStatus::Runnable;
            }
            (total, fully_clear)
        };
        // Origin half: this suspender no longer suspends the target once its
        // own count hits zero. Re-check the target's per-suspender map because
        // the suspender may still hold other nested suspends on it.
        let still_suspending = self
            .get(target)
            .map(|p| p.is_suspended_by(suspender))
            .unwrap_or(false);
        if !still_suspending
            && let Some(origin) = self.get_mut(suspender)
            && let Some(r) = origin.rare_opt_mut()
        {
            r.suspending.remove(target);
        }
        // The target became schedulable; ask the scheduler to re-enqueue it.
        // Only when every hold cleared -- a dist-busy park keeps it parked.
        if fully_clear {
            self.pending_wakeups.push(target.clone());
        }
        Some(total)
    }

    /// Release every suspend held by `suspender` (called when it exits).
    ///
    /// For each `target` the dying `suspender` was suspending, drops the
    /// suspender's entry on the target; targets whose total thereby reaches `0`
    /// are resumed (status -> `Runnable`, pushed onto `pending_wakeups`). This
    /// mirrors OTP collapsing the dying process's origin suspend monitors and
    /// demonitoring the targets so an orphaned suspend cannot wedge a process
    /// off the run queue forever.
    ///
    /// OTP: `erts_proc_exit_handle_monitor` (origin `ERTS_MON_TYPE_SUSPEND` arm).
    pub fn release_suspends_by(&mut self, suspender: &Pid) {
        release_suspends_by(self, suspender);
    }

    /// Fully release a single suspend `suspender` held on `target`, resuming the
    /// target if its total suspend count thereby reaches zero.
    ///
    /// Drops the WHOLE nested count `suspender` held on `target` (on-exit cleanup
    /// semantics -- OTP's suspend-monitor DOWN releases the dead suspender's
    /// entire count, not one level). When the target's `suspenders` map empties
    /// and it was `Suspended`, it is transitioned back to `Runnable` and pushed
    /// onto [`Self::pending_wakeups`] so the scheduler re-enqueues it. A no-op if
    /// the target is gone or `suspender` held no suspend on it (idempotent).
    ///
    /// Shared by the local exit path ([`Self::release_suspends_by`]), the
    /// co-resident arm of [`Self::release_remote_suspends_by`], and the
    /// [`CrossSchedSignal::ReleaseSuspend`] drain arm on the target's owner.
    ///
    /// OTP: `erts_proc_exit_handle_monitor` (origin `ERTS_MON_TYPE_SUSPEND` arm).
    pub fn release_suspend_of(&mut self, suspender: &Pid, target: &Pid) {
        release_suspend_of(self, suspender, target);
    }

    /// Release every suspend the exiting `suspender` held on a SIBLING-owned
    /// target (#138), the cross-scheduler counterpart of
    /// [`Self::release_suspends_by`].
    ///
    /// The origin `ProcessRareState::suspending` set only tracks co-resident
    /// targets (its bookkeeping runs under the target's owning `&mut`); a
    /// cross-scheduler suspend records the target in
    /// `ProcessRareState::suspending_remote` instead, on the suspender side. On
    /// exit this drains that set and, for each target, either releases it INLINE
    /// (a target that resolves as co-resident) or routes a
    /// fire-and-forget [`CrossSchedSignal::ReleaseSuspend`] to its owner. A dead
    /// suspender must not wedge a sibling off the run queue forever -- OTP's
    /// suspend-monitor DOWN auto-resume, whose target may be on any scheduler.
    ///
    /// At N=1 (no outbox) `suspending_remote` is always empty -- no suspend ever
    /// routes cross-scheduler -- so this drains nothing and the exit path stays
    /// byte-identical.
    pub fn release_remote_suspends_by(&mut self, suspender: &Pid) {
        release_remote_suspends_by(self, suspender);
    }

    // -----------------------------------------------------------------------
    // Port-keyed `busy_dist_port` suspend / resume (distribution back-pressure)
    // -----------------------------------------------------------------------

    /// Park `sender` on the busy distribution port `dist_port` because it drove
    /// the peer's outbound queue over `+zdbbl` (`busy_dist_port` back-pressure).
    ///
    /// The PORT-keyed analogue of [`Self::suspend_target`]: idempotent per
    /// `(port, sender)` pair (a sender already parked on this port is a no-op),
    /// records the park on both the forward set (`ProcessRareState::dist_busy_ports`)
    /// and the reverse index (`ProcessTable::dist_port_suspends`), and transitions the
    /// sender to [`ProcessStatus::Suspended`] when it is in a schedulable run
    /// state -- holding it off the run queue exactly like an explicit
    /// `suspend_process/1`. A sender that is already suspended (whether by a
    /// `suspend_process` suspender or a park on another busy port) stays
    /// suspended; the park just adds a hold. A gone sender is a silent no-op.
    ///
    /// OTP: `erts_suspend`, which suspends the sending process (`ctx->c_p`) on
    /// the busy up-crossing and adds it to the distribution entry's suspended
    /// set.
    pub fn suspend_on_dist_port(&mut self, sender: &Pid, dist_port: &DreamPort) {
        // The body lives on the owner seam, so both physical owners run it.
        crate::ResidentOwner::suspend_on_dist_port(self, sender, dist_port);
    }

    /// Resume EVERY sender parked on `dist_port` because its outbound queue
    /// drained below `+zdbbl / 2` (`busy_dist_port` down-crossing).
    ///
    /// The PORT-keyed, resume-all counterpart of [`Self::resume_target`]:
    /// consumes the port's whole parked set at once, drops the port from each
    /// sender's forward set, and transitions any sender with no remaining hold
    /// ([`crate::Process::has_suspend_hold`]) back to [`ProcessStatus::Runnable`],
    /// pushing it onto [`Self::pending_wakeups`] so the scheduler re-enqueues it.
    /// A sender that is ALSO explicitly `suspend_process`-suspended, or parked on
    /// another still-busy port, stays suspended. Idempotent: a port with no
    /// parked senders is a no-op.
    ///
    /// OTP: the queue draining below `erts_dist_buf_busy_limit/2` triggers
    /// `erts_resume_processes(get_suspended_on_de(dep))`, resuming all senders
    /// suspended on the distribution entry in one shot.
    pub fn resume_dist_port(&mut self, dist_port: &DreamPort) {
        // The body lives on the owner seam, so both physical owners run it.
        crate::ResidentOwner::resume_dist_port(self, dist_port);
    }

    /// Whether `pid` refers to a process that is observably alive.
    ///
    /// Returns `true` only for processes in a pre-exit lifecycle state
    /// (`Created`, `Runnable`, `Running`, `Waiting`, `TrapWaiting`,
    /// `Hibernated`). A process in `Exiting(_)` or `Exited` reports
    /// `false`: from the caller's perspective the process is gone, even
    /// though the cleanup sequence may still be unwinding.
    ///
    /// This matches OTP's observable contract for process-introspection
    /// BIFs that touch `ERTS_PSFLG_EXITING` (process_info, link, monitor,
    /// is_process_alive, ...). OTP traps to a continuation that waits
    /// for the exit to complete and then reports the post-sync answer;
    /// DREAM has no trap-and-sync primitive at the BIF layer so we
    /// short-circuit by treating `Exiting` as not-alive. See `is_process_alive_1`
    /// and `process_info_aux`.
    ///
    /// New `ProcessStatus` variants force a deliberate decision: the
    /// exhaustive `match` below refuses to compile when a new variant is
    /// added without classifying it.
    pub fn is_alive(&self, pid: &Pid) -> bool {
        let Some(proc) = self.get(pid) else {
            return false;
        };
        match proc.status {
            ProcessStatus::Created
            | ProcessStatus::Runnable
            | ProcessStatus::Running
            | ProcessStatus::Waiting
            | ProcessStatus::TrapWaiting
            | ProcessStatus::Hibernated
            | ProcessStatus::Suspended => true,
            ProcessStatus::Exiting(_) | ProcessStatus::Exited => false,
        }
    }

    /// Liveness as observed by `erlang:is_process_alive/1`, honouring queued
    /// exit signals the target has not drained yet.
    ///
    /// `is_alive` reads the status flag directly. That is correct for an
    /// already-`Exiting` process, but it over-reports `true` for a process that
    /// is still nominally runnable yet carries an unprocessed *fatal* exit
    /// signal in its queue (e.g. the link-propagated `:shutdown` a just-exited
    /// parent left behind). OTP's `is_process_alive_1` routes the alive-request
    /// *through* the target's signal queue precisely so that earlier exit
    /// signal is processed first; the observer then sees the post-drain answer
    /// (`false`). We model that without a trap-and-sync primitive: if the target
    /// is otherwise alive but a queued exit would kill it on its next drain,
    /// report `false`.
    ///
    /// OTP: `is_process_alive_1` (the `ERTS_PSFLG_SIG_Q` trap-out branch).
    pub fn is_alive_observed(&self, pid: &Pid) -> bool {
        let Some(proc) = self.get(pid) else {
            // Not in THIS scheduler's table. At N>1 a genuinely-live process may
            // be statically placed on a sibling, so its `Process` record is
            // absent here. Consult the node-global live set for a LOCAL-node pid
            // (K-A chunk 5f): it holds every created-not-yet-exited local pid
            // regardless of home scheduler, and `is_process_alive` only needs the
            // boolean existence answer. A remote-node pid is never in the set
            // (it gates on local-node membership) -- it stays `false` here, which
            // matches OTP's net result when the dist query cannot reach it; true
            // remote liveness is the separate distribution path, untouched.
            //
            // The sibling-owned process is alive in the only sense this BIF asks
            // about (it exists and has not exited). We cannot read the sibling's
            // signal queue to apply the queued-fatal-exit refinement cross-thread;
            // that refinement only changes the answer in the narrow self-observed
            // race window (a linked parent just exited and the doomed peer has not
            // drained the link-exit). The owner scheduler still drains that exit
            // and removes the pid from the set, so the steady-state answer
            // converges; serving the live boolean here is the correct, hot-path
            // answer for a sibling-owned pid.
            //
            // At N=1 every local pid is self-owned and present in `processes`, so
            // this arm is never taken -- the answer is byte-identical to before.
            // The set is sharded; this locks only the key's own shard (read),
            // not a node-global lock.
            return self.pid_directory.live_set().contains(pid);
        };
        if !self.is_alive(pid) {
            return false;
        }
        !proc.inbox.pending_fatal_exit(proc.flags.trap_exit)
    }

    /// Number of live processes.
    pub fn len(&self) -> usize {
        self.processes.len()
    }

    /// Iterate the PIDs currently registered in the table.
    ///
    /// Scheduler-wide diagnostics and bounded maintenance passes use this when
    /// they genuinely need every resident identity. Pending spawn execution is
    /// served from its mutation-driven index instead of scanning this iterator.
    pub fn iter_pids(&self) -> impl Iterator<Item = Pid> + '_ {
        self.processes.pids()
    }

    /// Read every resident in turn without collecting their identities.
    ///
    /// The allocation-free enumeration a per-iteration scheduler question
    /// wants, where [`Self::iter_pids`] is for a caller that must keep the
    /// identities past the walk. The resident-store owner answers the same
    /// question through its own slot scan.
    pub fn visit_residents(&self, mut visit: impl FnMut(&Process)) {
        for (_pid, process) in self.processes.iter() {
            visit(process);
        }
    }

    /// The number of processes parked with a pending trap future.
    ///
    /// Identified by `TrapWaiting` status AND a non-`None` `pending_trap` -- the
    /// same predicate `Scheduler::has_pending_traps` gates on. Derived by scan,
    /// deliberately NOT a maintained counter: a scan cannot fall out of sync
    /// with the several park/clear/reap sites, and the trap set is small.
    /// This includes async socket and TLS traps as well as blocking/offload work,
    /// so it is scheduler bookkeeping rather than a blocking-pool utilization
    /// metric. O(n_processes).
    pub fn pending_trap_count(&self) -> usize {
        self.iter_pids()
            .filter(|pid| {
                self.get(pid)
                    .map(|p| p.status == ProcessStatus::TrapWaiting && p.pending_trap.is_some())
                    .unwrap_or(false)
            })
            .count()
    }

    /// Re-publish a still-pending spawn intent that could not be consumed yet.
    pub fn publish_spawn_intent(&mut self, pid: &Pid) {
        if let Some(exact_pid) = self.get(pid).map(|process| process.pid.clone()) {
            self.pending_work.spawn_intents.publish(&exact_pid);
        }
    }

    /// Take a spawn intent from a published candidate, if one is still present.
    pub fn take_spawn_intent(&mut self, pid: &Pid) -> Option<SpawnIntent> {
        self.processes
            .get_mut_by_key(self.packed_local_pid_key(pid)?)
            .and_then(|proc| proc.spawn_intent.take())
    }

    /// Published candidates whose processes may carry a pending spawn intent.
    ///
    /// This drains the publication index. Callers must still validate the
    /// process state because stale candidates are possible when work is served
    /// by another path before the scheduler consumes the index.
    pub fn pids_with_spawn_intents(&mut self) -> Vec<Pid> {
        self.pending_work.spawn_intents.drain()
    }

    /// Queue a parked introspection request and publish the target PID.
    ///
    /// Returning `true` is an acceptance guarantee: the request will either be
    /// served by the target or resolved by exit cleanup. An `Exiting` record is
    /// still present while links and monitors unwind, but it can no longer run
    /// an interpreter slot. Rejecting it here closes the exit-after-drain race
    /// where new work could otherwise be parked after cleanup had already
    /// resolved the target's accepted requests.
    pub fn push_pending_introspect(&mut self, pid: &Pid, request: PendingIntrospect) -> bool {
        let Some(proc) = self.get_mut(pid) else {
            return false;
        };
        if matches!(
            proc.status,
            ProcessStatus::Exiting(_) | ProcessStatus::Exited
        ) {
            return false;
        }
        proc.pending_introspect_mut().push(request);
        let exact_pid = proc.pid.clone();
        self.pending_work.introspect.publish(&exact_pid);
        true
    }

    /// Published candidates whose processes may carry parked introspection work.
    pub fn pids_with_pending_introspect(&mut self) -> Vec<Pid> {
        self.pending_work.introspect.drain()
    }

    /// Park a process on an async BIF trap and publish it to the scheduler.
    pub fn install_pending_trap(&mut self, pid: &Pid, future: TrapFuture) -> bool {
        let Some(proc) = self.get_mut(pid) else {
            return false;
        };
        proc.status = ProcessStatus::TrapWaiting;
        proc.pending_trap = Some(future);
        let exact_pid = proc.pid.clone();
        self.pending_work.traps.publish(&exact_pid);
        true
    }

    /// Re-publish a trap future that returned `Poll::Pending`.
    pub fn publish_pending_trap(&mut self, pid: &Pid) {
        if let Some(exact_pid) = self.get(pid).map(|process| process.pid.clone()) {
            self.pending_work.traps.publish(&exact_pid);
        }
    }

    /// Published candidates whose processes may carry an in-flight async trap.
    pub fn pids_with_pending_traps(&mut self) -> Vec<Pid> {
        self.pending_work.traps.drain()
    }

    /// Whether any trap candidate is currently published.
    ///
    /// Callers that only need a no-work fast gate can use this without
    /// draining the publication index. The eventual trap drain still validates
    /// each candidate because stale publications are possible.
    pub fn has_pending_trap_candidates(&self) -> bool {
        !self.pending_work.traps.is_empty()
    }

    /// Returns `true` if the table is empty.
    pub fn is_empty(&self) -> bool {
        self.processes.is_empty()
    }

    /// Clear every process's seq_trace token, resetting the node-wide
    /// sequential trace state. Drops each live process's installed token and
    /// the token attached to every queued mailbox message (keeping the
    /// positional `mailbox_tokens` lockstep with `mailbox`).
    ///
    /// Backs `erlang:system_flag(reset_seq_trace, true)` (what
    /// `seq_trace:reset_trace/0` calls). OTP's `bif.c::system_flag_2`
    /// `am_reset_seq_trace` arm walks the whole process table setting
    /// `seq_trace_token = NIL`, zeroing `seq_trace_clock` / `seq_trace_lastcnt`,
    /// and calling `erts_proc_sig_clear_seq_trace_tokens` to drop the tokens
    /// queued on in-flight messages.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn clear_all_seq_trace_tokens(&mut self) {
        for proc in self.processes.values_mut() {
            proc.reset_seq_trace_state();
            proc.inbox.clear_message_tokens();
        }
    }

    // -----------------------------------------------------------------------
    // Send
    // -----------------------------------------------------------------------

    /// Enqueue a message into the target process's mailbox with no seq_trace
    /// token (system messages, timer messages, internal delivery).
    ///
    /// Returns `false` if the target PID is not in the table (process has
    /// already exited; the message is silently dropped per BEAM semantics --
    /// `!` on a dead pid is not an error).
    ///
    /// Does NOT change the process status. Wakeup (re-enqueueing into the
    /// scheduler run queue) is the scheduler's responsibility: the scheduler
    /// inspects `ctx.wakeups` after each slot and publishes resident-store lane
    /// membership for any `Waiting` process that has a pending message. This
    /// keeps `ProcessTable` free of scheduler coupling.
    ///
    /// Use [`Self::send_with_token`] when the caller has a live seq_trace token
    /// (i.e. from `deliver_send` / `bif_send` paths).
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn send(&mut self, target: &Pid, msg: Term) -> bool {
        let trace_msg = if let Some(proc) = self.get_mut(target) {
            let trace = proc.flags.trace_flags != 0;
            let trace_msg = trace.then(|| msg.clone());
            #[cfg(feature = "test-observability")]
            let mailbox_target_state = MailboxTargetState::from_process(proc);
            proc.push_with_token(msg, None);
            #[cfg(feature = "test-observability")]
            {
                self.message_observation
                    .record_local_delivery(LocalDeliveryOutcome::ResidentAdmission);
                self.message_observation
                    .record_mailbox_enqueue(mailbox_target_state);
                self.message_observation.record_payload_copy();
            }
            trace_msg
        } else {
            #[cfg(feature = "test-observability")]
            self.message_observation
                .record_local_delivery(LocalDeliveryOutcome::DeadTargetDrop);
            return false;
        };
        if let Some(msg) = trace_msg {
            self.trace_message_enqueued(target, &msg);
        }
        true
    }

    /// Deliver a tokenless system message to `target` WHEREVER it currently lives,
    /// routing cross-scheduler when it is sibling-owned and waking it. The routed
    /// analogue of [`Self::send`] (which is local-only): this
    /// is the same `deliver_to_local_pid_routed` seam the timer-fire path uses.
    ///
    /// Used by tokenless VM messages whose receiver may be sibling-owned, such
    /// as async timer replies and `system_profile/2` events. Returns `false` only
    /// for a genuinely dead target (BEAM's silent drop). At N=1 (no outbox) this
    /// is the byte-identical local delivery.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn deliver_routed(&mut self, target: &Pid, msg: Term) -> bool {
        self.deliver_to_local_pid_routed(target.clone(), &msg, MsgToken::Undefined, true, false)
            .is_some()
    }

    /// Deliver a scheduler-admitted off-VM message to a resolved local process.
    ///
    /// An off-VM runtime operation has no executing BEAM process whose
    /// seq-trace state can be read. Treat the delivery as an ordinary tokenless
    /// user send, so it resets the receiver's seq-trace token, routes across
    /// scheduler ownership, and wakes the target without pretending the
    /// synthetic wire pid is resident.
    ///
    /// Runtime integrations must first resolve the exact local target.
    /// Ordinary BEAM and native-process sends continue to use
    /// [`Self::deliver_send`], which requires a resident executing sender.
    #[doc(hidden)]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn deliver_off_vm_send(&mut self, target: &Pid, message: &Term) -> bool {
        self.deliver_to_local_pid_routed(
            target.clone(),
            message,
            MsgToken::from_user_send(None),
            true,
            false,
        )
        .is_some()
    }

    /// Synchronous self-mailbox sweep with full `Keep`/`Remove`/`Forward`
    /// handling: the in-VM form of a caller-side `receive Pat -> ... after 0`
    /// drain over the running process's OWN mailbox.
    ///
    /// `who` is the sweeping process (it scans its own mailbox -- OTP never
    /// rewrites another process's mailbox cross-process). For each message in
    /// receive (FIFO) order, `decide` returns a [`SweepAction`]:
    ///
    /// - [`SweepAction::Keep`]: the message stays, keeping its relative receive
    ///   order. The receive cursor is left clean (rescans from the head next
    ///   receive), exactly as an `after 0` drain leaves it.
    /// - [`SweepAction::Remove`]: the message is dropped. No term crosses a
    ///   process boundary.
    /// - [`SweepAction::Forward`]: the message is removed here and re-sent
    ///   to `to` via [`ProcessTable::send`] (the `inet` `controlling_process/2`
    ///   ownership-handoff case). Routing through `send` is deliberate: it
    ///   inherits `push_with_token`'s C4 off-heap detach (and, on the target,
    ///   the cross-scheduler delivery machinery) so a term moving into another
    ///   process's arena is never left dangling. The forward is delivered with
    ///   no seq_trace token, matching `inet`'s plain-`!` re-send of buffered
    ///   socket data.
    ///
    /// Returns `(forwarded, removed)`: the count of messages re-sent to a live
    /// target via `Forward`, and the count dropped via `Remove`. A `Forward` to
    /// an already-dead pid is silently dropped (BEAM `!`-to-dead-pid semantics)
    /// and is NOT counted in `forwarded`. Returns `(0, 0)` if `who` is not in
    /// the table.
    ///
    /// A message's seq-trace token is removed with it. A `Forward` re-sends
    /// without a token, matching `inet`'s plain `!` send of buffered socket
    /// data.
    ///
    /// # OTP reference
    ///
    /// `lib/kernel/src/inet.erl` implements `tcp_sync_input` and
    /// `udp_sync_input` as self-mailbox `receive ... after 0` drains during
    /// `controlling_process/2` handoff.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn sweep_self_mailbox<D>(&mut self, who: &Pid, decide: D) -> (usize, usize)
    where
        D: FnMut(&Term) -> SweepAction<Pid>,
    {
        let Some(proc) = self.get_mut(who) else {
            return (0, 0);
        };

        // Excise Remove + Forward messages while retaining the order of the
        // remaining inbox. `Inbox::sweep` also resets the save pointer.
        let removed = proc.inbox.sweep(decide);

        // Collect the forward set before releasing the &mut borrow on `proc`,
        // so we can call `self.send` (which needs &mut self) for each.
        let mut forwards: Vec<(Pid, Term)> = Vec::new();
        let mut removed_count = 0usize;
        for r in removed {
            match r.action {
                SweepAction::Forward(to) => forwards.push((to, r.term)),
                SweepAction::Remove => removed_count += 1,
                // `Mailbox::sweep` never returns `Keep` in its removal stream.
                SweepAction::Keep => {}
            }
        }

        // Phase 2: re-send each forwarded message through the normal send path.
        // `send` performs the C4 detach via `push_with_token`; a dead target is
        // a silent drop (BEAM `!`-to-dead-pid), not counted as forwarded.
        let mut forwarded_count = 0usize;
        for (to, term) in forwards {
            if self.send(&to, term) {
                forwarded_count += 1;
            }
        }

        (forwarded_count, removed_count)
    }

    /// Enqueue a message into the target process's mailbox, attaching the
    /// provided seq_trace token to the message envelope.
    ///
    /// `token` should be `Some` only for local sends from a process with an
    /// active `seq_trace_token`; the caller should already have advanced the
    /// sender's process-local clock and passed the resulting event/wire
    /// snapshot here.
    ///
    /// Returns `false` if the target PID is unknown (dead/already exited).
    ///
    /// OTP analogue: `erts_queue_message` with `ERL_MESSAGE_TOKEN(mp)` set to
    /// the sender's token copy.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn send_with_token(
        &mut self,
        target: &Pid,
        msg: Term,
        token: Option<SeqTraceToken>,
    ) -> bool {
        // `Option<SeqTraceToken>` is the SYSTEM-delivery surface: a `None` token
        // means `am_undefined` (PRESERVE), matching OTP's `erts_queue_message`.
        // External callers (io replies, dist replies, drain fan-out) rely on
        // this preserve-on-tokenless mapping. A USER send that must RESET on a
        // tokenless sender goes through the three-state
        // [`Self::send_msg_token_prio`] with [`MsgToken::from_user_send`].
        self.send_msg_token_prio(target, &msg, MsgToken::from_opt(token), false)
    }

    /// Priority-aware, three-state form of [`Self::send_with_token`] (EEP-76).
    /// The `token` is the full tri-state [`MsgToken`]: `Undefined` (PRESERVE,
    /// system delivery), `Nil` (RESET, a tokenless USER send / signal), or
    /// `Token` (INSTALL). When `priority` is true the message is inserted ahead
    /// of ordinary mailbox traffic (`Process::push_priority_msg_token`);
    /// otherwise it tail-appends. `priority` is set only by the `erlang:send/3
    /// [priority]` path once the destination has resolved to an active priority
    /// alias, so every other caller keeps the ordinary tail-append behaviour.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn send_msg_token_prio(
        &mut self,
        target: &Pid,
        msg: &Term,
        token: MsgToken,
        priority: bool,
    ) -> bool {
        let Some(target_key) = self.packed_local_pid_key(target) else {
            return false;
        };
        // For the io_reply intercept below, a ReplyAs ref retains or regains
        // this VM's Internal provenance when it round-trips through a remote
        // group leader. `io_reply_waiters` therefore matches the stable
        // domain-and-reference identity rather than a rewritten wire
        // node/creation.
        let trace_receive = if let Some(proc) = self.processes.get_mut_by_key(target_key) {
            // Intercept `{io_reply, ReplyAs, Reply}` messages that match a
            // pending io_reply_waiters slot registered by the synchronous
            // io_request round-trip (io:format / io:get_line / io:setopts with
            // a Pid io_server). When the ref matches a waiter, fill the slot
            // and SHORT-CIRCUIT -- do NOT push the message to the mailbox.
            //
            // Why skip the mailbox: the slot is the rendezvous for the
            // `NativeOutcome::Trap` future (IoReplyFuture / IoReplyPassthrough).
            // Delivering the same message to the mailbox as well causes
            // catch-all receive clauses in io_server-adjacent modules (notably
            // epp.beam's `loop/1`) to see the stray `{io_reply, ...}` and
            // log "Epp: unknown '{io_reply,...}'" noise.  DREAM's design
            // replaces OTP's blocking `receive {io_reply, ...}` with the trap
            // slot; delivering twice defeats that substitution.
            //
            // When the ref is NOT in io_reply_waiters (legacy receive path or
            // an io_reply not originated by this BIF surface), the message
            // falls through to the normal mailbox push so that Erlang-side
            // receive clauses can still match it.
            //
            // OTP source: lib/stdlib/src/io.erl::execute_request/3 -- the
            // caller waits `receive {io_reply, MRef, Reply} -> Reply end`.
            // In real BEAM the message IS only in the mailbox (the process
            // must pop it there); DREAM's trap-slot design means the message
            // must reach exactly one destination: either the slot (matched
            // waiter) or the mailbox (unmatched / legacy path).
            if proc
                .rare_opt()
                .is_some_and(|r| !r.io_reply_waiters.is_empty())
                && let ReprView::Tuple(fields) = msg.view()
                && fields.len() == 3
                && matches!(fields[0].view(), ReprView::Atom(a) if a.atom().as_str() == "io_reply")
                && let ReprView::Ref(reply_as_ref) = fields[1].view()
                && let Some(slot) = proc
                    .rare_opt_mut()
                    .and_then(|r| r.io_reply_waiters.remove(reply_as_ref))
            {
                // The reply's cons spine is arena-resident in the sender's
                // (io-server's) collectable heap, but it is now handed to a
                // long-lived `Arc<Mutex>` the caller's trap future drains on
                // a later slot. Both heaps may collect between store and
                // poll, leaving the slot pointing at a bulk-reclaimed cell.
                // Copy it into the heap-independent off-heap `Box`-RAII form
                // so it survives detached from any process arena (the same
                // escape the message/ETS/exception boundaries already use).
                #[cfg(feature = "test-observability")]
                self.state.message_observation.record_off_heap_detach();
                let reply = dreamvm_term::OffHeapTerm::detach(&fields[2]);
                if let Ok(mut guard) = slot.lock() {
                    *guard = Some(reply);
                }
                // The io_request round-trip (`send_io_request_to_pid`)
                // monitored the io-server using `erl_ref` as the monitor ref
                // so a dead io-server resolves the trap (the F11 path). OTP's
                // `io.erl::execute_request/3` demonitors with `[flush]` the
                // instant the `{io_reply, Mref, Reply}` arrives:
                //   `receive {io_reply, Mref, Reply} ->
                //        erlang:demonitor(Mref, [flush]), ...`
                // Without this, every io:format leaks a monitor on the GL,
                // and a later io-server exit drops a spurious
                // `{'DOWN', Ref, process, Pid, normal}` into the caller's
                // mailbox -- a do-nothing escript accumulated several DOWNs
                // C BEAM never produces. Capture the monitor target now (the
                // observer is this `send` target -- the caller awaiting the
                // reply) and demonitor+flush after the `proc` borrow ends.
                let monitor_ref = reply_as_ref.clone();
                let demonitor_target = proc
                    .rare_opt()
                    .and_then(|r| r.monitors_out.get(&monitor_ref).cloned());
                if let Some(mon_target) = demonitor_target {
                    let observer = proc.pid.clone();
                    // For a REMOTE io-server monitor (the synchronous remote
                    // io:format round-trip), the `self.demonitor` below only
                    // scrubs THIS side -- the peer's connection-side
                    // `local_monitors` entry must be cancelled with a
                    // DOP_DEMONITOR_P or it leaks one entry per remote
                    // io:format until nodedown. Queue it, mirroring
                    // bif_demonitor's remote arm. No-op for the common local
                    // io-server (the intercept above only matches an
                    // io_reply_waiters ref).
                    let target_pid = mon_target.process_pid().cloned();
                    match &mon_target {
                        OutgoingMonitorTarget::Pid(pid)
                            if pid.local_parts(&self.identity_domain).is_none() =>
                        {
                            self.pending_dist_demonitors.push(PendingDistDemonitor {
                                watcher: observer.clone(),
                                target: DistMonitorTarget::Pid(pid.clone()),
                                ref_: reply_as_ref.clone(),
                            });
                        }
                        OutgoingMonitorTarget::Name { name, node, .. } => {
                            self.pending_dist_demonitors.push(PendingDistDemonitor {
                                watcher: observer.clone(),
                                target: DistMonitorTarget::Name {
                                    node: node.atom().clone(),
                                    name: name.atom().clone(),
                                },
                                ref_: reply_as_ref.clone(),
                            });
                        }
                        OutgoingMonitorTarget::Pid(_) => {}
                    }
                    if let Some(target_pid) = target_pid {
                        self.demonitor(&observer, &target_pid, &MonitorRef(monitor_ref), true);
                    } else {
                        self.demonitor_without_pid(&observer, &MonitorRef(monitor_ref), true);
                    }
                }
                // Slot filled; skip mailbox delivery entirely.
                #[cfg(feature = "test-observability")]
                self.message_observation.record_io_reply_intercept();
                return true;
            }
            let trace_receive = proc.flags.trace_flags != 0;
            #[cfg(feature = "test-observability")]
            let mailbox_target_state = MailboxTargetState::from_process(proc);
            #[cfg(feature = "test-observability")]
            let copies_token_label = matches!(&token, MsgToken::Token(_));
            if priority {
                proc.push_priority_msg_token_ref(msg, token);
            } else {
                proc.push_msg_token_ref(msg, token);
            }
            #[cfg(feature = "test-observability")]
            {
                self.message_observation
                    .record_mailbox_enqueue(mailbox_target_state);
                self.message_observation.record_payload_copy();
                if copies_token_label {
                    self.message_observation.record_token_label_copy();
                }
            }
            trace_receive
        } else {
            return false;
        };
        if trace_receive {
            self.trace_message_enqueued(target, msg);
        }
        true
    }

    /// External-delivery shape: enqueue `msg` into `target`'s mailbox,
    /// flip status `Waiting -> Runnable` so the scheduler picks it up,
    /// and queue `target` on [`Self::pending_wakeups`].
    ///
    /// This is the canonical contract for any path that delivers a
    /// message from OUTSIDE the slot dispatch (retained distribution events,
    /// `drain_pending_nodeups`, future timer fires, ...).
    /// The signal-wakeup drain (`drain_table_signal_wakeups` in
    /// `dreamvm-sched`) only wakes processes already in `Runnable` or
    /// `Exiting`; in-slot paths flip Waiting -> Runnable before pushing
    /// to `pending_wakeups`, and external paths must do the same or
    /// the message rots in a mailbox the scheduler never re-examines.
    ///
    /// Returns the value of [`Self::send`]: `true` when delivered,
    /// `false` when the target pid is dead/unknown.
    ///
    /// OTP analogue: `erts_queue_message` is what dist's
    /// `erts_proc_lookup`/`erts_whereis_process` callers invoke;
    /// internally it raises the receiver's
    /// `ERTS_PROC_LOCKS_NEED_WRITE` bit so the scheduler sees the
    /// wakeup obligation atomically. Splitting `send` from
    /// "send + wake" lets in-slot paths build their own wakeup story
    /// (`op_send`'s `ctx.wakeups`) while external paths use the
    /// unified delivery shape.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn deliver_external(&mut self, target: &Pid, msg: Term) -> bool {
        self.deliver_external_with_token(target, msg, None)
    }

    /// Fire every `erlang:monitor_node/{2,3}` watch on `node` and retire it.
    ///
    /// Each outstanding watch produces one `{nodedown, Node}` message, in
    /// subscription order, and is then removed: OTP's node monitor is attached
    /// to the connection, so a later reconnect does not revive it and the
    /// caller must arm a new one. A process holding N watches on the same node
    /// receives N messages, matching
    /// `erl_proc_sig_queue.c::convert_to_nodedown_messages`, which loops the
    /// monitor's reference count.
    ///
    /// Distinct from the `monitor_nodes` subscriber fan-out, which survives
    /// nodedown and carries an Info term. Returns the number of messages
    /// delivered.
    ///
    /// OTP: `dist.c::monitor_node` (arming) and
    /// `erl_proc_sig_queue.c::convert_to_nodedown_messages` (the emit).
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn fire_node_monitors(&mut self, node: &erly_symbols::Atom) -> usize {
        let armed: Vec<(Pid, usize)> = self
            .iter_pids()
            .filter_map(|pid| {
                let count = self
                    .get(&pid)?
                    .rare_opt()?
                    .node_monitors
                    .iter()
                    .filter(|watched| *watched == node)
                    .count();
                (count > 0).then_some((pid, count))
            })
            .collect();

        let mut delivered = 0;
        for (pid, count) in armed {
            if let Some(proc) = self.get_mut(&pid) {
                proc.rare_mut()
                    .node_monitors
                    .retain(|watched| watched != node);
            }
            let msg = Term::tuple(vec![
                Term::atom(erly_symbols::Atom::known("nodedown")),
                Term::atom(node.clone()),
            ]);
            for _ in 0..count {
                if self.deliver_external(&pid, msg.clone()) {
                    delivered += 1;
                }
            }
        }
        delivered
    }

    /// Deliver an inbound distribution message through a local process or
    /// off-VM channel alias.
    ///
    /// This is the semantic door for `DOP_ALIAS_SEND` and the message arm of
    /// `DOP_ALTACT_SIG_SEND`: it resolves the node-global alias, gates EEP-76
    /// priority on the alias kind, classifies the receiver's seq_trace-token
    /// action from the wire token, and routes a process alias to its current
    /// scheduler owner. Channel aliases retain their one-shot completion
    /// behavior. An absent alias is a silent drop.
    ///
    /// `wire_token` is the raw ETF token term carried by `DOP_ALIAS_SEND_TT`
    /// (op 34, `token = tuple[4]`) or by `DOP_ALTACT_SIG_SEND` (op 37) with the
    /// `ERTS_DOP_ALTACT_SIG_FLG_TOKEN` bit set, and `None` for the tokenless
    /// forms (op 33, and op 37 without the TOKEN bit) that OTP queues with a
    /// `NIL` token. An alias send is a USER message, so the classification is
    /// the same three-way one [`Self::deliver_external_user`] documents:
    /// INSTALL a decodable token, RESET otherwise -- never PRESERVE.
    ///
    /// Callers with no wire in front of them (a native-host or off-VM send to a
    /// local alias) pass `None`: a tokenless local user send resets the
    /// receiver's token exactly as a tokenless inbound one does.
    ///
    /// OTP reference: `dist.c` `case DOP_ALIAS_SEND_TT` and the
    /// `DOP_ALTACT_SIG_SEND` message arm both reach
    /// `erts_proc_sig_send_dist_altact_msg(from, to, edep, ede_hfrag, token,
    /// prio)`, whose `token` argument is this parameter.
    #[doc(hidden)]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn deliver_external_alias(
        &mut self,
        alias: &DreamRef,
        msg: Term,
        wire_token: Option<Term>,
        priority: bool,
    ) -> bool {
        if alias.local_parts(&self.identity_domain).is_none() {
            return false;
        }
        if let Some(owner) = self.resolve_alias(alias) {
            let is_prio = priority && self.is_priority_alias(alias);
            let decoded = wire_token
                .as_ref()
                .and_then(SeqTraceToken::try_from_dist_term);
            return self
                .deliver_alias_msg_routed(
                    owner,
                    alias.clone(),
                    msg,
                    MsgToken::from_user_send(decoded),
                    true,
                    is_prio,
                )
                .is_some();
        }
        if let Some(sender) = self.take_channel_alias(alias) {
            sender.send(msg);
            return true;
        }
        false
    }

    /// Priority-aware form of [`Self::deliver_external_user`] (EEP-76).
    ///
    /// Delivers an inbound-distribution USER message to a local `target`,
    /// inserting it into the mailbox's priority prefix when `priority` is set.
    /// Used by the dist alias-send apply path for a remote
    /// `erlang:send(PrioAlias, Msg, [priority])` that arrived as
    /// `DOP_ALTACT_SIG_SEND` with the PRIO flag: the caller has already
    /// confirmed the resolved alias is an active priority alias (OTP's
    /// receiver-side `prio & ERTS_ML_FLG_PRIO_ALIAS` gate), so `priority` here is
    /// the already-gated verdict.
    ///
    /// `wire_token` classifies the receiver's seq_trace-token action exactly as
    /// in [`Self::deliver_external_user`]: `Some` (an op-34 `DOP_ALIAS_SEND_TT`
    /// or op-37 TOKEN-flagged control tuple) INSTALLs, `None` (the tokenless
    /// forms OTP queues with a `NIL` token) RESETs. A user message never
    /// preserves.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn deliver_external_user_prio(
        &mut self,
        target: &Pid,
        msg: Term,
        wire_token: Option<Term>,
        priority: bool,
    ) -> bool {
        let decoded = wire_token
            .as_ref()
            .and_then(SeqTraceToken::try_from_dist_term);
        if !self.send_msg_token_prio(target, &msg, MsgToken::from_user_send(decoded), priority) {
            return false;
        }
        self.wake_external_delivery(target);
        true
    }

    /// Generate a wakeup obligation for `target` after an external delivery, but
    /// only when the receiver was actually parked. A Runnable / Running process is
    /// already scheduled (or about to be) and will pick up the message at its next
    /// signal drain; pushing into `pending_wakeups` for it would just feed the
    /// owner a redundant wake nomination. The resident store's membership
    /// transition is idempotent, but avoiding the nomination saves the extra
    /// lookup. Shared by every `deliver_external*` door.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn wake_external_delivery(&mut self, target: &Pid) {
        let Some(key) = self.packed_local_pid_key(target) else {
            return;
        };
        let needs_wake = matches!(
            self.processes.get_mut_by_key(key),
            Some(proc) if proc.wake_eligible()
        );
        if needs_wake {
            if let Some(proc) = self.processes.get_mut_by_key(key) {
                proc.status = ProcessStatus::Runnable;
            }
            if let Some(process) = self.processes.get_by_key(key) {
                self.pending_wakeups.push(process.pid.clone());
            }
        }
    }

    /// Deliver `msg` to a local `target`'s mailbox carrying a `NIL` seq_trace
    /// token (RESET semantics), returning the delivered-to pid for a wakeup
    /// obligation (`None` if the target is gone).
    ///
    /// The port-exit hop. OTP's `erts_deliver_port_exit` -> `send_gen_exit_signal`
    /// is reached with `c_p == NULL`, so the exit signal's token is hard-coded
    /// `NIL` and no seq_trace event fires (`seq_trace == false`). On
    /// receiving the `{'EXIT', Port, Reason}` message, a token-owning port owner
    /// therefore RESETS its active token to `[]` (OTP `remove_message` `NIL`
    /// branch). Distinct from [`Self::send`] (which delivers `am_undefined` /
    /// PRESERVE) and from [`Self::send_with_token`] (a plain / dist send).
    ///
    /// Status flips + run-queue re-enqueue are the caller's responsibility (the
    /// interp `port_close` intercept pushes the returned pid onto `ctx.wakeups`),
    /// mirroring the `deliver_send(_, wake_target_on_success = false)` contract.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn deliver_exit_reset(&mut self, target: &Pid, msg: Term) -> Option<Pid> {
        let key = self.packed_local_pid_key(target)?;
        let trace_receive = {
            let proc = self.processes.get_mut_by_key(key)?;
            let trace = proc.flags.trace_flags != 0;
            proc.push_with_nil_token(msg.clone());
            trace
        };
        if trace_receive {
            self.trace_message_enqueued(target, &msg);
        }
        Some(target.clone())
    }

    /// Token-carrying variant of [`Self::deliver_external`] for inbound
    /// distribution messages that carry a seq_trace token (`DOP_SEND_TT` /
    /// `DOP_SEND_SENDER_TT`).
    ///
    /// `token` is the raw wire token term (a 5-tuple `{Flags, Label, Serial,
    /// Sender, LastCnt}`). When `Some`, it is decoded via
    /// `SeqTraceToken::try_from_dist_term` and attached to the message
    /// envelope via `send_with_token`. Malformed tokens are silently dropped
    /// (the message is still delivered without a token), matching OTP's
    /// resilience policy for user-supplied dist messages.
    ///
    /// OTP analogue: `erts_queue_dist_message(rp, locks, edep, ede_hfrag, token, from)`
    /// in `dist.c` -- the `token` arg maps to our `token` parameter here.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn deliver_external_with_token(
        &mut self,
        target: &Pid,
        msg: Term,
        token: Option<Term>,
    ) -> bool {
        let decoded_token = token.as_ref().and_then(SeqTraceToken::try_from_dist_term);
        if !self.send_with_token(target, msg, decoded_token) {
            return false;
        }
        self.wake_external_delivery(target);
        true
    }

    /// Deliver an inbound-distribution USER message (`DOP_SEND` / `DOP_SEND_TT`,
    /// `DOP_REG_SEND` / `DOP_REG_SEND_TT`, `DOP_SEND_SENDER`, `DOP_ALIAS_SEND`,
    /// `DOP_ALTACT_SIG_SEND` message form) to a local `target`, classifying the
    /// receiver's seq_trace-token action by the wire token's presence.
    ///
    /// Unlike [`Self::deliver_external`] (a SYSTEM delivery, `am_undefined` /
    /// PRESERVE, for spawn replies, `nodeup`/`nodedown`, tracer messages), a
    /// plain inbound user message has NO PRESERVE state: OTP queues it via
    /// `erts_queue_dist_message` with the control message's token slot, which
    /// is `NIL` for a non-`_TT` opcode (`token = NIL`) and the live 5-tuple for
    /// a `_TT` opcode. The receiver therefore RESETS its active token to `[]`
    /// on a tokenless inbound user send, and INSTALLS the carried token on a
    /// `_TT` send (`remove_message`); it never preserves. This is the
    /// intent-carrying inbound-dist counterpart of the local
    /// [`Self::deliver_send`] user-send reset.
    ///
    /// `wire_token` is the raw ETF token term (a 5-tuple `{Flags, Label, Serial,
    /// Sender, LastCnt}`) when the opcode was a `_TT` variant, else `None`:
    /// - `None` (non-`_TT`) -> `MsgToken::Nil` (RESET).
    /// - `Some(tuple)` that decodes -> `MsgToken::Token` (INSTALL).
    /// - `Some(tuple)` that fails to decode (a malformed token a real OTP peer
    ///   never emits) -> `MsgToken::Nil` (RESET), via [`MsgToken::from_user_send`]:
    ///   a user message never preserves, so a reset is the correct fallback, not
    ///   a spurious PRESERVE.
    ///
    /// Returns `false` when the target pid is unknown (dead or already exited):
    /// the OTP silent drop for an inbound send to a gone process.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn deliver_external_user(
        &mut self,
        target: &Pid,
        msg: Term,
        wire_token: Option<Term>,
    ) -> bool {
        self.deliver_external_user_prio(target, msg, wire_token, false)
    }

    // -----------------------------------------------------------------------
    // Link / Unlink
    // -----------------------------------------------------------------------

    /// Establish a bidirectional link between two processes.
    ///
    /// Returns `false` if either PID is not in the table.
    pub fn link(&mut self, a: &Pid, b: &Pid) -> bool {
        let Some(a_key) = self.packed_local_pid_key(a) else {
            return false;
        };
        let Some(b_key) = self.packed_local_pid_key(b) else {
            return false;
        };
        if a_key == b_key {
            return self.processes.get_by_key(a_key).is_some();
        }
        let [proc_a, proc_b] = self.processes.get_disjoint_mut(a_key, b_key);
        let (Some(proc_a), Some(proc_b)) = (proc_a, proc_b) else {
            return false;
        };
        SignalDispatch::link(proc_a, proc_b);
        true
    }

    /// Commit one child ready-link through an issuance-time route pin.
    ///
    /// The observed route names the exact parent generation requested by the
    /// child transaction. A sibling-owned parent is admitted directly through
    /// that generation's stable producer, then paired with a routed wake that
    /// carries the same observation. Closing either rejects the producer
    /// admission or folds the admitted link before publishing Dead. A reused
    /// PID has another cell and producer, so it cannot consume this link.
    ///
    /// The child half is reserved before target admission and inserted only
    /// after admission succeeds. For a same-owner parent, route validation and
    /// both link mutations run under this table's exclusive owner borrow.
    #[doc(hidden)]
    pub fn establish_exact_ready_link(
        &mut self,
        child: &Pid,
        observed_parent: ResolvedPidRoute,
    ) -> bool {
        let parent = observed_parent.key().pid().clone();
        if child == &parent
            || child.local_parts(&self.identity_domain).is_none()
            || parent.local_parts(&self.identity_domain).is_none()
            || !self.contains(child)
        {
            return false;
        }

        let current_parent = match self.re_resolve_pid_route(&observed_parent) {
            crate::PidRouteRelation::Current => observed_parent,
            crate::PidRouteRelation::Superseded { current } => current,
            crate::PidRouteRelation::NotLive
            | crate::PidRouteRelation::StaleGeneration
            | crate::PidRouteRelation::StaleProducer
            | crate::PidRouteRelation::FutureEpoch
            | crate::PidRouteRelation::CorruptTransition
            | crate::PidRouteRelation::UnexpectedMoving => return false,
        };
        if !matches!(current_parent.state(), ResolvedPidRouteState::Active { .. }) {
            return false;
        }

        if self.contains(&parent) {
            return self.link(child, &parent);
        }

        {
            let Some(child_process) = self.get_mut(child) else {
                return false;
            };
            if child_process.rare_mut().links.try_reserve(1).is_err() {
                return false;
            }
        }

        let wake_home = {
            let Some(outbox) = &self.cross_sched else {
                return false;
            };
            if outbox.routed_senders.is_none() {
                return false;
            }
            outbox
                .staged_wake_home(&current_parent)
                .expect("an exact Active ready-link route has a wake home")
        };
        if !current_parent
            .producer()
            .stage_relationship_signal(Signal::Link {
                from: child.clone(),
            })
        {
            return false;
        }
        self.get_mut(child)
            .expect("the source owner retains the ready child during admission")
            .rare_mut()
            .links
            .insert(parent);
        {
            let outbox = self
                .cross_sched
                .as_ref()
                .expect("an admitted sibling ready link retains its outbox");
            outbox.record_activity();
            outbox.record_delivery_stage();
            assert!(
                outbox.post_routed_wake(wake_home, current_parent),
                "an admitted ready link lost its exact-route wake lane"
            );
        }
        true
    }

    /// Mark `linker`'s half of its link to `peer` as an EEP-76 *priority* link
    /// (`erlang:link(Peer, [priority])`). When `peer` later dies, the resulting
    /// `{'EXIT', Peer, Reason}` message delivered to a `trap_exit` `linker` is
    /// inserted ahead of ordinary mailbox traffic.
    ///
    /// Additive companion to [`ProcessTable::link`]: the caller establishes the
    /// link first (which is bidirectional), then marks its own half priority.
    /// Priority is one-sided in OTP -- `ERTS_ML_FLG_PRIO_ML` sits on the
    /// receiver's own link (`bif.c::erts_link_opts`), and the receive-side gate
    /// reads it from the receiver's own link tree
    /// (`erts_proc_sig_handle_exit`). A no-op if `linker` is absent.
    pub fn mark_link_priority(&mut self, linker: &Pid, peer: &Pid) {
        if linker.local_parts(&self.identity_domain).is_none()
            || peer.local_parts(&self.identity_domain).is_none()
        {
            return;
        }
        if let Some(proc) = self.get_mut(linker) {
            proc.rare_mut().priority_links.insert(peer.clone());
        }
    }

    /// Mark the monitor `mref` placed by `observer` as an EEP-76 *priority*
    /// monitor (`erlang:monitor(process, Target, [priority])`). When the
    /// monitored target dies, the resulting `{'DOWN', Ref, ...}` message is
    /// inserted ahead of ordinary mailbox traffic.
    ///
    /// Additive companion to [`ProcessTable::monitor`]: the caller establishes
    /// the monitor first (minting `mref`), then marks it priority. Priority
    /// sits on the ORIGIN (observer) half in OTP
    /// (`erts_monitor_opts`); the DOWN's priority is decided from that
    /// origin flag. A no-op if `observer` is absent.
    pub fn mark_monitor_priority(&mut self, observer: &Pid, mref: &DreamRef) {
        if mref.local_parts(&self.identity_domain).is_none() {
            return;
        }
        if let Some(proc) = self.get_mut(observer) {
            proc.rare_mut().priority_monitors_out.insert(mref.clone());
        }
    }

    /// Remove the link between `a` and `b`.
    ///
    /// Idempotent for a live `a`: if `b` is gone or the processes are not
    /// linked, this still clears any stale half-link held by `a` and returns
    /// `true`. Returns `false` only when `a` itself no longer exists.
    pub fn unlink(&mut self, a: &Pid, b: &Pid) -> bool {
        if a.local_parts(&self.identity_domain).is_none()
            || b.local_parts(&self.identity_domain).is_none()
        {
            return false;
        }
        let Some(a_key) = self.packed_local_pid_key(a) else {
            return false;
        };
        let Some(b_key) = self.packed_local_pid_key(b) else {
            return false;
        };
        if a_key == b_key {
            return self.processes.get_by_key(a_key).is_some();
        }
        let [proc_a, proc_b] = self.processes.get_disjoint_mut(a_key, b_key);
        let Some(proc_a) = proc_a else {
            return false;
        };
        let peer_pid = proc_b
            .as_ref()
            .map(|process| process.pid.clone())
            .unwrap_or_else(|| b.clone());
        if let Some(proc_b) = proc_b {
            let local_pid = proc_a.pid.clone();
            SignalDispatch::unlink(proc_a, proc_b);
            proc_a.rare_mut().links_unlinking.remove(&peer_pid);
            proc_b.rare_mut().links_unlinking.remove(&local_pid);
        } else {
            let rare = proc_a.rare_mut();
            rare.links.remove(&peer_pid);
            rare.priority_links.remove(&peer_pid);
            rare.links_unlinking.remove(&peer_pid);
        }
        true
    }

    // -----------------------------------------------------------------------
    // Monitor / Demonitor
    // -----------------------------------------------------------------------

    /// Place a monitor on a *registered name*, recording the name so the DOWN
    /// object is `{Name, node()}`.
    ///
    /// Resolves `name` to a live local pid and records the pid-keyed monitor
    /// and its `name_monitors_in[ref] = name` identity in one target operation.
    /// Demonitor and the exit walk retain `{Name, node()}` rather than
    /// collapsing the DOWN object to the resolved pid.
    ///
    /// Returns:
    /// - `true` -- the name resolved to a live pid and the monitor is in place;
    ///   the DOWN fires on the target's exit.
    /// - `false` -- the name is unregistered (or registered to a non-pid, or the
    ///   target raced to exit). The caller delivers a synchronous `DOWN(noproc)`
    ///   via [`Self::deliver_immediate_named_down`] (OTP fires the noproc DOWN at
    ///   monitor-creation time for a dead/absent name target). No table state is
    ///   recorded in this arm.
    ///
    /// OTP: `erts_monitor` resolves the atom name via `erts_whereis_name_to_id`;
    /// a miss delivers an immediate noproc DOWN, a hit records the monitor and
    /// keeps the name on the target-side monitor data
    /// (`ErtsMonitorData::u.name`).
    pub fn monitor_by_name(
        &mut self,
        observer_pid: &Pid,
        name: &AtomIndex,
        monitor_ref: DreamRef,
    ) -> bool {
        let target_pid = match self.whereis_name(name) {
            Some(RegName::Pid(p)) => p,
            _ => return false, // unregistered / non-pid: caller fires noproc DOWN
        };
        if self
            .monitor_with_registered_name(
                observer_pid,
                &target_pid,
                monitor_ref,
                Some(name.clone()),
            )
            .is_none()
        {
            // Target raced to exit between resolve and record: treat as noproc.
            return false;
        }
        true
    }

    /// Deliver a synchronous `{'DOWN', Ref, process, {Name, node()}, noproc}`
    /// into `observer_pid`'s mailbox.
    ///
    /// The immediate-DOWN arm of a name-target monitor whose name does not
    /// resolve to a live pid: OTP delivers the noproc DOWN at monitor-creation
    /// time so the watcher's `receive` resolves instead of hanging. The object
    /// is the `{Name, node()}` 2-tuple. Mirrors `deliver_immediate_down_term`
    /// in `dreamvm-bif-erlang`'s `monitor/2`, but built here so the host-driven
    /// drain (which has no BIF context) can fire it.
    ///
    /// A `Waiting` observer is flipped to `Runnable` and pushed onto
    /// `pending_wakeups` so it re-runs its `receive` and sees the DOWN.
    ///
    /// # Panics
    ///
    /// Panics if `reason` is longer than 255 Unicode codepoints
    /// (`erly_symbols::AtomError::TooLong` from
    /// [`erly_symbols::Atom::from_utf8`]). Every call site in this
    /// workspace passes the fixed literal `"noproc"`, but this is a public
    /// function and nothing in its signature enforces the length bound on
    /// an arbitrary caller-supplied `reason`. Also panics if building the
    /// DOWN message needs to intern `DOWN` or `process` and the VM's
    /// per-scheduler atom table is already at capacity; see
    /// [`crate::signal_queue::down_message_with_object`]'s `# Panics`.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn deliver_immediate_named_down(
        &mut self,
        observer_pid: &Pid,
        monitor_ref: &DreamRef,
        name: &AtomIndex,
        reason: &str,
    ) {
        let local_node = self.local_node().clone();
        // NOTE(doc-sweep): every in-workspace caller passes "noproc", but this
        // panics on a hypothetical >255-codepoint `reason` from any other
        // caller of this public function; see the `# Panics` section above.
        let reason_atom =
            erly_symbols::Atom::from_utf8(reason.as_bytes()).expect("reason atom must parse");
        let reason_term = Term::atom_indexed(AtomIndex::pack(reason_atom, 0, 0));
        let object = crate::signal_queue::name_node_object(name, &local_node);
        // OTP 24+ `{tag, T}`: an immediate `noproc` DOWN for an unregistered
        // name carries the monitor's custom first-element tag too. The tag was
        // registered in `monitor_tags` by `monitor_setup` before this fires;
        // consume it one-shot (mirroring the live-exit name-target DOWN path).
        let down = match self.monitor_tags.remove(monitor_ref) {
            Some(tag) => crate::signal_queue::down_message_with_object_tagged(
                monitor_ref,
                tag.into_term(),
                object,
                reason_term,
                &self.atom_table,
            ),
            None => crate::signal_queue::down_message_with_object(
                monitor_ref,
                object,
                reason_term,
                &self.atom_table,
            ),
        };
        let (trace_receive, wake) = if let Some(observer_proc) = self.get_mut(observer_pid) {
            let trace = observer_proc.flags.trace_flags != 0;
            observer_proc.push_with_token(down.clone(), None);
            let wake = if observer_proc.wake_eligible() {
                observer_proc.status = ProcessStatus::Runnable;
                Some(observer_proc.pid.clone())
            } else {
                None
            };
            (trace, wake)
        } else {
            (false, None)
        };
        self.pending_wakeups.extend(wake);
        if trace_receive {
            self.trace_message_enqueued(observer_pid, &down);
        }
    }

    /// Deliver `{'DOWN', Ref, process, Pid, noproc}` for a monitor whose local
    /// pid target was already gone when the monitor was established.
    ///
    /// # Panics
    ///
    /// Never in practice from the `noproc` atom construction: `b"noproc"` is
    /// a fixed, valid, well-under-255-codepoint literal. Panics if building
    /// the DOWN message needs to intern `DOWN` or `process` and the VM's
    /// per-scheduler atom table is already at capacity; see
    /// [`crate::signal_queue::down_message_with_object`]'s `# Panics`.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn deliver_immediate_pid_down(
        &mut self,
        observer_pid: &Pid,
        monitor_ref: &DreamRef,
        target_pid: &Pid,
    ) {
        // The body lives on the owner seam, so both physical owners run it.
        crate::ResidentOwner::deliver_immediate_pid_down(
            self,
            observer_pid,
            monitor_ref,
            target_pid,
        );
    }

    /// Deliver an immediate `{'DOWN', Ref, process, Pid, Reason}` for a pid
    /// monitor that resolves while it is being established.
    ///
    /// Local absent targets use `noproc`; an external target for which an
    /// ackless host monitor has no distribution carrier uses `noconnection`.
    /// The message is enqueued and traced through the same path in both cases,
    /// and a waiting observer is made runnable.
    ///
    /// # Panics
    ///
    /// Panics if `reason` is longer than 255 Unicode codepoints, or if building
    /// the DOWN message needs to intern protocol atoms after the scheduler's
    /// atom table has reached capacity.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn deliver_immediate_pid_down_reason(
        &mut self,
        observer_pid: &Pid,
        monitor_ref: &DreamRef,
        target_pid: &Pid,
        reason: &str,
    ) {
        // The body lives on the owner seam, so both physical owners run it.
        crate::ResidentOwner::deliver_immediate_pid_down_reason(
            self,
            observer_pid,
            monitor_ref,
            target_pid,
            reason,
        );
    }

    /// Deliver a `badsig` exit signal from a port to its connected (owner)
    /// process.
    ///
    /// Fired when a bang-op port message (`Port ! Msg` *or* `erlang:send(Port,
    /// Msg)` -- both share OTP's `do_send`) is malformed or sent by a non-owner.
    /// OTP `io.c::send_badsig` calls `erts_proc_sig_send_exit(&prt->common,
    /// prt->common.id, connected, am_badsig, ...)`: the exit's `From` is the
    /// port id and the reason is the atom `badsig`.
    ///
    /// A `trap_exit` owner receives `{'EXIT', Port, badsig}` in its mailbox
    /// (the `From` is the *port* term, mirroring `Scheduler::
    /// deliver_port_exit_signal`'s natural-EOF path); a non-trapping owner is
    /// killed with reason `badsig`. The decision is made when the owner drains
    /// the typed port-exit signal, preserving signal/message arrival order and
    /// reading `trap_exit` at the receiver-owned observation point. A fatal
    /// result then returns through the scheduler rather than letting this lower
    /// process-table layer perform partial terminal cleanup.
    ///
    /// A `Waiting` owner that traps is flipped to `Runnable` and pushed onto
    /// `pending_wakeups` so it re-runs its `receive` and observes the `'EXIT'`.
    ///
    /// # Panics
    ///
    /// Never in practice: `b"badsig"` is a fixed, valid, well-under-255-
    /// codepoint literal, so [`erly_symbols::Atom::from_utf8`] cannot fail
    /// on it.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn deliver_port_badsig(&mut self, port: &DreamPort, owner: &Pid, sender: &Pid) {
        let badsig_atom = erly_symbols::Atom::from_utf8(b"badsig").expect("badsig atom");
        let reason = ExitReason::Abnormal(Term::atom_indexed(AtomIndex::pack(badsig_atom, 0, 0)));
        let from = port.clone();
        let wake = if let Some(owner_process) = self.get_mut(owner) {
            owner_process.push_signal(Signal::PortExit { from, reason });
            Some(owner_process.pid.clone())
        } else {
            None
        };
        let delivered = wake.is_some();
        self.pending_wakeups.extend(wake);
        if delivered && owner == sender {
            self.pending_self_signal_drain = true;
        }
    }

    /// Place a monitor from `observer_pid` onto `target_pid`.
    ///
    /// Returns `None` if either PID is not in the table.
    pub fn monitor(
        &mut self,
        observer_pid: &Pid,
        target_pid: &Pid,
        monitor_ref: DreamRef,
    ) -> Option<MonitorRef> {
        self.monitor_with_registered_name(observer_pid, target_pid, monitor_ref, None)
    }

    /// Place a monitor while retaining its registered-name identity.
    pub fn monitor_with_registered_name(
        &mut self,
        observer_pid: &Pid,
        target_pid: &Pid,
        monitor_ref: DreamRef,
        registered_name: Option<AtomIndex>,
    ) -> Option<MonitorRef> {
        monitor_ref.local_parts(&self.identity_domain)?;
        let observer_key = self.packed_local_pid_key(observer_pid)?;
        let target_key = self.packed_local_pid_key(target_pid)?;
        let registered_identity =
            registered_name.map(|name| (name, AtomIndex::pack(self.local_node(), 0, 0)));

        let established = if observer_key == target_key {
            let proc = self.processes.get_mut_by_key(observer_key)?;
            let proc_pid = proc.pid.clone();
            let incoming_name = registered_identity
                .as_ref()
                .map(|(name, _node)| name.clone());
            let outgoing_target = match registered_identity {
                Some((name, node)) => OutgoingMonitorTarget::Name {
                    name,
                    node,
                    resolved_local_pid: Some(proc_pid.clone()),
                },
                None => OutgoingMonitorTarget::Pid(proc_pid.clone()),
            };
            proc.rare_mut()
                .monitors_out
                .insert(monitor_ref.clone(), outgoing_target);
            proc.record_incoming_monitor(monitor_ref.clone(), proc_pid, incoming_name);
            Some(MonitorRef(monitor_ref))
        } else {
            let [observer, target] = self.processes.get_disjoint_mut(observer_key, target_key);
            let (Some(observer), Some(target)) = (observer, target) else {
                return None;
            };
            Some(SignalDispatch::monitor(
                observer,
                target,
                monitor_ref,
                registered_identity,
            ))
        };
        #[cfg(feature = "test-observability")]
        self.message_observation.record_monitor_setup();
        established
    }

    /// Cancel a monitor from `observer_pid`.
    ///
    /// Returns `false` only when the OBSERVER itself is missing -- a dead
    /// observer has nothing to demonitor. If the observer is live but the
    /// target has already exited, the observer's `monitors_out[ref]` is
    /// cleared and (with `flush = true`) any already-delivered DOWN is
    /// scrubbed from the observer's mailbox -- matching OTP's
    /// `demonitor(Ref, [flush])` semantics where a dead target is the
    /// expected case in `gen_server:call`'s timeout-safety pattern.
    ///
    /// OTP source: `erts_proc_sig_send_demonitor` (`erl_proc_sig_queue.c`).
    /// The target-side cleanup is a no-op when the target is already
    /// gone; OTP returns the same observer-side outcome whether the
    /// target lived or not.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn demonitor(
        &mut self,
        observer_pid: &Pid,
        target_pid: &Pid,
        mref: &MonitorRef,
        flush: bool,
    ) -> bool {
        let accepted = (|| {
            if mref.0.local_parts(&self.identity_domain).is_none() {
                return false;
            }
            let Some(observer_key) = self.packed_local_pid_key(observer_pid) else {
                return false;
            };
            if flush {
                self.ingest_staged_for_down_scrub(observer_pid);
            }

            let Some(target_key) = self.packed_local_pid_key(target_pid) else {
                let Some(observer) = self.processes.get_mut_by_key(observer_key) else {
                    return false;
                };
                Self::clear_observer_monitor(observer, mref, flush);
                self.monitor_tags.remove(&mref.0);
                return true;
            };

            if observer_key == target_key {
                let Some(observer) = self.processes.get_mut_by_key(observer_key) else {
                    return false;
                };
                if Self::clear_observer_monitor(observer, mref, flush) {
                    observer.remove_incoming_monitor(&mref.0);
                }
                self.monitor_tags.remove(&mref.0);
                return true;
            }

            let [observer, target] = self.processes.get_disjoint_mut(observer_key, target_key);
            let Some(observer) = observer else {
                return false;
            };
            if let Some(target) = target {
                // Live-target path: clear both sides + flush.
                SignalDispatch::demonitor(observer, target, mref, flush);
            } else {
                // Dead-target path: observer-side cleanup only. Removes the
                // stale `monitors_out[ref]` entry and, if `flush = true`,
                // scrubs any pending DOWN from BOTH the mailbox (a DOWN already
                // converted to a term by a previous drain) AND the signal queue
                // (a `Signal::Down` enqueued by `exit_process` but not yet
                // drained at `LoopRec`). Without scrubbing both, `gen_server:call`'s
                // post-reply demonitor can leave a stale DOWN that surfaces as an
                // unexpected message on the observer's next `receive`.
                Self::clear_observer_monitor(observer, mref, flush);
            }
            // Drop any custom DOWN tag for this monitor (it will never fire now).
            self.monitor_tags.remove(&mref.0);
            true
        })();
        #[cfg(feature = "test-observability")]
        if accepted {
            self.message_observation.record_demonitor();
        }
        accepted
    }

    /// Cancel an outgoing monitor that has no process pid on this VM.
    ///
    /// Remote registered-name monitors use this path: their connection-side
    /// cleanup is queued by the caller, while this method retires the
    /// process-owned origin entry and optional queued DOWN.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn demonitor_without_pid(
        &mut self,
        observer_pid: &Pid,
        mref: &MonitorRef,
        flush: bool,
    ) -> bool {
        if mref.0.local_parts(&self.identity_domain).is_none() {
            return false;
        }
        let Some(observer_key) = self.packed_local_pid_key(observer_pid) else {
            return false;
        };
        if flush {
            self.ingest_staged_for_down_scrub(observer_pid);
        }
        let Some(observer) = self.processes.get_mut_by_key(observer_key) else {
            return false;
        };
        Self::clear_observer_monitor(observer, mref, flush);
        self.monitor_tags.remove(&mref.0);
        true
    }

    /// Cancel one typed outgoing monitor target.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn demonitor_target(
        &mut self,
        observer_pid: &Pid,
        target: &OutgoingMonitorTarget,
        mref: &MonitorRef,
        flush: bool,
    ) -> bool {
        match target.process_pid() {
            Some(target_pid) => self.demonitor(observer_pid, target_pid, mref, flush),
            None => self.demonitor_without_pid(observer_pid, mref, flush),
        }
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn clear_observer_monitor(observer: &mut Process, mref: &MonitorRef, flush: bool) -> bool {
        let monitor_ref = &mref.0;
        let removed = {
            let r = observer.rare_mut();
            let removed = r.monitors_out.remove(monitor_ref).is_some();
            // Clear any EEP-76 priority-monitor mark alongside the monitor.
            r.priority_monitors_out.remove(monitor_ref);
            // Clear any demonitor-class alias mark alongside the monitor (the
            // alias itself is removed by the demonitor BIF's `remove_alias`).
            r.alias_monitors_out.remove(monitor_ref);
            removed
        };
        if flush {
            Self::scrub_down(observer, monitor_ref);
        }
        removed
    }

    /// Scrub a monitor ref's five-element message from `observer`'s mailbox
    /// and its typed DOWN from the signal queue -- the
    /// `demonitor(Ref, [flush])` contract.
    ///
    /// Shared by the dead-target arm of [`ProcessTable::demonitor`] and by
    /// [`ProcessTable::flush_down`] (the fired-monitor arm in the
    /// `erlang:demonitor/2` BIF, where the monitor entry is already gone).
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn scrub_down(observer: &mut Process, monitor_ref: &DreamRef) {
        crate::signals::flush_down_message(observer, monitor_ref);
        observer.inbox.flush_down_signal(monitor_ref);
    }

    /// Fold the observer's outer producer before scanning its inner queues for
    /// a monitor `DOWN`.
    ///
    /// OTP's `demonitor(Ref, [flush])` traps to a zero-time receive, whose
    /// receive path fetches the public signal queue before deciding no matching
    /// message exists. DREAM's stable producer is that outer queue:
    /// scanning only the scheduler-owned inbox would let an already-staged
    /// sibling `DOWN` reappear after the flush returns.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn ingest_staged_for_down_scrub(&mut self, observer_pid: &Pid) {
        self.ingest(observer_pid);
    }

    /// Flush any five-element monitor message carrying `monitor_ref` as its
    /// second element from `observer`'s mailbox, plus its typed DOWN from the
    /// signal queue, without touching monitor bookkeeping.
    ///
    /// The fired-monitor arm of `erlang:demonitor(Ref, [flush])`: when the
    /// monitored process already exited, the DOWN was converted into a
    /// mailbox message at the observer's last receive and
    /// `monitors_out[ref]` was removed (a fired monitor is deactivated).
    /// OTP still flushes in that arm: `demonitor_2` traps to
    /// `erts_internal:flush_monitor_messages/3` unconditionally when
    /// `[flush]` was passed, including the `am_false` result path. Skipping
    /// it leaves a stale monitor message that surfaces on the observer's next
    /// receive. The mailbox match follows OTP's
    /// `erts_internal:flush_monitor_messages/3` pattern `{_, Ref, _, _, _}`, so
    /// custom monitor tags are covered too.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn flush_down(&mut self, observer_pid: &Pid, monitor_ref: &DreamRef) {
        if monitor_ref.local_parts(&self.identity_domain).is_none() {
            return;
        }
        self.ingest_staged_for_down_scrub(observer_pid);
        if let Some(observer) = self.get_mut(observer_pid) {
            Self::scrub_down(observer, monitor_ref);
        }
    }

    // -----------------------------------------------------------------------
    // Exit
    // -----------------------------------------------------------------------

    /// Exit a process: send the exit signal to `pid`, propagate to links,
    /// deliver DOWN to monitors, and remove from the table.
    ///
    /// This implements the BEAM exit sequence:
    ///
    /// 1. Mark the process `Exiting`.
    /// 2. Propagate exit signal along all links (BEAM semantics via
    ///    `deliver_exit_signal`).
    /// 3. Deliver `{'DOWN', Ref, process, Pid, Reason}` to each monitor-in
    ///    observer.
    /// 4. Remove the process from the table (set to `Exited`, then drop).
    ///
    /// OTP citation: `erl_process.c::erts_continue_exit_process` -- the exit
    /// sequence walks the link set and monitor table in order.
    ///
    /// # Panics
    ///
    /// Never in practice. The exit walk asserts several same-VM invariants
    /// while unwinding `pid`'s own retained state -- parked remote-call
    /// refs, pending distributed-spawn request/reply refs, resident
    /// name-monitor refs, and `pid`'s own table key -- each `expect`ing
    /// that the ref or pid carries this table's identity-domain local
    /// parts. Every one of these values was minted by this VM and stored
    /// on a process that was, by construction, resident in this exact
    /// table, so none can carry a foreign domain. It also reconstructs a
    /// reply-tag atom for each failed system task from a `&'static str`
    /// constant, which [`erly_symbols::Atom::from_utf8`] cannot reject.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn exit_process(&mut self, pid: &Pid, reason: ExitReason) {
        if let Some(retirement) = exit_process(self, pid, reason) {
            self.complete_resident_retirement(retirement);
        }
    }

    /// Remove a halt-caller process from the table WITHOUT delivering exit
    /// signals to its monitors or links.
    ///
    /// OTP semantics: `erts_halt` / `erts_exit` bypass `erts_do_exit_process`
    /// entirely -- the VM is exiting, so no per-process signal propagation runs
    /// for the halting process. Monitors receive NO DOWN message; linked
    /// processes receive NO EXIT signal.
    ///
    /// This method performs only the housekeeping cleanup that is safe and
    /// necessary:
    /// - Symmetric cleanup of `monitors_out` (the halting process was the
    ///   watcher): removes the dangling `monitors_in` back-references from
    ///   each monitored target so they do not accumulate stale entries.
    /// - Unregisters any name held by the halting process.
    /// - Drains the alias table entries owned by the halting process.
    /// - Removes the process from the process table.
    ///
    /// It does NOT:
    /// - Push `Signal::Exit` to linked processes.
    /// - Push `Signal::Down` to monitors-in observers.
    /// - Set `monitors_in` observer signal wakeups.
    ///
    /// Called by the scheduler's `HaltCalled` arm (the halt-path equivalent of
    /// the `Ok(return_value)` arm that calls `exit_process` for normal exits).
    ///
    /// # Panics
    ///
    /// Panics if the exact close capability accepted for this resident cannot
    /// publish cleanup completion after the resident is removed. That indicates
    /// internal PID-directory ownership corruption.
    pub fn remove_process_halted(&mut self, pid: &Pid) {
        if let Some(retirement) = remove_process_halted(self, pid) {
            self.complete_resident_retirement(retirement);
        }
    }

    // -----------------------------------------------------------------------
    // Hibernate
    // -----------------------------------------------------------------------

    /// Hibernate a process: GC the heap to minimum, set status to Hibernated.
    ///
    /// `resume_args` must be the three argument terms from the interpreter's
    /// X-registers at the point of the `erlang:hibernate/3` call (Module,
    /// Function, Args). They are passed as live GC roots so they survive
    /// the hibernate full-sweep GC, matching OTP `garbage_collect_hibernate`,
    /// which passes `p->arg_reg[0..arity]` to `full_sweep_heaps`. Pass `&[]`
    /// when no resume context is needed
    /// (e.g. tests exercising the GC-shrink path in isolation).
    ///
    /// Returns `false` if the PID is not in the table.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn hibernate(
        &mut self,
        pid: &Pid,
        resume_args: &[Term],
        accounting: &dreamvm_gc::GcAccounting,
    ) -> bool {
        if let Some(proc) = self.get_mut(pid) {
            SignalDispatch::hibernate(proc, resume_args, accounting);
            true
        } else {
            false
        }
    }

    // -----------------------------------------------------------------------
    // Local name registry
    // -----------------------------------------------------------------------

    /// Register `name` -> `pid` in the local name table.
    ///
    /// Raises `NameRegError` if:
    /// - The name is already registered by any target.
    /// - The pid already holds a registered name (a process may hold at
    ///   most one name at a time; OTP `register.c::erts_register_name`
    ///   checks `proc->common.u.alive.reg`).
    /// - The pid is not observably alive, including an `Exiting`/`Exited`
    ///   resident or one with a queued fatal exit (OTP sets
    ///   `c_p->fvalue = am_notalive`).
    ///
    /// OTP: `erts_register_name`.
    ///
    /// # Errors
    ///
    /// Returns [`NameRegError::NameAlreadyRegistered`] when `name` is
    /// already bound to another target, [`NameRegError::PidAlreadyNamed`]
    /// when `pid` already holds a different name, and
    /// [`NameRegError::ProcessNotAlive`] when `pid` is not observably alive.
    pub fn register_name(&mut self, name: AtomIndex, pid: Pid) -> Result<(), NameRegError> {
        // Any observably-live LOCAL pid, not just one resident in the caller's
        // own table. Requiring `self.contains(&pid)` made `register/2` fail
        // with `notalive` whenever the target happened to be homed on a
        // sibling scheduler -- a load-dependent, wrong `badarg` on a process
        // that `is_process_alive/1` reported as alive in the same breath. It
        // is invisible at N=1 and intermittent above it; ExUnit's
        // `CaptureServer` hit it restoring `:standard_error` after a capture,
        // which aborted whole Elixir and Phoenix suites.
        //
        // The registry is node-global, so a sibling-owned target needs no
        // access to the owner's table. What the old check was buying was
        // serialization against that target's exit cleanup, and that is what
        // the write lock now buys instead: the liveness read happens INSIDE
        // the registry write lock, and `terminate` removes the pid from the
        // live set BEFORE it takes that lock to unregister. So either this
        // call wins the lock and sees a live pid -- in which case the cleanup
        // that follows removes the name it just inserted -- or the cleanup
        // wins, and the live-set read here already reports it gone.
        //
        // OTP: `erts_register_name` locks the target process for exactly this
        // reason; the registry lock is DREAM's equivalent serialization point.
        let mut registry = self
            .name_registry
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !self.is_alive_observed(&pid) {
            return Err(NameRegError::ProcessNotAlive);
        }
        registry.register(name, RegisteredId::Pid(pid))
    }

    /// Register one admitted child while atomically retaining a collision
    /// owner for the typed host-runtime startup terminal.
    ///
    /// RESIDENT-AWARE: this is not a pass-through to the state method of the
    /// same name, and the differing arity is why. The registry itself is
    /// resident-independent state, but the liveness question is resident work:
    /// [`Self::is_alive_observed`] reads the child's own record and its queued
    /// fatal exit, which is what makes OTP answer `notalive` for a process the
    /// live set still lists. A resident owner therefore has to ask its residents
    /// first and hand the observation to the registry write, rather than let
    /// the registry re-derive it from the live set alone.
    #[doc(hidden)]
    pub fn register_child_name(
        &mut self,
        name: AtomIndex,
        pid: Pid,
    ) -> Result<(), NameRegistrationFailure> {
        let observed_alive = self.is_alive_observed(&pid);
        self.state.register_child_name(name, pid, observed_alive)
    }

    /// Register `name` -> `port` in the local name table.
    ///
    /// Raises `NameRegError` if:
    /// - The name is already registered by any target.
    /// - The port already holds a registered name.
    ///
    /// Unlike the pid path, `dreamvm-process` keeps no port-liveness table
    /// (ports live outside this crate), so there is no `ProcessNotAlive`
    /// precondition for ports; the caller passes a port it knows to be live.
    /// OTP's `erts_register_name` checks `r.pt->common.u.alive.reg` for the
    /// already-named guard and rejects a NULL `erts_id2port` lookup.
    ///
    /// OTP: `erts_register_name` (the `is_internal_port(id)` branch).
    ///
    /// # Errors
    ///
    /// Returns [`NameRegError::ProcessNotAlive`] when `port` does not carry
    /// this table's identity-domain local parts (the port-liveness stand-in
    /// noted above), [`NameRegError::NameAlreadyRegistered`] when `name` is
    /// already bound to another target, and
    /// [`NameRegError::PidAlreadyNamed`] when `port` already holds a
    /// different name.
    pub fn register_port(&mut self, name: AtomIndex, port: DreamPort) -> Result<(), NameRegError> {
        process_services::register_port(&self.identity_domain, &self.name_registry, name, port)
    }

    /// Unregister a name from the node-global name registry.
    ///
    /// Returns `true` if the name was present and removed; `false` if the
    /// name was not registered.
    ///
    /// OTP: `unregister_1`, which raises `badarg` when the name is not
    /// registered (the BIF layer, not this method, is responsible for converting
    /// `false` to `badarg`).
    pub fn unregister_name(&mut self, name: &AtomIndex) -> bool {
        process_services::unregister_name(&self.name_registry, name)
    }

    /// Look up the target (pid or port) registered under `name`.
    ///
    /// Returns `None` if the name is not registered.
    ///
    /// OTP: `erts_whereis_name_to_id`, which returns either
    /// `rp->p->common.id` (a pid) or `rp->pt->common.id` (a port), and
    /// `am_undefined` when the name is not in the hash table. The BIF layer
    /// (`whereis_1`) converts `None` to the atom `undefined`.
    pub fn whereis_name(&self, name: &AtomIndex) -> Option<RegName> {
        process_services::whereis_name(&self.name_registry, name)
    }

    /// Look up the name registered by `pid`, if any.
    ///
    /// Used by `process_info/2` with key `registered_name` and by the
    /// exit cleanup path to avoid a scan of the forward map.
    pub fn name_of_pid(&self, pid: &Pid) -> Option<AtomIndex> {
        process_services::name_of_pid(&self.identity_domain, &self.name_registry, pid)
    }

    /// Look up the name registered by `port`, if any.
    ///
    /// Port lifecycle owners use this reverse lookup for `port_info/1,2` and
    /// to release a registration when the port closes.
    ///
    /// OTP citation: `register.c::erts_whereis_name_to_id` stores processes
    /// and ports in the same node-global registry.
    pub fn name_of_port(&self, port: &DreamPort) -> Option<AtomIndex> {
        process_services::name_of_port(&self.identity_domain, &self.name_registry, port)
    }

    /// Remove the name held by `port`, returning it when one was registered.
    ///
    /// A port registration has the port's lifetime: every explicit or natural
    /// close path calls this alongside removing the live port.
    ///
    /// OTP citation: `register.c::erts_unregister_name` is called from port
    /// termination cleanup when `prt->common.u.alive.reg` is set.
    pub fn unregister_port(&mut self, port: &DreamPort) -> Option<AtomIndex> {
        process_services::unregister_port(&self.identity_domain, &self.name_registry, port)
    }

    /// All currently-registered names, order unspecified.
    ///
    /// OTP citation: `register.c::registered_0` -- walks the hash table
    /// and builds a list of all registered atom names.
    pub fn registered_names(&self) -> Vec<AtomIndex> {
        process_services::registered_names(&self.name_registry)
    }

    /// Clone the shared node-global name-registry handle.
    ///
    /// `Scheduler::new_sibling` installs the primary's handle into each sibling
    /// table via [`Self::set_name_registry`] so all N tables share one
    /// registry. Also exposed for tests asserting the share is real.
    pub fn name_registry_handle(&self) -> SharedNameRegistry {
        Arc::clone(&self.name_registry)
    }

    /// Replace this table's name-registry handle with a shared one.
    ///
    /// Called once at sibling construction, before any BEAM code runs, so the
    /// freshly-created sibling table joins the primary's node-global registry
    /// instead of keeping its own empty one. A no-op-equivalent at N=1 (the
    /// single table keeps the registry it was constructed with).
    pub fn set_name_registry(&mut self, registry: SharedNameRegistry) {
        self.name_registry = registry;
    }

    /// Join another scheduler table's inbound registered-name monitor index.
    ///
    /// Called while constructing a sibling, before either table can process
    /// distribution events concurrently.
    pub fn share_inbound_dist_name_monitors_with(&mut self, other: &Self) {
        self.inbound_dist_name_monitors = Arc::clone(&other.inbound_dist_name_monitors);
    }

    /// Record an exact VM-local alias -> owner `ErlPid` in the node-global alias table
    /// (K-A chunk 5e). Called by `erlang:alias/0,1` and the `monitor/3
    /// {alias,_}` path. Visible immediately to every sibling scheduler.
    ///
    /// Returns `false` rather than accepting a source-erased or foreign-domain
    /// reference. Matching node text and reference words do not confer local
    /// alias authority.
    pub fn insert_alias(&mut self, alias: DreamRef, owner: Pid) -> bool {
        if alias.local_parts(&self.identity_domain).is_none()
            || owner.local_parts(&self.identity_domain).is_none()
        {
            return false;
        }
        self.alias_table
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(alias, owner);
        #[cfg(feature = "test-observability")]
        self.message_observation.record_alias_registration();
        true
    }

    /// Record an alias `ErlRef` -> a channel completion route in the node-global
    /// alias table. Off-VM calls, evals, and waits use these routes instead of a
    /// process mailbox. Channel aliases are never BEAM-visible.
    pub fn insert_channel_alias(&mut self, alias: DreamRef, sender: CompletionSender) -> bool {
        if alias.local_parts(&self.identity_domain).is_none() {
            return false;
        }
        self.alias_table
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert_channel(alias, sender);
        true
    }

    /// Register one off-VM channel alias as a monitor of `target`.
    ///
    /// The alias write lock serializes registration with target exit. The live
    /// set is inspected while that lock is held, and exit removes the pid while
    /// holding the same lock, so registration cannot slip between the target's
    /// monitor fan-out and its liveness removal. `Err(sender)` means the target
    /// was already gone and lets the scheduler report `noproc` immediately.
    ///
    /// # Errors
    ///
    /// Returns `Err(sender)`, handing the caller's [`CompletionSender`] back
    /// unconsumed, when `alias` or `target` does not carry this table's
    /// identity-domain local parts, or when `target` is not (or no longer)
    /// in the live set.
    pub fn insert_monitored_channel_alias(
        &mut self,
        alias: DreamRef,
        target: Pid,
        sender: CompletionSender,
    ) -> Result<(), CompletionSender> {
        if alias.local_parts(&self.identity_domain).is_none()
            || target.local_parts(&self.identity_domain).is_none()
        {
            return Err(sender);
        }
        let mut aliases = self
            .alias_table
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !self.pid_directory.live_set().contains(&target) {
            return Err(sender);
        }
        aliases.insert_monitored_channel(alias, target, sender);
        Ok(())
    }

    /// Take the channel sender for `alias`, if it is a live *channel* alias,
    /// unregistering it in the same step. A live `Pid` alias, or an absent
    /// alias, is left untouched and answers `None`, so the hot BEAM send path
    /// (which resolves via [`Self::resolve_alias`]) never disturbs a process
    /// alias here, and a late second reply to a spent channel alias drops
    /// silently.
    pub fn take_channel_alias(&mut self, alias: &DreamRef) -> Option<CompletionSender> {
        alias.local_parts(&self.identity_domain)?;
        let sender = self
            .alias_table
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take_channel(alias);
        if sender.is_some() {
            self.cancel_pending_off_vm_remote_channel_monitor(alias);
            if let Some(established) = alias
                .exact_local_identity_key()
                .and_then(|key| self.established_off_vm_remote_channel_monitors.remove(&key))
            {
                self.pending_off_vm_remote_channel_demonitors
                    .push(established.into_demonitor());
            }
        }
        sender
    }

    /// Record an alias `ErlRef` -> owner `ErlPid` AND mark it a *priority alias*
    /// (EEP-76, `erlang:alias([priority])`). A `send(alias, Msg, [priority])`
    /// to it inserts the message ahead of ordinary mailbox traffic.
    pub fn insert_priority_alias(&mut self, alias: DreamRef, owner: Pid) -> bool {
        if alias.local_parts(&self.identity_domain).is_none()
            || owner.local_parts(&self.identity_domain).is_none()
        {
            return false;
        }
        self.alias_table
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert_priority(alias, owner);
        #[cfg(feature = "test-observability")]
        self.message_observation.record_alias_registration();
        true
    }

    /// Resolve an alias ref to its owner pid via the node-global alias table.
    pub fn resolve_alias(&self, alias: &DreamRef) -> Option<Pid> {
        alias.local_parts(&self.identity_domain)?;
        self.alias_table
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(alias)
    }

    /// Revalidate an alias signal at its receiver-owned conversion point.
    ///
    /// Sender-side resolution only chooses the owner to route to. This second
    /// lookup decides whether the arrival-ordered signal converts or drops. An
    /// active result is immediately followed by one receiver-home payload copy
    /// and one mailbox admission in the interpreter drain.
    #[doc(hidden)]
    pub fn revalidate_alias_message(&mut self, owner: &Pid, alias: &DreamRef, msg: &Term) -> bool {
        let active = self.resolve_alias(alias).is_some();
        #[cfg(feature = "test-observability")]
        {
            self.message_observation
                .record_alias_revalidation(active, msg.heap_word_size());
            if active && let Some(process) = self.get(owner) {
                let state = MailboxTargetState::from_process(process);
                self.message_observation.record_mailbox_enqueue(state);
            }
        }
        #[cfg(not(feature = "test-observability"))]
        let _ = (owner, msg);
        active
    }

    /// Remove a single alias (`erlang:unalias/1` / demonitor-with-flush),
    /// returning the owner it was bound to.
    pub fn remove_alias(&mut self, alias: &DreamRef) -> Option<Pid> {
        alias.local_parts(&self.identity_domain)?;
        let removed = self
            .alias_table
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(alias);
        // Record every alias deactivation so a captured delivery timeline shows
        // whether the alias was deactivated before or after reply conversion.
        // `was_active` distinguishes a real deactivation from a no-op
        // remove (already gone).
        if dreamvm_resources::alias_trace::enabled() {
            dreamvm_resources::alias_trace::record_deactivate(alias, removed.is_some());
        }
        #[cfg(feature = "test-observability")]
        if removed.is_some() {
            self.message_observation.record_alias_removal();
        }
        removed
    }

    /// Clone the shared node-global alias-table handle.
    ///
    /// `Scheduler::new_sibling` installs the primary's handle into each sibling
    /// table via [`Self::set_alias_registry`] so all N tables share one alias
    /// table. Also exposed for tests asserting the share is real.
    pub fn alias_registry_handle(&self) -> SharedAliasRegistry {
        Arc::clone(&self.alias_table)
    }

    /// Replace this table's alias-table handle with a shared one.
    ///
    /// Called once at sibling construction, before any BEAM code runs, so the
    /// freshly-created sibling table joins the primary's node-global alias table
    /// instead of keeping its own empty one. A no-op-equivalent at N=1 (the
    /// single table keeps the registry it was constructed with).
    pub fn set_alias_registry(&mut self, registry: SharedAliasRegistry) {
        self.alias_table = registry;
    }

    /// Clone the shared node-global live-pid set handle (K-A chunk 5f).
    ///
    /// Sibling construction receives the primary's PID-directory root, so all
    /// tables share one live set and cross-scheduler `is_process_alive` sees
    /// every node-local pid regardless of home scheduler. Also exposed for tests
    /// asserting the share is real.
    pub fn live_set_handle(&self) -> SharedLiveSet {
        self.pid_directory.live_set()
    }

    /// Snapshot every live local pid in node process-table order.
    ///
    /// The returned pids remain addresses, not lifecycle leases. Callers must
    /// tolerate a process exiting before its later owner-routed query runs.
    pub fn live_pids(&self) -> Vec<Pid> {
        self.pid_directory.live_set().snapshot()
    }

    // -----------------------------------------------------------------------
    // Crashdump / introspection snapshot
    // -----------------------------------------------------------------------

    /// Snapshot every live process for crashdump capture.
    ///
    /// Returns one [`ProcessSnapshot`] per process in an unspecified order.
    /// The snapshot is taken in a single pass over the process table; no locks
    /// are held after return. Called at fault time by the L9 daemon/capture
    /// site, which converts each entry to `dreamvm_logging::crashdump::
    /// ProcessInfo`.
    pub fn process_snapshot(&self) -> Vec<ProcessSnapshot> {
        let mut out = Vec::with_capacity(self.processes.len());
        let names = self
            .name_registry
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for (_pid, proc) in self.processes.iter() {
            let registered_name = names
                .name_of(&RegisteredId::Pid(proc.pid.clone()))
                .map(|idx| idx.atom().as_str().to_owned());
            let state = match &proc.status {
                ProcessStatus::Created => "Created",
                ProcessStatus::Runnable => "Runnable",
                ProcessStatus::Running => "Running",
                ProcessStatus::Waiting => "Waiting",
                ProcessStatus::TrapWaiting => "TrapWaiting",
                ProcessStatus::Hibernated => "Hibernated",
                ProcessStatus::Suspended => "Suspended",
                ProcessStatus::Exiting(_) => "Exiting",
                ProcessStatus::Exited => "Exited",
            };
            // Format the initial_call MFA as "module:function/arity" when
            // present.  The atom().as_str() call resolves an AtomIndex to
            // its string via the erly_symbols interning table -- always
            // cheap (no lock, no allocation).
            //
            // OTP: "Spawned as" field in `erl_crash.dump`'s per-process
            // section (`erts/emulator/beam/erl_crash_dump.c::print_process_info`).
            let spawned_as = proc
                .initial_call
                .as_ref()
                .map(|(m, f, a)| format!("{}:{}/{}", m.atom().as_str(), f.atom().as_str(), a));

            // young_len() + old_len() are O(1) Vec::len() reads -- safe at
            // snapshot time even if a GC is in flight (single-threaded at
            // v0.6; the snapshot always runs from the same thread that owns
            // the heap).
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            let stack_heap_words = (proc.heap.young_len() + proc.heap.old_len()) as u64;
            #[cfg(feature = "term-heap-kernel-migration")]
            let stack_heap_words = self
                .processes
                .heap_observation(&proc.pid)
                .expect("a table process retains its physical heap seat")
                .live_words as u64;

            out.push(ProcessSnapshot {
                pid: format!("{}", proc.pid),
                registered_name,
                state: state.to_string(),
                message_queue_len: proc.inbox.message_len() as u64,
                spawned_as,
                reductions: proc.reductions,
                stack_heap_words,
            });
        }
        out
    }

    // -----------------------------------------------------------------------
    // Typed introspection reads (E3, the Rust-facing twin)
    // -----------------------------------------------------------------------

    /// The node-global registered names as their atoms (`erlang:registered/0`).
    /// The typed-read companion of [`Self::registered_names`], which returns the
    /// in-VM packed indices.
    pub fn registered_atoms(&self) -> Vec<erly_symbols::Atom> {
        process_services::registered_atoms(&self.name_registry)
    }

    /// A typed [`ProcessSummary`](dreamvm_bif_traits::ProcessSummary) of `pid`,
    /// or `None` if it is not live -- the `process_info`-shaped read the
    /// introspection twin projects in both the on-scheduler `Env` context and
    /// the off-VM `SubstrateQuery` round-trip. Every field is real VM-tracked
    /// state; Rust-side heap is NOT included (`dreamvm:native_info` owns that).
    pub(crate) fn process_summary(&self, pid: &Pid) -> Option<dreamvm_bif_traits::ProcessSummary> {
        let proc = self.get(pid)?;
        #[cfg(feature = "term-heap-kernel-migration")]
        let heap = self
            .processes
            .heap_observation(pid)
            .expect("a table process retains its physical heap seat");
        let pending_work_limits = self
            .pending_work_defaults
            .effective(proc.pending_work_limits());
        Some(dreamvm_bif_traits::ProcessSummary {
            pid: pid.to_erly(),
            registered_name: self.registered_name(&proc.pid),
            status: process_status_atom_name(&proc.status),
            message_queue_len: proc.inbox.message_len(),
            pending_message_count: proc.pending_message_len(),
            pending_signal_count: proc.pending_signal_len(),
            pending_message_limit: pending_work_limits
                .pending_messages()
                .map(PendingWorkLimit::get),
            pending_signal_limit: pending_work_limits
                .pending_signals()
                .map(PendingWorkLimit::get),
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            heap_words: proc.heap.young_len() + proc.heap.old_len(),
            #[cfg(feature = "term-heap-kernel-migration")]
            heap_words: heap.live_words,
            reductions: proc.reductions,
            initial_call: proc
                .initial_call
                .as_ref()
                .map(|(m, f, a)| (m.atom().clone(), f.atom().clone(), *a)),
            trap_exit: proc.flags.trap_exit,
        })
    }

    pub(crate) fn process_heap_observation(
        &self,
        pid: &Pid,
    ) -> Option<crate::process::ProcessHeapObservation> {
        let key = self.packed_local_pid_key(pid)?;
        let stored = self.processes.inner.get(&key.0)?;
        #[cfg(feature = "term-heap-kernel-migration")]
        {
            Some(stored.heap_observation())
        }
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        {
            Some(crate::process::ProcessHeapObservation::from_heap(
                &stored.heap,
            ))
        }
    }

    pub(crate) fn set_process_fullsweep_after(&mut self, pid: &Pid, value: u32) -> Option<u32> {
        let key = self.packed_local_pid_key(pid)?;
        let stored = self.processes.inner.get_mut(&key.0)?;
        let process = stored_process_mut(stored);
        let prior = process.flags.fullsweep_after.unwrap_or(u16::MAX as u32);
        process.flags.fullsweep_after = Some(value);
        #[cfg(feature = "term-heap-kernel-migration")]
        stored
            .heap
            .set_max_minor_gcs(value.min(u16::MAX as u32) as u16);
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        process
            .heap
            .set_max_minor_gcs(value.min(u16::MAX as u32) as u16);
        Some(prior)
    }

    pub(crate) fn set_process_min_bin_vheap_size(
        &mut self,
        pid: &Pid,
        value: usize,
        vm_floor: usize,
    ) -> Option<usize> {
        let rounded = dreamvm_gc::next_bin_vheap_size_with_floor(value, vm_floor);
        let key = self.packed_local_pid_key(pid)?;
        let stored = self.processes.inner.get_mut(&key.0)?;
        let process = stored_process_mut(stored);
        let prior = process.flags.min_bin_vheap_size;
        process.flags.min_bin_vheap_size = rounded;
        #[cfg(feature = "term-heap-kernel-migration")]
        stored.heap.set_min_bin_vheap_size(rounded);
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        process.heap.set_min_bin_vheap_size(rounded);
        Some(prior)
    }

    /// Node-wide, process-tier memory aggregates
    /// ([`MemoryStats`](dreamvm_bif_traits::MemoryStats)) -- the
    /// `erlang:memory()`-shaped read of the introspection twin. An
    /// O(n_processes) scan of the honestly-tracked per-process heap + mailbox;
    /// broader allocator carriers are deliberately out (DREAM has no
    /// `alloc_util` framework to attribute them).
    pub fn memory_stats(&self) -> dreamvm_bif_traits::MemoryStats {
        let mut total_heap_words = 0usize;
        let mut total_message_queue_len = 0usize;
        for (_pid, proc) in self.processes.iter() {
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            {
                total_heap_words += proc.heap.young_len() + proc.heap.old_len();
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            {
                total_heap_words += self
                    .processes
                    .heap_observation(&proc.pid)
                    .expect("a table process retains its physical heap seat")
                    .live_words;
            }
            total_message_queue_len += proc.inbox.message_len();
        }
        dreamvm_bif_traits::MemoryStats {
            process_count: self.processes.len(),
            total_heap_words,
            total_message_queue_len,
        }
    }

    // -----------------------------------------------------------------------
    // Timers
    // -----------------------------------------------------------------------

    /// Mutable borrow of the per-node timer wheel.
    ///
    /// Scheduler and table-level integration code use this low-level borrow.
    /// Process-aware BIFs instead use the semantic timer operations on
    /// [`crate::ResidentOps`] and cannot recover the wheel.
    pub fn timers_mut(&mut self) -> &mut TimerWheel {
        &mut self.timers
    }

    /// Shared borrow of the per-scheduler timer wheel (read-only inspection:
    /// liveness, remaining time, count). The cross-scheduler cancel/read tests
    /// assert on a sibling wheel's contents through here.
    pub fn timers(&self) -> &TimerWheel {
        &self.timers
    }

    /// Cancel (`cancel = true`) or read (`cancel = false`) a native timer armed
    /// by [`ProcessState::arm_native_timer`] or [`ProcessState::arm_native_timer_with_ref`] in
    /// this scheduler's wheel. Returns the
    /// milliseconds remaining until it would fire, or `None` if it already
    /// fired / was cancelled / is not a live timer of this scheduler. Reading is
    /// non-destructive; cancelling removes it.
    ///
    /// Synchronous and LOCAL: the BIF path above this seam validates identity
    /// provenance and performs cross-scheduler async routing. A native ref
    /// comes straight from [`ProcessState::arm_native_timer`], retains this VM domain,
    /// and matches the wheel's stable local key directly. A ref for a timer
    /// armed on a sibling scheduler reads `None` here; the cross-scheduler BIF
    /// path must route access back to the arming wheel.
    pub fn access_native_timer(&mut self, timer_ref: &DreamRef, cancel: bool) -> Option<u64> {
        timer_ref.local_parts(&self.identity_domain)?;
        let now = dreamvm_timer::now_ms();
        if cancel {
            if let Some(prepared) = self.prepared_native_timers.remove(timer_ref) {
                return Some(prepared.deadline.saturating_sub(now));
            }
            self.timers.cancel(timer_ref, now)
        } else {
            self.timers.read(timer_ref, now)
        }
    }

    /// Whether this worker's timer wheel has a timer whose deadline has ARRIVED
    /// (`peek_earliest_deadline() <= now`), the deadline-aware liveness fact an
    /// ordinary scheduler boundary uses before parking. A far-future timer (a
    /// `gen_server:call` timeout, a net_kernel ticktime) is NOT due and returns
    /// `false`.
    ///
    /// Cost: `now_ms()` (a vDSO monotonic read) is consulted ONLY when a timer
    /// is on the wheel; the common timer-free slot short-circuits at
    /// `peek_earliest_deadline() == None` with no clock read.
    pub fn has_due_timer(&self) -> bool {
        self.timers
            .peek_earliest_deadline()
            .is_some_and(|deadline| deadline <= dreamvm_timer::now_ms())
    }

    /// Expire every timer due at `now`.
    ///
    /// Returns the number of timers that fired. The scheduler calls this once
    /// per slot with a fresh monotonic-ms `now`. Ordinary timers deliver their
    /// configured mailbox message. Receive and await deadlines queue the
    /// process for wakeup without delivering a message. Fiber deadlines
    /// republish the installed trap directly so the scheduler checks that
    /// fiber's park condition once.
    ///
    /// Targets that have since exited are skipped silently (the timeout message
    /// is dropped, matching BEAM: a message to a dead pid is not an error).
    ///
    /// OTP: mirrors the timer-service callback in `erl_hl_timer.c`
    /// (`tmr->btm.message` is enqueued to the destination on expiry, then the
    /// destination is scheduled via the normal message-arrival path).
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn expire_timers(&mut self, now: u64) -> usize {
        // The body lives on the owner seam, so both physical owners run it.
        crate::ResidentOwner::expire_timers(self, now)
    }

    /// Monotonic-ms deadline of the soonest live timer, or `None` if no timers
    /// are pending. Lets the scheduler bound an idle park (the A4 idle-wakeup
    /// loop parks on this deadline).
    pub fn next_timer_deadline(&mut self) -> Option<u64> {
        self.timers.next_deadline()
    }

    /// Arm a `receive ... after T` timer for a parked process (A4).
    ///
    /// Registers a [`dreamvm_timer::DeliveryKind::ReceiveTimeout`] timer at
    /// `deadline` (absolute monotonic ms) targeting `pid`, and records the
    /// timer ref plus the post-receive resume IP on the process so a later
    /// expiry (handled in [`Self::expire_timers`]) resumes execution at the
    /// `timeout` opcode. No-op if the pid is not in the table.
    ///
    /// OTP: `erts_set_proc_timer_*` armed from `wait.src`/`wait.int`, which
    /// also stashes `$NEXT_INSTRUCTION` in `c_p->def_arg_reg[0]`.
    pub fn arm_receive_timer(&mut self, pid: &Pid, deadline: u64, resume_ip: usize) {
        // The body lives on the owner seam, so both physical owners run it.
        crate::ResidentOwner::arm_receive_timer(self, pid, deadline, resume_ip);
    }

    /// Arm a native selective-receive (`NativeOutcome::AwaitMailbox`) deadline
    /// timer for `pid` and return its ref.
    ///
    /// Registers a [`dreamvm_timer::DeliveryKind::AwaitTimeout`] timer at
    /// `deadline` (absolute monotonic ms) targeting `pid`. Unlike
    /// [`Self::arm_receive_timer`] the ref is NOT stored on `receive_timer`
    /// (which the bytecode `receive ... after` path owns): the caller records it
    /// on the process's `mailbox_await` state's `timeout_ref`, which the
    /// `expire_timers` `AwaitTimeout` arm consults for the stale-ref guard.
    /// Returns `None` if the pid is not in the table.
    pub fn arm_await_timeout(&mut self, pid: &Pid, deadline: u64) -> Option<DreamRef> {
        // The body lives on the owner seam, so both physical owners run it.
        crate::ResidentOwner::arm_await_timeout(self, pid, deadline)
    }

    /// Arm a timer that republishes a scheduler-owned fiber trap at `deadline`.
    ///
    /// No message is delivered. The generated ref is retained on the process
    /// and checked at expiry, so clearing it after an early mailbox match makes
    /// the old wheel entry stale rather than waking a later park.
    pub fn arm_fiber_wake(&mut self, pid: &Pid, deadline: u64) -> Option<DreamRef> {
        // The body lives on the owner seam, so both physical owners run it.
        crate::ResidentOwner::arm_fiber_wake(self, pid, deadline)
    }

    /// Disarm the current fiber wake logically. The timer wheel uses lazy
    /// tombstones; expiry will observe the missing ref and do nothing.
    pub fn clear_fiber_wake(&mut self, pid: &Pid) {
        if let Some(proc) = self.get_mut(pid) {
            proc.take_fiber_wake_timer();
        }
    }

    /// Cancel the receive-after timer armed for `pid`, if any (A4).
    ///
    /// Called when a `receive` matches a message before its `after` timer
    /// fires: the timer must be removed so a later sweep does not resume the
    /// process a second time. Clears both `receive_timer` and
    /// `receive_timeout_resume_ip`. No-op if no timer is armed.
    ///
    /// OTP: `erts_cancel_proc_timer(c_p)` invoked when the receive completes
    /// (the `remove_message` / `timeout` paths).
    pub fn cancel_receive_timer(&mut self, pid: &Pid) {
        let armed_ref = self
            .get_mut(pid)
            .and_then(|proc| proc.take_armed_receive_timer());
        if let Some(r) = armed_ref {
            self.cancel_receive_timer_ref(&r);
        }
    }

    /// Cancel the receive-after timer for a cached local pid key.
    pub fn cancel_receive_timer_by_local_key(&mut self, key: &LocalPidKey) {
        let Some(packed) = key.packed_for(&self.identity_domain) else {
            return;
        };
        let armed_ref = self
            .processes
            .get_mut_by_key(packed)
            .and_then(|proc| proc.take_armed_receive_timer());
        if let Some(r) = armed_ref {
            self.cancel_receive_timer_ref(&r);
        }
    }

    /// Cancel a specific receive-after timer ref in this scheduler's wheel.
    ///
    /// The wheel half of receive-timer cancellation: the process-local
    /// bookkeeping is cleared separately by
    /// [`Process::take_armed_receive_timer`], which yields the ref passed here.
    /// Lets the interpreter's `remove_message` fold the token consume and timer
    /// take into one current-process borrow, then cancel the wheel entry once.
    pub fn cancel_receive_timer_ref(&mut self, timer_ref: &DreamRef) {
        // `now` is only used for the discarded remaining-ms return value.
        self.timers.cancel(timer_ref, 0);
        #[cfg(feature = "test-observability")]
        self.message_observation.record_receive_timer_cancellation();
    }

    /// Take the post-receive resume IP recorded when a receive-after timer
    /// fired, clearing it (A4).
    ///
    /// The scheduler calls this when it re-enqueues a process woken by a
    /// `ReceiveTimeout` expiry: `Some(ip)` means the wakeup was a timeout (set
    /// `task.interp.ip = ip` to run the `after` clause); `None` means the
    /// wakeup came from a message arrival (resume at the already-stored
    /// LoopRec IP).
    pub fn take_receive_timeout_resume_ip(&mut self, pid: &Pid) -> Option<usize> {
        self.get_mut(pid)
            .and_then(|proc| proc.receive_timed_out.take())
    }
}

// ---------------------------------------------------------------------------
// ExitReason From<Term> helper for the signal propagation path
// ---------------------------------------------------------------------------

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl From<Term> for ExitReason {
    /// Wrap an arbitrary term as an abnormal exit reason.
    fn from(t: Term) -> Self {
        ExitReason::Abnormal(t)
    }
}

// ---------------------------------------------------------------------------
// The exit walk, written against the owner seam
// ---------------------------------------------------------------------------
//
// These are the exit path's own bodies, moved off `ProcessTable` and onto
// [`ResidentOwner`] so the scheduler kernel can run the same code once it
// owns residents in a slot arena rather than a local pid map. They are not
// re-derivations: each is the method that was here, with its resident
// touches routed through the seam and its state touches reaching
// `ProcessState` directly. `ProcessTable` keeps a thin inherent wrapper for
// each so its several hundred existing callers are untouched, which is what
// lets the walk move one body at a time with the suite green throughout.

/// Prepare removal of a process during VM halt, without delivering exit or
/// DOWN signals.
///
/// The halt counterpart of [`exit_process`]: it retires the same
/// relationships so no survivor keeps a dangling reference, but it delivers
/// nothing, because the VM the observers live in is going away too.
///
/// Written against [`ResidentOwner`] for the same reason as the exit walk -
/// one body, either owner.
///
/// The returned retirement must be consumed by the physical resident owner.
/// `ProcessTable` removes its row through the inherent wrapper; a scheduler
/// store consumes the exact `RunLease` or leases the resident for close.
///
/// # Panics
///
/// Never in practice, and for the same reason as [`exit_process`]: it asserts
/// same-VM invariants while unwinding `pid`'s own retained state, and every
/// value it checks was minted by this VM and stored on a process that was, by
/// construction, resident in this exact owner.
pub fn remove_process_halted(
    owner: &mut impl ResidentOwner,
    pid: &Pid,
) -> Option<ResidentRetirement> {
    let exact_pid = owner.resident_pid(pid)?;
    queue_fiber_apply_cancel(owner, pid);
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    resolve_pending_introspect_on_exit(owner, pid);
    #[cfg(feature = "term-heap-kernel-migration")]
    owner.with_resident_mut(pid, |process| {
        drop(process.drain_pending_introspect());
        if let Some(rare) = process.rare_opt_mut() {
            drop(rare.introspect_reply_waiters.drain());
        }
    });
    let (monitors_out, monitors_in, suspended_by) = owner.with_resident_mut(pid, |proc| {
        proc.transition_to_exiting(ExitStatusReason { is_normal: true });
        // The monitor/link cluster lives behind the lazy rare box. A
        // process with no monitors (common) has `rare_opt() == None` and
        // we collect empties without forcing the allocation.
        let monitors_out: Vec<(DreamRef, OutgoingMonitorTarget)> =
            proc.rare_opt().map_or(Vec::new(), |r| {
                r.monitors_out
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect()
            });
        // Collect monitors_in with their observers (we will NOT push DOWN
        // signals). The observer owns the ref's custom DOWN tag.
        let monitors_in: Vec<(DreamRef, Pid)> = proc.rare_opt().map_or(Vec::new(), |r| {
            r.monitors_in
                .iter()
                .map(|(monitor_ref, observer)| (monitor_ref.clone(), observer.clone()))
                .collect()
        });
        let suspended_by: Vec<Pid> = proc
            .rare_opt()
            .map_or(Vec::new(), |r| r.suspenders.keys().cloned().collect());
        (monitors_out, monitors_in, suspended_by)
    })?;

    // Symmetric cleanup of monitors_out (dying process WAS the watcher):
    // drop each target's monitors_in entry pointing at this now-dead process
    // so a later exit on the target does not iterate a stale watcher pid.
    for (ref_id, monitor_target) in &monitors_out {
        if let Some(target_pid) = monitor_target.process_pid() {
            owner.with_resident_mut(target_pid, |target_proc| {
                target_proc.remove_incoming_monitor(ref_id);
            });
        }
        // The halting process was the observer, so it owns this tag.
        owner.take_monitor_tag(&exact_pid, ref_id);
    }

    // Symmetric cleanup of suspend monitors (target half only, same as
    // exit_process): each suspender's `suspending` set still names this
    // now-dead pid; drop those entries.
    release_suspends_by(owner, &exact_pid);
    // Origin half, SIBLING-owned targets (#138): route a release to each
    // sibling target's owner, as in `exit_process`.
    release_remote_suspends_by(owner, &exact_pid);
    // Dist-port parks (`busy_dist_port`): drop the dying sender from every
    // busy distribution port's parked set (same rationale as `exit_process`).
    release_dist_parks_of(owner, &exact_pid);
    for suspender_pid in &suspended_by {
        owner.with_resident_mut(suspender_pid, |suspender_proc| {
            if let Some(r) = suspender_proc.rare_opt_mut() {
                r.suspending.remove(&exact_pid);
            }
        });
    }

    // Drop the dying process's own monitors_out entries from the
    // custom-tag registry (same as exit_process does for monitors_out).
    // The monitors_in refs are now dead (no DOWN will fire); drop any
    // custom tags associated with them too.
    for (ref_id, observer_pid) in &monitors_in {
        owner.take_monitor_tag(observer_pid, ref_id);
    }

    // Drain alias_table entries owned by the halting process (same reason
    // as in exit_process: prevents stale dead-pid entries accumulating).
    let (abandoned_callers, closing_pid) = {
        let mut aliases = owner
            .state()
            .alias_table
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let callers = aliases.take_channel_monitors(&exact_pid);
        aliases.remove_owned_by(&exact_pid);
        // See `exit_process`: this lock pairing closes the registration vs
        // exit race. Halt does not deliver DOWN, so dropping these senders
        // makes callers observe VM closure instead of a fabricated reason.
        let closing = owner
            .state()
            .pid_directory
            .begin_close_for_vm_halt(&exact_pid);
        (callers, closing)
    };

    // Unregister any name held by the halting process. After the live-set
    // removal above, for the reason `exit_process` spells out.
    owner
        .state()
        .name_registry
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .unregister_id(&RegisteredId::Pid(exact_pid.clone()));

    drop(abandoned_callers);

    // Return the exact terminal authority to the physical resident owner.
    Some(ResidentRetirement {
        pid: exact_pid,
        directory: ResidentCloseClaim::from_closing(
            closing_pid.expect("a halted resident retains exact close authority"),
        ),
    })
}

/// Prepare a process exit: send the exit signal to `pid`, propagate to links,
/// deliver DOWN to monitors, and return its terminal retirement authority.
///
/// This implements the BEAM exit sequence:
///
/// 1. Mark the process `Exiting`.
/// 2. Propagate exit signal along all links (BEAM semantics via
///    `deliver_exit_signal`).
/// 3. Deliver `{'DOWN', Ref, process, Pid, Reason}` to each monitor-in
///    observer.
/// 4. Return the terminal retirement for the physical owner to consume.
///
/// OTP citation: `erl_process.c::erts_continue_exit_process` -- the exit
/// sequence walks the link set and monitor table in order.
///
/// The walk interleaves state effects (distribution queues, the name registry,
/// aliases) with resident effects (signal pushes, wake nominations) and that
/// interleaving is BEAM-observable, so it is preserved exactly: this is the
/// body that lived on `ProcessTable`, with its resident touches routed through
/// [`ResidentOwner`] and its state touches reaching `ProcessState` directly.
/// Nothing is deferred into a second pass.
///
/// # Panics
///
/// Never in practice. The exit walk asserts several same-VM invariants
/// while unwinding `pid`'s own retained state -- parked remote-call
/// refs, pending distributed-spawn request/reply refs, resident
/// name-monitor refs, and `pid`'s own resident key -- each `expect`ing
/// that the ref or pid carries this owner's identity-domain local
/// parts. Every one of these values was minted by this VM and stored
/// on a process that was, by construction, resident in this exact
/// owner, so none can carry a foreign domain. It also reconstructs a
/// reply-tag atom for each failed system task from a `&'static str`
/// constant, which [`erly_symbols::Atom::from_utf8`] cannot reject.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn exit_process(
    owner: &mut impl ResidentOwner,
    pid: &Pid,
    reason: ExitReason,
) -> Option<ResidentRetirement> {
    let exact_pid = owner.resident_pid(pid)?;
    queue_fiber_apply_cancel(owner, pid);
    // Fold sibling-staged delivery before capturing unfinished system
    // tasks. If the target exits before executing one, OTP notifies the
    // requester with `false` rather than dropping the request.
    if owner.state().inbox_directory.is_some() {
        owner.close_inbox_and_ingest(pid);
    }
    resolve_pending_introspect_on_exit(owner, pid);
    clean_up_exit_relationship_signals(owner, pid);
    // A fiber can be dropped while its remote gen_call is parked but before
    // the daemon drains the monitor/request queues. Cancel those unsent
    // halves together. Once the queues have drained, DreamNode's ordinary
    // watcher-exit walk owns the distributed DEMONITOR_P cleanup instead.
    // The parked call targets are captured under the resident visitor and the
    // node predicate is applied outside it. `FiberCallTarget::Pid(p).node()` is
    // `p.node_atom()`, so filtering after the capture selects exactly what the
    // per-arm guards selected.
    let parked_call_targets: Vec<(DreamRef, FiberCallTarget)> = owner
        .with_resident(pid, |proc| {
            proc.fiber_park().map_or(Vec::new(), |park| match park {
                FiberPark::GenCall { reply_ref, server } => {
                    vec![(reply_ref.clone(), server.clone())]
                }
                FiberPark::MultiCall { pending, .. } => pending
                    .iter()
                    .map(|(_, reply_ref, server)| {
                        (reply_ref.clone(), FiberCallTarget::Pid(server.clone()))
                    })
                    .collect(),
                _ => Vec::new(),
            })
        })
        .unwrap_or_default();
    let abandoned_remote_calls: Vec<_> = parked_call_targets
        .into_iter()
        .filter(|(_, server)| !owner.state().is_local_node(&server.node()))
        .collect();
    let mut handled_remote_monitor_cleanup: Vec<LocalRefIdentityKey> = Vec::new();
    for (reply_ref, server) in abandoned_remote_calls {
        reply_ref
            .local_parts(&owner.state().identity_domain)
            .expect("a parked local call retains a ref from this VM");
        let reply_key = reply_ref
            .exact_local_identity_key()
            .expect("a parked local call retains exact local ref identity");
        if owner
            .state_mut()
            .cancel_pending_dist_gen_call(&exact_pid, &server, &reply_ref)
        {
            handled_remote_monitor_cleanup.push(reply_key);
            continue;
        }
        // The setup already reached the daemon. Use the canonical
        // distributed demonitor queue; the daemon removes the
        // connection-side local-monitor entry and emits DEMONITOR_P.
        let target = match server {
            FiberCallTarget::Pid(pid) => DistMonitorTarget::Pid(pid.clone()),
            FiberCallTarget::RemoteName { name, node } => DistMonitorTarget::Name {
                node: node.atom().clone(),
                name: name.atom().clone(),
            },
        };
        owner
            .state_mut()
            .pending_dist_demonitors
            .push(PendingDistDemonitor {
                watcher: exact_pid.clone(),
                target,
                ref_: reply_ref.clone(),
            });
        handled_remote_monitor_cleanup.push(reply_key);
    }

    // Cancel spawn requests that never left this scheduler. Sent requests
    // with link/monitor setup transfer to a VM-shared cold registry: a late
    // successful reply must still reject the target-side link with this
    // process's actual exit reason and/or remove the target-side monitor.
    // OTP moves the same pending monitors into `pend_spawn_monitors` for
    // `handle_dist_spawn_reply_exiting`.
    let identity_domain = owner.state().identity_domain.clone();
    let mut unsent_spawn_refs: Vec<LocalRefIdentityKey> = Vec::new();
    owner
        .state_mut()
        .pending_dist_spawn_requests
        .retain(|request| {
            if request.from == exact_pid {
                request
                    .request_ref
                    .local_parts(&identity_domain)
                    .expect("a pending local spawn retains a ref from this VM");
                unsent_spawn_refs.push(
                    request
                        .request_ref
                        .exact_local_identity_key()
                        .expect("a pending local spawn retains exact local ref identity"),
                );
                false
            } else {
                true
            }
        });
    let pending_spawn_state = owner
        .with_resident_mut(pid, |proc| {
            proc.rare_opt_mut()
                .map(|rare| rare.dist_spawn_reply_state.drain().collect::<Vec<_>>())
                .unwrap_or_default()
        })
        .unwrap_or_default();
    let exit_reason =
        dreamvm_term::OffHeapTerm::detach(&reason.term_clone(&owner.state().atom_table));
    for (request_ref, state) in pending_spawn_state {
        request_ref
            .local_parts(&identity_domain)
            .expect("a pending spawn reply retains a ref from this VM");
        let request_key = request_ref
            .exact_local_identity_key()
            .expect("a pending spawn reply retains exact local ref identity");
        if unsent_spawn_refs.contains(&request_key) || !(state.link || state.monitor) {
            continue;
        }
        owner.state_mut().record_dist_spawn_cleanup(
            exact_pid.clone(),
            request_ref,
            DistSpawnCleanupState {
                peer_node: state.peer_node,
                link: state.link,
                monitor: state.monitor,
                abandoned: false,
                exit_reason: Some(exit_reason.clone()),
            },
        );
    }

    // Collect links and monitors before mutating other processes.
    let Some((
        links,
        monitors_in,
        name_monitors_in,
        monitors_out,
        suspended_by,
        exit_pid_term,
        is_normal,
        exit_seq_token,
        failed_system_tasks,
    )) = owner.with_resident_mut(pid, |proc| {
        proc.transition_to_exiting(reason.as_exit_status());
        // Capture the dying process's active seq_trace token for its exit
        // signal, with the serial bump OTP's `send_gen_exit_signal` applies
        // (`erl_proc_sig_queue.c:1700-1703`: `seq_trace = c_p &&
        // have_seqtrace(token); if (seq_trace) seq_trace_update_serial(c_p)`).
        // A trapping linked receiver installs this token on receiving the
        // `{'EXIT', From, Reason}` message (its `From` field is the dying
        // process). A tokenless dying process leaves this `None`, and the
        // link-exit signal carries `MsgToken::Nil` (RESET) unchanged.
        //
        // The label is detached off-heap: the dying process's arena is freed
        // before a linked receiver drains the queued signal, so a bare clone
        // would dangle.
        let exit_seq_token: Option<SeqTraceToken> =
            proc.advance_seq_trace_for_send().map(|token| {
                let mut captured = token;
                captured.detach_label_off_heap();
                captured
            });
        // Capture the monitor/link cluster up front (it lives behind the
        // lazily-allocated rare box now). A process with no monitors/links
        // -- the common case -- has `rare_opt() == None` and we collect
        // empty Vecs without forcing the heap allocation. A process that
        // holds monitors/links materialised the box on first use; we walk
        // the live sets here.
        //
        // OTP: `erts_continue_exit_process` (erl_process.c:14559) walks
        // the exiting process's monitor tree and calls
        // `erts_proc_exit_handle_monitor`; in the `origin` arm (the
        // dying process WAS the watcher) it issues a demonitor to the
        // target so both halves come down atomically. We mirror that
        // local half here.
        // Sort the transient snapshot by BEAM pid order. The retained
        // authority set itself uses lifecycle-stable private keys because
        // wrapper ordering may change when the local wire identity
        // activates.
        let links: Vec<Pid> = proc
            .rare_opt()
            .map_or(Vec::new(), |r| r.links.sorted_values());
        // monitors_in is keyed by ref (value = observer PID).
        let monitors_in: Vec<(DreamRef, Pid)> = proc.rare_opt().map_or(Vec::new(), |r| {
            r.monitors_in
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect()
        });
        // The name-target override map (ADR 0015 C10 / C5 GAP 2): a ref
        // here delivers `{Name, node()}` as the DOWN object instead of the
        // pid. Empty for every pid-target monitor.
        let name_monitors_in: Vec<(LocalRefIdentityKey, AtomIndex)> =
            proc.rare_opt().map_or(Vec::new(), |r| {
                r.name_monitors_in
                    .iter()
                    .map(|(reference, name)| {
                        reference
                            .local_parts(&identity_domain)
                            .expect("a resident name-monitor ref belongs to this VM");
                        (
                            reference.exact_local_identity_key().expect(
                                "an internal name-monitor ref retains exact local identity",
                            ),
                            name.clone(),
                        )
                    })
                    .collect::<Vec<_>>()
            });
        // Capture typed outgoing targets so local pid relationships can
        // remove their symmetric `monitors_in` entry and remote
        // relationships can retire their exact connection half.
        let monitors_out: Vec<(DreamRef, OutgoingMonitorTarget)> =
            proc.rare_opt().map_or(Vec::new(), |r| {
                r.monitors_out
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect()
            });
        // Suspend monitors, target half: the pids currently suspending the
        // dying process.
        let suspended_by: Vec<Pid> = proc
            .rare_opt()
            .map_or(Vec::new(), |r| r.suspenders.keys().cloned().collect());
        let exit_pid_term = proc.pid.clone();
        let is_normal = reason.is_normal();
        let mut failed_system_tasks: Vec<(Pid, Term, &'static str)> = proc
            .inbox
            .signal_iter()
            .filter_map(|signal| match signal {
                Signal::SystemTask {
                    requester,
                    request_id,
                    kind,
                } => Some((
                    requester.clone(),
                    request_id.clone(),
                    match kind {
                        SystemTaskKind::GarbageCollect { .. } => "garbage_collect",
                        SystemTaskKind::CheckProcessCode { .. } => "check_process_code",
                    },
                )),
                _ => None,
            })
            .collect();
        failed_system_tasks.extend(proc.drain_pending_system_gc().into_iter().map(|request| {
            (
                request.requester,
                request.request_id.into_term(),
                "garbage_collect",
            )
        }));
        failed_system_tasks.extend(proc.drain_pending_system_code_checks().into_iter().map(
            |request| {
                (
                    request.requester,
                    request.request_id.into_term(),
                    "check_process_code",
                )
            },
        ));
        (
            links,
            monitors_in,
            name_monitors_in,
            monitors_out,
            suspended_by,
            exit_pid_term,
            is_normal,
            exit_seq_token,
            failed_system_tasks,
        )
    })
    else {
        return None; // already gone
    };

    for (requester, request_id, tag) in failed_system_tasks {
        let reply = Term::tuple(vec![
            Term::atom(erly_symbols::Atom::from_utf8(tag.as_bytes()).expect("static atom")),
            request_id,
            Term::atom(erly_symbols::Atom::from_utf8(b"false").expect("static atom")),
        ]);
        let _ = owner.deliver_send(pid, &Term::pid(requester), &reply, true);
    }

    // The selected process is gone, so no later DEMONITOR_P should target
    // it through the scheduler-side ref binding. The connection table owns
    // the reverse MONITOR_P_EXIT and retires its corresponding entries.
    owner
        .state()
        .inbound_dist_name_monitors
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .retain(|_, target| target != &exact_pid);

    // A remote monitor's connection half must not outlive its watcher.
    // If setup is still scheduler-local, cancel it. If a worker already
    // published setup to the coordinator (or the coordinator sent it), the
    // queue is absent, so append DEMONITOR_P to the same worker FIFO. This
    // closes the publication/exit race without sharing the peer pool.
    for (ref_id, monitor_target) in &monitors_out {
        let handled_cleanup = ref_id
            .local_parts(&owner.state().identity_domain)
            .and_then(|_| ref_id.exact_local_identity_key())
            .is_some_and(|key| handled_remote_monitor_cleanup.contains(&key));
        if monitor_target
            .process_pid()
            .is_some_and(|pid| pid.local_parts(&owner.state().identity_domain).is_some())
            || handled_cleanup
        {
            continue;
        }
        let target = match monitor_target {
            OutgoingMonitorTarget::Pid(target_pid) => DistMonitorTarget::Pid(target_pid.clone()),
            OutgoingMonitorTarget::Name { name, node, .. } => DistMonitorTarget::Name {
                node: node.atom().clone(),
                name: name.atom().clone(),
            },
        };
        if !owner
            .state_mut()
            .cancel_pending_dist_monitor(&exact_pid, &target, ref_id)
        {
            owner
                .state_mut()
                .pending_dist_demonitors
                .push(PendingDistDemonitor {
                    watcher: exact_pid.clone(),
                    target,
                    ref_: ref_id.clone(),
                });
        }
    }

    // Symmetric cleanup of monitors_out: the dying process was the
    // watcher; each target's monitors_in still references this
    // about-to-die pid. Drop those entries now so a later exit on the
    // target does not iterate a stale ref + dead-watcher tuple. The
    // ProcessTable holds the canonical state for in-VM monitors. Remote
    // origin monitors are connection-owned after their setup queue drains;
    // the parked fiber-call case above queues its DEMONITOR_P explicitly,
    // while DreamNode owns the general watcher-exit connection walk.
    for (ref_id, monitor_target) in &monitors_out {
        if let Some(target_pid) = monitor_target.process_pid() {
            owner.with_resident_mut(target_pid, |target_proc| {
                target_proc.remove_incoming_monitor(ref_id);
            });
        }
        // Drop any custom DOWN tag for a monitor the exiting observer held
        // (it can never fire now -- the observer is gone).
        owner.take_monitor_tag(&exact_pid, ref_id);
    }

    // Symmetric cleanup of suspend monitors (erlang:suspend_process/1,2):
    //
    //  - Origin half: the dying process may have been suspending other
    //    processes. Release every outstanding suspend it held so no target
    //    is wedged off the run queue by a dead suspender (resumes targets
    //    whose total thereby reaches zero). Mirrors OTP collapsing the
    //    exiting process's origin `ERTS_MON_TYPE_SUSPEND` monitors.
    //
    //  - Target half: the dying process may itself have been suspended by
    //    others. Its `suspenders` map dies with it, but each suspender's
    //    `suspending` set still names this now-dead pid; drop those stale
    //    origin entries so a later resume_process/exit does not iterate a
    //    dangling target. OTP demonitors the target half on exit.
    release_suspends_by(owner, &exact_pid);
    // Origin half, SIBLING-owned targets: release the suspends the dying
    // process held on targets owned by other schedulers (the count lives on
    // those owners' tables, unreachable from here -- route a fire-and-forget
    // release to each). #138: OTP's DOWN auto-resume reaches any scheduler.
    release_remote_suspends_by(owner, &exact_pid);
    // Dist-port parks (`busy_dist_port` back-pressure): drop the dying sender
    // from every busy distribution port's parked set so a later
    // `resume_dist_port` never iterates a dangling pid.
    release_dist_parks_of(owner, &exact_pid);
    for suspender_pid in &suspended_by {
        owner.with_resident_mut(suspender_pid, |suspender_proc| {
            if let Some(r) = suspender_proc.rare_opt_mut() {
                r.suspending.remove(&exact_pid);
            }
        });
    }

    // Propagate exit signal to each linked process by ENQUEUEING a
    // `Signal::Exit { link_exit: true }` into the linked process's signal
    // queue -- NOT by applying `deliver_exit_signal` synchronously.
    //
    // A.15 (trap_exit flag race): the F_TRAP_EXIT flag must be read when the
    // RECEIVING process handles the signal from its queue, not when the
    // dying process sends it. OTP reads the flag late
    // (`erl_proc_sig_queue.c:4738` -- the `c_p->flags & F_TRAP_EXIT` check
    // is in `handle_exit_signal`, driven by the receiver). Applying
    // `deliver_exit_signal` here would bind the trap_exit decision at the
    // sender's exit instant, so a linked process that sets `trap_exit` after
    // the partner died (but before its own next receive) could not trap the
    // exit. Enqueuing the signal defers the decision to the interpreter's
    // signal-drain at the receiver's next `LoopRec` boundary, where the
    // up-to-date flag is read (same path already exercised by
    // `dreamvm-sched/tests/signal_drain.rs` for `exit/2` signals).
    //
    // We then push the linked PID into `pending_wakeups` so the scheduler
    // re-enqueues it (`erts_proc_notify_new_sig` in `erl_proc_sig_queue.c`
    // wakes a Waiting process when a new signal lands in its outer queue).
    // Without this wakeup, a trap_exit supervisor parked in its gen_server
    // receive loop never observes the EXIT signal from a crashing linked
    // worker. (G1f bug: `exit_process` woke monitor observers but not link
    // recipients.)
    // Lift the name lookup BEFORE the loop: the registry read guard is held
    // across the per-link resident visits.
    // Exit-to trace: link-propagation leg of `exit_process`. Walks the
    // exiting process's links and emits an event per link whose
    // registered name matches `DREAMVM_TRACE_EXIT_TO`. Gated on
    // `tracing::enabled!` so the name lookups + Vec build compile away
    // when no subscriber is active at TRACE. Enable with:
    //   DREAM_LOG=dreamvm_process::exit_to=trace \
    //   DREAMVM_TRACE_EXIT_TO=<registered-name>
    if tracing::enabled!(target: "dreamvm_process::exit_to", tracing::Level::TRACE)
        && let Ok(target) = std::env::var("DREAMVM_TRACE_EXIT_TO")
    {
        let names = owner
            .state()
            .name_registry
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let matches: Vec<(Pid, Pid)> = links
            .iter()
            .filter_map(|link_pid| {
                let exact = owner.resident_pid(link_pid)?;
                names
                    .name_of(&RegisteredId::Pid(exact.clone()))
                    .map(|n| n.atom().as_str() == target.as_str())
                    .unwrap_or(false)
                    .then(|| (link_pid.clone(), exact))
            })
            .collect();
        if !matches.is_empty() {
            let from_label = names
                .name_of(&RegisteredId::Pid(exact_pid.clone()))
                .map(|n| format!("{pid:?}:{}", n.atom().as_str()))
                .unwrap_or_else(|| format!("{pid:?}"));
            for (link_pid, exact_link_pid) in &matches {
                let to_label = names
                    .name_of(&RegisteredId::Pid(exact_link_pid.clone()))
                    .map(|n| format!("{link_pid:?}:{}", n.atom().as_str()))
                    .unwrap_or_else(|| format!("{link_pid:?}"));
                tracing::trace!(
                    target: "dreamvm_process::exit_to",
                    from = %from_label,
                    to = %to_label,
                    reason = ?reason,
                    is_normal,
                    via = "link-prop",
                    "exit_to",
                );
            }
        }
    }
    // Reverse-DOP_EXIT (link-death) back-propagation: a dying process that a
    // remote node linked to must send `{DOP_EXIT, DeadPid, RemoteLinker,
    // Reason}` to each peer that linked to it.
    //
    // The authoritative remote-linker set is the per-connection `dist_links`
    // table (populated by the inbound `DOP_LINK` handler), NOT the dying
    // process's `proc.links`: when the target is killed while a `Signal::Link`
    // still sits unprocessed in its signal queue (e.g. it exits straight out
    // of a `receive` without crossing a `LoopRec` signal-drain), `proc.links`
    // never recorded the remote linker, yet `dist_links` did. So
    // `exit_process` (scheduler layer, no access to `dist_links`) parks a
    // single `PendingDistLinkExit` carrying the dying pid, the reason, and
    // the dying process's seq-trace token; the daemon's
    // `flush_local_link_exit` resolves the fan-out from each peer's
    // `dist_links` (a no-op when the dead pid had no remote linker).
    //
    // OTP: `erts_proc_exit_handle_link` (`erl_process.c:14068`) ->
    // `erts_dsig_send_exit_tt` (`dist.c:1715`, reached at
    // `erl_process.c:14030` / `erl_process.c:14131`), which emits
    // `{DOP_EXIT, ...}` -- NOT `DOP_EXIT2`, which `exit/2` uses -- or the
    // `_TT` variant when the dying process holds a token.
    for link_pid in &links {
        // Cross-scheduler link-exit (multi-scheduler K-A 5b): a linked peer
        // owned by a *sibling* scheduler is not resident here, so the
        // bare resident visit below would MISS and silently drop the
        // EXIT -- a trapping supervisor on another scheduler thread would
        // never learn its child crashed. Route through the same
        // `try_route_cross_sched` seam `op_send` / the io seam use: enqueue a
        // `CrossSchedSignal::Exit` (carrying a heap-independent off-heap
        // reason term, since it crosses to a sibling thread that GCs
        // independently) onto the peer's home inbox, where the owning
        // scheduler converts it back to `ExitReason` and applies it under its
        // own `&mut` (`apply_local_cross_sched_signal`). At N=1 no outbox is
        // installed, so `try_route_cross_sched` returns false and this takes
        // the byte-identical local path.
        // The reason term carried both locally and across the inbox: a
        // normal exit becomes the `normal` atom (the drain's
        // `term_to_exit_reason_sched` maps it back to `ExitReason::Normal`),
        // any other reason is the cloned reason term.
        let reason_term = if is_normal {
            ExitReason::Normal.term_clone(&owner.state().atom_table)
        } else {
            reason.term_clone(&owner.state().atom_table)
        };
        let exit_signal = CrossSchedSignal::Exit {
            target: link_pid.clone(),
            from: exit_pid_term.clone(),
            reason: dreamvm_term::OffHeapTerm::detach(&reason_term),
            // Link propagation: the receiver applies link-exit trap
            // semantics (a `normal` link-exit is inert against a
            // non-trapping partner).
            link_exit: true,
            // Link-exit priority is re-derived at the receiver from its own
            // `priority_links` half (EEP-76 `link(Peer, [priority])`); it is
            // not carried on the envelope.
            priority: false,
        };
        // The directory is the live-placement authority. Check it before
        // the base-home route so a peer admitted to a non-base sibling still
        // receives the linked EXIT. The base resolver can report this table
        // as home while the process is physically resident on a sibling; a
        // direct lookup then misses and would silently lose the signal. Keep
        // the older route as the fallback for N>1 unit configurations
        // without a directory.
        if owner.try_route_cross_sched(exit_signal) {
            continue;
        }
        // ADR 0022 point 4 (single visibility point): fold any cross-scheduler
        // entries already staged for this linked peer BEFORE the resident
        // signal push, so this link-EXIT lands in per-sender arrival order
        // behind an earlier still-staged message/signal. Without it, a sender
        // that reached this peer cross-scheduler (staged, un-ingested) and
        // then took a local resident push would have the EXIT folded ahead
        // of the earlier staged entry, the same class fixed for messages in
        // deliver_to_local_pid_routed). N>1-gated (+S1 stages nothing, so this
        // is skipped and byte-identical). See the signal/message FIFO note
        // below.
        if owner.state().inbox_directory.is_some() {
            owner.ingest(link_pid);
        }
        let wake_linked = owner.with_resident_mut(link_pid, |linked_proc| {
            let signal_reason: ExitReason = if is_normal {
                ExitReason::Normal
            } else {
                reason_term.into()
            };
            // Signal/message FIFO ordering (the gen:call-reply-vs-linked-EXIT
            // divergence): a linked process must observe this link-propagated
            // EXIT in arrival order relative to any message a third process
            // delivers to it after the dying process exited. The unified inbox
            // (`Process::inbox`) holds signals and messages in ONE arrival-
            // ordered queue and folds a queued `Signal::Exit` into the message
            // stream AT ITS ARRIVAL SLOT at the target's next `LoopRec`
            // (`drain_signals`), matching OTP's single arrival-ordered outer
            // queue (`erl_proc_sig_queue.c`). So a supervisor processes a dead
            // child's EXIT before a later `which_children` / `delete_child`
            // `gen_server:call` issued by the `gen_server:stop` caller it just
            // replied to -- the EXIT is enqueued here, ahead of that later call.
            //
            // This is the SINGLE path for every linked target, parked or not:
            // the unified drain delivers in arrival order regardless of the
            // target's run state, so no parked-case special case is needed.
            // A.15 (the late `trap_exit` read) is preserved -- the flag is read
            // at the target's `LoopRec`, exactly where the non-parked case
            // always read it; the drain also applies the link-active gate
            // (`erl_proc_sig_queue.c:4674-4685`), discarding a stale or
            // `unlinking` link.
            linked_proc.push_signal(Signal::Exit {
                from: exit_pid_term.clone(),
                reason: signal_reason,
                link_exit: true,
                // Link propagation never sets NORMAL_KILLS: a normal exit
                // from a dying linked process is inert against a
                // non-trapping partner (`erl_proc_sig_queue.c:4758`).
                normal_kills: false,
                // The dying process's captured token (serial-bumped, label
                // detached off-heap). A trapping receiver installs it; a
                // tokenless dying process leaves this `None` -> the exit hop
                // carries `MsgToken::Nil` (RESET) via `from_exit_token`.
                //
                // Residual: OTP calls `send_gen_exit_signal` -- and thus
                // `seq_trace_update_serial` -- once PER recipient, so with
                // multiple linked trappers each installs a monotonically
                // higher serial. We bump once and share the captured token
                // across every local link, so multiple trappers see the same
                // serial. The absolute serial is implementation-fragile
                // (it reflects each VM's internal send count) and is not a
                // robust cross-VM observable; the single-link case (the
                // norm, and the `procexit_diff` rig) matches OTP exactly.
                trace_token: exit_seq_token.clone(),
                // Link-exit priority is re-derived at the receiver from its
                // own `priority_links` half, not carried on the signal.
                priority: false,
            });
            // A parked receiver needs an explicit wakeup. Waiting processes
            // are flipped runnable here. TrapWaiting processes stay parked,
            // but enter the scheduler's signal-wakeup drain so an observable
            // exit can interrupt the trap (or, for fibers, become a mailbox
            // lifecycle delivery). Runnable/Running processes are already
            // scheduled; waking them again would double-enqueue their pid.
            if linked_proc.wake_eligible() {
                linked_proc.status = ProcessStatus::Runnable;
                return true;
            }
            linked_proc.status == ProcessStatus::TrapWaiting
        });
        if wake_linked == Some(true) {
            owner.queue_wakeup(link_pid.clone());
        }
    }
    // Park the reverse link-death intent for the daemon. We cannot tell here
    // whether this pid had a remote linker (that lives in the connection
    // `dist_links`), so on a DISTRIBUTED node we always queue: the daemon's
    // flush is a no-op when `dist_links` holds no entry for this pid, and the
    // queue is drained every loop iteration. A normal exit still propagates
    // DOP_EXIT with reason `normal` (inert against a non-trapping remote
    // linker), matching C BEAM walking the link set on every exit.
    //
    // BUT gate on distribution being UP. A truly non-distributed domain
    // projects `nonode@nohost` and has no active incarnation, so
    // `dist_links` is provably empty everywhere and this parked entry can
    // NEVER route -- it is dead weight. The shared identity domain is the
    // authoritative evidence that distribution is up.
    // Worse, on the non-daemon drive paths (escript / `-eval` / Gleam / mix
    // via `boot_executor`) NOTHING drains `pending_dist_*`, so the entries
    // accumulate forever (a slow leak) and get folded into the GC rootset
    // every slot. Skipping the park when un-distributed is SOUND (no peer =>
    // no remote linker; unlike `proc.links`, node-aliveness is authoritative)
    // and closes both the leak and the per-slot rootset cost. A named node
    // still queues, so the daemon/dist path is byte-identical.
    if owner.state().has_distribution_identity() {
        let reason = detach_remote_msg(&reason.term_clone(&owner.state().atom_table));
        owner
            .state_mut()
            .pending_dist_link_exits
            .push(PendingDistLinkExit {
                pid: exact_pid.clone(),
                // Detach off-heap: this runs at process exit, which drops the
                // dying process's heap; the daemon drains + encodes this reason
                // AFTER, so a reason term still pointing into the (now-freed) heap
                // would be a use-after-free under the flip (the dist-churn UAF
                // class). See `detach_remote_msg`.
                reason,
                // The dying process's active token, already serial-bumped by
                // the `exit_seq_token` capture above (OTP bumps once per exit
                // signal it emits; DREAM captures one bump for the whole
                // fan-out, the same token the local `{'EXIT', ...}` receivers
                // install). `to_token_tuple` renders the canonical wire
                // 5-tuple with `Sender` = the dying pid, which is what
                // `seq_trace_update_serial` stamps before
                // `erts_dsig_send_exit_tt` builds the control tuple.
                //
                // Detached off-heap for the same reason as `reason`: the label
                // may be an arbitrary term and the daemon encodes it after the
                // dying process's arena is freed.
                trace_token: exit_seq_token
                    .as_ref()
                    .map(|token| detach_remote_msg(&token.to_token_tuple(&exact_pid))),
            });
    }

    // Deliver DOWN notifications to monitors-in observers via the signal
    // queue, NOT directly to the mailbox.
    //
    // # Why the signal queue, not the mailbox?
    //
    // Enqueuing `Signal::Down` interleaves correctly with other signals
    // (Exit, Link, Unlink) already queued for the observer: the drain loop
    // processes them in FIFO order at the observer's next `LoopRec`.
    // Direct mailbox injection bypasses that ordering -- a DOWN arriving
    // before a queued Exit was consumed could be seen before the process
    // died, an observable race in multi-scheduler scenarios.
    //
    // OTP `ERTS_SIG_Q_OP_MONITOR_DOWN` (op 2) is itself a signal in the
    // outer queue, consumed by `handle_monitor_down` inside the signal
    // drain at `erl_proc_sig_queue.c:1720-1770`. Routing through the
    // signal queue mirrors this faithfully.
    //
    // The observer still has the monitor in `monitors_out` at this point
    // (exit_process has not yet removed it), so the `still_subscribed`
    // gate in `drain_signals` passes and the DOWN is delivered. If the
    // observer called `demonitor(Ref, [flush])` BEFORE this exit, it
    // already cleared `monitors_out[ref_id]`; the drain's `still_subscribed`
    // check then discards the in-flight signal, which is correct (the
    // caller explicitly cancelled the monitor).
    //
    // Wake semantics: a `Waiting` observer must be re-enqueued now, just
    // as it was on the direct-mailbox path, because `Signal::Down` in the
    // signal queue does not automatically wake it (no wakeup hook on signal
    // enqueue in the single-scheduler model; `erts_proc_notify_new_sig` is
    // the OTP analogue). The observer re-drains at `LoopRec` on its next
    // slot.
    let reason_term = reason.term_clone(&owner.state().atom_table);
    let local_node = AtomIndex::pack(owner.state().local_node(), 0, 0);
    for (monitor_ref, observer_pid) in &monitors_in {
        let object = monitor_ref
            .local_parts(&owner.state().identity_domain)
            .and_then(|_| monitor_ref.exact_local_identity_key())
            .and_then(|key| {
                name_monitors_in
                    .iter()
                    .find_map(|(candidate, name)| (candidate == &key).then_some(name.clone()))
            })
            .map_or_else(
                || crate::MonitorObject::Pid(exit_pid_term.clone()),
                |name| crate::MonitorObject::Name {
                    name,
                    node: local_node.clone(),
                },
            );
        // Cross-scheduler monitor-DOWN (multi-scheduler K-A 5b): a watcher
        // owned by a *sibling* scheduler is not resident here, so
        // the bare resident visit below would MISS and silently drop
        // the DOWN -- a watcher on another scheduler thread never learns its
        // monitored process died. Route the `Signal::Down` through the same
        // cross-scheduler seam (the off-heap reason term crosses to a sibling
        // thread that GCs independently). At N=1 no outbox is installed, so
        // this takes the byte-identical local path.
        if owner.try_route_cross_sched(CrossSchedSignal::MonitorDown {
            target: observer_pid.clone(),
            mref: monitor_ref.clone(),
            object: object.clone().into(),
            reason: dreamvm_term::OffHeapTerm::detach(&reason_term),
        }) {
            continue;
        }
        // ADR 0022 point 4 (single visibility point): fold staged cross-
        // scheduler entries for this observer BEFORE the resident DOWN push, so
        // the monitor-DOWN keeps per-sender arrival order behind an earlier
        // still-staged message or signal from a sibling delivery path.
        // N>1-gated (+S1 byte-identical). Mirrors the link-EXIT site above.
        if owner.state().inbox_directory.is_some() {
            owner.ingest(observer_pid);
        }
        let wake_observer = owner.with_resident_mut(observer_pid, |observer_proc| {
            // A caller parked on a synchronous io_request to this now-dead
            // io-server resolves through its trap slot, not its mailbox:
            // see `Process::settle_io_reply_on_down`. The DOWN is still
            // queued so the ordinary monitor bookkeeping is unchanged.
            observer_proc.settle_io_reply_on_down(monitor_ref);
            observer_proc.push_signal(Signal::Down {
                ref_id: monitor_ref.clone(),
                object,
                reason: reason_term.clone(),
            });
            // Re-enqueue Waiting observers: they are parked at a receive
            // and need a slot to drain the newly-queued signal.
            // (`TrapWaiting` must NOT be woken here -- same rule as for
            // arriving messages: only the trap-completion path wakes it.
            // `wake_eligible()` encodes that rule: a plain I/O trap stays
            // non-eligible; only a mailbox-await trap would wake here.)
            if observer_proc.wake_eligible() {
                observer_proc.status = ProcessStatus::Runnable;
                return true;
            }
            false
        });
        if wake_observer == Some(true) {
            owner.queue_wakeup(observer_pid.clone());
        }
    }

    // Drain alias_table entries owned by the dying process.
    //
    // `alias_table` maps ErlRef -> ErlPid (the process that created the
    // alias). Entries are normally removed by `erlang:unalias/1` or by
    // demonitoring with flush. Without this sweep, entries for dead pids
    // accumulate forever and `send_to` (the Repr::Ref arm) will hit them
    // on every subsequent alias send, find that the send to the owner
    // returns false, and silently drop the message -- but the entry stays
    // in the map, leaking memory and causing repeated false lookups.
    //
    // OTP: `erts_continue_exit_process` (erl_process.c) calls
    // `erts_cleanup_offheap` which releases alias monitor nodes; the alias
    // ref itself is removed from the alias hash table at that point. The
    // alias table is node-global (K-A chunk 5e), so the sweep removes the
    // dying pid's aliases from the shared registry under its write lock.
    let (off_vm_callers, closing_pid) = {
        let mut aliases = owner
            .state()
            .alias_table
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let callers = aliases.take_channel_monitors(&exact_pid);
        aliases.remove_owned_by(&exact_pid);

        // Keep monitor registration and exit atomic across sibling
        // schedulers: registration checks this live set while holding the
        // same alias lock. Removing it also scrubs the shared route under
        // the pid's publication shard. Once the pid leaves the set, a later
        // call reports `noproc` instead of installing a monitor that can
        // never fire.
        let closing = owner.state().pid_directory.begin_close(&exact_pid);
        (callers, closing)
    };

    // Unregister any name held by the dying process.
    //
    // Ordered AFTER the live-set removal above, and that order is load
    // bearing: `register_name` reads the live set while holding this same
    // registry write lock, so a sibling scheduler either sees the pid
    // still live and inserts a name this call then removes, or sees it
    // gone and refuses. Unregistering first would leave the window where
    // a registration lands on an already-cleaned pid and the name sticks
    // to a dead process forever.
    //
    // OTP: `erl_process.c::erts_continue_exit_process` calls
    // `erts_unregister_name` (via `unregister_process`) which clears
    // `proc->common.u.alive.reg`. The shared node-global registry frees
    // the entry by reverse-lookup so no full scan is needed.
    owner
        .state()
        .name_registry
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .unregister_id(&RegisteredId::Pid(exact_pid.clone()));

    for caller in off_vm_callers {
        caller.server_down(reason_term.clone());
    }

    // Return the exact terminal authority to the physical resident owner.
    Some(ResidentRetirement {
        pid: exact_pid,
        directory: ResidentCloseClaim::from_closing(
            closing_pid.expect("an exiting resident retains exact close authority"),
        ),
    })
}

/// Clean up queued relationship signals after process exit begins.
///
/// A fatal signal can leave later link/monitor operations in the same
/// arrival-ordered inbox. OTP 29.0.5 handles those in
/// `erts_proc_sig_handle_exit`: queued Monitor and Link operations report
/// `noproc`, Unlink replies with its correlated ack, and Demonitor/UnlinkAck
/// are released. Process them in that order here rather than folding them into
/// the exiting process's relationship snapshots. `Signal::Link` and
/// `Signal::Monitor` carries registered-name identity when local setup used a
/// name. Priority state remains on the observer/source half.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn clean_up_exit_relationship_signals(owner: &mut impl ResidentOwner, pid: &Pid) {
    let dying_pid = owner.resident_pid(pid).unwrap_or_else(|| pid.clone());
    let signals: Vec<Signal> = owner
        .with_resident(pid, |process| {
            process
                .inbox
                .signal_iter()
                .filter(|signal| {
                    matches!(
                        signal,
                        Signal::Link { .. }
                            | Signal::Unlink { .. }
                            | Signal::UnlinkAck { .. }
                            | Signal::Monitor { .. }
                            | Signal::Demonitor { .. }
                    )
                })
                .cloned()
                .collect()
        })
        .unwrap_or_default();

    for signal in signals {
        match signal {
            Signal::Link { from } => {
                if from.local_parts(&owner.state().identity_domain).is_none() {
                    owner.state_mut().pending_dist_relationship_noprocs.push(
                        PendingDistRelationshipNoproc::Link {
                            local: dying_pid.clone(),
                            remote: from.clone(),
                        },
                    );
                    continue;
                }
                let noproc = Term::atom_indexed(
                    owner
                        .state()
                        .atom_table
                        .intern("noproc")
                        .expect("atom table cap"),
                );
                let exit = CrossSchedSignal::Exit {
                    target: from.clone(),
                    from: dying_pid.clone(),
                    reason: OffHeapTerm::detach(&noproc),
                    link_exit: true,
                    priority: false,
                };
                if owner.try_route_cross_sched(exit) {
                    continue;
                }
                let should_wake = owner
                    .with_resident_mut(&from, |process| {
                        process.push_signal(Signal::Exit {
                            from: dying_pid.clone(),
                            reason: ExitReason::Abnormal(noproc),
                            link_exit: true,
                            normal_kills: false,
                            trace_token: None,
                            priority: false,
                        });
                        process.wake_eligible() || process.status == ProcessStatus::TrapWaiting
                    })
                    .unwrap_or(false);
                if should_wake {
                    owner.queue_wakeup(from);
                }
            }
            Signal::Unlink { from, id } => {
                let unlinking_back = owner
                    .with_resident(pid, |process| {
                        process
                            .rare_opt()
                            .is_some_and(|rare| rare.links_unlinking.contains_key(&from))
                    })
                    .unwrap_or(false);
                if !unlinking_back {
                    owner.with_resident_mut(pid, |process| {
                        let rare = process.rare_mut();
                        rare.links.remove(&from);
                        rare.priority_links.remove(&from);
                    });
                }

                let ack = CrossSchedSignal::UnlinkAck {
                    target: from.clone(),
                    from: dying_pid.clone(),
                    id,
                };
                if owner.try_route_cross_sched(ack) {
                    continue;
                }
                let should_wake = owner
                    .with_resident_mut(&from, |process| {
                        process.push_signal(Signal::UnlinkAck {
                            from: dying_pid.clone(),
                            id,
                        });
                        process.wake_eligible() || process.status == ProcessStatus::TrapWaiting
                    })
                    .unwrap_or(false);
                if should_wake {
                    owner.queue_wakeup(from);
                }
            }
            Signal::UnlinkAck { .. } => {}
            Signal::Monitor {
                ref_id,
                by,
                registered_name,
            } => {
                if by.local_parts(&owner.state().identity_domain).is_none() {
                    owner.state_mut().pending_dist_relationship_noprocs.push(
                        PendingDistRelationshipNoproc::Monitor {
                            local: dying_pid.clone(),
                            watcher: by.clone(),
                            ref_: ref_id.clone(),
                        },
                    );
                    continue;
                }
                let noproc = Term::atom_indexed(
                    owner
                        .state()
                        .atom_table
                        .intern("noproc")
                        .expect("atom table cap"),
                );
                let object = match registered_name {
                    Some(name) => crate::MonitorObject::Name {
                        name,
                        node: AtomIndex::pack(owner.state().local_node(), 0, 0),
                    },
                    None => crate::MonitorObject::Pid(dying_pid.clone()),
                };
                let down = CrossSchedSignal::MonitorDown {
                    target: by.clone(),
                    mref: ref_id.clone(),
                    object: object.clone().into(),
                    reason: OffHeapTerm::detach(&noproc),
                };
                if owner.try_route_cross_sched(down) {
                    continue;
                }
                let should_wake = owner
                    .with_resident_mut(&by, |process| {
                        // See `Process::settle_io_reply_on_down`: a trap-parked
                        // io_request caller resolves through its slot.
                        process.settle_io_reply_on_down(&ref_id);
                        process.push_signal(Signal::Down {
                            ref_id,
                            object,
                            reason: noproc,
                        });
                        process.wake_eligible() || process.status == ProcessStatus::TrapWaiting
                    })
                    .unwrap_or(false);
                if should_wake {
                    owner.queue_wakeup(by);
                }
            }
            Signal::Demonitor { .. } => {}
            _ => unreachable!("relationship filter admitted another signal"),
        }
    }
}

/// Release one suspend `suspender` holds over `target`, resuming the target
/// when that was its last hold.
///
/// OTP: `erts_proc_exit_handle_monitor` (origin `ERTS_MON_TYPE_SUSPEND` arm).
pub(crate) fn release_suspend_of(owner: &mut impl ResidentOwner, suspender: &Pid, target: &Pid) {
    let resumed = owner.with_resident_mut(target, |tproc| {
        if tproc
            .rare_opt_mut()
            .is_some_and(|r| r.suspenders.remove(suspender).is_some())
            && !tproc.has_suspend_hold()
            && tproc.status == ProcessStatus::Suspended
        {
            tproc.status = ProcessStatus::Runnable;
            return true;
        }
        false
    });
    if resumed == Some(true) {
        owner.queue_wakeup(target.clone());
    }
}

/// Drop every suspend `suspender` holds over a co-resident target.
pub(crate) fn release_suspends_by(owner: &mut impl ResidentOwner, suspender: &Pid) {
    let Some(targets) = owner.with_resident_mut(suspender, |proc| {
        proc.rare_mut().suspending.drain().collect::<Vec<Pid>>()
    }) else {
        return;
    };
    for target in targets {
        release_suspend_of(owner, suspender, &target);
    }
}

/// Drop every suspend `suspender` holds over a sibling-owned target.
pub(crate) fn release_remote_suspends_by(owner: &mut impl ResidentOwner, suspender: &Pid) {
    let Some(targets) = owner.with_resident_mut(suspender, |proc| {
        proc.rare_mut()
            .suspending_remote
            .drain()
            .collect::<Vec<Pid>>()
    }) else {
        return;
    };
    for target in targets {
        // Co-resident under the current placement: release it against this
        // owner (the sibling route no longer applies).
        if owner.resident_pid(&target).is_some() && owner.home_is_local(&target) {
            release_suspend_of(owner, suspender, &target);
            continue;
        }
        // Still sibling-owned: route the release to the target's owning
        // scheduler, which applies it under its own authority at its next
        // slot. If routing fails (target raced away entirely) the target is
        // already gone -- nothing to release.
        let Some(home) = owner.state().coordination_owner_home(&target) else {
            continue;
        };
        owner.state().route_control_to_home(
            home,
            CrossSchedSignal::ReleaseSuspend {
                target,
                suspender: suspender.clone(),
            },
        );
    }
}

/// Hand a BEAM runner abandoned by an exiting fiber to the scheduler.
///
/// The owner discovers the ownership while it still holds the fiber's park
/// state, but only the scheduler owns apply-result routes and can kill the
/// runner.
pub(crate) fn queue_fiber_apply_cancel(owner: &mut impl ResidentOwner, pid: &Pid) {
    let runner = owner
        .with_resident(pid, |process| match process.fiber_park()? {
            FiberPark::ResolverPending { runner } | FiberPark::EvalPending { runner, .. } => {
                runner.clone()
            }
            _ => None,
        })
        .flatten();
    if let Some(runner) = runner {
        owner.queue_fiber_apply_cancel(runner);
    }
}

/// Drop the exiting sender from every dist port that still parks it.
///
/// The dying process's forward [`crate::Process::dist_busy_ports`] set names
/// the ports whose reverse index still references it, so each is dropped, and
/// any port whose set thereby empties is removed. A dead sender must not
/// linger in a port's parked set (a later `resume_dist_port` would iterate a
/// dangling pid).
pub(crate) fn release_dist_parks_of(owner: &mut impl ResidentOwner, sender: &Pid) {
    let ports: Vec<DreamPort> = owner
        .with_resident(sender, |proc| {
            proc.rare_opt()
                .map_or(Vec::new(), |r| r.dist_busy_ports.iter().cloned().collect())
        })
        .unwrap_or_default();
    if ports.is_empty() {
        return;
    }
    let state = owner.state_mut();
    for port in ports {
        if let Some(set) = state.dist_port_suspends.get_mut(&port) {
            set.remove(sender);
            if set.is_empty() {
                state.dist_port_suspends.remove(&port);
            }
        }
    }
}

/// Answer every introspection request parked on the exiting process.
///
/// OTP reports a dead target as `undefined` for `process_info/2`. The purge
/// frame scan is a separate boolean protocol: a process whose exit is being
/// completed cannot retain a live old-code frame, so its result is `false`.
/// Route through the same local-cell/cross-scheduler reply seam as an
/// ordinary served request so every accepted variant completes exactly once.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn resolve_pending_introspect_on_exit(owner: &mut impl ResidentOwner, pid: &Pid) {
    let pending = owner
        .with_resident_mut(pid, Process::drain_pending_introspect)
        .unwrap_or_default();
    for request in pending {
        let result = match request.items {
            dreamvm_resources::cross_sched::IntrospectItems::CheckProcessCode(_) => {
                Term::atom(erly_symbols::Atom::known("false"))
            }
            _ => Term::atom(erly_symbols::Atom::known("undefined")),
        };
        owner.route_or_deliver_introspect_reply(
            &request.requester,
            &request.req_ref,
            result,
            &request.reply,
        );
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
mod tests {
    use super::*;
    use crate::inbox::InboxProducer;
    use dreamvm_atom_table::AtomTable;
    use dreamvm_term::Term;
    use erly_symbols::{Atom, Pid as ErlPid, Ref as ErlRef};

    struct PanicOnDropFuture {
        directory: Arc<PidDirectory>,
        live_set: SharedLiveSet,
        pid: Pid,
        producer: Arc<InboxProducer>,
        observed_closing: Arc<std::sync::atomic::AtomicBool>,
    }

    impl std::future::Future for PanicOnDropFuture {
        type Output = Result<Term, dreamvm_error::Exception>;

        fn poll(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Self::Output> {
            std::task::Poll::Pending
        }
    }

    impl Drop for PanicOnDropFuture {
        fn drop(&mut self) {
            assert_eq!(
                self.live_set.closing_source_phase(&self.pid),
                Some(PublicationPhase::Active),
                "resident cleanup observes the exact Active-to-Closing phase"
            );
            assert!(
                !self.live_set.contains(&self.pid),
                "closing removes live visibility before resident cleanup"
            );
            assert!(
                self.live_set.directory_entry_exists(&self.pid),
                "the exact key cannot be reclaimed during resident cleanup"
            );
            assert!(
                self.directory.admitted_count() > 0,
                "+P remains charged while this resident destructor runs"
            );
            assert!(
                self.producer.reserve_nif_send().is_none(),
                "producer admission closes before resident cleanup"
            );
            self.observed_closing
                .store(true, std::sync::atomic::Ordering::Release);
            panic!("injected process-owned destructor panic");
        }
    }

    fn panic_on_drop_trap(
        table: &ProcessTable,
        pid: &Pid,
        observed_closing: Arc<std::sync::atomic::AtomicBool>,
    ) -> TrapFuture {
        Box::pin(PanicOnDropFuture {
            directory: table.pid_directory_handle(),
            live_set: table.live_set_handle(),
            pid: pid.clone(),
            producer: table.get(pid).unwrap().inbox.producer(),
            observed_closing,
        })
    }

    fn table() -> ProcessTable {
        ProcessTable::new(Arc::new(AtomTable::default()))
    }

    fn process_state() -> ProcessState {
        ProcessState::new_with_runtime_limits(
            Arc::new(AtomTable::default()),
            Arc::new(SpawnDefaultsStore::new()),
            Arc::new(PendingWorkDefaultsStore::new()),
            crate::ProcessLimit::new(64).expect("the fixture process limit is valid"),
        )
    }

    fn sibling_table(owner: &ProcessTable, atoms: Arc<AtomTable>) -> ProcessTable {
        ProcessTable::with_pid_directory_in_domain(
            owner.pid_directory_handle(),
            atoms,
            owner.identity_domain().clone(),
        )
    }

    fn publish_nonresident(table: &ProcessTable, pid: &Pid) {
        table
            .live_set_handle()
            .prepare_publication(pid, None, PublicationPhase::Active)
            .expect("test PID publication")
            .publish();
    }

    fn seed_initial_test_route(
        table: &ProcessTable,
        pid: &Pid,
        home: usize,
        producer: Arc<InboxProducer>,
    ) {
        let directory = table.pid_directory_handle();
        let generation = directory
            .directory_generation(pid)
            .expect("a test route requires a live directory generation");
        directory
            .prepare_initial_route(pid, generation, home, producer)
            .expect("the test route is seeded once for the exact generation")
            .publish();
    }

    fn install_test_routed_lanes(
        table: &mut ProcessTable,
        homes: usize,
    ) -> Vec<dreamvm_resources::cross_sched::Receiver<crate::RoutedPidSignal>> {
        use dreamvm_resources::cross_sched::Channel;

        if table.cross_sched.is_none() {
            let raw_senders = (0..homes)
                .map(|_| Channel::<CrossSchedSignal>::new().0)
                .collect();
            table.install_cross_sched_outbox(0, raw_senders, Box::new(|_| 0));
        }
        let pairs: Vec<_> = (0..homes)
            .map(|_| Channel::<crate::RoutedPidSignal>::new())
            .collect();
        let senders = pairs.iter().map(|(sender, _)| sender.clone()).collect();
        let receivers = pairs.into_iter().map(|(_, receiver)| receiver).collect();
        table.install_routed_cross_sched_outbox(senders, Box::new(|_| None));
        receivers
    }

    /// The table-global distribution queue is not owned by any one process
    /// heap. A queued sequential-trace label must therefore detach when the
    /// send is parked, before the sender reaches its slot-boundary GC.
    #[cfg(feature = "unsafe-arena")]
    #[test]
    #[allow(unsafe_code)]
    fn pending_dist_send_trace_label_is_heap_independent() {
        let mut source_heap = dreamvm_gc::ProcessHeap::new();
        let _installed = unsafe { source_heap.install_arena() };
        let label = Term::cons(Term::int(7), Term::nil());
        assert!(label.first_arena_resident().is_some());

        let domain = VmIdentityDomain::new();
        let from = domain.mint_pid(1, 0).expect("valid local pid");
        let remote = Pid::external(ErlPid::new(
            "peer@host".parse().expect("valid peer atom"),
            2,
            0,
            1,
        ));
        let send = PendingDistSend::new(
            DistSendTarget::Pid(remote),
            from,
            dreamvm_term::OffHeapTerm::detach(&Term::int(9)),
            Some(SeqTraceToken {
                label,
                ..SeqTraceToken::default()
            }),
        );
        send.trace_token()
            .expect("trace token retained")
            .label
            .debug_assert_off_heap("pending distribution send trace label");
    }

    /// A late distributed-spawn reply can retain the requester's exit reason
    /// after that requester and its process heap are gone. The queued link
    /// action therefore owns a detached graph rather than a GC root borrowed
    /// from the dead requester.
    #[cfg(feature = "unsafe-arena")]
    #[test]
    #[allow(unsafe_code)]
    fn pending_dist_spawn_link_exit_reason_outlives_its_source_heap() {
        let reason = {
            let mut source_heap = dreamvm_gc::ProcessHeap::new();
            let installed = unsafe { source_heap.install_arena() };
            let source = Term::cons(Term::int(17), Term::nil());
            assert!(source.first_arena_resident().is_some());

            let reason = dreamvm_term::OffHeapTerm::detach(&source);
            drop(installed);
            drop(source_heap);
            reason
        };

        reason.debug_assert_off_heap("pending distributed-spawn link exit reason");
        assert_eq!(
            reason.as_term(),
            &Term::cons(Term::int(17), Term::nil()),
            "detaching preserves the exact BEAM reason after source teardown"
        );
    }

    /// A contained panic that unwound while holding the node-global name or
    /// alias registry must not make either unusable for every later caller.
    ///
    /// Both registries are shared by every scheduler's process table, so the
    /// next acquisition after a poisoning panic is a sibling scheduler thread
    /// outside any `catch_unwind`. Their critical sections are plain map
    /// operations, so poison carries no information; see the "Mutex poisoning"
    /// section of `docs/stewardship/resilience.md`.
    #[test]
    fn poisoned_node_global_registries_still_serve_exit_and_snapshot() {
        let mut t = table();
        let pid = t.spawn(SpawnOpts::default());
        let name = t
            .atom_table
            .intern("poison_probe")
            .expect("atom table capacity");
        assert!(t.register_name(name.clone(), pid.clone()).is_ok());

        for lock in [
            Arc::clone(&t.name_registry) as Arc<dyn std::any::Any + Send + Sync>,
            Arc::clone(&t.alias_table) as Arc<dyn std::any::Any + Send + Sync>,
        ] {
            let panicked = std::thread::spawn(move || {
                if let Some(names) =
                    lock.downcast_ref::<RwLock<crate::name_registry::NameRegistry>>()
                {
                    let _guard = names.write().unwrap();
                    panic!("contained panic while holding the name registry");
                }
                let aliases = lock
                    .downcast_ref::<RwLock<crate::alias_registry::AliasRegistry>>()
                    .expect("one of the two node-global registries");
                let _guard = aliases.write().unwrap();
                panic!("contained panic while holding the alias registry");
            })
            .join();
            assert!(panicked.is_err(), "the helper thread must have panicked");
        }

        // Both registries still answer: the snapshot reads names, and exit
        // unregisters the name and sweeps the dying pid's aliases.
        assert_eq!(
            t.process_snapshot()
                .iter()
                .filter(|p| p.registered_name.as_deref() == Some("poison_probe"))
                .count(),
            1
        );
        t.exit_process(&pid, ExitReason::Normal);
        assert!(t.whereis_name(&name).is_none());
    }

    fn off(term: Term) -> dreamvm_term::OffHeapTerm {
        dreamvm_term::OffHeapTerm::detach(&term)
    }

    fn nif_send(table: &mut ProcessTable, caller: &Pid, target: &Pid, msg: &Term) -> bool {
        let Some(prepared) = table.prepare_nif_send(caller, target) else {
            return false;
        };
        table.commit_nif_send(prepared, msg);
        true
    }

    fn pending_remote_call(table: &ProcessTable, n: u32) -> PendingOffVmRemoteChannelMonitor {
        let peer = "peer@host".parse::<Atom>().expect("valid atom");
        PendingOffVmRemoteChannelMonitor {
            ref_: table
                .identity_domain()
                .mint_ref([n, 0, 0])
                .expect("valid local channel-monitor ref"),
            wire_watcher: table
                .identity_domain()
                .mint_pid(0, n)
                .expect("valid local channel watcher"),
            target: OffVmRemoteChannelTarget::Pid(Pid::external(ErlPid::new(peer, n, 0, 0))),
            action: OffVmRemoteAction::Call(off(Term::from(n as i64))),
        }
    }

    /// EEP-76 residual (dist priority alias, receiver side): the apply path for
    /// an inbound `DOP_ALTACT_SIG_SEND` priority alias message delivers with
    /// priority ONLY when the resolved alias is an active priority alias
    /// (`erlang:alias([priority])`) -- OTP's `prio & ERTS_ML_FLG_PRIO_ALIAS`
    /// receiver-side gate. A priority send to an ORDINARY alias is ordinary.
    #[test]
    fn deliver_external_user_prio_honours_priority_only_for_a_priority_alias() {
        // -- Priority alias: the message jumps ahead of a queued ordinary one.
        let mut t = table();
        let owner = t.spawn(SpawnOpts::default());
        let prio_alias = t
            .identity_domain()
            .mint_ref([1, 0, 0])
            .expect("valid local priority alias");
        t.insert_priority_alias(prio_alias.clone(), owner.clone());
        assert!(t.send(&owner, Term::from(1i64)), "seed an ordinary message");

        // Mirror the apply-site gate: is_prio = wire_prio && is_priority_alias.
        let wire_prio = true;
        let is_prio = wire_prio && t.is_priority_alias(&prio_alias);
        assert!(is_prio, "an active priority alias passes the gate");
        let resolved = t.resolve_alias(&prio_alias).expect("alias resolves");
        assert!(t.deliver_external_user_prio(&resolved, Term::from(99i64), None, is_prio));
        assert_eq!(
            t.get(&owner).expect("owner").inbox.peek_all(),
            vec![Term::from(99i64), Term::from(1i64)],
            "a priority alias-send lands ahead of the queued ordinary message"
        );

        // -- Ordinary alias: the wire PRIO flag is gated OFF -> tail append.
        let mut t = table();
        let owner = t.spawn(SpawnOpts::default());
        let plain_alias = t
            .identity_domain()
            .mint_ref([2, 0, 0])
            .expect("valid local alias");
        t.insert_alias(plain_alias.clone(), owner.clone());
        assert!(t.send(&owner, Term::from(1i64)), "seed an ordinary message");

        let wire_prio = true;
        let is_prio = wire_prio && t.is_priority_alias(&plain_alias);
        assert!(!is_prio, "an ordinary alias fails the priority gate");
        let resolved = t.resolve_alias(&plain_alias).expect("alias resolves");
        assert!(t.deliver_external_user_prio(&resolved, Term::from(99i64), None, is_prio));
        assert_eq!(
            t.get(&owner).expect("owner").inbox.peek_all(),
            vec![Term::from(1i64), Term::from(99i64)],
            "a priority send to an ordinary alias is an ordinary tail append"
        );
    }

    #[test]
    fn port_badsig_to_another_owner_stays_typed_and_does_not_arm_sender_drain() {
        let mut t = table();
        let sender = t.spawn(SpawnOpts::default());
        let owner = t.spawn(SpawnOpts::default());
        let port = t
            .identity_domain()
            .mint_port(77)
            .expect("valid local test port");

        t.deliver_port_badsig(&port, &owner, &sender);

        assert!(
            !t.pending_self_signal_drain,
            "a different sender must not drain its own signal queue"
        );
        match t.get_mut(&owner).and_then(Process::next_signal) {
            Some(Signal::PortExit { from, reason }) => {
                assert_eq!(from, port);
                assert!(matches!(reason, ExitReason::Abnormal(term)
                        if matches!(term.view(), ReprView::Atom(atom)
                            if atom.atom().as_str() == "badsig")));
            }
            other => panic!("owner must receive a typed port exit, got {other:?}"),
        }
    }

    /// Drain one queued `Signal::Exit` from `pid` and apply it via
    /// `deliver_exit_signal`, returning `true` if the process died.
    ///
    /// Mirrors what the interpreter's `LoopRec` signal-drain does: it reads
    /// the receiver's *current* `trap_exit` flag and decides kill-vs-message.
    /// Tests use this to verify the async link-exit contract (`exit_process`
    /// enqueues; the receiver decides at drain time -- A.15).
    fn drain_one_exit(t: &mut ProcessTable, pid: &Pid) -> bool {
        let sig = t.get_mut(pid).and_then(|p| p.next_signal());
        let (from, reason, link_exit, normal_kills) = match sig {
            Some(Signal::Exit {
                from,
                reason,
                link_exit,
                normal_kills,
                trace_token: _,
                priority: _,
            }) => (from, reason, link_exit, normal_kills),
            other => panic!("expected a queued Exit signal, got {other:?}"),
        };
        let at = Arc::clone(&t.atom_table);
        let proc = t.get_mut(pid).expect("process must still be present");
        SignalDispatch::deliver_exit_signal(proc, &from, reason, link_exit, normal_kills, &at)
    }

    // -----------------------------------------------------------------------
    // Spawn
    // -----------------------------------------------------------------------

    #[test]
    fn spawn_creates_runnable_process() {
        let mut t = table();
        let pid = t.spawn(SpawnOpts::default());
        let proc = t.get(&pid).expect("process must be in table");
        assert_eq!(proc.status, ProcessStatus::Runnable);
    }

    #[test]
    fn private_reservation_cannot_publish_into_a_sibling_table() {
        let atoms = Arc::new(AtomTable::default());
        let mut owner = ProcessTable::new(Arc::clone(&atoms));
        let mut sibling = sibling_table(&owner, atoms);
        owner.set_max_processes(1);
        let directory = owner.pid_directory_handle();
        let reserved = owner
            .reserve_direct_process(SpawnOpts::default())
            .expect("the owner reserves its only process slot");
        let pid = reserved.pid().clone();
        assert_eq!(directory.admitted_count(), 1);

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            reserved.publish(&mut sibling);
        }));

        assert!(result.is_err(), "sibling seating must fail before insert");
        assert!(!owner.contains(&pid));
        assert!(!sibling.contains(&pid));
        assert!(!owner.live_set_handle().directory_entry_exists(&pid));
        assert_eq!(
            directory.admitted_count(),
            0,
            "failed cross-table seating returns the exact private admission"
        );
        let replacement = owner
            .reserve_direct_process(SpawnOpts::default())
            .expect("the failed seat conserves owner admission capacity");
        drop(replacement);
        assert_eq!(directory.admitted_count(), 0);
    }

    #[test]
    fn standalone_table_reservation_rejects_runtime_extraction() {
        let mut table = table();
        table.set_max_processes(1);
        let directory = table.pid_directory_handle();
        let reserved = table
            .reserve_direct_process(SpawnOpts::default())
            .expect("the standalone table reserves one private process");
        let pid = reserved.pid().clone();

        assert!(reserved.into_runtime_admission().is_err());
        assert!(!table.contains(&pid));
        assert!(!table.live_set_handle().directory_entry_exists(&pid));
        assert_eq!(directory.admitted_count(), 0);
        assert!(
            table.reserve_direct_process(SpawnOpts::default()).is_ok(),
            "rejected runtime extraction restores standalone admission"
        );
    }

    #[test]
    fn private_boot_driver_preparation_publishes_exact_process_fields() {
        let mut table = table();
        let group_leader = table.spawn(SpawnOpts::default());
        let erlang = table.atom_table.intern("erlang").expect("intern erlang");
        let apply = table.atom_table.intern("apply").expect("intern apply");
        let mut reserved = table
            .reserve_direct_process(SpawnOpts::default())
            .expect("reserve boot driver");
        let pid = reserved.pid().clone();

        reserved.prepare_boot_driver(
            Some((erlang.clone(), apply.clone())),
            Some(group_leader.clone()),
        );
        assert!(
            table.get(&pid).is_none(),
            "prepared boot state remains private until publication"
        );

        let published = reserved.publish(&mut table);
        assert_eq!(published, pid);
        let process = table.get(&pid).expect("published boot driver");
        assert_eq!(process.initial_call, Some((erlang, apply, 2)));
        assert_eq!(process.group_leader, Some(group_leader));

        let mut fallback = table
            .reserve_direct_process(SpawnOpts::default())
            .expect("reserve fallback boot driver");
        let fallback_pid = fallback.pid().clone();
        fallback.prepare_boot_driver(None, None);
        fallback.publish(&mut table);
        let fallback = table
            .get(&fallback_pid)
            .expect("published fallback boot driver");
        assert_eq!(fallback.initial_call, None);
        assert_eq!(fallback.group_leader, None);
    }

    // -- decoupled-delivery directory population (ADR 0022) ------------------

    #[test]
    fn inbox_directory_tracks_live_processes_and_routes_to_them() {
        use dreamvm_resources::cross_sched::Channel;
        let mut t = table();
        // The directory rides with an outbox (installed together at N>1); the
        // outbox home is what spawn publishes as each process's directory home.
        let (tx, _rx) = Channel::<CrossSchedSignal>::new();
        t.install_cross_sched_outbox(0, vec![tx], Box::new(|_| 0));
        let dir = t.pid_directory_handle().enable_inbox_routes();
        t.install_inbox_directory(Arc::clone(&dir));

        // Spawn publishes the resident process's producer into the directory.
        let pid = t.spawn(SpawnOpts::default());
        assert_eq!(dir.len(), 1, "spawn publishes one producer");
        let (dir_home, dir_producer) = dir.get(&pid).expect("directory has the entry");
        assert_eq!(
            dir_home, 0,
            "the entry carries the spawning scheduler's home"
        );
        // The directory's handle IS the resident process's own producer.
        let live_producer = t.get(&pid).expect("resident").inbox.producer();
        assert!(
            Arc::ptr_eq(&dir_producer, &live_producer),
            "directory points at the resident process's own producer"
        );
        // End-to-end: staging through the directory handle reaches the live
        // inbox after the consumer ingests -- the whole point of the directory.
        dir_producer.stage_message(Term::int(42), None);
        t.get_mut(&pid).expect("resident").inbox.ingest();
        assert_eq!(t.get(&pid).expect("resident").inbox.message_len(), 1);

        // Exit scrubs the entry, in the same path that removes the Process.
        let pinned_route = t
            .pid_directory_handle()
            .resolve_route(&pid)
            .expect("the exact route pins its generation");
        t.exit_process(&pid, ExitReason::Normal);
        assert!(dir.is_empty(), "exit scrubs the producer");
        assert!(dir.get(&pid).is_none());
        assert!(t.get(&pid).is_none(), "resident cleanup precedes Dead");
        assert!(
            t.live_set_handle().directory_entry_exists(&pid),
            "the old route pin retains only a Dead tombstone"
        );
        assert!(Arc::ptr_eq(pinned_route.producer(), &live_producer));
        drop(pinned_route);
        assert!(!t.live_set_handle().directory_entry_exists(&pid));
    }

    #[test]
    fn sibling_retained_route_rejects_late_delivery_after_table_teardown() {
        use dreamvm_resources::cross_sched::Channel;

        let atoms = Arc::new(AtomTable::default());
        let mut owner = ProcessTable::new(Arc::clone(&atoms));
        let mut sibling = sibling_table(&owner, atoms);
        owner.set_max_processes(1);
        let (owner_tx, _owner_rx) = Channel::<CrossSchedSignal>::new();
        let (sibling_tx, _sibling_rx) = Channel::<CrossSchedSignal>::new();
        owner.install_cross_sched_outbox(
            0,
            vec![owner_tx.clone(), sibling_tx.clone()],
            Box::new(|_| 0),
        );
        sibling.install_cross_sched_outbox(1, vec![owner_tx, sibling_tx], Box::new(|_| 1));
        let pid_directory = owner.pid_directory_handle();
        let directory = pid_directory.enable_inbox_routes();
        owner.install_inbox_directory(Arc::clone(&directory));
        sibling.install_inbox_directory(Arc::clone(&directory));
        let pid = owner.try_spawn(SpawnOpts::default()).unwrap();
        let retained = sibling
            .pid_directory_handle()
            .resolve_route(&pid)
            .expect("the sibling pins the exact arrival cell");

        drop(owner);

        assert!(!retained.producer().try_stage_message_token(
            Term::int(17),
            MsgToken::Undefined,
            false,
        ));
        assert!(retained.producer().reserve_nif_send().is_none());
        assert!(sibling.live_set_handle().directory_entry_exists(&pid));
        assert_eq!(
            pid_directory.resolve_route(&pid).unwrap_err(),
            PidMigrationError::NotLive
        );
        drop(retained);
        assert!(!sibling.live_set_handle().directory_entry_exists(&pid));
    }

    #[test]
    fn route_exhaustion_drain_releases_pid_shard_for_prepared_nif_trace() {
        use dreamvm_resources::cross_sched::Channel;

        let atoms = Arc::new(AtomTable::default());
        let mut owner = ProcessTable::new(Arc::clone(&atoms));
        let mut sibling = sibling_table(&owner, atoms);
        owner.set_max_processes(2);
        let (owner_tx, _owner_rx) = Channel::<CrossSchedSignal>::new();
        let (sibling_tx, _sibling_rx) = Channel::<CrossSchedSignal>::new();
        owner.install_cross_sched_outbox(
            0,
            vec![owner_tx.clone(), sibling_tx.clone()],
            Box::new(|_| 0),
        );
        sibling.install_cross_sched_outbox(1, vec![owner_tx, sibling_tx], Box::new(|_| 1));
        let directory = owner.pid_directory_handle();
        let inbox_directory = directory.enable_inbox_routes();
        owner.install_inbox_directory(Arc::clone(&inbox_directory));
        sibling.install_inbox_directory(inbox_directory);
        let _routed_inboxes = install_test_routed_lanes(&mut sibling, 2);
        let target = owner.try_spawn(SpawnOpts::default()).unwrap();
        let caller = sibling.try_spawn(SpawnOpts::default()).unwrap();
        let prepared = sibling
            .prepare_nif_send(&caller, &target)
            .expect("the sibling NIF send retains producer admission");
        owner
            .live_set_handle()
            .set_route_epoch(&target, crate::live_set::RouteEpoch::MAX);
        let route = directory
            .resolve_route(&target)
            .expect("the terminal route remains visible before movement");
        let (probe_tx, probe_rx) = std::sync::mpsc::channel();
        let probe_directory = Arc::clone(&directory);
        let probe_target = target.clone();
        owner
            .live_set_handle()
            .set_before_producer_seal_probe(move || {
                let shard_was_reentrant = matches!(
                    probe_directory.resolve_route(&probe_target),
                    Err(PidMigrationError::NotLive)
                );
                let _ = probe_tx.send(shard_was_reentrant);
            });
        let close_directory = Arc::clone(&directory);
        let close_thread = std::thread::spawn(move || close_directory.begin_migration(route, 1));

        let shard_was_reentrant = probe_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("producer sealing must not retain the PID shard");
        assert!(
            shard_was_reentrant,
            "the admitted trace re-resolution observes fail-closed Closing"
        );
        drop(prepared);
        assert_eq!(
            close_thread.join().unwrap().unwrap_err(),
            PidMigrationError::RouteEpochExhausted
        );
    }

    #[test]
    fn abandoned_route_precursor_cannot_kill_a_live_resident_or_release_admission() {
        use dreamvm_resources::cross_sched::Channel;

        let mut owner = table();
        owner.set_max_processes(1);
        let (tx, _rx) = Channel::<CrossSchedSignal>::new();
        owner.install_cross_sched_outbox(0, vec![tx], Box::new(|_| 0));
        let pid_directory = owner.pid_directory_handle();
        let directory = pid_directory.enable_inbox_routes();
        owner.install_inbox_directory(Arc::clone(&directory));
        let pid = owner.try_spawn(SpawnOpts::default()).unwrap();
        let movement = pid_directory
            .begin_migration(pid_directory.resolve_route(&pid).unwrap(), 1)
            .expect("the process-private precursor begins");

        std::thread::spawn(move || drop(movement)).join().unwrap();

        assert!(owner.get(&pid).is_some());
        assert_eq!(
            pid_directory.resolve_route(&pid).unwrap().state(),
            ResolvedPidRouteState::Active { home: 0 }
        );
        assert_eq!(
            owner.try_spawn(SpawnOpts::default()),
            Err(SpawnLimitError),
            "the live resident retains its only +P slot"
        );
        owner.exit_process(&pid, ExitReason::Normal);
    }

    #[test]
    fn moving_route_has_no_coordination_owner_or_static_fallback() {
        use dreamvm_resources::cross_sched::Channel;

        let atoms = Arc::new(AtomTable::default());
        let mut owner = ProcessTable::new(Arc::clone(&atoms));
        let mut sibling = sibling_table(&owner, atoms);
        let (owner_tx, owner_rx) = Channel::<CrossSchedSignal>::new();
        let (sibling_tx, sibling_rx) = Channel::<CrossSchedSignal>::new();
        owner.install_cross_sched_outbox(
            0,
            vec![owner_tx.clone(), sibling_tx.clone()],
            Box::new(|_| 0),
        );
        sibling.install_cross_sched_outbox(1, vec![owner_tx, sibling_tx], Box::new(|_| 0));
        let pid_directory = owner.pid_directory_handle();
        let inbox_directory = pid_directory.enable_inbox_routes();
        owner.install_inbox_directory(Arc::clone(&inbox_directory));
        sibling.install_inbox_directory(inbox_directory);
        let target = owner.try_spawn(SpawnOpts::default()).unwrap();
        let movement = pid_directory
            .begin_migration(pid_directory.resolve_route(&target).unwrap(), 1)
            .expect("the inactive movement precursor begins");

        assert_eq!(sibling.coordination_owner_home(&target), None);
        assert!(!sibling.home_is_local(&target));
        assert!(
            sibling.try_route_cross_sched(CrossSchedSignal::Wake {
                target: target.clone(),
            }),
            "raw coordination consumes an unresolved Moving target"
        );
        assert!(
            owner_rx.drain().is_empty() && sibling_rx.drain().is_empty(),
            "Moving cannot route through the static/base placement fallback"
        );

        drop(movement);
        assert_eq!(
            sibling.coordination_owner_home(&target),
            Some(0),
            "restoration exposes the exact Active owner again"
        );
        owner.exit_process(&target, ExitReason::Normal);
    }

    #[test]
    fn live_pid_without_route_has_no_coordination_static_fallback() {
        use dreamvm_resources::cross_sched::Channel;

        let atoms = Arc::new(AtomTable::default());
        let mut owner = ProcessTable::new(Arc::clone(&atoms));
        let mut sibling = sibling_table(&owner, atoms);
        let target = owner.try_spawn(SpawnOpts::default()).unwrap();
        let (owner_tx, _owner_rx) = Channel::<CrossSchedSignal>::new();
        let (sibling_tx, _sibling_rx) = Channel::<CrossSchedSignal>::new();
        owner.install_cross_sched_outbox(
            0,
            vec![owner_tx.clone(), sibling_tx.clone()],
            Box::new(|_| 0),
        );
        sibling.install_cross_sched_outbox(1, vec![owner_tx, sibling_tx], Box::new(|_| 0));
        let inbox_directory = owner.pid_directory_handle().enable_inbox_routes();
        owner.install_inbox_directory(Arc::clone(&inbox_directory));
        sibling.install_inbox_directory(inbox_directory);

        assert_eq!(
            sibling.coordination_owner_home(&target),
            None,
            "a live generation missing its route must fail closed"
        );
        assert!(!sibling.home_is_local(&target));

        owner.exit_process(&target, ExitReason::Normal);
    }

    #[test]
    fn failed_publication_reservation_leaves_no_process_or_route() {
        use dreamvm_resources::cross_sched::Channel;

        let mut table = table();
        table.set_max_processes(1);
        let (tx, _rx) = Channel::<CrossSchedSignal>::new();
        table.install_cross_sched_outbox(0, vec![tx], Box::new(|_| 0));
        let directory = table.pid_directory_handle().enable_inbox_routes();
        table.install_inbox_directory(Arc::clone(&directory));
        table.live_set_handle().fail_next_publication_reservation();

        assert_eq!(table.try_spawn(SpawnOpts::default()), Err(SpawnLimitError));
        assert_eq!(table.len(), 0);
        assert!(table.live_set_handle().is_empty());
        assert!(directory.is_empty());

        let pid = table
            .try_spawn(SpawnOpts::default())
            .expect("failed publication returns its admission slot");
        assert!(table.get(&pid).is_some());
        assert!(table.live_set_handle().contains(&pid));
        assert!(directory.get(&pid).is_some());
    }

    #[test]
    fn inbox_directory_not_installed_is_a_noop() {
        // +S 1: no directory installed; spawn/exit never touch it (no panic) and
        // the resident delivery path is unchanged.
        let mut t = table();
        let pid = t.spawn(SpawnOpts::default());
        assert_eq!(
            t.get(&pid).expect("resident").status,
            ProcessStatus::Runnable
        );
        t.exit_process(&pid, ExitReason::Normal);
        assert!(
            t.get(&pid).is_none(),
            "process removed normally without a directory"
        );
    }

    /// The current process arena remains stable across a process-table rehash.
    ///
    /// `cons_alloc` dereferences the `*mut Region` installed at context-in for
    /// every cons allocation in the running process's slot. That
    /// pointer comes from `ProcessHeap::young_region_ptr`, and `Process` lives
    /// by value, inline, in `ProcessTable.processes: HashMap<ErlPid, Process>`.
    /// A mid-slot `spawn` inserts into that `HashMap` synchronously
    /// (the spawn BIFs reach `processes.insert` inside the dispatch block), and
    /// an insert that crosses the load-factor threshold rehashes and *relocates
    /// every entry*, including the running `Process`.
    ///
    /// Storing the young `Region` inline would let a rehash
    /// dangle the installed pointer -- a use-after-move the very next
    /// `Term::cons` would hit. `ProcessHeap` instead boxes the
    /// `Region` (`Box<Region>` on `ProcessHeap`): the heap allocation is
    /// move-stable, so relocating the `Process` memcpies the `Box`'s pointer but
    /// leaves the boxed `Region` exactly where it was. This test checks that:
    /// capture a process's `young_region_ptr`, force the table to rehash by
    /// spawning enough siblings to cross the load factor, then assert the
    /// pointer is unchanged AND still derefs to the same (still-empty) region.
    ///
    /// Without the `Box` this fails (the address moves with the rehashed
    /// `Process`); with it, the boxed arena is genuinely slot-stable.
    #[cfg(feature = "unsafe-arena")]
    #[test]
    fn boxed_young_region_survives_table_rehash() {
        let mut t = table();

        // Spawn the process whose arena pointer we will pin.
        let pinned = t.spawn(SpawnOpts::default());
        let pinned_ptr = t
            .get_mut(&pinned)
            .expect("pinned process present")
            .heap
            .young_region_ptr();
        assert!(
            !pinned_ptr.is_null(),
            "a fresh boxed region has a real address"
        );

        // The table starts at capacity 0 (`HashMap::new`), so spawning a few
        // hundred siblings forces multiple rehashes -- the exact mid-slot
        // `processes.insert` that relocates the running `Process` inline. If the
        // arena were inline, `pinned`'s region would move with it.
        for _ in 0..512 {
            t.spawn(SpawnOpts::default());
        }

        // The pinned process moved in the bucket array (its inline fields have
        // new addresses), but the BOXED region did not: its heap allocation is
        // where it was minted.
        let after_ptr = t
            .get_mut(&pinned)
            .expect("pinned process still present after rehash")
            .heap
            .young_region_ptr();
        assert_eq!(
            pinned_ptr, after_ptr,
            "the boxed young Region's address must survive a ProcessTable rehash"
        );

        // Round-trip through the GC crate's typed dereference to prove the
        // address names a usable `Region`, not a dangling box.
        assert!(
            dreamvm_gc::region_is_empty_via_ptr(after_ptr),
            "the slot-stable pointer must deref to the live (empty) boxed region"
        );
    }

    /// An in-process host minting self-pids from the table's shared
    /// `Arc<PidGenerator>` must never collide with a table-spawned pid.
    ///
    /// This is the regression guard for the bug C6 fixes: before the field
    /// became `Arc<PidGenerator>`, the host's `DreamSubstrateTx` held a
    /// *separate* generator that started at the same counter state, so a
    /// host mint and a table spawn would issue identical `ErlPid`s. Sharing
    /// the one Arc means the atomic counter is single-source: interleaved
    /// mints from both faces are all distinct.
    #[test]
    fn host_minted_and_table_spawned_pids_never_collide() {
        use std::collections::HashSet;

        let mut t = table();
        // The host's view: the SAME generator the table spawns from.
        let host_gen = t.arc_pid_gen();
        assert!(
            Arc::ptr_eq(&host_gen, &t.arc_pid_gen()),
            "arc_pid_gen must hand out the table's own generator, not a clone of the value"
        );

        let mut seen: HashSet<(u32, u32)> = HashSet::new();
        // Interleave host mints (off-scheduler self-pid allocation) with table
        // spawns (on-scheduler process creation); every pid must be unique.
        for _ in 0..500 {
            let host_pid = host_gen.next();
            assert!(
                seen.insert((host_pid.id, host_pid.serial)),
                "host-minted pid {host_pid:?} collided"
            );
            let table_pid = t.spawn(SpawnOpts::default());
            assert!(
                seen.insert((table_pid.id(), table_pid.serial())),
                "table-spawned pid {table_pid:?} collided with a host-minted pid"
            );
        }
    }

    #[test]
    fn spawn_assigns_unique_pids() {
        let mut t = table();
        let p1 = t.spawn(SpawnOpts::default());
        let p2 = t.spawn(SpawnOpts::default());
        assert_ne!(p1, p2, "two spawns must produce distinct PIDs");
    }

    #[test]
    fn spawned_process_has_empty_mailbox() {
        let mut t = table();
        let pid = t.spawn(SpawnOpts::default());
        let proc = t.get(&pid).unwrap();
        assert!(proc.inbox.message_is_empty());
    }

    #[test]
    fn local_pid_user_fast_delivers_tokenless_user_send() {
        let mut t = table();
        let caller = t.spawn(SpawnOpts::default());
        let target = t.spawn(SpawnOpts::default());
        let exact_target = target.clone();

        let delivered =
            t.try_deliver_local_pid_user_fast(&caller, &exact_target, &Term::from(7i64));

        // A freshly-spawned target is `Runnable` (not parked in a receive), so the
        // fast lane delivers but does NOT preflip -- the drain owns eligibility.
        assert!(matches!(&delivered, FastSend::DeliveredPlain(p) if *p == target));
        let proc = t.get_mut(&target).expect("target remains live");
        assert_eq!(proc.inbox.peek_current(), Some(&Term::from(7i64)));
        assert_eq!(proc.consume_current_msg_token(), MsgToken::Nil);
    }

    #[test]
    fn local_pid_user_fast_preflips_a_waiting_receiver() {
        let mut t = table();
        let caller = t.spawn(SpawnOpts::default());
        let target = t.spawn(SpawnOpts::default());
        let exact_target = target.clone();
        // Park the target in a plain `receive`.
        t.get_mut(&target).expect("target live").status = ProcessStatus::Waiting;

        let delivered =
            t.try_deliver_local_pid_user_fast(&caller, &exact_target, &Term::from(7i64));

        // Delivered AND preflipped: status flipped to Runnable, priority read out.
        assert!(matches!(
            &delivered,
            FastSend::DeliveredPreflipped(p, prio)
                if *p == target && *prio == ProcessPriority::Normal
        ));
        let proc = t.get(&target).expect("target remains live");
        assert_eq!(
            proc.status,
            ProcessStatus::Runnable,
            "a preflipped receiver is Runnable before the drain runs"
        );
        assert_eq!(proc.inbox.peek_current(), Some(&Term::from(7i64)));
    }

    #[test]
    fn local_pid_user_fast_silent_drops_dead_local_pid() {
        let mut t = table();
        let caller = t.spawn(SpawnOpts::default());
        let target = t.spawn(SpawnOpts::default());
        t.exit_process(&target, ExitReason::Normal);
        let exact_target = target;

        let delivered =
            t.try_deliver_local_pid_user_fast(&caller, &exact_target, &Term::from(7i64));

        assert!(matches!(delivered, FastSend::DeadDrop));
    }

    #[test]
    fn local_pid_user_fast_defers_when_sender_has_seq_trace_token() {
        let mut t = table();
        let caller = t.spawn(SpawnOpts::default());
        let target = t.spawn(SpawnOpts::default());
        let exact_target = target.clone();
        t.get_mut(&caller)
            .expect("caller remains live")
            .flags
            .seq_trace_token = Some(SeqTraceToken::default());

        let delivered =
            t.try_deliver_local_pid_user_fast(&caller, &exact_target, &Term::from(7i64));

        assert!(matches!(delivered, FastSend::Fallback));
        assert!(
            t.get(&target)
                .expect("target remains live")
                .inbox
                .message_is_empty()
        );
    }

    #[test]
    fn local_pid_user_fast_defers_when_io_reply_waiter_is_present() {
        use std::sync::Mutex;

        let mut t = table();
        let caller = t.spawn(SpawnOpts::default());
        let target = t.spawn(SpawnOpts::default());
        let exact_target = target.clone();
        let waiter_ref = t
            .identity_domain()
            .mint_ref([99, 0, 0])
            .expect("valid local waiter ref");
        t.get_mut(&target)
            .expect("target remains live")
            .rare_mut()
            .io_reply_waiters
            .insert(waiter_ref, Arc::new(Mutex::new(None)));

        let delivered =
            t.try_deliver_local_pid_user_fast(&caller, &exact_target, &Term::from(7i64));

        assert!(matches!(delivered, FastSend::Fallback));
        assert!(
            t.get(&target)
                .expect("target remains live")
                .inbox
                .message_is_empty()
        );
    }

    #[test]
    fn spawned_process_has_empty_link_set() {
        let mut t = table();
        let pid = t.spawn(SpawnOpts::default());
        let proc = t.get(&pid).unwrap();
        assert!(proc.rare_opt().is_none_or(|r| r.links.is_empty()));
    }

    #[test]
    fn spawn_link_inherits_parents_group_leader() {
        // OTP `erl_create_process` sets `child->group_leader =
        // parent->group_leader`. A root process whose GL has never been
        // explicitly set inherits its own pid as its effective GL (via the
        // self-fallback in `group_leader/0`); a child of such a process
        // therefore inherits the parent's pid.
        let mut t = table();
        let root = t.spawn(SpawnOpts::default());
        let child = t.spawn_link(&root, SpawnOpts::default()).unwrap();
        let exact_root = root;

        let child_proc = t.get(&child).unwrap();
        assert_eq!(
            child_proc.group_leader.as_ref(),
            Some(&exact_root),
            "child must inherit parent's pid as GL when parent had none set"
        );
    }

    #[test]
    fn spawn_link_inherits_explicitly_set_group_leader() {
        let mut t = table();
        let endpoint = t.spawn(SpawnOpts::default());
        let mid = t.spawn(SpawnOpts::default());
        let exact_endpoint = endpoint.clone();
        // Endpoint sets itself as `mid`'s GL (e.g. Phoenix endpoint
        // overriding `group_leader/2`).
        t.get_mut(&mid).unwrap().group_leader = Some(exact_endpoint.clone());
        // Now a child of `mid` should inherit `endpoint`, not `mid`.
        let child = t.spawn_link(&mid, SpawnOpts::default()).unwrap();

        let child_proc = t.get(&child).unwrap();
        assert_eq!(
            child_proc.group_leader.as_ref(),
            Some(&exact_endpoint),
            "child must inherit the parent's GL field, not the parent's pid"
        );
    }

    #[test]
    fn spawn_inherits_parents_active_seq_trace_token() {
        // OTP `erl_create_process` copies the parent's active seq_trace token
        // into the child at spawn (bumping the parent's serial first). A child
        // of a token-carrying parent therefore runs under an inherited token
        // (same label); a child of a tokenless parent stays tokenless.
        let mut t = table();
        let parent = t.spawn(SpawnOpts::default());
        // Give the parent an active token with a distinctive label + serial.
        {
            let process = t.get_mut(&parent).unwrap();
            process.flags.seq_trace_token = Some(SeqTraceToken {
                label: Term::int(42),
                send: true,
                ..SeqTraceToken::default()
            });
            process.set_seq_trace_serial(5, 5);
        }

        let child = t.spawn_link(&parent, SpawnOpts::default()).unwrap();

        let child_tok = t
            .get(&child)
            .unwrap()
            .flags
            .seq_trace_token
            .as_ref()
            .expect("child must inherit the parent's active token");
        assert_eq!(child_tok.label, Term::int(42), "inherited label");
        assert!(child_tok.send, "inherited send flag");
        // The spawn bumps the parent's serial (`seq_trace_update_serial(parent)`)
        // and the child inherits the bumped value with the parent as sender.
        assert_eq!(child_tok.serial_curr, 6, "serial bumped at spawn");
        assert_eq!(
            child_tok.sender,
            Some(parent.clone()),
            "inherited token's From is the parent"
        );

        // The parent's own token also advanced (OTP mutates the parent).
        let parent_tok = t
            .get(&parent)
            .unwrap()
            .flags
            .seq_trace_token
            .as_ref()
            .unwrap();
        assert_eq!(parent_tok.serial_curr, 6, "parent serial advanced at spawn");
    }

    #[test]
    fn tokenless_parent_spawns_tokenless_child() {
        let mut t = table();
        let parent = t.spawn(SpawnOpts::default());
        let child = t.spawn_link(&parent, SpawnOpts::default()).unwrap();
        assert!(
            t.get(&child).unwrap().flags.seq_trace_token.is_none(),
            "a tokenless parent must leave the child tokenless"
        );
    }

    #[test]
    fn exit_signal_captures_dying_process_seq_trace_token() {
        // OTP `send_gen_exit_signal` -> `seq_trace_update_serial(c_p)`: a dying
        // process under an active token stamps that token (serial bumped, From =
        // itself) into its link-exit signal, so a trapping linked receiver
        // installs it. A tokenless dying process carries no token (`None` ->
        // MsgToken::Nil RESET on the receiver).
        let mut t = table();
        let parent = t.spawn(SpawnOpts::default());
        let child = t.spawn_link(&parent, SpawnOpts::default()).unwrap();
        // Arm the child with an active token.
        {
            let process = t.get_mut(&child).unwrap();
            process.flags.seq_trace_token = Some(SeqTraceToken {
                label: Term::int(77),
                send: true,
                ..SeqTraceToken::default()
            });
            process.set_seq_trace_serial(9, 9);
        }

        t.exit_process(
            &child,
            ExitReason::from(Term::atom_indexed(t.atom_table.intern("boom").unwrap())),
        );

        // The parent's queued link-exit signal must carry the child's token,
        // serial-bumped, with the child recorded as sender.
        let sig = t.get_mut(&parent).and_then(|p| p.next_signal());
        let tok = match sig {
            Some(Signal::Exit {
                trace_token,
                link_exit: true,
                ..
            }) => trace_token.expect("link-exit must carry the dying child's token"),
            other => panic!("expected a link Exit signal, got {other:?}"),
        };
        assert_eq!(tok.label, Term::int(77), "captured label");
        assert_eq!(tok.serial_curr, 10, "serial bumped at exit");
        assert_eq!(
            tok.sender,
            Some(child.clone()),
            "captured token's From is the dying child"
        );
    }

    #[test]
    fn tokenless_exit_carries_no_trace_token() {
        let mut t = table();
        let parent = t.spawn(SpawnOpts::default());
        let child = t.spawn_link(&parent, SpawnOpts::default()).unwrap();
        // Child has no token.
        t.exit_process(
            &child,
            ExitReason::from(Term::atom_indexed(t.atom_table.intern("boom").unwrap())),
        );
        let sig = t.get_mut(&parent).and_then(|p| p.next_signal());
        match sig {
            Some(Signal::Exit {
                trace_token,
                link_exit: true,
                ..
            }) => assert!(
                trace_token.is_none(),
                "a tokenless dying process must not attach a trace token"
            ),
            other => panic!("expected a link Exit signal, got {other:?}"),
        }
    }

    #[test]
    fn spawn_link_creates_bidirectional_link() {
        let mut t = table();
        let parent = t.spawn(SpawnOpts::default());
        let child = t.spawn_link(&parent, SpawnOpts::default()).unwrap();

        let parent_proc = t.get(&parent).unwrap();
        let child_proc = t.get(&child).unwrap();

        assert!(
            parent_proc
                .rare_opt()
                .is_some_and(|r| r.links.contains(&child)),
            "parent must link to child"
        );
        assert!(
            child_proc
                .rare_opt()
                .is_some_and(|r| r.links.contains(&parent)),
            "child must link to parent"
        );
    }

    #[test]
    fn spawn_link_child_crash_before_running_notifies_trapping_parent() {
        // A.13: spawn_link is atomic -- the link exists before the child can
        // run or exit. A child that crashes "immediately" (before getting a
        // scheduler slot) must still notify the parent, because the link was
        // recorded at PCB creation. Here we never run the child; we exit it
        // straight after spawn_link to model the fast-crash race.
        //
        // OTP: `spawn_link/1,3` establishes the link inside `create_process`
        // before the child is enqueued, closing the spawn-then-link race that
        // a two-step `spawn` + `link` would have.
        let mut t = table();
        let parent = t.spawn(SpawnOpts::default());
        // Parent traps exits so the abnormal child exit becomes a message.
        t.get_mut(&parent).unwrap().flags.trap_exit = true;

        let child = t
            .spawn_link(&parent, SpawnOpts::default())
            .expect("parent is alive, spawn_link must succeed");

        // The link must already be bidirectional, before the child ran.
        assert!(
            t.get(&child)
                .unwrap()
                .rare_opt()
                .is_some_and(|r| r.links.contains(&parent)),
            "child->parent link must exist at spawn time"
        );
        assert!(
            t.get(&parent)
                .unwrap()
                .rare_opt()
                .is_some_and(|r| r.links.contains(&child)),
            "parent->child link must exist at spawn time"
        );

        // Child crashes abnormally before ever running.
        t.exit_process(&child, ExitReason::Abnormal(Term::from(99i64)));

        // The exit is queued into the (trapping) parent; draining it converts
        // to a message rather than killing the parent.
        let died = drain_one_exit(&mut t, &parent);
        assert!(
            !died,
            "trapping parent must not die on the child's link exit"
        );
        let parent_proc = t.get(&parent).unwrap();
        assert_eq!(
            parent_proc.inbox.message_len(),
            1,
            "trapping parent must receive EXIT from fast-crashing linked child"
        );
        assert_eq!(
            parent_proc.status,
            ProcessStatus::Runnable,
            "trapping parent must stay alive"
        );
    }

    // -----------------------------------------------------------------------
    // Send
    // -----------------------------------------------------------------------

    #[test]
    fn send_enqueues_message() {
        let mut t = table();
        let pid = t.spawn(SpawnOpts::default());
        let ok = t.send(&pid, Term::from(42i64));
        assert!(ok);
        let proc = t.get(&pid).unwrap();
        assert_eq!(proc.inbox.message_len(), 1);
    }

    #[cfg(feature = "test-observability")]
    #[test]
    fn authority_observation_counts_physical_resident_map_probes() {
        let mut table = table();
        let pid = table.spawn(SpawnOpts::default());
        let _ = table.take_authority_observation();

        assert!(table.get(&pid).is_some());
        assert!(table.get_mut(&pid).is_some());

        let snapshot = table.take_authority_observation();
        assert_eq!(snapshot.resident_read_lookups(), 1);
        assert_eq!(snapshot.resident_read_hits(), 1);
        assert_eq!(snapshot.resident_write_lookups(), 1);
        assert_eq!(snapshot.resident_write_hits(), 1);
        assert_eq!(table.authority_observation(), Default::default());
    }

    #[test]
    fn send_to_dead_pid_returns_false() {
        let mut t = table();
        let ghost = t
            .identity_domain()
            .mint_pid(9999, 9999)
            .expect("valid absent local pid");
        let ok = t.send(&ghost, Term::from(1i64));
        assert!(!ok, "send to dead PID must return false");
    }

    #[cfg(feature = "test-observability")]
    #[test]
    fn message_observation_classifies_fast_resident_and_dead_local_routes() {
        let mut t = table();
        let caller = t.spawn(SpawnOpts::default());
        let target = t.spawn(SpawnOpts::default());
        t.get_mut(&target).unwrap().status = ProcessStatus::Waiting;

        assert!(matches!(
            t.try_deliver_local_pid_user_fast(&caller, &target, &Term::from(42_i64)),
            FastSend::DeliveredPreflipped(_, _)
        ));
        let ghost = t
            .identity_domain()
            .mint_pid(9999, 9999)
            .expect("valid absent local pid");
        assert!(matches!(
            t.try_deliver_local_pid_user_fast(&caller, &ghost, &Term::from(7_i64)),
            FastSend::DeadDrop
        ));

        let snapshot = t.message_observation();
        assert_eq!(snapshot.local_delivery_attempts(), 2);
        assert_eq!(snapshot.classified_local_delivery_outcomes(), 2);
        assert_eq!(snapshot.resident_admissions(), 1);
        assert_eq!(snapshot.transfer_handoffs(), 0);
        assert_eq!(snapshot.dead_target_drops(), 1);
        assert_eq!(snapshot.mailbox_enqueues(), 1);
        assert_eq!(
            snapshot.mailbox_target_state(MailboxTargetState::Waiting),
            1
        );
        assert_eq!(snapshot.wake_eligible_mailbox_enqueues(), 1);
        assert_eq!(snapshot.payload_copy_operations(), 1);
        assert_eq!(snapshot.token_label_copy_operations(), 0);
        assert_eq!(snapshot.off_heap_detach_operations(), 0);
    }

    #[cfg(feature = "test-observability")]
    #[test]
    fn message_observation_calls_an_exact_wake_handoff_a_transfer_not_a_completion() {
        use dreamvm_resources::cross_sched::Channel;

        let atoms = Arc::new(AtomTable::default());
        let mut sender_table = ProcessTable::new(Arc::clone(&atoms));
        let caller = sender_table.spawn(SpawnOpts::default());
        let mut receiver_table = sibling_table(&sender_table, atoms);
        let target = receiver_table.spawn(SpawnOpts::default());
        let producer = receiver_table
            .get(&target)
            .expect("target is resident on its owner")
            .inbox
            .producer();
        let directory = sender_table.pid_directory_handle().enable_inbox_routes();
        seed_initial_test_route(&sender_table, &target, 1, producer);
        let (sender_tx, _sender_rx) = Channel::<CrossSchedSignal>::new();
        let (receiver_tx, receiver_rx) = Channel::<CrossSchedSignal>::new();
        let routed_target = target.clone();
        sender_table.install_cross_sched_outbox(
            0,
            vec![sender_tx, receiver_tx],
            Box::new(move |pid| if pid == &routed_target { 1 } else { 0 }),
        );
        let routed_inboxes = install_test_routed_lanes(&mut sender_table, 2);
        sender_table.install_inbox_directory(directory);

        let delivered = sender_table
            .deliver_send(
                &caller,
                &Term::pid(target.clone()),
                &Term::from(9_i64),
                false,
            )
            .unwrap();
        assert_eq!(delivered, Some(target));
        assert!(receiver_rx.drain().is_empty());
        assert_eq!(
            routed_inboxes[1].drain().len(),
            1,
            "the exact wake handoff is observable"
        );

        let snapshot = sender_table.message_observation();
        assert_eq!(snapshot.local_delivery_attempts(), 1);
        assert_eq!(snapshot.classified_local_delivery_outcomes(), 1);
        assert_eq!(snapshot.resident_admissions(), 0);
        assert_eq!(snapshot.transfer_handoffs(), 1);
        assert_eq!(snapshot.dead_target_drops(), 0);
        assert_eq!(snapshot.mailbox_enqueues(), 0);
        assert_eq!(snapshot.payload_copy_operations(), 0);
        assert_eq!(snapshot.off_heap_detach_operations(), 1);
    }

    #[cfg(feature = "test-observability")]
    #[test]
    fn message_observation_does_not_call_a_directory_dead_drop_a_handoff() {
        use dreamvm_resources::cross_sched::Channel;

        let atoms = Arc::new(AtomTable::default());
        let mut sender_table = ProcessTable::new(Arc::clone(&atoms));
        let caller = sender_table.spawn(SpawnOpts::default());
        let mut receiver_table = sibling_table(&sender_table, atoms);
        let target = receiver_table.spawn(SpawnOpts::default());
        let producer = receiver_table
            .get(&target)
            .expect("target is resident on its owner")
            .inbox
            .producer();
        let directory = sender_table.pid_directory_handle().enable_inbox_routes();
        seed_initial_test_route(&sender_table, &target, 1, producer);

        let (sender_tx, _sender_rx) = Channel::<CrossSchedSignal>::new();
        let (receiver_tx, receiver_rx) = Channel::<CrossSchedSignal>::new();
        let routed_target = target.clone();
        sender_table.install_cross_sched_outbox(
            0,
            vec![sender_tx, receiver_tx],
            Box::new(move |pid| if pid == &routed_target { 1 } else { 0 }),
        );
        let routed_inboxes = install_test_routed_lanes(&mut sender_table, 2);
        sender_table.install_inbox_directory(directory);
        receiver_table.exit_process(&target, ExitReason::Normal);

        let delivered = sender_table
            .deliver_send(
                &caller,
                &Term::pid(target.clone()),
                &Term::from(10_i64),
                false,
            )
            .unwrap();
        assert_eq!(delivered, None);
        assert!(receiver_rx.drain().is_empty());
        assert!(
            routed_inboxes
                .iter()
                .all(|receiver| receiver.drain().is_empty())
        );

        let snapshot = sender_table.message_observation();
        assert_eq!(snapshot.local_delivery_attempts(), 1);
        assert_eq!(snapshot.classified_local_delivery_outcomes(), 1);
        assert_eq!(snapshot.resident_admissions(), 0);
        assert_eq!(snapshot.transfer_handoffs(), 0);
        assert_eq!(snapshot.dead_target_drops(), 1);
        assert_eq!(snapshot.off_heap_detach_operations(), 1);
    }

    #[cfg(feature = "test-observability")]
    #[test]
    fn message_observation_counts_exact_mailbox_copy_and_trap_wake_state() {
        let mut t = table();
        let target = t.spawn(SpawnOpts::default());
        let target_proc = t.get_mut(&target).unwrap();
        target_proc.status = ProcessStatus::TrapWaiting;
        target_proc.trap_wants_mailbox = true;

        assert!(t.send_with_token(&target, Term::from(11_i64), Some(SeqTraceToken::default())));
        t.get_mut(&target).unwrap().trap_wants_mailbox = false;
        assert!(t.send_with_token(&target, Term::from(12_i64), None));

        let snapshot = t.take_message_observation();
        assert_eq!(snapshot.local_delivery_attempts(), 0);
        assert_eq!(snapshot.mailbox_enqueues(), 2);
        assert_eq!(
            snapshot.mailbox_target_state(MailboxTargetState::TrapWaitingMailbox),
            1
        );
        assert_eq!(
            snapshot.mailbox_target_state(MailboxTargetState::TrapWaitingOther),
            1
        );
        assert_eq!(snapshot.wake_eligible_mailbox_enqueues(), 1);
        assert_eq!(snapshot.payload_copy_operations(), 2);
        assert_eq!(snapshot.token_label_copy_operations(), 1);
        assert_eq!(t.message_observation(), MessageSnapshot::default());
    }

    #[cfg(feature = "test-observability")]
    #[test]
    fn message_observation_counts_alias_and_call_lifecycle_domains() {
        let mut t = table();
        let caller = t.spawn(SpawnOpts::default());
        let owner = t.spawn(SpawnOpts::default());
        let target = t.spawn(SpawnOpts::default());
        let alias = t
            .identity_domain()
            .mint_ref([700, 0, 0])
            .expect("valid alias ref");
        let msg = Term::tuple(vec![Term::from(1_i64), Term::from(2_i64)]);
        let msg_words = msg.heap_word_size();

        assert!(t.insert_alias(alias.clone(), owner.clone()));
        assert_eq!(
            t.deliver_send(&caller, &Term::reference(alias.clone()), &msg, false,)
                .expect("local alias send"),
            Some(owner.clone())
        );
        assert!(t.revalidate_alias_message(&owner, &alias, &msg));
        assert_eq!(t.remove_alias(&alias), Some(owner.clone()));
        assert!(!t.revalidate_alias_message(&owner, &alias, &msg));

        let ghost = t
            .identity_domain()
            .mint_pid(9999, 9999)
            .expect("valid absent owner");
        let dead_alias = t
            .identity_domain()
            .mint_ref([701, 0, 0])
            .expect("valid dead alias ref");
        assert!(t.insert_alias(dead_alias.clone(), ghost));
        assert_eq!(
            t.deliver_send(
                &caller,
                &Term::reference(dead_alias),
                &Term::from(3_i64),
                false,
            )
            .expect("dead local alias send"),
            None
        );

        let monitor_ref = t
            .identity_domain()
            .mint_ref([702, 0, 0])
            .expect("valid monitor ref");
        let monitor = t
            .monitor(&caller, &target, monitor_ref)
            .expect("live monitor setup");
        assert!(t.demonitor(&caller, &target, &monitor, false));

        t.arm_receive_timer(&caller, 100, 42);
        t.cancel_receive_timer(&caller);
        t.record_selective_receive_scan(true);
        t.record_selective_receive_scan(false);
        t.record_selective_receive_removal();

        let snapshot = t.message_observation();
        assert_eq!(snapshot.alias_stage_attempts(), 2);
        assert_eq!(snapshot.classified_alias_stage_outcomes(), 2);
        assert_eq!(snapshot.alias_resident_stages(), 1);
        assert_eq!(snapshot.alias_transfer_stages(), 0);
        assert_eq!(snapshot.alias_dead_drops(), 1);
        #[cfg(feature = "unsafe-arena")]
        {
            assert_eq!(snapshot.alias_signal_detach_operations(), 1);
            assert_eq!(snapshot.alias_signal_detach_words(), msg_words);
        }
        #[cfg(not(feature = "unsafe-arena"))]
        {
            assert_eq!(snapshot.alias_signal_detach_operations(), 0);
            assert_eq!(snapshot.alias_signal_detach_words(), 0);
        }
        assert_eq!(snapshot.alias_receiver_revalidations(), 2);
        assert_eq!(snapshot.classified_alias_revalidation_outcomes(), 2);
        assert_eq!(snapshot.alias_conversions(), 1);
        assert_eq!(snapshot.alias_conversion_drops(), 1);
        assert_eq!(snapshot.alias_conversion_copy_operations(), 1);
        assert_eq!(snapshot.alias_conversion_copy_words(), msg_words);
        assert_eq!(snapshot.alias_registrations(), 2);
        assert_eq!(snapshot.alias_removals(), 1);
        assert_eq!(snapshot.monitor_setups(), 1);
        assert_eq!(snapshot.demonitor_operations(), 1);
        assert_eq!(snapshot.receive_timer_arms(), 1);
        assert_eq!(snapshot.receive_timer_cancellations(), 1);
        assert_eq!(snapshot.selective_receive_scans(), 2);
        assert_eq!(snapshot.selective_receive_scan_hits(), 1);
        assert_eq!(snapshot.selective_receive_removals(), 1);
        assert_eq!(snapshot.mailbox_enqueues(), 1);
    }

    #[test]
    fn nif_send_reports_delivery_and_preserves_sequence_trace_state() {
        let mut t = table();
        let caller = t.spawn(SpawnOpts::default());
        let target = t.spawn(SpawnOpts::default());
        let sender_token = SeqTraceToken {
            serial_prev: 3,
            serial_curr: 4,
            send: true,
            ..SeqTraceToken::default()
        };
        let receiver_token = SeqTraceToken {
            serial_prev: 8,
            serial_curr: 9,
            ..SeqTraceToken::default()
        };
        t.get_mut(&caller).unwrap().flags.seq_trace_token = Some(sender_token.clone());
        t.get_mut(&target).unwrap().flags.seq_trace_token = Some(receiver_token.clone());
        t.get_mut(&target).unwrap().status = ProcessStatus::Waiting;

        assert!(nif_send(&mut t, &caller, &target, &Term::from(42_i64)));
        assert_eq!(t.take_pending_wakeups(), vec![target.clone()]);
        assert_eq!(
            t.get(&caller).unwrap().flags.seq_trace_token,
            Some(sender_token),
            "the NULL message-env path must not advance the sender token"
        );
        let target_process = t.get_mut(&target).unwrap();
        assert_eq!(
            target_process.inbox.peek_current(),
            Some(&Term::from(42_i64))
        );
        assert_eq!(
            target_process.consume_current_msg_token(),
            MsgToken::Undefined
        );
        assert_eq!(
            target_process.flags.seq_trace_token,
            Some(receiver_token),
            "am_undefined preserves the receiver's active token"
        );
    }

    #[test]
    fn nif_callback_send_needs_no_live_caller_and_uses_undefined_token() {
        let mut t = table();
        let target = t.spawn(SpawnOpts::default());
        let receiver_token = SeqTraceToken {
            serial_prev: 11,
            serial_curr: 12,
            ..SeqTraceToken::default()
        };
        t.get_mut(&target).unwrap().flags.seq_trace_token = Some(receiver_token.clone());
        t.get_mut(&target).unwrap().status = ProcessStatus::Waiting;
        let exact_target = target.clone();

        let prepared = t
            .prepare_nif_callback_send(&exact_target)
            .expect("a no-process callback can reserve a live local target");
        t.commit_nif_send(prepared, &Term::from(77_i64));

        assert_eq!(t.take_pending_wakeups(), vec![target.clone()]);
        let target_process = t.get_mut(&target).unwrap();
        assert_eq!(
            target_process.inbox.peek_current(),
            Some(&Term::from(77_i64))
        );
        assert_eq!(
            target_process.consume_current_msg_token(),
            MsgToken::Undefined
        );
        assert_eq!(target_process.flags.seq_trace_token, Some(receiver_token));
    }

    #[test]
    fn nif_send_rejects_dead_or_exiting_participants() {
        let mut t = table();
        let caller = t.spawn(SpawnOpts::default());
        let target = t.spawn(SpawnOpts::default());
        let ghost = t
            .identity_domain()
            .mint_pid(9999, 0)
            .expect("valid absent local pid");

        assert!(!nif_send(&mut t, &caller, &ghost, &Term::from(1_i64)));

        t.get_mut(&target)
            .unwrap()
            .transition_to_exiting(ExitStatusReason { is_normal: true });
        assert!(!nif_send(&mut t, &caller, &target, &Term::from(2_i64)));
        assert!(t.get(&target).unwrap().inbox.message_is_empty());

        let target = t.spawn(SpawnOpts::default());
        t.get_mut(&caller)
            .unwrap()
            .transition_to_exiting(ExitStatusReason { is_normal: true });
        assert!(!nif_send(&mut t, &caller, &target, &Term::from(3_i64)));
        assert!(t.get(&target).unwrap().inbox.message_is_empty());
    }

    #[test]
    fn vm_identity_domains_are_chosen_at_table_construction() {
        let atoms = Arc::new(AtomTable::default());
        let mut owner = table();
        let independent = table();
        assert!(
            !owner
                .identity_domain()
                .same_vm(independent.identity_domain())
        );
        let owner_pid = owner.spawn(SpawnOpts::default());
        let owner_local_domain = owner.local_pid_domain();
        assert!(
            owner_local_domain.contains(&owner_pid),
            "the Rustler compatibility accessor must retain this VM's membership"
        );
        assert!(
            !independent.local_pid_domain().contains(&owner_pid),
            "an independent table must not accept the owner's pid"
        );

        let sibling = ProcessTable::new_in_domain(atoms, owner.identity_domain().clone());
        assert!(owner.identity_domain().same_vm(sibling.identity_domain()));
    }

    // -----------------------------------------------------------------------
    // send_with_token: io_reply waiter interception
    //
    // When an `{io_reply, Ref, Reply}` message arrives and its ref is in
    // `io_reply_waiters`, the slot must be filled and the message must NOT
    // be pushed to the mailbox (prevents the double-delivery that caused
    // "Epp: unknown '{io_reply,...}'" noise in compile:file/2).
    //
    // When the ref is unknown (no registered waiter), the message must fall
    // through to the normal mailbox push so that Erlang-side receive clauses
    // can still match it.
    // -----------------------------------------------------------------------

    /// Matching io_reply: slot filled, mailbox stays empty.
    ///
    /// Regression test for the double-delivery bug: before the fix,
    /// `send_with_token` filled the slot AND pushed the `{io_reply,...}` to
    /// the mailbox. `epp.beam`'s catch-all receive then logged
    /// "Epp: unknown '{io_reply,...}'" for every `compile:file/2` call.
    #[test]
    fn send_with_token_io_reply_matching_waiter_fills_slot_skips_mailbox() {
        use std::sync::Mutex;

        let mut t = table();
        let target = t.spawn(SpawnOpts::default());

        // Mint a ref to use as the ReplyAs token.
        let local_ref = t
            .identity_domain()
            .mint_ref([1, 0, 0])
            .expect("valid local reply ref");

        // Register a reply-slot on the target process (mirrors what the
        // io:format BIF does before returning NativeOutcome::Trap).
        let slot: Arc<Mutex<Option<dreamvm_term::OffHeapTerm>>> = Arc::new(Mutex::new(None));
        t.get_mut(&target)
            .unwrap()
            .rare_mut()
            .io_reply_waiters
            .insert(local_ref.clone(), Arc::clone(&slot));

        // Build {io_reply, Ref, ok}.
        let ref_term = Term::reference(local_ref);
        let ok_term = Term::atom(erly_symbols::Atom::from_utf8(b"ok").unwrap());
        let io_reply_tag = Term::atom(erly_symbols::Atom::from_utf8(b"io_reply").unwrap());
        let msg = Term::tuple(vec![io_reply_tag, ref_term, ok_term.clone()]);

        // Deliver. Must return true (target is alive).
        let delivered = t.send_with_token(&target, msg, None);
        assert!(delivered, "send to live target must return true");

        // Slot must be filled with the reply body.
        let guard = slot.lock().unwrap();
        assert_eq!(
            guard.as_ref(),
            Some(&off(ok_term.clone())),
            "slot must contain the reply body"
        );
        drop(guard);

        // Mailbox must be empty: the message was consumed by the slot.
        let proc = t.get(&target).unwrap();
        assert_eq!(
            proc.inbox.message_len(),
            0,
            "matched io_reply must NOT be pushed to the mailbox"
        );
        #[cfg(feature = "test-observability")]
        {
            let snapshot = t.message_observation();
            assert_eq!(snapshot.local_delivery_attempts(), 0);
            assert_eq!(snapshot.mailbox_enqueues(), 0);
            assert_eq!(snapshot.io_reply_intercepts(), 1);
            assert_eq!(snapshot.payload_copy_operations(), 0);
            assert_eq!(snapshot.token_label_copy_operations(), 0);
            assert_eq!(snapshot.off_heap_detach_operations(), 1);
        }
    }

    /// Unmatched io_reply (unknown ref): message goes to mailbox, slot unchanged.
    ///
    /// The legacy path: an `{io_reply, ...}` whose ref has no registered waiter
    /// must be treated as an ordinary message -- pushed to the mailbox so that
    /// an Erlang-side `receive` can still match it. No slot is created or touched.
    #[test]
    fn send_with_token_io_reply_unknown_ref_falls_through_to_mailbox() {
        let mut t = table();
        let target = t.spawn(SpawnOpts::default());

        // A ref that is NOT registered in io_reply_waiters.
        let unknown_ref = t
            .identity_domain()
            .mint_ref([2, 0, 0])
            .expect("valid unknown local ref");
        let ref_term = Term::reference(unknown_ref);
        let ok_term = Term::atom(erly_symbols::Atom::from_utf8(b"ok").unwrap());
        let io_reply_tag = Term::atom(erly_symbols::Atom::from_utf8(b"io_reply").unwrap());
        let msg = Term::tuple(vec![io_reply_tag, ref_term, ok_term]);

        let delivered = t.send_with_token(&target, msg, None);
        assert!(delivered, "send to live target must return true");

        // Message must be in the mailbox (no waiter to consume it).
        let proc = t.get(&target).unwrap();
        assert_eq!(
            proc.inbox.message_len(),
            1,
            "unmatched io_reply must be delivered to the mailbox"
        );
        // io_reply_waiters is still empty (nothing was registered or removed).
        assert!(
            proc.rare_opt()
                .is_none_or(|r| r.io_reply_waiters.is_empty()),
            "no waiter must be created for an unknown ref"
        );
    }

    // -----------------------------------------------------------------------
    // deliver_send: remote alias ref -> DistSendTarget::AliasRef
    //
    // When `Alias ! Msg` targets a ref minted on a remote node, deliver_send
    // must queue a DistSendTarget::AliasRef in pending_dist_sends rather than
    // silently dropping the message.  The local alias_table is not consulted
    // because the ref belongs to a different node.
    //
    // OTP citation: `erts_dsig_send_msg`'s `is_external_ref(remote)` branch.
    // -----------------------------------------------------------------------

    /// A remote alias ref (node != local) is queued as `DistSendTarget::AliasRef`
    /// in `pending_dist_sends`, not dropped silently.
    #[test]
    fn deliver_send_remote_alias_ref_queues_dist_send() {
        let mut t = table();
        let caller = t.spawn(SpawnOpts::default());

        // Craft a ref whose node differs from the local node ("nonode@nohost").
        // This simulates a ref minted on a peer that was handed to this node.
        let remote_node = "peer@host".parse::<Atom>().expect("valid atom");
        let remote_ref =
            ErlRef::new(remote_node.clone(), 1, &[42, 0, 0]).expect("valid remote ref");
        let remote_alias = DreamRef::external(remote_ref);
        let to = Term::reference(remote_alias.clone());
        let msg = Term::from(99i64);

        let result = t.deliver_send(&caller, &to, &msg, false);
        assert!(result.is_ok(), "remote alias must not raise badarg");
        assert_eq!(
            result.unwrap(),
            None,
            "remote alias: no local delivery, returns None"
        );

        let pending = t.take_pending_dist_sends();
        assert_eq!(
            pending.len(),
            1,
            "one DistSendTarget::AliasRef must be queued"
        );
        let entry = &pending[0];
        match &entry.target {
            DistSendTarget::AliasRef { alias, priority } => {
                assert_eq!(
                    alias, &remote_alias,
                    "queued alias ref must match the target ref"
                );
                assert!(!priority, "a `!`/send-2 remote alias send is not priority");
            }
            other => panic!("expected AliasRef, got {other:?}"),
        }
        assert_eq!(&entry.from, &caller, "from must be the caller pid");
    }

    /// `erlang:send(RemoteAlias, Msg, [priority])` threads the raw `[priority]`
    /// option onto the queued `DistSendTarget::AliasRef` (EEP-76 encode side).
    /// The remote alias's priority-alias state lives on the OWNING node, so the
    /// sender does NOT gate the bit on `is_priority_alias` locally -- the raw
    /// option rides the wire and the receiver downgrades it if the alias is not
    /// actually a priority alias.
    #[test]
    fn deliver_send_prio_remote_alias_ref_carries_priority_bit() {
        let mut t = table();
        let caller = t.spawn(SpawnOpts::default());
        let remote_node = "peer@host".parse::<Atom>().expect("valid atom");
        let remote_ref = ErlRef::new(remote_node, 1, &[42, 0, 0]).expect("valid remote ref");
        let remote_alias = DreamRef::external(remote_ref);
        let to = Term::reference(remote_alias.clone());

        let result = t.deliver_send_prio(&caller, &to, &Term::from(99i64), false, true);
        assert!(result.is_ok(), "remote alias must not raise badarg");
        assert_eq!(result.unwrap(), None, "remote alias: no local delivery");

        let pending = t.take_pending_dist_sends();
        assert_eq!(
            pending.len(),
            1,
            "one DistSendTarget::AliasRef must be queued"
        );
        match &pending[0].target {
            DistSendTarget::AliasRef { alias, priority } => {
                assert_eq!(alias, &remote_alias);
                assert!(
                    priority,
                    "the [priority] option must ride the queued remote alias send"
                );
            }
            other => panic!("expected AliasRef, got {other:?}"),
        }
    }

    /// A `seq_trace`d send to a remote alias carries the sender's active token
    /// onto the queued `DistSendTarget::AliasRef`, exactly as the `{Name, Node}`
    /// arm does.
    ///
    /// `erts_dsig_send_msg` computes `send_token` once per send and lets it pick
    /// `DOP_ALIAS_SEND_TT` (op 34) over `DOP_ALIAS_SEND` (op 33), or set
    /// `ERTS_DOP_ALTACT_SIG_FLG_TOKEN` on the op-37 form. DREAM parked the alias
    /// entry with `trace_token: None`, so a traced `gen_server:call` reply --
    /// which is an alias send to the caller's `[alias|Ref]` tag -- lost the
    /// trace at the node boundary.
    #[test]
    fn deliver_send_remote_alias_ref_carries_the_sender_seq_trace_token() {
        let mut t = table();
        let caller = t.spawn(SpawnOpts::default());
        {
            let process = t.get_mut(&caller).expect("caller resident");
            process.flags.seq_trace_token = Some(SeqTraceToken {
                label: Term::int(77),
                send: true,
                ..Default::default()
            });
            process.set_seq_trace_serial(0, 4);
        }

        let remote_node = "peer@host".parse::<Atom>().expect("valid atom");
        let remote_ref = ErlRef::new(remote_node, 1, &[42, 0, 0]).expect("valid remote ref");
        let to = Term::reference(DreamRef::external(remote_ref));

        t.deliver_send(&caller, &to, &Term::from(99i64), false)
            .expect("remote alias must not raise badarg");

        let pending = t.take_pending_dist_sends();
        assert_eq!(pending.len(), 1);
        let token = pending[0]
            .trace_token()
            .expect("the sender's active token must ride the queued alias send");
        assert_eq!(token.label, Term::int(77), "label must survive");
        assert_eq!(
            token.serial_curr, 5,
            "the token must be serial-updated for the send, as the {{Name, Node}} arm is"
        );
    }

    /// A local alias ref (node == local "nonode@nohost") resolves via
    /// alias_table and delivers directly -- NOT via the dist queue.
    #[test]
    fn deliver_send_local_alias_ref_delivers_locally() {
        let mut t = table();
        let owner = t.spawn(SpawnOpts::default());
        let caller = t.spawn(SpawnOpts::default());

        // Mint a local ref and register it in alias_table.
        let alias = t
            .identity_domain()
            .mint_ref([7, 0, 0])
            .expect("valid local alias");
        assert!(t.insert_alias(alias.clone(), owner.clone()));

        let to = Term::reference(alias);
        let msg = Term::from(77i64);

        let result = t.deliver_send(&caller, &to, &msg, false);
        assert!(result.is_ok());
        // Local delivery succeeded: returned Some(owner).
        assert_eq!(result.unwrap(), Some(owner.clone()));
        // No dist send was queued.
        assert!(
            t.take_pending_dist_sends().is_empty(),
            "local alias must not queue a dist send"
        );
        // RECEIVER-SIDE model: the reply is enqueued as an `AliasMsg` SIGNAL, not
        // committed as a mailbox message. It materialises (or drops, if the alias
        // deactivated first) only when the OWNER drains its signal queue -- the
        // interp `Signal::AliasMsg` conversion. At this layer we assert the signal
        // is queued carrying the payload; the convert-or-drop is an interp test.
        let owner_proc = t.get(&owner).expect("owner must still exist");
        assert_eq!(
            owner_proc.inbox.message_len(),
            0,
            "the reply must NOT be a committed mailbox message pre-drain"
        );
        assert_eq!(
            owner_proc.inbox.signal_len(),
            1,
            "the reply must be queued as one AliasMsg signal"
        );
        match owner_proc.inbox.signal_iter().next() {
            Some(crate::signal_queue::Signal::AliasMsg { msg, .. }) => {
                assert_eq!(msg, &Term::from(77i64), "the AliasMsg carries the payload");
            }
            other => panic!("expected an AliasMsg signal, got {other:?}"),
        }
    }

    /// A reply sent to a *channel* alias (the off-VM `call`/`eval` reply route)
    /// is handed to the waiting caller's channel and the alias unregisters in
    /// the same step. A second reply to the same alias then finds nothing and drops silently, exactly like a reply to a deactivated BEAM
    /// reply tag. The `Pid` send path
    /// (`deliver_send_local_alias_ref_delivers_locally`) is untouched: this arm
    /// only runs once `resolve_alias` has answered "no live pid alias".
    #[test]
    fn deliver_send_to_channel_alias_routes_reply_and_unregisters() {
        use std::sync::{Arc, Mutex};

        let mut t = table();
        let caller = t.spawn(SpawnOpts::default());

        let alias = t
            .identity_domain()
            .mint_ref([9, 0, 0])
            .expect("valid local channel alias");

        // The scheduler / host layer would wrap its reply channel here; a test
        // closure into a shared sink stands in for the caller's oneshot.
        let sink: Arc<Mutex<Vec<dreamvm_term::OffHeapTerm>>> = Arc::new(Mutex::new(Vec::new()));
        let sink_w = Arc::clone(&sink);
        assert!(t.insert_channel_alias(
            alias.clone(),
            CompletionSender::new(move |term| sink_w.lock().expect("sink lock").push(term)),
        ));

        let to = Term::reference(alias.clone());

        // First reply: routes to the channel, no pid delivery, no dist queue.
        let result = t.deliver_send(&caller, &to, &Term::from(88i64), false);
        assert_eq!(result.unwrap(), None, "channel alias: no pid delivery");
        assert_eq!(
            *sink.lock().expect("sink lock"),
            vec![off(Term::from(88i64))],
            "the reply term reached the channel"
        );
        assert!(
            t.take_pending_dist_sends().is_empty(),
            "a local channel alias must not queue a dist send"
        );
        assert_eq!(
            t.resolve_alias(&alias),
            None,
            "delivering the reply unregistered the alias"
        );

        // Late second reply: the alias is spent, so it drops silently.
        let again = t.deliver_send(&caller, &to, &Term::from(99i64), false);
        assert_eq!(
            again.unwrap(),
            None,
            "a late reply to a spent channel alias drops"
        );
        assert_eq!(
            sink.lock().expect("sink lock").len(),
            1,
            "only the first reply was delivered"
        );
    }

    #[test]
    fn cancelling_pending_remote_call_never_queues_demonitor() {
        let mut table = table();
        let call = pending_remote_call(&table, 41);
        let alias = call.ref_.clone();
        assert!(table.insert_channel_alias(alias.clone(), CompletionSender::new(|_| {})));
        table.queue_off_vm_remote_channel_monitor(call.clone());

        assert!(table.take_channel_alias(&alias).is_some());
        assert!(table.pending_off_vm_remote_channel_monitors.is_empty());
        assert!(
            table
                .take_pending_off_vm_remote_channel_demonitors()
                .is_empty()
        );
    }

    #[test]
    fn consuming_established_remote_call_queues_exact_connection_cleanup() {
        let mut table = table();
        let call = pending_remote_call(&table, 42);
        let alias = call.ref_.clone();
        assert!(table.insert_channel_alias(alias.clone(), CompletionSender::new(|_| {})));
        table.establish_off_vm_remote_channel_monitor(&call);

        assert!(table.take_channel_alias(&alias).is_some());
        assert!(table.pending_off_vm_remote_channel_monitors.is_empty());
        assert_eq!(
            table.take_pending_off_vm_remote_channel_demonitors(),
            vec![PendingOffVmRemoteChannelDemonitor {
                target_node: NodeName::parse("peer@host").unwrap(),
                ref_: call.ref_,
            }]
        );
    }

    #[test]
    fn remote_server_down_consumes_alias_without_demonitor() {
        use std::sync::{Arc, Mutex};

        let mut table = table();
        let call = pending_remote_call(&table, 43);
        let alias = call.ref_.clone();
        let outcomes = Arc::new(Mutex::new(Vec::new()));
        let outcomes_w = Arc::clone(&outcomes);
        assert!(table.insert_channel_alias(
            alias.clone(),
            CompletionSender::new_monitored(move |outcome| {
                outcomes_w.lock().expect("outcome lock").push(outcome)
            }),
        ));
        table.establish_off_vm_remote_channel_monitor(&call);
        let reason = Term::atom(Atom::known("noproc"));

        assert!(table.complete_channel_alias_server_down(&alias, reason.clone()));
        assert_eq!(
            *outcomes.lock().expect("outcome lock"),
            vec![Err(off(reason))]
        );
        assert!(
            table
                .take_pending_off_vm_remote_channel_demonitors()
                .is_empty()
        );
        assert!(!table.has_channel_alias(&alias));
    }

    #[test]
    fn cancelling_local_channel_monitor_removes_alias_and_exit_subscription() {
        use std::sync::{Arc, Mutex};

        let mut table = table();
        let target = table.spawn(SpawnOpts::default());
        let alias = table
            .identity_domain()
            .mint_ref([44, 0, 0])
            .expect("valid local channel alias");
        let outcomes = Arc::new(Mutex::new(Vec::new()));
        let outcomes_w = Arc::clone(&outcomes);
        table
            .insert_monitored_channel_alias(
                alias.clone(),
                target.clone(),
                CompletionSender::new_monitored(move |outcome| {
                    outcomes_w.lock().expect("outcome lock").push(outcome)
                }),
            )
            .expect("live target accepts monitor");

        assert!(table.has_channel_alias(&alias));
        assert!(table.take_channel_alias(&alias).is_some());
        assert!(!table.has_channel_alias(&alias));
        table.exit_process(&target, ExitReason::Normal);
        assert!(
            outcomes.lock().expect("outcome lock").is_empty(),
            "cancelled monitor must not receive the later exit"
        );
    }

    #[test]
    fn channel_monitor_rejects_a_stale_pid_generation() {
        let mut table = table();
        let live = table.spawn(SpawnOpts::default());
        let stale = table
            .identity_domain()
            .mint_pid(live.id(), live.serial().wrapping_add(1))
            .expect("valid absent local pid generation");
        let alias = table
            .identity_domain()
            .mint_ref([45, 0, 0])
            .expect("valid local channel alias");

        assert!(table.is_alive(&live));
        assert!(
            table
                .insert_monitored_channel_alias(
                    alias,
                    stale,
                    CompletionSender::new_monitored(|_| {})
                )
                .is_err(),
            "a live slot must not make another pid generation monitorable"
        );
    }

    /// Sending to a dead local alias (alias_table has no entry for the ref)
    /// silently drops -- same as OTP's expired-alias behaviour. No dist send.
    #[test]
    fn deliver_send_dead_local_alias_drops_silently() {
        let mut t = table();
        let caller = t.spawn(SpawnOpts::default());

        // Ref is local but NOT in alias_table.
        let alias = t
            .identity_domain()
            .mint_ref([55, 0, 0])
            .expect("valid absent local alias");
        let to = Term::reference(alias);
        let msg = Term::from(0i64);

        let result = t.deliver_send(&caller, &to, &msg, false);
        // Silent drop: Ok(None), no badarg.
        assert!(result.is_ok());
        assert_eq!(
            result.unwrap(),
            None,
            "dead alias must return None (silent drop)"
        );
        assert!(
            t.take_pending_dist_sends().is_empty(),
            "no dist send for dead local alias"
        );
    }

    /// A locally-minted alias retains VM authority after the node activates
    /// distribution, so delivery remains local without consulting its
    /// wire-projected node atom.
    #[test]
    fn deliver_send_local_alias_is_local_on_distributed_node() {
        let domain = VmIdentityDomain::new();
        let incarnation = domain
            .begin_distribution_incarnation()
            .expect("reserve distributed test incarnation");
        let mut reservation = dreamvm_term::NodeIdentityReservation::exact(
            NodeName::parse("alias-local@host").expect("valid node"),
            0,
        )
        .expect("reserve distributed identity");
        domain
            .activate_distribution(&incarnation, &mut reservation)
            .expect("activate distributed identity");
        let mut t = ProcessTable::new_in_domain(Arc::new(AtomTable::default()), domain.clone());
        assert_eq!(
            t.local_node().as_str(),
            "alias-local@host",
            "precondition: the table is a distributed node"
        );

        let owner = t.spawn(SpawnOpts::default());
        let caller = t.spawn(SpawnOpts::default());

        let alias = domain
            .mint_ref([7, 0, 0])
            .expect("valid local distributed alias");
        t.insert_alias(alias.clone(), owner.clone());

        let to = Term::reference(alias);
        let msg = Term::from(77i64);

        let result = t.deliver_send(&caller, &to, &msg, false);
        assert!(result.is_ok());
        assert_eq!(
            result.unwrap(),
            Some(owner.clone()),
            "a VM-owned alias must resolve LOCALLY on a distributed node, \
             not route to the dist queue"
        );
        assert!(
            t.take_pending_dist_sends().is_empty(),
            "the local alias reply must NOT be queued as a remote DOP_ALIAS_SEND"
        );
        // RECEIVER-SIDE model: the reply is queued as an `AliasMsg` signal for the
        // owner's drain to convert, not committed to the mailbox at send.
        let owner_proc = t.get(&owner).expect("owner must still exist");
        assert_eq!(
            owner_proc.inbox.message_len(),
            0,
            "the reply must not be a committed mailbox message pre-drain"
        );
        assert_eq!(
            owner_proc.inbox.signal_len(),
            1,
            "the reply must be queued as one AliasMsg signal for the owner's drain"
        );
    }

    /// A genuine REMOTE alias ref -- one bearing a concrete PEER node name (not
    /// the local node, not the sentinel) -- must still route via the dist queue.
    /// Guards the fix above from over-reaching: only the sentinel and the live
    /// local name count as local; a real peer name is remote.
    #[test]
    fn deliver_send_concrete_peer_alias_ref_still_routes_remote_on_dist_node() {
        let domain = VmIdentityDomain::new();
        let incarnation = domain
            .begin_distribution_incarnation()
            .expect("reserve distributed test incarnation");
        let mut reservation = dreamvm_term::NodeIdentityReservation::exact(
            NodeName::parse("alias-peer-route@host").expect("valid node"),
            0,
        )
        .expect("reserve distributed identity");
        domain
            .activate_distribution(&incarnation, &mut reservation)
            .expect("activate distributed identity");
        let mut t = ProcessTable::new_in_domain(Arc::new(AtomTable::default()), domain);
        let caller = t.spawn(SpawnOpts::default());

        let peer_node = "peer@host".parse::<Atom>().expect("valid atom");
        let remote_ref = ErlRef::new(peer_node, 1, &[42, 0, 0]).expect("valid ref");
        let remote_alias = DreamRef::external(remote_ref);
        let to = Term::reference(remote_alias.clone());

        let result = t.deliver_send(&caller, &to, &Term::from(99i64), false);
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), None, "remote alias: no local delivery");
        let pending = t.take_pending_dist_sends();
        assert_eq!(pending.len(), 1, "a concrete peer alias must route to dist");
        match &pending[0].target {
            DistSendTarget::AliasRef { alias, .. } => assert_eq!(alias, &remote_alias),
            other => panic!("expected AliasRef, got {other:?}"),
        }
    }

    /// RECEIVER-SIDE model, cross-scheduler leg: a local alias whose owner is NOT
    /// resident in the sending table (sibling-owned) stages the `AliasMsg`
    /// signal directly into the owner's stable producer via the directory, the
    /// same single visibility point the monitor DOWN rides,
    /// so the reply and the DOWN share one arrival-ordered queue and the owner's
    /// drain resolves them in order. No dist send; the signal is not committed
    /// as a message here.
    #[test]
    fn deliver_send_local_alias_to_nonresident_owner_stages_signal_into_producer() {
        use crate::inbox::Inbox;
        let mut t = table();
        let caller = t.spawn(SpawnOpts::default());

        // An owner that lives on a SIBLING: present in the shared alias table and
        // the directory, but absent from THIS table's `processes`.
        let owner = t
            .identity_domain()
            .mint_pid(4242, 0)
            .expect("valid nonresident sibling pid");
        publish_nonresident(&t, &owner);

        // Install a directory so the non-resident branch is reachable, and publish
        // the owner's producer into it (as spawn does at N>1).
        let owner_inbox = Inbox::new();
        let producer = owner_inbox.producer();
        let dir = t.pid_directory_handle().enable_inbox_routes();
        seed_initial_test_route(&t, &owner, 1, std::sync::Arc::clone(&producer));
        let routed_inboxes = install_test_routed_lanes(&mut t, 2);
        t.install_inbox_directory(std::sync::Arc::clone(&dir));

        let alias = t
            .identity_domain()
            .mint_ref([9, 0, 0])
            .expect("valid local alias");
        t.insert_alias(alias.clone(), owner.clone());

        let to = Term::reference(alias);
        let result = t.deliver_send(&caller, &to, &Term::from(123i64), false);
        assert_eq!(
            result.unwrap(),
            Some(owner.clone()),
            "a non-resident alias owner returns Some (staged to its producer)"
        );
        assert!(
            t.take_pending_dist_sends().is_empty(),
            "a LOCAL alias must never queue a dist send"
        );
        assert!(matches!(
            routed_inboxes[1].drain().as_slice(),
            [routed]
                if matches!(routed.signal(), CrossSchedSignal::Wake { target } if target == &owner)
        ));

        // The signal is staged in the owner's producer; ingest it into the inbox
        // and confirm it arrived as an AliasMsg (NOT committed as a message).
        let mut owner_inbox = owner_inbox;
        owner_inbox.ingest();
        assert_eq!(
            owner_inbox.message_len(),
            0,
            "the staged reply is a signal, not a committed message"
        );
        assert_eq!(
            owner_inbox.signal_len(),
            1,
            "one AliasMsg staged + ingested"
        );
        match owner_inbox.signal_iter().next() {
            Some(crate::signal_queue::Signal::AliasMsg { msg, .. }) => {
                assert_eq!(*msg, Term::from(123i64));
            }
            other => panic!("expected an AliasMsg signal, got {other:?}"),
        }
        #[cfg(feature = "test-observability")]
        {
            let snapshot = t.message_observation();
            assert_eq!(snapshot.alias_stage_attempts(), 1);
            assert_eq!(snapshot.classified_alias_stage_outcomes(), 1);
            assert_eq!(snapshot.alias_resident_stages(), 0);
            assert_eq!(snapshot.alias_transfer_stages(), 1);
            assert_eq!(snapshot.alias_dead_drops(), 0);
            #[cfg(feature = "unsafe-arena")]
            assert_eq!(snapshot.alias_signal_detach_operations(), 1);
            #[cfg(not(feature = "unsafe-arena"))]
            assert_eq!(snapshot.alias_signal_detach_operations(), 0);
        }
    }

    #[test]
    fn external_alias_to_nonresident_owner_uses_routed_producer() {
        use crate::inbox::Inbox;

        let mut sender_table = table();
        let owner = sender_table
            .identity_domain()
            .mint_pid(4243, 0)
            .expect("valid nonresident sibling pid");
        publish_nonresident(&sender_table, &owner);
        let alias = sender_table
            .identity_domain()
            .mint_ref([10, 0, 0])
            .expect("valid local alias");

        let mut owner_inbox = Inbox::new();
        let directory = sender_table.pid_directory_handle().enable_inbox_routes();
        seed_initial_test_route(&sender_table, &owner, 1, owner_inbox.producer());
        let routed_inboxes = install_test_routed_lanes(&mut sender_table, 2);
        sender_table.install_inbox_directory(directory);
        sender_table.insert_alias(alias.clone(), owner.clone());

        assert!(sender_table.deliver_external_alias(&alias, Term::from(124i64), None, false));
        assert!(matches!(
            routed_inboxes[1].drain().as_slice(),
            [routed]
                if matches!(routed.signal(), CrossSchedSignal::Wake { target } if target == &owner)
        ));
        owner_inbox.ingest();
        assert_eq!(owner_inbox.message_len(), 0);
        match owner_inbox.signal_iter().next() {
            Some(crate::signal_queue::Signal::AliasMsg {
                alias: delivered,
                msg,
                priority,
                ..
            }) => {
                assert_eq!(delivered, &alias);
                assert_eq!(*msg, Term::from(124i64));
                assert!(!priority);
            }
            other => panic!("expected a routed AliasMsg, got {other:?}"),
        }
    }

    /// A locally minted pid retains its source VM across Erlang distribution
    /// projection and exact-current VM-bound decode. A local `Pid ! Msg` must
    /// therefore find the process through its stable domain-local key rather
    /// than depending on projected node/creation fields.
    ///
    /// OTP reference: `dec_pid` converts an inbound external pid naming this
    /// node to an *internal* pid via `make_internal_pid`, dropping creation
    /// (gated on `dec_is_this_node`); an internal pid carries no creation.
    /// DREAM records that distinction in the pid wrapper before lookup.
    #[test]
    fn deliver_send_to_dist_round_tripped_local_pid_delivers() {
        let mut t = table();
        let caller = t.spawn(SpawnOpts::default());
        // The spawned pid belongs to this table's identity domain.
        let target = t.spawn(SpawnOpts::default());
        let wire_target = target.to_erly();

        // Construct an exact-current source-erased wire projection and restore
        // authority at the VM-bound decode boundary.
        let round_tripped = ErlPid::new(
            wire_target.node().clone(),
            target.id(),
            target.serial(),
            wire_target.creation(),
        );
        let decoded = t
            .identity_domain()
            .classify_pid(round_tripped, None)
            .expect("exact-current wire pid decodes into this VM");
        let to = Term::pid(decoded);
        let msg = Term::from(42i64);

        let result = t.deliver_send(&caller, &to, &msg, false);
        assert!(result.is_ok(), "send must resolve, not error");
        assert_eq!(
            result.unwrap(),
            Some(target.clone()),
            "send must resolve to the local process under its table key"
        );
        assert!(
            t.take_pending_dist_sends().is_empty(),
            "an exact-current local pid must route locally, never via the dist queue"
        );
        let target_proc = t.get(&target).expect("target must still exist");
        assert_eq!(
            target_proc.inbox.message_len(),
            1,
            "message must land in the target's mailbox, not be dropped"
        );
    }

    /// The same provenance contract must make `is_alive` (the engine behind
    /// `is_process_alive/1`) find a round-tripped Internal pid through the
    /// shared local-key lookup boundary.
    #[test]
    fn is_alive_for_dist_round_tripped_local_pid() {
        let mut t = table();
        let target = t.spawn(SpawnOpts::default());
        let wire_target = target.to_erly();
        let round_tripped = ErlPid::new(
            wire_target.node().clone(),
            target.id(),
            target.serial(),
            wire_target.creation(),
        );
        let decoded = t
            .identity_domain()
            .classify_pid(round_tripped, None)
            .expect("exact-current wire pid decodes into this VM");
        assert!(
            t.is_alive(&decoded),
            "is_alive must resolve an exact-current decoded local pid"
        );
        assert!(
            t.contains(&decoded),
            "contains must resolve an exact-current decoded local pid"
        );
    }

    /// GAP-10 regression: a registered server name must resolve to its OWNER
    /// pid and route to that owner -- never to the calling process -- even when
    /// the caller's pid carries a divergent (live EPMD) creation.
    ///
    /// This is the process-registration half of the dialyzer `--build_plt`
    /// `exit(calling_self)` defect. OTP's `gen:call` does `Process = where(Name)`
    /// (i.e. `whereis(Name)`) then guards `Process =:= self() -> exit(calling_self)`
    /// in `gen:call`. The bug surfaced when a local pid that had round-tripped
    /// over distribution came back stamped with the live creation: keyed under
    /// the generator's creation (`0`), the stamped pid missed the
    /// `ProcessTable.processes` hash and a `Pid ! Msg` silently dropped. A
    /// caller whose own identity diverged could then have a named send mis-route
    /// such that the resolved target effectively collapsed onto self.
    ///
    /// The two invariants this locks in:
    ///   1. `whereis_name(Name)` returns the OWNER's registry pid, distinct from
    ///      any creation-divergent caller pid -- it never collapses onto self.
    ///   2. Routing to that resolved pid reaches the owner's mailbox under the
    ///      table key, regardless of the resolved pid's creation field.
    ///
    /// OTP reference: `erts_whereis_name_to_id` (name -> owner id) and
    /// `dec_pid` (drops creation for a this-node pid, so an internal pid's
    /// identity is `(num, ser)` only).
    #[test]
    fn whereis_resolves_to_owner_not_caller_under_creation_divergence() {
        let mut t = table();
        // The CALLER (the gen:call'er). It registers nothing.
        let caller = t.spawn(SpawnOpts::default());
        // A DIFFERENT process: the registered server (the gen_server owner).
        let owner = t.spawn(SpawnOpts::default());
        let name = t.atom_table.intern("dialyzer_codeserver").unwrap();
        t.register_name(name.clone(), owner.clone())
            .expect("register the owner under the name");

        // (1) whereis resolves to the owner -- NOT the caller / self.
        let resolved = match t.whereis_name(&name) {
            Some(RegName::Pid(p)) => p,
            other => panic!("whereis must resolve to the owner pid, got {other:?}"),
        };
        assert_eq!(resolved, owner, "whereis(Name) must return the OWNER's pid");
        assert_ne!(
            resolved, caller,
            "whereis(Name) must never collapse onto the caller's pid \
             (this is the `Process =:= self()` -> calling_self surface)"
        );

        // (2) A `gen:call`-shaped send to the resolved pid must reach the OWNER,
        // even when the resolved pid is presented with a divergent creation (as
        // a dist-round-tripped local pid would be). It must NOT land in the
        // caller's own mailbox and must NOT route off-node.
        let resolved_wire = resolved.to_erly();
        let resolved_stamped = ErlPid::new(
            resolved_wire.node().clone(),
            resolved.id(),
            resolved.serial(),
            resolved_wire.creation(),
        );
        let resolved_decoded = t
            .identity_domain()
            .classify_pid(resolved_stamped, None)
            .expect("exact-current resolved pid decodes into this VM");
        let to = Term::pid(resolved_decoded);
        let routed = t
            .deliver_send(&caller, &to, &Term::from(7i64), false)
            .expect("send to the resolved name must route, not error");
        assert_eq!(
            routed,
            Some(owner.clone()),
            "the send must resolve to the OWNER under its table key"
        );
        assert!(
            t.take_pending_dist_sends().is_empty(),
            "an exact-current local owner pid routes locally, never via dist"
        );
        assert_eq!(
            t.get(&owner).expect("owner alive").inbox.message_len(),
            1,
            "the message must land in the OWNER's mailbox"
        );
        assert_eq!(
            t.get(&caller).expect("caller alive").inbox.message_len(),
            0,
            "the message must NOT land in the caller's own mailbox (calling_self)"
        );
    }

    /// GAP-10 companion: an unregistered name resolves to `None` (the BIF layer
    /// maps this to the atom `undefined`), never to the caller. OTP's
    /// `erts_whereis_name_to_id` initialises `res = am_undefined` and only
    /// overwrites it on a hash hit (`register.c`), so an unknown name can never
    /// surface as a live pid -- let alone self.
    #[test]
    fn whereis_unregistered_name_is_none_never_self() {
        let mut t = table();
        let _caller = t.spawn(SpawnOpts::default());
        let unknown = t.atom_table.intern("no_such_registered_name").unwrap();
        assert_eq!(
            t.whereis_name(&unknown),
            None,
            "an unregistered name resolves to None (undefined), never a pid"
        );
    }

    // -----------------------------------------------------------------------
    // Link / Unlink
    // -----------------------------------------------------------------------

    #[test]
    fn table_link_is_bidirectional() {
        let mut t = table();
        let a = t.spawn(SpawnOpts::default());
        let b = t.spawn(SpawnOpts::default());
        t.link(&a, &b);
        assert!(
            t.get(&a)
                .unwrap()
                .rare_opt()
                .is_some_and(|r| r.links.contains(&b))
        );
        assert!(
            t.get(&b)
                .unwrap()
                .rare_opt()
                .is_some_and(|r| r.links.contains(&a))
        );
    }

    #[test]
    fn table_unlink_removes_both_sides() {
        let mut t = table();
        let a = t.spawn(SpawnOpts::default());
        let b = t.spawn(SpawnOpts::default());
        t.link(&a, &b);
        t.unlink(&a, &b);
        assert!(
            t.get(&a)
                .unwrap()
                .rare_opt()
                .is_none_or(|r| r.links.is_empty())
        );
        assert!(
            t.get(&b)
                .unwrap()
                .rare_opt()
                .is_none_or(|r| r.links.is_empty())
        );
    }

    #[test]
    fn table_unlink_is_idempotent_after_the_peer_is_gone() {
        let mut t = table();
        let process = t.spawn(SpawnOpts::default());
        // OTP internal pid numbers are 28 bits. Use the largest legal number
        // so this remains an absent local peer without violating identity bounds.
        let gone = t
            .identity_domain()
            .mint_pid((1 << 28) - 1, 0)
            .expect("valid absent local pid");
        t.get_mut(&process)
            .expect("process exists")
            .rare_mut()
            .links
            .insert(gone.clone());

        assert!(
            t.unlink(&process, &gone),
            "a live caller can always finish unlinking a local pid"
        );
        assert!(
            t.get(&process)
                .expect("process remains alive")
                .rare_opt()
                .is_none_or(|rare| !rare.links.contains(&gone)),
            "the caller must not retain a stale half-link"
        );
    }

    // -----------------------------------------------------------------------
    // Monitor / Demonitor
    // -----------------------------------------------------------------------

    #[test]
    fn table_monitor_records_in_both_tables() {
        let mut t = table();
        let observer = t.spawn(SpawnOpts::default());
        let target = t.spawn(SpawnOpts::default());
        let r = t
            .identity_domain()
            .mint_ref([1, 0, 0])
            .expect("valid monitor ref");
        let mref = t.monitor(&observer, &target, r.clone()).unwrap();

        assert!(
            t.get(&observer)
                .unwrap()
                .rare_opt()
                .is_some_and(|r| r.monitors_out.contains_key(mref.inner()))
        );
        // monitors_in is keyed by ref; verify the ref is recorded.
        assert!(
            t.get(&target)
                .unwrap()
                .rare_opt()
                .is_some_and(|rs| rs.monitors_in.contains_key(&r))
        );
    }

    #[test]
    fn table_monitor_self_records_in_both_tables() {
        let mut t = table();
        let pid = t.spawn(SpawnOpts::default());
        let r = t
            .identity_domain()
            .mint_ref([2, 0, 0])
            .expect("valid monitor ref");
        let mref = t.monitor(&pid, &pid, r.clone()).unwrap();

        let proc = t.get(&pid).unwrap();
        assert_eq!(
            proc.rare_opt()
                .and_then(|rs| rs.monitors_out.get(mref.inner())),
            Some(&OutgoingMonitorTarget::Pid(pid.clone())),
            "self-monitor must record the outgoing half"
        );
        assert_eq!(
            proc.rare_opt().and_then(|rs| rs.monitors_in.get(&r)),
            Some(&pid),
            "self-monitor must record the incoming half"
        );
    }

    #[test]
    fn table_monitor_accepts_exact_current_source_erased_pid() {
        let mut t = table();
        let pid = t.spawn(SpawnOpts::default());
        let wire = pid.to_erly();
        let stamped = ErlPid::new(
            wire.node().clone(),
            wire.id(),
            wire.serial(),
            wire.creation(),
        );
        let decoded = t
            .identity_domain()
            .classify_pid(stamped, None)
            .expect("exact-current source-erased pid belongs to this VM");
        let r = t
            .identity_domain()
            .mint_ref([3, 0, 0])
            .expect("valid monitor ref");

        let mref = t
            .monitor(&decoded, &decoded, r.clone())
            .expect("exact-current decoded pid is local");

        let proc = t.get(&pid).unwrap();
        assert_eq!(
            proc.rare_opt()
                .and_then(|rs| rs.monitors_out.get(mref.inner())),
            Some(&OutgoingMonitorTarget::Pid(pid.clone())),
            "monitor lookup must normalize the observer pid"
        );
        assert_eq!(
            proc.rare_opt().and_then(|rs| rs.monitors_in.get(&r)),
            Some(&pid),
            "monitor lookup must normalize the target pid"
        );
    }

    #[test]
    fn double_monitor_same_target_yields_two_refs_and_two_downs() {
        // A.1: one observer placing two monitors on the same target via two
        // monitor/2 calls must produce two distinct refs, and BOTH must fire a
        // DOWN when the target exits. Regression guard: if monitors_out (or
        // monitors_in) were keyed by target pid rather than by ref, the second
        // monitor would clobber the first and only one DOWN would be delivered.
        //
        // OTP: `erts_monitor_create` keys the monitor tree by ref; a process
        // may hold multiple independent monitors on the same target.
        let mut t = table();
        let observer = t.spawn(SpawnOpts::default());
        let target = t.spawn(SpawnOpts::default());
        let r1 = t
            .identity_domain()
            .mint_ref([101, 0, 0])
            .expect("valid first monitor ref");
        let r2 = t
            .identity_domain()
            .mint_ref([102, 0, 0])
            .expect("valid second monitor ref");
        assert_ne!(r1, r2, "the two monitor refs must be distinct");

        t.monitor(&observer, &target, r1.clone()).unwrap();
        t.monitor(&observer, &target, r2.clone()).unwrap();

        // Observer's out-table must hold both refs (not clobbered).
        {
            let obs = t.get(&observer).unwrap();
            assert!(
                obs.rare_opt()
                    .is_some_and(|r| r.monitors_out.contains_key(&r1)),
                "ref 1 must survive"
            );
            assert!(
                obs.rare_opt()
                    .is_some_and(|r| r.monitors_out.contains_key(&r2)),
                "ref 2 must survive"
            );
            assert_eq!(
                obs.rare_opt().map_or(0, |r| r.monitors_out.len()),
                2,
                "two monitors_out entries"
            );
        }
        // Target's in-table must hold both refs.
        {
            let tgt = t.get(&target).unwrap();
            assert_eq!(
                tgt.rare_opt().map_or(0, |r| r.monitors_in.len()),
                2,
                "two monitors_in entries"
            );
        }

        t.exit_process(&target, ExitReason::Normal);

        // DOWN is now routed through the signal queue, not the mailbox
        // directly. Each monitor fires one `Signal::Down` into the signal
        // queue; the drain loop converts it to a mailbox message at the
        // observer's next `LoopRec`. Verify the queue depth.
        let obs = t.get(&observer).unwrap();
        assert_eq!(
            obs.inbox.signal_len(),
            2,
            "both monitors must fire a Signal::Down on target exit"
        );
        // Mailbox is still empty at this point (conversion happens at drain).
        assert_eq!(
            obs.inbox.message_len(),
            0,
            "DOWN goes via signal queue, not directly to mailbox"
        );
    }

    #[test]
    fn table_demonitor_clears_tables() {
        let mut t = table();
        let observer = t.spawn(SpawnOpts::default());
        let target = t.spawn(SpawnOpts::default());
        let r = t
            .identity_domain()
            .mint_ref([2, 0, 0])
            .expect("valid monitor ref");
        let mref = t.monitor(&observer, &target, r.clone()).unwrap();
        t.demonitor(&observer, &target, &mref, false);

        assert!(
            t.get(&observer)
                .unwrap()
                .rare_opt()
                .is_none_or(|r| r.monitors_out.is_empty())
        );
        // monitors_in is keyed by ref; verify the ref was removed.
        assert!(
            !t.get(&target)
                .unwrap()
                .rare_opt()
                .is_some_and(|rs| rs.monitors_in.contains_key(&r))
        );
    }

    #[test]
    fn table_demonitor_self_clears_both_tables() {
        let mut t = table();
        let pid = t.spawn(SpawnOpts::default());
        let r = t
            .identity_domain()
            .mint_ref([22, 0, 0])
            .expect("valid monitor ref");
        let mref = t.monitor(&pid, &pid, r.clone()).unwrap();

        assert!(t.demonitor(&pid, &pid, &mref, true));

        let proc = t.get(&pid).unwrap();
        assert!(
            !proc
                .rare_opt()
                .is_some_and(|rs| rs.monitors_out.contains_key(&r)),
            "self demonitor must remove the outgoing half"
        );
        assert!(
            !proc
                .rare_opt()
                .is_some_and(|rs| rs.monitors_in.contains_key(&r)),
            "self demonitor must remove the incoming half"
        );
        assert_eq!(
            proc.inbox.signal_len(),
            0,
            "self demonitor must not leave queued DOWN signals"
        );
        assert_eq!(
            proc.inbox.message_len(),
            0,
            "self demonitor must not leave queued DOWN messages"
        );
    }

    #[test]
    fn demonitor_dead_target_with_flush_clears_observer_state_and_scrubs_down() {
        // OTP: `demonitor(Ref, [flush])` against an already-dead target must
        // clear the observer's monitors_out + scrub the queued DOWN from the
        // mailbox. This is the gen_server:call timeout-safety pattern:
        // monitor the callee, send the request, receive either the reply or
        // a DOWN, then demonitor with flush to scrub any race-window DOWN.
        // Before the fix, demonitor returned false on a dead target and left
        // monitors_out + the DOWN dangling.
        let mut t = table();
        let observer = t.spawn(SpawnOpts::default());
        let target = t.spawn(SpawnOpts::default());
        let r = t
            .identity_domain()
            .mint_ref([3, 0, 0])
            .expect("valid monitor ref");
        let mref = t.monitor(&observer, &target, r.clone()).unwrap();

        // Target exits abnormally; exit_process routes a Signal::Down into
        // the observer's signal queue (not the mailbox directly).
        t.exit_process(&target, ExitReason::Abnormal(Term::from(99i64)));
        assert_eq!(
            t.get(&observer).unwrap().inbox.signal_len(),
            1,
            "observer must have a Signal::Down in its signal queue when target exits"
        );
        assert_eq!(
            t.get(&observer).unwrap().inbox.message_len(),
            0,
            "DOWN is in the signal queue, not the mailbox yet"
        );

        // Now the observer (still alive) calls demonitor with flush.
        let ok = t.demonitor(&observer, &target, &mref, true);
        assert!(
            ok,
            "demonitor on a live observer must succeed even when target is dead"
        );
        assert!(
            t.get(&observer)
                .unwrap()
                .rare_opt()
                .is_none_or(|r| r.monitors_out.is_empty()),
            "monitors_out must be cleared on the dead-target path"
        );
        assert_eq!(
            t.get(&observer).unwrap().inbox.signal_len(),
            0,
            "Signal::Down must be scrubbed from the signal queue by flush"
        );
        assert_eq!(
            t.get(&observer).unwrap().inbox.message_len(),
            0,
            "mailbox must also be clean after flush"
        );
    }

    #[test]
    fn flush_down_scrubs_a_fired_monitors_down_from_the_mailbox() {
        // Regression for the kernel-boot "Supervisor received unexpected
        // message: {'DOWN', Ref, process, Pid, normal}" leak.
        //
        // This is the *fired-monitor* arm of `erlang:demonitor(Ref, [flush])`,
        // distinct from the dead-target arm above. The monitored process exits
        // FIRST; the observer's next receive drains the DOWN into the mailbox
        // and deactivates the monitor (removes monitors_out[ref] -- a fired
        // monitor is one-shot, OTP-faithful). A LATER demonitor(Ref, [flush])
        // therefore finds NO live monitor: `bif_demonitor` takes
        // `demonitor_impl`'s ref-not-found arm and calls `ProcessTable::flush_down`
        // (not `ProcessTable::demonitor`). That path must STILL scrub the
        // already-queued DOWN from the mailbox.
        //
        // OTP: `demonitor_2` (erts/emulator/beam/bif.c:636-643) traps to
        // `erts_internal:flush_monitor_messages/3` whenever `[flush]` was passed
        // -- INCLUDING the `am_false` (no-live-monitor) result path. The
        // deterministic victim was kernel_sup's proc_lib:start_link-synced
        // on_load child: it acks and exits `normal` before `gen`'s post-sync
        // demonitor, so the stale DOWN surfaced as an unexpected message in the
        // supervisor's `handle_info` where real OTP boots silently.
        let mut t = table();
        let observer = t.spawn(SpawnOpts::default());
        let target = t.spawn(SpawnOpts::default());
        let r = t
            .identity_domain()
            .mint_ref([7, 0, 0])
            .expect("valid monitor ref");
        t.monitor(&observer, &target, r.clone()).unwrap();

        // Reproduce the fired-and-drained state: the monitored target exited
        // and the observer already drained the DOWN into its mailbox, which (per
        // the LoopRec drain) deactivates the monitor by removing monitors_out[ref].
        let down = crate::signal_queue::down_message(
            &r,
            &target,
            Term::atom_indexed(t.atom_table().intern("normal").unwrap()),
            t.atom_table(),
        );
        {
            let obs = t.get_mut(&observer).unwrap();
            obs.push_with_token(down, None);
            obs.rare_mut().monitors_out.remove(&r);
        }
        assert_eq!(
            t.get(&observer).unwrap().inbox.message_len(),
            1,
            "precondition: the fired monitor's DOWN sits in the observer's mailbox"
        );
        assert!(
            t.get(&observer)
                .unwrap()
                .rare_opt()
                .is_none_or(|r| r.monitors_out.is_empty()),
            "precondition: the fired monitor is already deactivated (one-shot)"
        );

        // The fired-monitor arm: erlang:demonitor(Ref, [flush]) with the monitor
        // already gone resolves to ProcessTable::flush_down.
        t.flush_down(&observer, &r);

        assert_eq!(
            t.get(&observer).unwrap().inbox.message_len(),
            0,
            "demonitor(Ref, [flush]) must scrub a fired monitor's DOWN from the \
             mailbox -- otherwise it leaks to the next receive as an unexpected \
             message (the kernel-boot supervisor noise)"
        );
    }

    #[test]
    fn demonitor_dead_observer_returns_false() {
        // The observer-missing case is the only path that still returns false:
        // a dead observer has no state to clean up.
        let mut t = table();
        let observer = t.spawn(SpawnOpts::default());
        let target = t.spawn(SpawnOpts::default());
        let r = t
            .identity_domain()
            .mint_ref([4, 0, 0])
            .expect("valid monitor ref");
        let mref = t.monitor(&observer, &target, r).unwrap();
        t.exit_process(&observer, ExitReason::Normal);
        assert!(
            !t.demonitor(&observer, &target, &mref, true),
            "demonitor on a dead observer returns false"
        );
    }

    // -----------------------------------------------------------------------
    // Exit propagation
    // -----------------------------------------------------------------------

    #[test]
    fn exit_removes_process_from_table() {
        let mut t = table();
        let pid = t.spawn(SpawnOpts::default());
        t.exit_process(&pid, ExitReason::Normal);
        assert!(
            !t.contains(&pid),
            "exited process must be removed from table"
        );
    }

    /// The node-global live set is the cross-scheduler liveness view (K-A chunk
    /// 5f): two tables sharing one set must both observe a pid spawned on either
    /// of them as alive, and an exit on the owner must clear it for both. This is
    /// the table-level unit behind `is_alive_observed`'s sibling-owned arm; the
    /// end-to-end two-scheduler proof lives in
    /// `dreamvm-sched/tests/cross_sched_is_process_alive.rs`.
    #[test]
    fn live_set_is_node_global_across_shared_tables() {
        let atoms = Arc::new(AtomTable::default());
        let mut owner = ProcessTable::new(Arc::clone(&atoms));
        // A sibling table sharing the owner's VM domain and process-admission
        // state, the way `Scheduler::new_sibling` wires it.
        let sibling = sibling_table(&owner, Arc::clone(&atoms));
        assert!(
            Arc::ptr_eq(&owner.live_set_handle(), &sibling.live_set_handle()),
            "owner and sibling must share one node-global live set"
        );

        // Spawn on the owner. It is absent from the sibling's `processes` map, so
        // the sibling resolves liveness through the shared set.
        let pid = owner.spawn(SpawnOpts::default());
        assert!(
            sibling.get(&pid).is_none(),
            "the pid is homed on the owner, absent from the sibling's table"
        );
        assert!(
            sibling.is_alive_observed(&pid),
            "a live process homed on the owner must read alive from the sibling \
             via the shared live set"
        );

        // Exit on the owner clears the shared set; the sibling now sees it dead.
        owner.exit_process(&pid, ExitReason::Normal);
        assert!(
            !sibling.is_alive_observed(&pid),
            "after the owner exits the process, the sibling must read it dead"
        );
    }

    #[test]
    fn normal_exit_does_not_kill_linked_non_trapping_process() {
        let mut t = table();
        let a = t.spawn(SpawnOpts::default());
        let b = t.spawn(SpawnOpts::default());
        t.link(&a, &b);
        t.exit_process(&a, ExitReason::Normal);

        // b must still be alive (normal exit is silently consumed when trap_exit=false)
        assert!(
            t.contains(&b),
            "normal exit must not kill linked non-trapping process"
        );
        let b_proc = t.get(&b).unwrap();
        assert_eq!(b_proc.status, ProcessStatus::Runnable);
    }

    #[test]
    fn abnormal_exit_kills_linked_non_trapping_process() {
        let mut t = table();
        let a = t.spawn(SpawnOpts::default());
        let b = t.spawn(SpawnOpts::default());
        t.link(&a, &b);
        t.exit_process(&a, ExitReason::Abnormal(Term::from(42i64)));

        // A.15 async contract: exit_process ENQUEUES a link-exit signal into b
        // rather than killing it synchronously. b is still alive (Runnable)
        // with a pending signal; the kill decision happens when b drains it.
        {
            let b_proc = t.get(&b).unwrap();
            assert_eq!(b_proc.status, ProcessStatus::Runnable);
            assert!(
                b_proc.has_pending_signals(),
                "b must have a queued link-exit signal"
            );
        }
        // Draining the signal: b is not trapping -> b dies.
        let died = drain_one_exit(&mut t, &b);
        assert!(died, "abnormal exit must kill linked non-trapping process");
        assert!(
            matches!(t.get(&b).unwrap().status, ProcessStatus::Exiting(_)),
            "b must be Exiting after draining the link-exit"
        );
    }

    /// `is_process_alive/1` observed-liveness must honour a queued, undrained
    /// link-exit. After a linked parent exits abnormally, the child is still
    /// nominally `Runnable` (the kill is deferred to its next signal drain), so
    /// the raw `is_alive` flag reads `true`. OTP routes the alive-request
    /// through the child's signal queue, so the queued fatal exit is processed
    /// first and the observer sees `false`.
    /// `is_alive_observed` must report that post-drain answer.
    ///
    /// Failing-first: before the fix, `is_process_alive/1` read `is_alive`
    /// directly and returned `true` for the about-to-die child, so an
    /// ExUnit `on_exit(fn -> if Process.alive?(pid), do: stop(pid) end)` ran
    /// `stop` and the late `:shutdown` link-exit raced the stop -- the exact
    /// divergence the `fleet` integration fixture's statem suite surfaced.
    #[test]
    fn observed_alive_is_false_for_a_queued_fatal_link_exit() {
        let mut t = table();
        let a = t.spawn(SpawnOpts::default());
        let b = t.spawn(SpawnOpts::default());
        t.link(&a, &b);

        // Parent exits :shutdown (non-normal). b gets a queued link-exit but is
        // not yet Exiting.
        t.exit_process(
            &a,
            ExitReason::Abnormal(Term::atom(
                erly_symbols::Atom::from_utf8(b"shutdown").unwrap(),
            )),
        );

        // Raw status flag still says alive (the kill is deferred).
        assert!(
            t.is_alive(&b),
            "precondition: b is still Runnable with the kill deferred"
        );
        assert!(
            t.get(&b).unwrap().has_pending_signals(),
            "precondition: b carries the queued link-exit"
        );

        // Observed liveness must match OTP: b is doomed, so report false.
        assert!(
            !t.is_alive_observed(&b),
            "is_process_alive/1 must observe the queued fatal link-exit as dead"
        );

        // After draining, raw and observed agree (both dead).
        assert!(drain_one_exit(&mut t, &b), "b dies on drain");
        assert!(!t.is_alive(&b));
        assert!(!t.is_alive_observed(&b));
    }

    /// The mirror case: a `trap_exit` child survives the same link-exit (it
    /// becomes an `{'EXIT', ...}` message), so observed-liveness stays `true`.
    /// This guards against over-reporting `false` -- the fix must only suppress
    /// liveness for exits that actually kill.
    #[test]
    fn observed_alive_is_true_for_a_trapped_link_exit() {
        let mut t = table();
        let a = t.spawn(SpawnOpts::default());
        let b = t.spawn(SpawnOpts::default());
        t.link(&a, &b);
        t.get_mut(&b).unwrap().flags.trap_exit = true;

        t.exit_process(&a, ExitReason::Abnormal(Term::from(7i64)));

        assert!(
            t.get(&b).unwrap().has_pending_signals(),
            "precondition: b carries the queued link-exit"
        );
        // A trapping process turns the exit into a message and lives on.
        assert!(
            t.is_alive_observed(&b),
            "a trapped link-exit must not suppress observed liveness"
        );
    }

    #[test]
    fn abnormal_exit_delivers_exit_message_to_trapping_linked_process() {
        let mut t = table();
        let a = t.spawn(SpawnOpts::default());
        let b = t.spawn(SpawnOpts::default());
        t.link(&a, &b);
        // Enable trap_exit on b.
        t.get_mut(&b).unwrap().flags.trap_exit = true;

        t.exit_process(&a, ExitReason::Abnormal(Term::from(99i64)));

        // A.15 async contract: the link-exit is queued; b (trapping) converts
        // it to a message when it drains the signal.
        let died = drain_one_exit(&mut t, &b);
        assert!(!died, "trap_exit process must not die on a link exit");
        let b_proc = t.get(&b).unwrap();
        assert_eq!(
            b_proc.inbox.message_len(),
            1,
            "trap_exit process must receive EXIT message"
        );
        assert_eq!(
            b_proc.status,
            ProcessStatus::Runnable,
            "trap_exit process must stay alive"
        );
    }

    #[test]
    fn exit_delivers_down_to_monitor_observer() {
        let mut t = table();
        let observer = t.spawn(SpawnOpts::default());
        let target = t.spawn(SpawnOpts::default());
        let r = t
            .identity_domain()
            .mint_ref([20, 0, 0])
            .expect("valid monitor ref");
        t.monitor(&observer, &target, r);

        t.exit_process(&target, ExitReason::Normal);

        // DOWN is now routed via the signal queue; the mailbox conversion
        // happens at drain time inside the interpreter's `LoopRec` handler.
        // Verify the signal queue has the DOWN, not the mailbox.
        {
            let obs_proc = t.get(&observer).unwrap();
            assert_eq!(
                obs_proc.inbox.signal_len(),
                1,
                "observer must have a Signal::Down in its signal queue"
            );
            assert_eq!(
                obs_proc.inbox.message_len(),
                0,
                "mailbox is empty before the signal is drained"
            );
        }

        // Verify the Signal::Down has the expected shape by peeking at it.
        let obs_proc = t.get_mut(&observer).unwrap();
        let sig = obs_proc.next_signal().expect("one pending signal");
        assert!(
            matches!(sig, Signal::Down { .. }),
            "pending signal must be Signal::Down; got {:?}",
            sig
        );
    }

    #[test]
    fn exit_does_not_kill_monitor_target_when_observer_exits() {
        // Monitors are unidirectional: the target is NOT affected when the
        // observer exits (only the observer receives DOWN on the target's exit).
        let mut t = table();
        let observer = t.spawn(SpawnOpts::default());
        let target = t.spawn(SpawnOpts::default());
        let r = t
            .identity_domain()
            .mint_ref([30, 0, 0])
            .expect("valid monitor ref");
        t.monitor(&observer, &target, r);

        // Observer exits: target should be unaffected.
        t.exit_process(&observer, ExitReason::Abnormal(Term::from(1i64)));

        assert!(t.contains(&target), "target must survive observer's exit");
        let tgt = t.get(&target).unwrap();
        assert_eq!(
            tgt.inbox.message_len(),
            0,
            "target must receive no messages"
        );
    }

    #[test]
    fn exit_clears_stale_monitors_in_on_targets() {
        // When a watcher exits, its `monitors_out` entries reference targets
        // whose `monitors_in` still point at the dead watcher. Without the
        // symmetric cleanup, a later exit on the target would walk the stale
        // ref + dead-watcher tuple and could deliver DOWN to a reused pid.
        // This is the supervisor `unexpected DOWN` symptom (H1 from the
        // post-v0.5 backlog diagnosis).
        let mut t = table();
        let observer = t.spawn(SpawnOpts::default());
        let target = t.spawn(SpawnOpts::default());
        let r = t
            .identity_domain()
            .mint_ref([31, 0, 0])
            .expect("valid monitor ref");
        t.monitor(&observer, &target, r.clone());

        // Pre-condition: target's monitors_in has the ref + watcher tuple.
        let in_before = t.get(&target).unwrap().rare_opt().unwrap();
        assert_eq!(
            in_before.monitors_in.len(),
            1,
            "monitor must register on target"
        );
        assert_eq!(in_before.monitors_in.get(&r), Some(&observer));

        // Observer exits.
        t.exit_process(&observer, ExitReason::Abnormal(Term::from(1i64)));

        // Post-condition: target's monitors_in has the entry cleared.
        let in_after_len = t
            .get(&target)
            .unwrap()
            .rare_opt()
            .map_or(0, |r| r.monitors_in.len());
        assert!(
            in_after_len == 0,
            "target's monitors_in must be cleared after observer exits"
        );
    }

    #[test]
    fn exit_drains_alias_table_entries_for_dead_pid() {
        // Aliases owned by a dying process must be removed from alias_table on
        // exit. Without the retain sweep, stale entries accumulate and
        // send_to(Ref) silently drops messages while burning a map lookup per
        // send attempt.
        let mut t = table();
        let owner = t.spawn(SpawnOpts::default());
        let other = t.spawn(SpawnOpts::default());

        let r1 = t
            .identity_domain()
            .mint_ref([50, 0, 0])
            .expect("valid first alias");
        let r2 = t
            .identity_domain()
            .mint_ref([51, 0, 0])
            .expect("valid second alias");
        let r3 = t
            .identity_domain()
            .mint_ref([52, 0, 0])
            .expect("valid surviving alias");

        // Manually insert alias entries -- bypasses any higher-level alias
        // creation logic and tests the table invariant directly.
        t.insert_alias(r1.clone(), owner.clone());
        t.insert_alias(r2.clone(), owner.clone());
        t.insert_alias(r3.clone(), other.clone());

        assert_eq!(
            t.alias_registry_handle()
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .len(),
            3,
            "pre-condition: three aliases"
        );

        // Exit the owner process.
        t.exit_process(&owner, ExitReason::Normal);

        // r1 and r2 must be gone; r3 (owned by `other`) must survive.
        assert!(
            t.resolve_alias(&r1).is_none(),
            "r1 (owned by exited pid) must be removed from alias_table"
        );
        assert!(
            t.resolve_alias(&r2).is_none(),
            "r2 (owned by exited pid) must be removed from alias_table"
        );
        assert!(
            t.resolve_alias(&r3).is_some(),
            "r3 (owned by live pid) must remain in alias_table"
        );
        assert_eq!(
            t.alias_registry_handle()
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .len(),
            1,
            "alias_table must have exactly one entry left"
        );
    }

    // -----------------------------------------------------------------------
    // Local name registry
    // -----------------------------------------------------------------------

    #[test]
    fn register_name_and_whereis_roundtrip() {
        let at = Arc::new(AtomTable::default());
        let mut t = ProcessTable::new(Arc::clone(&at));
        let pid = t.spawn(SpawnOpts::default());
        let name = at.intern("shell").unwrap();

        t.register_name(name.clone(), pid.clone()).unwrap();

        assert_eq!(
            t.whereis_name(&name),
            Some(RegName::Pid(pid.clone())),
            "whereis must return the registered pid"
        );
        assert_eq!(
            t.name_of_pid(&pid),
            Some(name),
            "name_of_pid must return the registered name"
        );
    }

    /// A live pid homed on a SIBLING scheduler registers like any other.
    ///
    /// `register_name` used to require the target to be resident in the
    /// caller's own table, so above N=1 schedulers `erlang:register/2` failed
    /// with `notalive` purely on where the target happened to be homed --
    /// while `is_process_alive/1`, which consults the node-global live set,
    /// answered `true` for the same pid. ExUnit's `CaptureServer` restores
    /// `:standard_error` from whichever process drains the capture, and hit
    /// exactly this: `could not register #PID<...> with name :standard_error
    /// because it is not alive`, aborting Elixir and Phoenix suites mid-run.
    #[test]
    fn register_name_accepts_a_sibling_owned_live_pid() {
        let at = Arc::new(AtomTable::default());
        let mut t = ProcessTable::new(Arc::clone(&at));
        let mut sibling_owner = sibling_table(&t, Arc::clone(&at));
        let sibling = sibling_owner.spawn(SpawnOpts::default());
        assert!(
            !t.contains(&sibling),
            "the pid must be non-resident for this test to mean anything"
        );
        assert!(
            t.is_alive_observed(&sibling),
            "the joined PID directory must publish the sibling-owned pid"
        );
        let name = at.intern("standard_error").unwrap();

        t.register_name(name.clone(), sibling.clone())
            .expect("a live sibling-owned pid is registrable");

        assert_eq!(t.whereis_name(&name), Some(RegName::Pid(sibling)));
    }

    /// ...and one that has left the live set is still `notalive`.
    #[test]
    fn register_name_rejects_a_sibling_pid_that_is_not_live() {
        let at = Arc::new(AtomTable::default());
        let mut t = ProcessTable::new(Arc::clone(&at));
        let sibling = t
            .identity_domain()
            .mint_pid(9002, 0)
            .expect("valid sibling pid");
        let name = at.intern("standard_error").unwrap();

        assert_eq!(
            t.register_name(name.clone(), sibling),
            Err(NameRegError::ProcessNotAlive),
            "dropping the residency check must not drop the liveness check"
        );
        assert_eq!(t.whereis_name(&name), None);
    }

    #[test]
    fn register_port_and_whereis_roundtrip() {
        // OTP register.c::erts_register_name accepts an internal PORT as well
        // as a pid; erts_whereis_name_to_id returns the port id. The live
        // registry must round-trip a registered port name back to the port.
        let at = Arc::new(AtomTable::default());
        let mut t = ProcessTable::new(Arc::clone(&at));
        let port = t
            .identity_domain()
            .mint_port(7)
            .expect("valid local registered port");
        let name = at.intern("my_port").unwrap();

        t.register_port(name.clone(), port.clone()).unwrap();

        assert_eq!(
            t.whereis_name(&name),
            Some(RegName::Port(port.clone())),
            "whereis must return the registered port"
        );
        assert_eq!(
            t.name_of_port(&port),
            Some(name.clone()),
            "name_of_port must return the registered name"
        );
        assert_eq!(t.unregister_port(&port), Some(name.clone()));
        assert_eq!(t.whereis_name(&name), None);
        assert_eq!(t.name_of_port(&port), None);
    }

    #[test]
    fn exiting_target_fails_unfinished_system_task() {
        let mut t = table();
        let requester = t.spawn(SpawnOpts::default());
        let target = t.spawn(SpawnOpts::default());
        t.get_mut(&target).unwrap().push_signal(Signal::SystemTask {
            request_id: Term::int(91),
            requester: requester.clone(),
            kind: SystemTaskKind::GarbageCollect {
                mode: crate::GcRequest::Major,
            },
        });

        t.exit_process(&target, ExitReason::Normal);

        let messages = t.get(&requester).unwrap().inbox.peek_all();
        assert_eq!(messages.len(), 1);
        let ReprView::Tuple(reply) = messages[0].view() else {
            panic!("system-task failure must be a tuple");
        };
        assert_eq!(reply.len(), 3);
        assert!(
            matches!(reply[0].view(), ReprView::Atom(a) if a.atom().as_str() == "garbage_collect")
        );
        assert_eq!(reply[1], Term::int(91));
        assert!(matches!(reply[2].view(), ReprView::Atom(a) if a.atom().as_str() == "false"));
    }

    #[test]
    fn register_port_duplicate_name_returns_error() {
        // A name already held (by a pid here) cannot be re-registered to a port.
        let at = Arc::new(AtomTable::default());
        let mut t = ProcessTable::new(Arc::clone(&at));
        let pid = t.spawn(SpawnOpts::default());
        let port = t.identity_domain().mint_port(11).expect("valid local port");
        let name = at.intern("contested").unwrap();

        t.register_name(name.clone(), pid).unwrap();
        let err = t.register_port(name, port).unwrap_err();
        assert_eq!(err, NameRegError::NameAlreadyRegistered);
    }

    #[test]
    fn register_port_already_named_returns_error() {
        // OTP: a port that already holds a name (r.pt->common.u.alive.reg)
        // cannot be registered under a second name.
        let at = Arc::new(AtomTable::default());
        let mut t = ProcessTable::new(Arc::clone(&at));
        let port = t.identity_domain().mint_port(13).expect("valid local port");
        let n1 = at.intern("port_one").unwrap();
        let n2 = at.intern("port_two").unwrap();

        t.register_port(n1, port.clone()).unwrap();
        let err = t.register_port(n2, port).unwrap_err();
        assert_eq!(err, NameRegError::PidAlreadyNamed);
    }

    #[test]
    fn unregister_frees_port_name() {
        let at = Arc::new(AtomTable::default());
        let mut t = ProcessTable::new(Arc::clone(&at));
        let port = t.identity_domain().mint_port(17).expect("valid local port");
        let name = at.intern("ephemeral_port").unwrap();

        t.register_port(name.clone(), port).unwrap();
        assert!(t.unregister_name(&name));
        assert_eq!(t.whereis_name(&name), None);
    }

    #[test]
    fn register_name_duplicate_name_returns_error() {
        let at = Arc::new(AtomTable::default());
        let mut t = ProcessTable::new(Arc::clone(&at));
        let p1 = t.spawn(SpawnOpts::default());
        let p2 = t.spawn(SpawnOpts::default());
        let name = at.intern("shell").unwrap();

        t.register_name(name.clone(), p1).unwrap();
        let err = t.register_name(name, p2).unwrap_err();
        assert_eq!(err, NameRegError::NameAlreadyRegistered);
    }

    #[test]
    fn register_name_pid_already_named_returns_error() {
        let at = Arc::new(AtomTable::default());
        let mut t = ProcessTable::new(Arc::clone(&at));
        let pid = t.spawn(SpawnOpts::default());
        let n1 = at.intern("name_one").unwrap();
        let n2 = at.intern("name_two").unwrap();

        t.register_name(n1, pid.clone()).unwrap();
        let err = t.register_name(n2, pid).unwrap_err();
        assert_eq!(err, NameRegError::PidAlreadyNamed);
    }

    #[test]
    fn register_name_dead_pid_returns_error() {
        let at = Arc::new(AtomTable::default());
        let mut t = ProcessTable::new(Arc::clone(&at));
        let name = at.intern("ghost").unwrap();
        let dead = t
            .identity_domain()
            .mint_pid(9999, 9999)
            .expect("valid absent local pid");

        let err = t.register_name(name, dead).unwrap_err();
        assert_eq!(err, NameRegError::ProcessNotAlive);
    }

    #[test]
    fn register_name_rejects_exiting_and_exited_process_records() {
        let at = Arc::new(AtomTable::default());
        let mut t = ProcessTable::new(Arc::clone(&at));
        let pid = t.spawn(SpawnOpts::default());

        t.get_mut(&pid)
            .unwrap()
            .transition_to_exiting(ExitStatusReason { is_normal: true });
        assert_eq!(
            t.register_name(at.intern("exiting_name").unwrap(), pid.clone()),
            Err(NameRegError::ProcessNotAlive)
        );

        t.get_mut(&pid).unwrap().transition_to_exited();
        assert_eq!(
            t.register_name(at.intern("exited_name").unwrap(), pid),
            Err(NameRegError::ProcessNotAlive)
        );
    }

    #[test]
    fn register_name_rejects_a_process_observed_dead_from_queued_exit() {
        let at = Arc::new(AtomTable::default());
        let mut t = ProcessTable::new(Arc::clone(&at));
        let source = t.spawn(SpawnOpts::default());
        let target = t.spawn(SpawnOpts::default());
        t.link(&source, &target);
        t.exit_process(&source, ExitReason::Abnormal(Term::from(42i64)));

        assert!(
            !t.is_alive_observed(&target),
            "the queued fatal link exit makes the target observably dead"
        );
        assert_eq!(
            t.register_name(at.intern("doomed_name").unwrap(), target),
            Err(NameRegError::ProcessNotAlive)
        );
    }

    #[test]
    fn unregister_name_returns_true_when_present() {
        let at = Arc::new(AtomTable::default());
        let mut t = ProcessTable::new(Arc::clone(&at));
        let pid = t.spawn(SpawnOpts::default());
        let name = at.intern("kernel").unwrap();

        t.register_name(name.clone(), pid).unwrap();
        assert!(t.unregister_name(&name));
        assert_eq!(t.whereis_name(&name), None);
    }

    #[test]
    fn unregister_name_returns_false_when_absent() {
        let at = Arc::new(AtomTable::default());
        let mut t = ProcessTable::new(Arc::clone(&at));
        let name = at.intern("nobody").unwrap();
        assert!(!t.unregister_name(&name));
    }

    #[test]
    fn registered_names_lists_all_names() {
        let at = Arc::new(AtomTable::default());
        let mut t = ProcessTable::new(Arc::clone(&at));
        let p1 = t.spawn(SpawnOpts::default());
        let p2 = t.spawn(SpawnOpts::default());
        let n1 = at.intern("alpha").unwrap();
        let n2 = at.intern("beta").unwrap();

        t.register_name(n1, p1).unwrap();
        t.register_name(n2, p2).unwrap();

        let mut names: Vec<String> = t
            .registered_names()
            .iter()
            .map(|a| a.atom().as_str().to_owned())
            .collect();
        names.sort();
        assert_eq!(names, vec!["alpha", "beta"]);
    }

    /// Render every BEAM-observable effect one exit had on the survivors.
    ///
    /// PIDs and refs are normalised to fixture indexes so the snapshot is
    /// stable, and signals are rendered by kind and origin rather than by
    /// `Debug`, so the pin survives a field being added to a signal but fails
    /// when a signal stops arriving, arrives twice, or arrives in a different
    /// order.
    fn exit_survivor_snapshot(
        table: &ProcessTable,
        pids: &[Pid],
        refs: &[DreamRef],
    ) -> Vec<String> {
        let index = |pid: &Pid| {
            pids.iter()
                .position(|candidate| candidate == pid)
                .map_or_else(|| "?".to_owned(), |at| at.to_string())
        };
        let ref_index = |value: &DreamRef| {
            refs.iter()
                .position(|candidate| candidate == value)
                .map_or_else(|| "?".to_owned(), |at| at.to_string())
        };
        let mut rows = Vec::new();
        for (at, pid) in pids.iter().enumerate() {
            let Some(process) = table.get(pid) else {
                rows.push(format!("{at}: gone"));
                continue;
            };
            let signals: Vec<String> = process
                .inbox
                .signal_iter()
                .map(|signal| match signal {
                    Signal::Exit {
                        from, link_exit, ..
                    } => format!("Exit(from={},link={link_exit})", index(from)),
                    Signal::Down { ref_id, .. } => format!("Down({})", ref_index(ref_id)),
                    Signal::Link { from } => format!("Link({})", index(from)),
                    Signal::Unlink { from, .. } => format!("Unlink({})", index(from)),
                    Signal::UnlinkAck { from, .. } => format!("UnlinkAck({})", index(from)),
                    Signal::Monitor { ref_id, .. } => format!("Monitor({})", ref_index(ref_id)),
                    Signal::Demonitor { .. } => "Demonitor".to_owned(),
                    other => signal_kind_name(other).to_string(),
                })
                .collect();
            let rare = process.rare_opt();
            let mut links: Vec<String> = rare
                .map(|rare| rare.links.iter().map(&index).collect())
                .unwrap_or_default();
            links.sort();
            let mut monitors_out: Vec<String> = rare
                .map(|rare| rare.monitors_out.keys().map(&ref_index).collect())
                .unwrap_or_default();
            monitors_out.sort();
            let mut monitors_in: Vec<String> = rare
                .map(|rare| rare.monitors_in.keys().map(&ref_index).collect())
                .unwrap_or_default();
            monitors_in.sort();
            let mut suspenders: Vec<String> = rare
                .map(|rare| rare.suspenders.iter().map(|(pid, _)| index(pid)).collect())
                .unwrap_or_default();
            suspenders.sort();
            let mut suspending: Vec<String> = rare
                .map(|rare| rare.suspending.iter().map(&index).collect())
                .unwrap_or_default();
            suspending.sort();
            rows.push(format!(
                "{at}: status={:?} mailbox={} signals=[{}] links=[{}] mon_out=[{}] \
                 mon_in=[{}] suspenders=[{}] suspending=[{}]",
                process.status,
                process.inbox.peek_all().len(),
                signals.join(","),
                links.join(","),
                monitors_out.join(","),
                monitors_in.join(","),
                suspenders.join(","),
                suspending.join(","),
            ));
        }
        rows
    }

    fn signal_kind_name(signal: &Signal) -> &'static str {
        match signal {
            Signal::Exit { .. } => "Exit",
            Signal::Down { .. } => "Down",
            Signal::Link { .. } => "Link",
            Signal::Unlink { .. } => "Unlink",
            Signal::UnlinkAck { .. } => "UnlinkAck",
            Signal::Monitor { .. } => "Monitor",
            Signal::Demonitor { .. } => "Demonitor",
            _ => "Other",
        }
    }

    /// Pin what one exit does to every relationship it participates in.
    ///
    /// `exit_process` is the largest and most interleaved function in the
    /// crate, and the resident-store switch has to run its effects under a
    /// different owner. Whatever shape that takes - re-threading the walk over
    /// a disjoint `(state, residents)` split, or capturing effects and
    /// applying them through `ResidentOps` - the observable result must not
    /// move. This is the ratchet for that: a rich fixture where the dying
    /// process is simultaneously a linker, a monitored target, a watcher, a
    /// suspender, a suspend target, and a registered name.
    ///
    /// It is deliberately a whole-survivor-state snapshot rather than a set of
    /// narrow assertions. A refactor that drops one DOWN, delivers an EXIT
    /// twice, or reorders two signals into one mailbox fails here, and those
    /// are exactly the divergences a 2000-line re-thread can introduce
    /// silently.
    #[test]
    fn exit_process_effects_on_every_relationship_are_pinned() {
        let atoms = Arc::new(AtomTable::default());
        let mut table = ProcessTable::new(Arc::clone(&atoms));
        // 0 dies. 1 links and traps. 2 links without trapping. 3 watches 0.
        // 0 watches 4. 5 suspends 0. 0 suspends 6.
        let pids: Vec<Pid> = (0..7).map(|_| table.spawn(SpawnOpts::default())).collect();
        let refs: Vec<DreamRef> = (0..2).map(|_| table.mint_ref()).collect();

        table.get_mut(&pids[1]).unwrap().flags.trap_exit = true;
        table.get_mut(&pids[3]).unwrap().status = ProcessStatus::Waiting;
        assert!(table.link(&pids[0], &pids[1]));
        assert!(table.link(&pids[0], &pids[2]));
        assert!(table.monitor(&pids[3], &pids[0], refs[0].clone()).is_some());
        assert!(table.monitor(&pids[0], &pids[4], refs[1].clone()).is_some());
        assert_eq!(table.suspend_target(&pids[5], &pids[0]), 1);
        assert_eq!(table.suspend_target(&pids[0], &pids[6]), 1);
        let name = atoms.intern("dying").expect("atom table capacity");
        table.register_name(name.clone(), pids[0].clone()).unwrap();
        let _ = table.take_pending_wakeups();

        table.exit_process(
            &pids[0],
            ExitReason::Abnormal(Term::atom(erly_symbols::Atom::known("boom"))),
        );

        let mut wakes: Vec<String> = table
            .take_pending_wakeups()
            .iter()
            .map(|pid| {
                pids.iter()
                    .position(|candidate| candidate == pid)
                    .map_or_else(|| "?".to_owned(), |at| at.to_string())
            })
            .collect();
        wakes.sort();
        wakes.dedup();

        assert_eq!(table.whereis_name(&name), None, "the name is released");
        assert_eq!(
            exit_survivor_snapshot(&table, &pids, &refs),
            vec![
                "0: gone".to_owned(),
                // The trapping linker keeps the link half until it drains the
                // queued EXIT; the signal is what it observes.
                "1: status=Runnable mailbox=0 signals=[Exit(from=0,link=true)] links=[0] \
                 mon_out=[] mon_in=[] suspenders=[] suspending=[]"
                    .to_owned(),
                "2: status=Runnable mailbox=0 signals=[Exit(from=0,link=true)] links=[0] \
                 mon_out=[] mon_in=[] suspenders=[] suspending=[]"
                    .to_owned(),
                // The watcher was parked in receive and is woken by its DOWN.
                "3: status=Runnable mailbox=0 signals=[Down(0)] links=[] mon_out=[0] \
                 mon_in=[] suspenders=[] suspending=[]"
                    .to_owned(),
                // The dying process was watching 4: that half is retired, so no
                // stale monitors_in survives to be walked on 4's own exit.
                "4: status=Runnable mailbox=0 signals=[] links=[] mon_out=[] mon_in=[] \
                 suspenders=[] suspending=[]"
                    .to_owned(),
                // 5 was suspending the dead process: its origin half is dropped.
                "5: status=Runnable mailbox=0 signals=[] links=[] mon_out=[] mon_in=[] \
                 suspenders=[] suspending=[]"
                    .to_owned(),
                // 6 was suspended BY the dead process and must be released, or
                // it is wedged off the run queue forever.
                "6: status=Runnable mailbox=0 signals=[] links=[] mon_out=[] mon_in=[] \
                 suspenders=[] suspending=[]"
                    .to_owned(),
            ],
            "wakes={wakes:?}"
        );
    }

    /// The name-target DOWN arm, pinned end to end.
    ///
    /// The exit walk retains the name object but leaves tag, priority, alias,
    /// and observer-half retirement to the ordinary DOWN drain. This proves a
    /// name monitor cannot bypass process-signal ordering.
    #[test]
    fn exit_routes_name_target_downs_through_the_ordered_signal_queue() {
        let atoms = Arc::new(AtomTable::default());
        let mut table = ProcessTable::new(Arc::clone(&atoms));
        let dying = table.spawn(SpawnOpts::default());
        // `plain` watches by name with a custom tag and is parked in receive.
        // `prioritised` watches by name with EEP-76 priority and already holds
        // an ordinary message, so the DOWN has somewhere to jump ahead of.
        let plain = table.spawn(SpawnOpts::default());
        let prioritised = table.spawn(SpawnOpts::default());
        let name = atoms.intern("named_server").expect("atom table capacity");
        table
            .register_name(name.clone(), dying.clone())
            .expect("the name is free");

        let plain_ref = table.mint_ref();
        let priority_ref = table.mint_ref();
        table.monitor_tags.insert(
            plain_ref.clone(),
            OffHeapTerm::detach(&Term::atom(erly_symbols::Atom::known("watching"))),
        );
        assert!(table.monitor_by_name(&plain, &name, plain_ref.clone()));
        assert!(table.monitor_by_name(&prioritised, &name, priority_ref.clone()));
        table
            .get_mut(&prioritised)
            .expect("resident")
            .rare_mut()
            .priority_monitors_out
            .insert(priority_ref.clone());
        assert!(table.send(
            &prioritised,
            Term::atom(erly_symbols::Atom::known("earlier"))
        ));
        table.get_mut(&plain).expect("resident").status = ProcessStatus::Waiting;
        let _ = table.take_pending_wakeups();

        table.exit_process(
            &dying,
            ExitReason::Abnormal(Term::atom(erly_symbols::Atom::known("boom"))),
        );

        assert_eq!(
            table.take_pending_wakeups(),
            vec![plain.clone()],
            "only the parked watcher is nominated for a wake"
        );
        assert!(table.monitor_tags.contains_key(&plain_ref));

        let plain_proc = table.get(&plain).expect("the watcher survives");
        assert_eq!(plain_proc.status, ProcessStatus::Runnable);
        assert!(
            matches!(
                plain_proc.inbox.signal_iter().next(),
                Some(Signal::Down {
                    ref_id,
                    object: crate::MonitorObject::Name { name: got_name, .. },
                    ..
                }) if ref_id == &plain_ref && got_name == &name
            ),
            "a name-target DOWN retains its object on the ordinary signal path"
        );
        assert!(
            plain_proc
                .rare_opt()
                .expect("the watcher retains its monitor cluster")
                .monitors_out
                .contains_key(&plain_ref),
            "the observer half remains authoritative until signal drain"
        );
        let plain_mailbox = plain_proc.inbox.peek_all();
        assert!(plain_mailbox.is_empty());

        let priority_mailbox = table
            .get(&prioritised)
            .expect("the prioritised watcher survives")
            .inbox
            .peek_all();
        assert_eq!(priority_mailbox.len(), 1);
        assert!(
            !format!("{:?}", priority_mailbox[0]).contains("DOWN"),
            "the name DOWN cannot bypass the queued earlier signal boundary"
        );
        assert!(matches!(
            table
                .get(&prioritised)
                .expect("the prioritised watcher survives")
                .inbox
                .signal_iter()
                .next(),
            Some(Signal::Down {
                ref_id,
                object: crate::MonitorObject::Name { name: got_name, .. },
                ..
            }) if ref_id == &priority_ref && got_name == &name
        ));
    }

    #[test]
    fn name_monitor_reassignment_demonitors_the_exact_original_ref() {
        let atoms = Arc::new(AtomTable::new(0));
        let mut table = ProcessTable::new(Arc::clone(&atoms));
        let observer = table.spawn(SpawnOpts::default());
        let original = table.spawn(SpawnOpts::default());
        let replacement = table.spawn(SpawnOpts::default());
        let name = AtomIndex::pack(erly_symbols::Atom::known("reassigned_monitor_target"), 0, 0);
        let node = AtomIndex::pack(table.local_node(), 0, 0);
        let original_ref = table.mint_ref();
        let replacement_ref = table.mint_ref();
        let replacement_self_ref = table.mint_ref();

        table
            .register_name(name.clone(), original.clone())
            .expect("register the original target");
        assert!(table.monitor_by_name(&observer, &name, original_ref.clone()));
        let original_target = OutgoingMonitorTarget::Name {
            name: name.clone(),
            node: node.clone(),
            resolved_local_pid: Some(original.clone()),
        };
        assert_eq!(
            table
                .get(&observer)
                .and_then(Process::rare_opt)
                .and_then(|rare| rare.monitors_out.get(&original_ref)),
            Some(&original_target),
            "the table owner publishes the complete creation-time name target"
        );

        assert!(table.unregister_name(&name));
        table
            .register_name(name.clone(), replacement.clone())
            .expect("reassign the name");
        assert!(table.monitor_by_name(&observer, &name, replacement_ref.clone()));
        let replacement_target = OutgoingMonitorTarget::Name {
            name: name.clone(),
            node: node.clone(),
            resolved_local_pid: Some(replacement.clone()),
        };
        assert_eq!(
            table
                .get(&observer)
                .and_then(Process::rare_opt)
                .and_then(|rare| rare.monitors_out.get(&replacement_ref)),
            Some(&replacement_target),
            "the later ref captures the replacement without rewriting the first"
        );
        assert!(table.monitor_by_name(&replacement, &name, replacement_self_ref.clone()));
        assert_eq!(
            table
                .get(&replacement)
                .and_then(Process::rare_opt)
                .and_then(|rare| rare.monitors_out.get(&replacement_self_ref)),
            Some(&replacement_target),
            "the table self-monitor route publishes the same complete name target"
        );

        assert!(table.demonitor_target(
            &observer,
            &original_target,
            &MonitorRef(original_ref.clone()),
            false,
        ));
        let observer_rare = table
            .get(&observer)
            .and_then(Process::rare_opt)
            .expect("the observer retains its second monitor");
        assert!(!observer_rare.monitors_out.contains_key(&original_ref));
        assert_eq!(
            observer_rare.monitors_out.get(&replacement_ref),
            Some(&replacement_target),
            "demonitoring the original ref cannot follow the reassigned name"
        );
        assert!(
            table
                .get(&original)
                .and_then(Process::rare_opt)
                .is_some_and(|rare| !rare.monitors_in.contains_key(&original_ref))
        );
        assert!(
            table
                .get(&replacement)
                .and_then(Process::rare_opt)
                .is_some_and(|rare| rare.monitors_in.contains_key(&replacement_ref))
        );
        table.exit_process(&replacement, ExitReason::Abnormal(Term::int(73)));
        assert!(
            table
                .get(&observer)
                .expect("the observer survives the replacement")
                .inbox
                .signal_iter()
                .any(|signal| matches!(
                    signal,
                    Signal::Down {
                        ref_id,
                        object: crate::MonitorObject::Name {
                            name: down_name,
                            node: down_node,
                        },
                        reason,
                    } if ref_id == &replacement_ref
                        && down_name == &name
                        && down_node == &node
                        && reason == &Term::int(73)
                )),
            "exit preserves the exact name and VM-owned node at a full atom cap"
        );
        assert!(
            atoms.is_empty(),
            "monitor setup and DOWN routing cannot admit VM-owned node identity"
        );
    }

    #[test]
    fn exit_process_frees_registered_name() {
        // OTP: erts_continue_exit_process calls unregister_process which clears
        // proc->common.u.alive.reg. Mirror: exit_process must clean up name_to_pid
        // and pid_to_name so the name is immediately available for re-registration.
        let at = Arc::new(AtomTable::default());
        let mut t = ProcessTable::new(Arc::clone(&at));
        let pid = t.spawn(SpawnOpts::default());
        let name = at.intern("dying_server").unwrap();

        t.register_name(name.clone(), pid.clone()).unwrap();
        t.exit_process(&pid, ExitReason::Normal);

        assert_eq!(
            t.whereis_name(&name),
            None,
            "name must be freed after registered process exits"
        );

        // The name is now free to register again.
        let new_pid = t.spawn(SpawnOpts::default());
        t.register_name(name, new_pid)
            .expect("re-register after exit must succeed");
    }

    #[test]
    fn linked_exit_enqueues_signal_for_async_trap_exit_handling() {
        // A.15: trap_exit flag race. When a linked process Q exits, the exit
        // must be delivered to P as a QUEUED Signal::Exit (async), NOT applied
        // synchronously reading P's trap_exit at Q's exit instant. Otherwise a
        // process that is about to call `process_flag(trap_exit, true)` and
        // then `receive` the EXIT cannot win the race -- it would be killed
        // before it ever flips the flag.
        //
        // OTP: `erl_proc_sig_queue.c:4738` -- the F_TRAP_EXIT check happens
        // when the receiving process HANDLES the signal from its queue, not
        // when the dying process sends it. The flag is read late.
        //
        // We model the race by leaving P non-trapping at Q's exit instant, then
        // flipping trap_exit AFTER the exit propagated, then draining P's signal
        // queue. P must convert the queued EXIT to a message and survive.
        let mut t = table();
        let p = t.spawn(SpawnOpts::default());
        let q = t.spawn(SpawnOpts::default());
        t.link(&p, &q);
        // P is NOT trapping exits at the instant Q dies.
        assert!(!t.get(&p).unwrap().flags.trap_exit);

        t.exit_process(&q, ExitReason::Abnormal(Term::from(7i64)));

        // P must still be alive: the exit was queued, not applied synchronously.
        assert!(
            t.contains(&p),
            "linked exit must be queued so P survives long enough to trap it"
        );
        // P now flips trap_exit (winning the race) and drains its signal queue.
        t.get_mut(&p).unwrap().flags.trap_exit = true;

        let sig = t
            .get_mut(&p)
            .unwrap()
            .next_signal()
            .expect("queued EXIT signal must be present");
        assert!(
            matches!(
                sig,
                crate::Signal::Exit {
                    link_exit: true,
                    ..
                }
            ),
            "queued signal must be a link exit"
        );
        // Apply it now that trap_exit is set: it must become a message, not kill.
        let (from, reason, link_exit, normal_kills) = match sig {
            crate::Signal::Exit {
                from,
                reason,
                link_exit,
                normal_kills,
                trace_token: _,
                priority: _,
            } => (from, reason, link_exit, normal_kills),
            _ => unreachable!(),
        };
        let at = Arc::clone(&t.atom_table);
        let p_proc = t.get_mut(&p).unwrap();
        let died = SignalDispatch::deliver_exit_signal(
            p_proc,
            &from,
            reason,
            link_exit,
            normal_kills,
            &at,
        );
        assert!(
            !died,
            "with trap_exit set, the EXIT must convert to a message"
        );
        assert_eq!(
            t.get(&p).unwrap().inbox.message_len(),
            1,
            "P (now trapping) must receive {{'EXIT', Q, Reason}}"
        );
    }

    #[test]
    fn exit_cleanup_reports_noproc_for_a_queued_link() {
        let mut t = table();
        let source = t.spawn(SpawnOpts::default());
        let target = t.spawn(SpawnOpts::default());
        t.get_mut(&target)
            .expect("target is alive")
            .push_signal(Signal::Link {
                from: source.clone(),
            });

        t.exit_process(
            &target,
            ExitReason::Abnormal(Term::atom(erly_symbols::Atom::known("boom"))),
        );

        assert!(matches!(
            t.get(&source)
                .expect("source remains alive until it drains the exit")
                .inbox
                .signal_iter()
                .next(),
            Some(Signal::Exit {
                from,
                reason: ExitReason::Abnormal(reason),
                link_exit: true,
                ..
            }) if from == &target
                && *reason == Term::atom_indexed(t.atom_table().intern("noproc").expect("atom cap"))
        ));
    }

    #[test]
    fn exit_cleanup_preserves_queued_link_then_unlink_result_order() {
        let mut t = table();
        let source = t.spawn(SpawnOpts::default());
        let target = t.spawn(SpawnOpts::default());
        {
            let rare = t.get_mut(&source).expect("source is alive").rare_mut();
            rare.links.insert(target.clone());
            rare.links_unlinking.insert(target.clone(), 17);
        }
        let target_process = t.get_mut(&target).expect("target is alive");
        target_process.push_signal(Signal::Link {
            from: source.clone(),
        });
        target_process.push_signal(Signal::Unlink {
            from: source.clone(),
            id: 17,
        });

        t.exit_process(
            &target,
            ExitReason::Abnormal(Term::atom(erly_symbols::Atom::known("boom"))),
        );

        let queued: Vec<_> = t
            .get(&source)
            .expect("source remains alive")
            .inbox
            .signal_iter()
            .collect();
        assert!(
            matches!(queued.as_slice(), [
                Signal::Exit {
                    from: exit_from,
                    reason: ExitReason::Abnormal(reason),
                    link_exit: true,
                    ..
                },
                Signal::UnlinkAck { from: ack_from, id: 17 },
            ] if exit_from == &target
                && ack_from == &target
                && *reason == Term::atom_indexed(t.atom_table().intern("noproc").expect("atom cap"))),
            "exit cleanup preserves Link then Unlink acknowledgement order"
        );
    }

    #[test]
    fn exit_cleanup_emits_down_before_discarding_a_later_demonitor() {
        let mut t = table();
        let observer = t.spawn(SpawnOpts::default());
        let target = t.spawn(SpawnOpts::default());
        let monitor_ref = t
            .identity_domain()
            .mint_ref([77, 0, 0])
            .expect("valid monitor reference");
        let target_process = t.get_mut(&target).expect("target is alive");
        target_process.push_signal(Signal::Monitor {
            ref_id: monitor_ref.clone(),
            by: observer.clone(),
            registered_name: None,
        });
        target_process.push_signal(Signal::Demonitor {
            ref_id: monitor_ref.clone(),
        });

        t.exit_process(
            &target,
            ExitReason::Abnormal(Term::atom(erly_symbols::Atom::known("boom"))),
        );

        let noproc = Term::atom_indexed(t.atom_table().intern("noproc").expect("atom cap"));
        let downs = t
            .get(&observer)
            .expect("observer remains alive")
            .inbox
            .signal_iter()
            .filter(|signal| {
                matches!(
                    signal,
                    Signal::Down { ref_id, reason, .. }
                        if ref_id == &monitor_ref && reason == &noproc
                )
            })
            .count();
        assert_eq!(
            downs, 1,
            "queued Monitor reports noproc before the later Demonitor is discarded"
        );
    }

    #[test]
    fn exit_cleanup_reports_noproc_for_a_queued_monitor() {
        let mut t = table();
        let observer = t.spawn(SpawnOpts::default());
        let target = t.spawn(SpawnOpts::default());
        let registered_name = t
            .atom_table()
            .intern("queued_name_target")
            .expect("atom cap");
        let monitor_ref = t
            .identity_domain()
            .mint_ref([78, 0, 0])
            .expect("valid monitor reference");
        t.get_mut(&target)
            .expect("target is alive")
            .push_signal(Signal::Monitor {
                ref_id: monitor_ref.clone(),
                by: observer.clone(),
                registered_name: Some(registered_name.clone()),
            });

        t.exit_process(
            &target,
            ExitReason::Abnormal(Term::atom(erly_symbols::Atom::known("boom"))),
        );

        assert!(
            t.get(&observer)
                .expect("observer remains alive")
                .inbox
                .signal_iter()
                .any(|signal| matches!(
                    signal,
                    Signal::Down {
                        ref_id,
                        object: crate::MonitorObject::Name { name, .. },
                        reason,
                    }
                        if ref_id == &monitor_ref
                            && name == &registered_name
                            && *reason == Term::atom_indexed(t.atom_table().intern("noproc").expect("atom cap"))
                )),
            "the queued name monitor receives a name-shaped terminal DOWN"
        );
    }

    #[test]
    fn exit_cleanup_queues_exact_noproc_for_remote_relationships() {
        let mut t = table();
        let owner = t
            .identity_domain()
            .begin_distribution_incarnation()
            .unwrap();
        let mut reservation = dreamvm_term::NodeIdentityReservation::exact(
            erly_symbols::NodeName::parse("exit-cleanup@host").unwrap(),
            7,
        )
        .unwrap();
        t.identity_domain()
            .activate_distribution(&owner, &mut reservation)
            .unwrap();
        let target = t.spawn(SpawnOpts::default());
        let remote_node = erly_symbols::Atom::known("peer@host");
        let remote_linker = ErlPid::new(remote_node.clone(), 41, 0, 1);
        let remote_watcher = ErlPid::new(remote_node, 42, 0, 1);
        let monitor_ref =
            ErlRef::new(remote_watcher.node().clone(), 1, &[79]).expect("valid monitor ref");
        let remote_linker = Pid::external(remote_linker);
        let remote_watcher = Pid::external(remote_watcher);
        let monitor_ref = DreamRef::external(monitor_ref);
        let target_process = t.get_mut(&target).expect("target is alive");
        target_process.push_signal(Signal::Link {
            from: remote_linker.clone(),
        });
        target_process.push_signal(Signal::Monitor {
            ref_id: monitor_ref.clone(),
            by: remote_watcher.clone(),
            registered_name: None,
        });

        t.exit_process(
            &target,
            ExitReason::Abnormal(Term::atom(erly_symbols::Atom::known("boom"))),
        );

        assert_eq!(
            t.take_pending_dist_relationship_noprocs(),
            vec![
                PendingDistRelationshipNoproc::Link {
                    local: target.clone(),
                    remote: remote_linker,
                },
                PendingDistRelationshipNoproc::Monitor {
                    local: target.clone(),
                    watcher: remote_watcher,
                    ref_: monitor_ref,
                },
            ]
        );
        assert_eq!(
            t.take_pending_dist_link_exits().len(),
            1,
            "the generic exit intent remains for already-established remote relationships"
        );
    }

    /// Reverse-DOP_EXIT (link-death) back-propagation: a dying local process
    /// queues exactly one `PendingDistLinkExit` carrying the dying pid + the
    /// exit reason, so the daemon can back-propagate `{DOP_EXIT, DeadPid,
    /// RemoteLinker, Reason}` to each peer that linked to it (resolved from the
    /// per-connection `dist_links` at drain time).
    ///
    /// This is the in-process half of the Gate-1 e2e differential
    /// (`dist_remote_link_exit_propagation_matching_c_beam`): C BEAM's oracle is
    /// `boom`; before this fix `exit_process` queued nothing, so the remote
    /// linker observed `none`.
    ///
    /// The entry is parked unconditionally rather than gated on `proc.links`:
    /// when the target is killed with a still-unprocessed `Signal::Link` in its
    /// queue (the live e2e case), `proc.links` never recorded the remote linker,
    /// yet the connection `dist_links` did -- so the daemon, not the table, is
    /// the authoritative gate.
    ///
    /// OTP: `erts_proc_exit_handle_link` (`erl_process.c:14068`) ->
    /// `dist.c::erts_dsig_send_exit_tt` (`dist.c:1715`) -- `{DOP_EXIT, Local,
    /// Remote, Reason}`, NOT `DOP_EXIT2`.
    #[test]
    fn exit_process_queues_reverse_dop_exit_with_pid_and_reason() {
        // A DISTRIBUTED node: only a distributed node parks a reverse-DOP_EXIT
        // intent -- a `nonode@nohost` node has no connection/peer, so there can be
        // no remote linker and nothing to back-propagate (see `NON_DISTRIBUTED_NODE`
        // + `exit_process_skips_dist_link_exit_on_undistributed_node`).
        let domain = VmIdentityDomain::new();
        let incarnation = domain
            .begin_distribution_incarnation()
            .expect("reserve distributed test incarnation");
        let mut reservation = dreamvm_term::NodeIdentityReservation::exact(
            NodeName::parse("reverse-exit-empty-links@host").expect("valid node"),
            0,
        )
        .expect("reserve distributed identity");
        domain
            .activate_distribution(&incarnation, &mut reservation)
            .expect("activate distributed identity");
        let mut t = ProcessTable::new_in_domain(Arc::new(AtomTable::default()), domain);
        let dying = t.spawn(SpawnOpts::default());

        let reason = Term::from(99i64); // stands in for `boom`
        t.exit_process(&dying, ExitReason::Abnormal(reason.clone()));

        let pending = t.take_pending_dist_link_exits();
        assert_eq!(
            pending.len(),
            1,
            "a dying process must queue exactly one PendingDistLinkExit"
        );
        assert_eq!(
            pending[0].pid, dying,
            "the queued entry must carry the DYING pid as the DOP_EXIT From"
        );
        assert_eq!(
            pending[0].reason, reason,
            "the queued entry must carry the exit reason for the wire DOP_EXIT"
        );
    }

    /// The reverse-DOP_EXIT intent is parked even when the dying process has a
    /// remote pid in its `proc.links` set (the in-`receive`-drained case): the
    /// pid + reason are what the daemon needs; the connection `dist_links` half
    /// supplies the remote-linker fan-out. Asserts the queued reason is the
    /// abnormal reason, not coerced to `normal`.
    #[test]
    fn exit_process_reverse_dop_exit_carries_abnormal_reason() {
        // Distributed node: a remote linker only exists when distribution is up,
        // and only then is the reverse-DOP_EXIT parked (see `NON_DISTRIBUTED_NODE`).
        let domain = VmIdentityDomain::new();
        let incarnation = domain
            .begin_distribution_incarnation()
            .expect("reserve distributed test incarnation");
        let mut reservation = dreamvm_term::NodeIdentityReservation::exact(
            NodeName::parse("reverse-exit-linked@host").expect("valid node"),
            0,
        )
        .expect("reserve distributed identity");
        domain
            .activate_distribution(&incarnation, &mut reservation)
            .expect("activate distributed identity");
        let mut t = ProcessTable::new_in_domain(Arc::new(AtomTable::default()), domain.clone());
        let dying = t.spawn(SpawnOpts::default());
        // A remote linker as the inbound DOP_LINK would record it on the target.
        let peer_node = "peer@host".parse::<Atom>().expect("valid atom");
        let remote_linker = Pid::external(ErlPid::new(peer_node, 17, 0, 1));
        t.get_mut(&dying)
            .expect("dying process is alive")
            .rare_mut()
            .links
            .insert(remote_linker);

        let boom = Term::from(7i64);
        t.exit_process(&dying, ExitReason::Abnormal(boom.clone()));

        let pending = t.take_pending_dist_link_exits();
        assert_eq!(pending.len(), 1, "one reverse-exit intent queued");
        assert_eq!(
            pending[0].reason, boom,
            "abnormal reason must reach the wire DOP_EXIT verbatim"
        );
    }

    /// An UN-distributed node (`nonode@nohost`) parks NO reverse-DOP_EXIT: it has
    /// no connection, so `dist_links` is empty everywhere and the entry could
    /// never route. Parking it anyway leaked on the non-daemon drive paths
    /// (escript / Gleam / mix via `boot_executor`, which never drains
    /// `pending_dist_*`) and cost a per-slot GC-rootset fold. The default test
    /// `table()` is `nonode@nohost`, so this is the common runtime shape.
    #[test]
    fn exit_process_skips_dist_link_exit_on_undistributed_node() {
        let mut t = table();
        assert_eq!(t.local_node().as_str(), NON_DISTRIBUTED_NODE);
        let dying = t.spawn(SpawnOpts::default());
        t.exit_process(&dying, ExitReason::Abnormal(Term::from(7i64)));
        assert!(
            t.take_pending_dist_link_exits().is_empty(),
            "an un-distributed node must NOT queue a reverse-DOP_EXIT (no peer)"
        );
    }

    // -----------------------------------------------------------------------
    // Hibernate
    // -----------------------------------------------------------------------

    #[test]
    fn table_hibernate_sets_status_hibernated() {
        let mut t = table();
        let pid = t.spawn(SpawnOpts::default());
        t.hibernate(&pid, &[], &dreamvm_gc::GcAccounting::new());
        assert_eq!(t.get(&pid).unwrap().status, ProcessStatus::Hibernated);
    }

    #[test]
    fn hibernate_on_dead_pid_returns_false() {
        let mut t = table();
        let ghost = t
            .identity_domain()
            .mint_pid(9999, 9999)
            .expect("valid absent local pid");
        assert!(!t.hibernate(&ghost, &[], &dreamvm_gc::GcAccounting::new()));
    }

    // OTP erl_gc.c:1019 -- hibernate passes resume args as live GC roots.
    // Verify the table-level API threads resume_args through to the GC.
    // Three distinct resume-arg terms are passed; after hibernate the heap
    // must hold exactly those 3 terms (50 dead terms were collected).
    //
    // This test covers the snapshot collector's `alloc` -> `young` Vec model.
    // Hibernate full-sweeps then DISCARDS the old heap like OTP (erl_gc.c
    // major_collection), so survivors compact back into `young` and `old_len()`
    // is 0. Under the arena collector the counters read the cons `Region` and these
    // immediate-int args are never heap cells, so it is ignored. Gated to
    // feature-off; hibernate survival under the arena collector is covered by the integration
    // boot differential. See the twin `signals::tests::hibernate_resume_args_survive_gc`.
    #[cfg_attr(feature = "unsafe-arena", ignore)]
    #[test]
    fn table_hibernate_resume_args_survive_gc() {
        let mut t = table();
        let pid = t.spawn(SpawnOpts::default());
        // Allocate 50 dead terms on the process heap.
        {
            let proc = t.get_mut(&pid).unwrap();
            for i in 0..50 {
                proc.heap.alloc(Term::from(i as i64));
            }
            // Allocate the 3 resume-arg terms.
            proc.heap.alloc(Term::from(100i64));
            proc.heap.alloc(Term::from(200i64));
            proc.heap.alloc(Term::from(300i64));
        }
        let resume_args = [Term::from(100i64), Term::from(200i64), Term::from(300i64)];
        assert!(t.hibernate(&pid, &resume_args, &dreamvm_gc::GcAccounting::new()));
        let proc = t.get(&pid).unwrap();
        assert_eq!(
            proc.status,
            ProcessStatus::Hibernated,
            "status must be Hibernated"
        );
        assert_eq!(
            proc.heap.young_len(),
            3,
            "young gen must hold the 3 resume-arg roots after hibernate \
             (old heap discarded on fullsweep; got {})",
            proc.heap.young_len()
        );
        assert_eq!(
            proc.heap.old_len(),
            0,
            "old gen must be empty after hibernate (old heap discarded on fullsweep)"
        );
    }

    // -----------------------------------------------------------------------
    // Receive-after timer lifecycle (A4 idle-process timer wakeup)
    // -----------------------------------------------------------------------

    #[test]
    fn arm_receive_timer_expiry_wakes_and_records_resume_ip() {
        // A process parked in `receive ... after T`: arming a receive-after
        // timer and letting it expire must flip the process Waiting -> Runnable,
        // record the post-receive resume IP in `receive_timed_out`, and queue
        // the process for wakeup -- WITHOUT delivering any mailbox message.
        let mut t = table();
        let pid = t.spawn(SpawnOpts::default());
        t.get_mut(&pid).unwrap().status = ProcessStatus::Waiting;

        t.arm_receive_timer(&pid, 100, 42);
        assert!(t.get(&pid).unwrap().receive_timer.is_some());
        assert_eq!(t.get(&pid).unwrap().receive_timeout_ip, Some(42));

        // Before the deadline: nothing fires.
        assert_eq!(
            t.expire_timers(99),
            0,
            "timer must not fire before deadline"
        );
        assert_eq!(t.get(&pid).unwrap().status, ProcessStatus::Waiting);
        assert_eq!(t.get(&pid).unwrap().receive_timed_out, None);

        // At the deadline: the receive-after timer fires.
        assert_eq!(t.expire_timers(100), 1, "timer must fire at deadline");
        let proc = t.get(&pid).unwrap();
        assert_eq!(
            proc.status,
            ProcessStatus::Runnable,
            "expiry must wake the parked process"
        );
        assert_eq!(
            proc.receive_timed_out,
            Some(42),
            "expiry must record the after-clause resume IP"
        );
        assert_eq!(proc.receive_timer, None, "fired timer ref must be cleared");
        assert!(
            proc.inbox.message_is_empty(),
            "a receive-after timeout must NOT deliver a mailbox message"
        );

        // The scheduler takes the resume IP exactly once.
        assert_eq!(t.take_receive_timeout_resume_ip(&pid), Some(42));
        assert_eq!(t.take_receive_timeout_resume_ip(&pid), None);
    }

    #[test]
    fn cancel_receive_timer_prevents_expiry_wakeup() {
        // A message arrives before the after-timer fires: cancelling the timer
        // must stop a later sweep from waking the process a second time.
        let mut t = table();
        let pid = t.spawn(SpawnOpts::default());
        t.get_mut(&pid).unwrap().status = ProcessStatus::Waiting;

        t.arm_receive_timer(&pid, 100, 7);
        t.cancel_receive_timer(&pid);

        let proc = t.get(&pid).unwrap();
        assert_eq!(proc.receive_timer, None, "cancel clears the timer ref");
        assert_eq!(proc.receive_timeout_ip, None, "cancel clears the resume IP");

        // The sweep at/after the deadline must be a no-op (tombstone skipped).
        assert_eq!(
            t.expire_timers(200),
            0,
            "a cancelled receive-after timer must not fire"
        );
        assert_eq!(
            t.get(&pid).unwrap().status,
            ProcessStatus::Waiting,
            "cancelled timer must not wake the process"
        );
        assert_eq!(t.get(&pid).unwrap().receive_timed_out, None);
    }

    #[test]
    fn next_timer_deadline_reports_armed_receive_timer() {
        // The idle-park loop bounds its sleep on `next_timer_deadline`; an armed
        // receive-after timer must be visible there.
        let mut t = table();
        let pid = t.spawn(SpawnOpts::default());
        assert_eq!(t.next_timer_deadline(), None, "no timers yet");
        t.arm_receive_timer(&pid, 1234, 0);
        assert_eq!(
            t.next_timer_deadline(),
            Some(1234),
            "armed receive-after timer must set the next deadline"
        );
    }

    // -----------------------------------------------------------------------
    // Native timer access (v0.8 A6): the `Env::start_timer` / `send_after` /
    // `cancel_timer` / `read_timer` substrate ops. These arm into the SAME
    // wheel and fire through the SAME `expire_timers` seam as the
    // `erlang:start_timer` BIF -- a fired native timer is an ordinary message.
    // -----------------------------------------------------------------------

    /// A `ProcessTable` plus the `AtomTable` handle its name registry shares, so
    /// a test can intern the `timeout` atom the wrapped fire shape carries and
    /// register a name for the fire-time-resolution tests.
    fn table_with_atoms() -> (ProcessTable, Arc<AtomTable>) {
        let at = Arc::new(AtomTable::default());
        let t = ProcessTable::new(Arc::clone(&at));
        (t, at)
    }

    /// A far-future `now` guaranteed to make any `delay_ms == 0` timer due
    /// (arm reads a fresh `now_ms()`, so the deadline is "roughly now"; adding a
    /// large slack sidesteps the real-clock read without a `sleep`).
    fn due_now() -> u64 {
        dreamvm_timer::now_ms() + 10_000
    }

    #[test]
    fn native_start_timer_delivers_wrapped_timeout_tuple() {
        // `Env::start_timer` (wrapped): the target receives `{timeout, Ref, Msg}`
        // where `Ref` is the ref arm returned -- the shape the gen_server
        // receive-timeout sentinel-match depends on.
        let (mut t, at) = table_with_atoms();
        let pid = t.spawn(SpawnOpts::default());
        let dest = Term::pid(t.get(&pid).expect("pid").pid.clone());
        let msg = Term::from(42i64);

        let r = t
            .arm_native_timer(&dest, 0, msg.clone(), true)
            .expect("a local pid is a valid timer dest");

        assert!(
            t.get(&pid).expect("pid").inbox.message_is_empty(),
            "no delivery before expiry"
        );
        assert_eq!(
            t.expire_timers(due_now()),
            1,
            "the timer fires at its deadline"
        );

        let expected = Term::tuple(vec![
            Term::atom_indexed(at.intern("timeout").unwrap()),
            Term::reference(r.clone()),
            msg,
        ]);
        assert_eq!(
            t.get(&pid).expect("pid").inbox.peek_all(),
            vec![expected],
            "start_timer delivers {{timeout, Ref, Msg}} with the returned ref"
        );
    }

    #[test]
    fn native_send_after_delivers_bare_message() {
        // `Env::send_after` (bare): the target receives the raw `Msg`, with no
        // `{timeout, Ref, _}` wrapper.
        let (mut t, _at) = table_with_atoms();
        let pid = t.spawn(SpawnOpts::default());
        let dest = Term::pid(t.get(&pid).expect("pid").pid.clone());
        let msg = Term::from(99i64);

        t.arm_native_timer(&dest, 0, msg.clone(), false)
            .expect("a local pid is a valid timer dest");
        assert_eq!(t.expire_timers(due_now()), 1);

        assert_eq!(
            t.get(&pid).expect("pid").inbox.peek_all(),
            vec![msg],
            "send_after delivers the bare message, unwrapped"
        );
    }

    #[test]
    fn prepared_async_timer_cannot_fire_before_commit() {
        let (mut t, _at) = table_with_atoms();
        let pid = t.spawn(SpawnOpts::default());
        let dest = Term::pid(t.get(&pid).expect("pid").pid.clone());
        let timer_ref = t
            .identity_domain()
            .mint_ref([7, 8, 0])
            .expect("valid local timer ref");

        t.prepare_native_timer_with_ref(timer_ref.clone(), &dest, 0, Term::from(99_i64), false)
            .expect("a local pid is a valid timer dest");

        t.expire_timers(due_now());
        assert!(
            t.get(&pid).expect("pid").inbox.message_is_empty(),
            "a prepared timer is not visible before ownership commits"
        );
        assert!(t.access_native_timer(&timer_ref, true).is_some());
        assert!(t.prepared_native_timers.is_empty());
    }

    #[test]
    fn committed_async_timer_preserves_original_deadline() {
        let (mut t, _at) = table_with_atoms();
        let pid = t.spawn(SpawnOpts::default());
        let dest = Term::pid(t.get(&pid).expect("pid").pid.clone());
        let timer_ref = t
            .identity_domain()
            .mint_ref([9, 10, 0])
            .expect("valid local timer ref");

        t.prepare_native_timer_with_ref(timer_ref.clone(), &dest, 0, Term::from(101_i64), false)
            .expect("a local pid is a valid timer dest");
        assert!(t.commit_prepared_native_timer(&timer_ref));
        t.expire_timers(due_now());

        assert_eq!(
            t.get(&pid).expect("pid").inbox.peek_all(),
            vec![Term::from(101_i64)]
        );
    }

    #[test]
    fn native_cancel_timer_returns_remaining_and_removes() {
        // `Env::cancel_timer`: a live timer's remaining ms is returned and the
        // timer is removed (a second cancel is `None`, and it never fires).
        let (mut t, _at) = table_with_atoms();
        let pid = t.spawn(SpawnOpts::default());
        let dest = Term::pid(t.get(&pid).expect("pid").pid.clone());

        let delay = 1_000_000;
        let r = t
            .arm_native_timer(&dest, delay, Term::from(1i64), false)
            .expect("valid dest");

        let remaining = t
            .access_native_timer(&r, true)
            .expect("a live timer cancels");
        assert!(
            remaining <= delay && remaining > delay - 1_000,
            "cancel returns the remaining ms (~{delay}, got {remaining})"
        );
        assert_eq!(
            t.access_native_timer(&r, true),
            None,
            "a second cancel of the same ref returns None (already removed)"
        );
        assert_eq!(
            t.expire_timers(due_now()),
            0,
            "a cancelled timer never fires"
        );
        assert!(t.get(&pid).expect("pid").inbox.message_is_empty());
    }

    #[test]
    fn native_read_timer_is_non_destructive() {
        // `Env::read_timer`: reading the remaining ms leaves the timer armed --
        // two reads agree, and a subsequent cancel still finds it live.
        let (mut t, _at) = table_with_atoms();
        let pid = t.spawn(SpawnOpts::default());
        let dest = Term::pid(t.get(&pid).expect("pid").pid.clone());

        let delay = 1_000_000;
        let r = t
            .arm_native_timer(&dest, delay, Term::from(1i64), false)
            .expect("valid dest");

        assert!(
            t.access_native_timer(&r, false).is_some(),
            "first read finds it"
        );
        assert!(
            t.access_native_timer(&r, false).is_some(),
            "read did not consume it"
        );
        assert!(
            t.access_native_timer(&r, true).is_some(),
            "cancel after two reads still finds the live timer"
        );
        assert_eq!(t.access_native_timer(&r, false), None, "gone after cancel");
    }

    #[test]
    fn native_timer_name_dest_resolves_at_fire_not_arm() {
        // A name destination is resolved at FIRE time (OTP `erl_hl_timer.c:1168`
        // `erts_whereis_name_to_id`): arming to a name that is not yet registered
        // succeeds, and registering it AFTER arming still delivers on expiry.
        let (mut t, at) = table_with_atoms();
        let pid = t.spawn(SpawnOpts::default());
        let name = at.intern("late_worker").unwrap();
        let dest = Term::atom_indexed(name.clone());
        let msg = Term::from(7i64);

        // Arm to the name BEFORE it names any process.
        t.arm_native_timer(&dest, 0, msg.clone(), false)
            .expect("an atom dest is always a valid arm (resolved at fire)");
        // Register the name only now -- the wheel stored the atom, unresolved.
        t.register_name(name, pid.clone()).unwrap();

        assert_eq!(t.expire_timers(due_now()), 1);
        assert_eq!(
            t.get(&pid).expect("pid").inbox.peek_all(),
            vec![msg],
            "the timer resolves the name at fire time and delivers to the registrant"
        );
    }

    #[test]
    fn native_timer_unregistered_name_fizzles_silently() {
        // A name that resolves to nothing at fire time drops the timeout with no
        // delivery and no crash -- OTP's `proc == NULL` no-op after
        // `erts_whereis_name_to_id` (`erl_hl_timer.c` `bif_timer_timeout`).
        let (mut t, at) = table_with_atoms();
        let witness = t.spawn(SpawnOpts::default());
        let dest = Term::atom_indexed(at.intern("ghost").unwrap());

        t.arm_native_timer(&dest, 0, Term::from(5i64), false)
            .expect("atom dest arms");
        // Fires (leaves the wheel) but resolves to no process, so nothing is
        // delivered anywhere.
        assert_eq!(
            t.expire_timers(due_now()),
            1,
            "the timer fires (leaves the wheel)"
        );
        assert!(t.timers().is_empty(), "no timer lingers after the fizzle");
        assert!(
            t.get(&witness).expect("witness").inbox.message_is_empty(),
            "an unregistered-name timeout is delivered to no one"
        );
    }

    #[test]
    fn native_timer_remote_dest_is_badarg() {
        // A remote (external) pid is rejected at ARM time, not fizzled at fire --
        // OTP `setup_bif_timer`'s `is_not_internal_pid && is_not_atom` guard.
        let (mut t, _at) = table_with_atoms();
        let remote_node = "other@host".parse::<Atom>().unwrap();
        let remote = Term::pid(Pid::external(ErlPid::new(remote_node, 5, 0, 0)));

        assert_eq!(
            t.arm_native_timer(&remote, 0, Term::from(1i64), true),
            Err(SendError::BadTarget),
            "a remote pid dest is a badarg at arm, never a silent no-op"
        );
    }

    #[test]
    fn native_timer_message_is_detached_at_arm() {
        // The message is copied off-heap at arm (the wheel takes `OffHeapTerm`),
        // so it survives arena churn between arm and fire and is delivered intact
        // -- the arc-A detach discipline the wheel enforces at compile time.
        let (mut t, _at) = table_with_atoms();
        let pid = t.spawn(SpawnOpts::default());
        let dest = Term::pid(t.get(&pid).expect("pid").pid.clone());
        // A compound payload (nested tuple) so a dangling-into-freed-arena bug
        // would corrupt the delivered structure, not just an immediate.
        let msg = Term::tuple(vec![
            Term::from(1i64),
            Term::tuple(vec![Term::from(2i64), Term::from(3i64)]),
        ]);
        let expected = msg.clone();

        t.arm_native_timer(&dest, 0, msg, false)
            .expect("valid dest");

        // Churn other process arenas AFTER arming; the detached copy must be
        // independent of any of it.
        for n in 0..8 {
            let other = t.spawn(SpawnOpts::default());
            t.send(&other, Term::tuple(vec![Term::from(n as i64); 4]));
        }

        assert_eq!(t.expire_timers(due_now()), 1);
        assert_eq!(
            t.get(&pid).expect("pid").inbox.peek_all(),
            vec![expected],
            "the detached message is delivered structurally intact after arena churn"
        );
    }

    // -----------------------------------------------------------------------
    // Default export registry (EmptyExportLookup)
    // -----------------------------------------------------------------------

    /// A bare `ProcessTable::new` must provide a working export registry
    /// (not None) that returns `false` for every non-builtin MFA.
    ///
    /// Previously `export_lookup` was `None` on construction, so test paths
    /// that called `bif_function_exported` on a bare table were relying on
    /// the `if let Some(...)` fallthrough. The default `EmptyExportLookup`
    /// makes the invariant explicit and prevents a future test from silently
    /// panicking on a None unwrap.
    #[test]
    fn bare_new_has_empty_export_registry_returning_false() {
        let t = table();

        // The registry must be installed (Some), not absent.
        let lookup = t
            .export_lookup()
            .expect("ProcessTable::new must install a default export registry");

        // An unregistered MFA must return false without panicking.
        let m = erly_symbols::Atom::from_utf8(b"my_module").unwrap();
        let f = erly_symbols::Atom::from_utf8(b"my_fun").unwrap();
        assert!(
            !lookup.is_exported(&m, &f, 1),
            "empty registry must return false for any non-builtin MFA"
        );
    }

    // -----------------------------------------------------------------------
    // +P process-limit enforcement (#res-1)
    // -----------------------------------------------------------------------

    /// `try_spawn` returns `SpawnLimitError` once the limit is hit, matching
    /// OTP's `error:system_limit` shape from `create_process`.
    ///
    /// OTP source: `bif.c::spawn_3` checks the return value of `create_process`
    /// and raises `EXC_SYSTEM_LIMIT` on NULL.
    #[test]
    fn try_spawn_enforces_max_processes_limit() {
        let mut t = table();
        t.set_max_processes(3);

        // Spawn up to the limit: each should succeed.
        let p1 = t.try_spawn(SpawnOpts::default()).expect("spawn 1 ok");
        let p2 = t.try_spawn(SpawnOpts::default()).expect("spawn 2 ok");
        let p3 = t.try_spawn(SpawnOpts::default()).expect("spawn 3 ok");

        assert!(t.contains(&p1));
        assert!(t.contains(&p2));
        assert!(t.contains(&p3));

        // One over the limit must fail.
        let result = t.try_spawn(SpawnOpts::default());
        assert_eq!(result, Err(SpawnLimitError));
    }

    /// `try_spawn_link` also enforces the limit.
    #[test]
    fn try_spawn_link_enforces_max_processes_limit() {
        let mut t = table();
        t.set_max_processes(2);

        // Spawn one process to act as the parent.
        let parent = t.try_spawn(SpawnOpts::default()).expect("parent spawn ok");

        // One more spawn to fill the table.
        t.try_spawn(SpawnOpts::default()).expect("second spawn ok");

        // Now the table is at capacity; try_spawn_link must return SpawnLimitError.
        let result = t.try_spawn_link(&parent, SpawnOpts::default());
        assert_eq!(
            result,
            Err(SpawnLimitError),
            "try_spawn_link must return Err at limit"
        );
    }

    fn pending_work_limit(value: u64) -> PendingWorkLimit {
        PendingWorkLimit::new(value).expect("valid test pending-work limit")
    }

    #[test]
    fn process_limit_above_vm_default_is_accepted_and_effective_vm_wins() {
        let mut table = table();
        table
            .pending_work_defaults()
            .set(PendingWorkLimits::new().with_pending_messages(pending_work_limit(10)));
        let pid = table
            .try_spawn(SpawnOpts {
                pending_work_limits: PendingWorkLimits::new()
                    .with_pending_messages(pending_work_limit(20)),
                ..SpawnOpts::default()
            })
            .expect("a process-local ceiling cannot weaken the VM ceiling");
        assert_eq!(
            table.effective_pending_work_limit(&pid, PendingWorkKind::PendingMessages),
            Some(pending_work_limit(10))
        );
    }

    #[test]
    fn live_vm_changes_compose_with_a_resident_process_constraint() {
        let mut table = table();
        table
            .pending_work_defaults()
            .set(PendingWorkLimits::new().with_pending_messages(pending_work_limit(100)));
        let pid = table
            .try_spawn(SpawnOpts {
                pending_work_limits: PendingWorkLimits::new()
                    .with_pending_messages(pending_work_limit(80)),
                ..SpawnOpts::default()
            })
            .unwrap();
        assert_eq!(
            table.effective_pending_work_limit(&pid, PendingWorkKind::PendingMessages),
            Some(pending_work_limit(80))
        );

        table
            .pending_work_defaults()
            .set(PendingWorkLimits::new().with_pending_messages(pending_work_limit(50)));
        assert_eq!(
            table.effective_pending_work_limit(&pid, PendingWorkKind::PendingMessages),
            Some(pending_work_limit(50))
        );

        table
            .pending_work_defaults()
            .set(PendingWorkLimits::new().with_pending_messages(pending_work_limit(200)));
        assert_eq!(
            table.effective_pending_work_limit(&pid, PendingWorkKind::PendingMessages),
            Some(pending_work_limit(80))
        );
    }

    #[test]
    fn vm_tightening_does_not_make_the_same_process_spec_fail_on_restart() {
        let mut table = table();
        let opts = SpawnOpts {
            pending_work_limits: PendingWorkLimits::new()
                .with_pending_messages(pending_work_limit(100)),
            ..SpawnOpts::default()
        };
        table.try_spawn(opts.clone()).unwrap();
        table
            .pending_work_defaults()
            .set(PendingWorkLimits::new().with_pending_messages(pending_work_limit(50)));
        let restarted = table
            .try_spawn(opts)
            .expect("VM tightening must not turn a safe process spec into a spawn-limit error");

        assert_eq!(
            table.effective_pending_work_limit(&restarted, PendingWorkKind::PendingMessages),
            Some(pending_work_limit(50))
        );
    }

    #[test]
    fn pending_work_defaults_are_shared_by_siblings_but_isolated_between_vms() {
        let atoms = Arc::new(AtomTable::default());
        let domain = VmIdentityDomain::new();
        let pid_gen = Arc::new(PidGenerator::new());
        let spawn_defaults = Arc::new(SpawnDefaultsStore::new());
        let pending_work_defaults = Arc::new(PendingWorkDefaultsStore::new());
        let first = ProcessTable::with_arc_pid_gen_and_defaults_in_domain(
            Arc::clone(&pid_gen),
            Arc::clone(&atoms),
            Arc::clone(&spawn_defaults),
            Arc::clone(&pending_work_defaults),
            domain.clone(),
        );
        let mut sibling = ProcessTable::with_arc_pid_gen_and_defaults_in_domain(
            pid_gen,
            Arc::clone(&atoms),
            spawn_defaults,
            pending_work_defaults,
            domain,
        );
        let separate_vm = ProcessTable::new(atoms);
        let sibling_pid = sibling.try_spawn(SpawnOpts::default()).unwrap();

        assert_eq!(
            sibling.effective_pending_work_limit(&sibling_pid, PendingWorkKind::PendingSignals),
            None
        );

        first
            .pending_work_defaults()
            .set(PendingWorkLimits::new().with_pending_signals(pending_work_limit(7)));
        assert_eq!(
            sibling.pending_work_defaults().get().pending_signals(),
            Some(pending_work_limit(7))
        );
        assert_eq!(
            sibling.effective_pending_work_limit(&sibling_pid, PendingWorkKind::PendingSignals),
            Some(pending_work_limit(7))
        );
        assert!(separate_vm.pending_work_defaults().get().is_empty());
    }

    #[test]
    fn ordinary_process_keeps_unbounded_queue_lookup_on_the_inherit_fast_path() {
        let mut table = table();
        let pid = table.try_spawn(SpawnOpts::default()).unwrap();

        assert!(table.pending_work_defaults().get().is_empty());
        assert!(!table.has_pending_work_limited_processes());
        assert!(table.get(&pid).unwrap().pending_work_limits().is_empty());
        assert_eq!(
            table.effective_pending_work_limit(&pid, PendingWorkKind::PendingMessages),
            None
        );
        assert_eq!(
            table.effective_pending_work_limit(&pid, PendingWorkKind::PendingSignals),
            None
        );
        assert!(table.get(&pid).unwrap().pending_work_limits().is_empty());
    }

    #[test]
    fn process_summary_distinguishes_current_counts_from_effective_limits() {
        let mut table = table();
        table.pending_work_defaults().set(
            PendingWorkLimits::new()
                .with_pending_messages(pending_work_limit(100))
                .with_pending_signals(pending_work_limit(50)),
        );
        let pid = table
            .try_spawn(SpawnOpts {
                pending_work_limits: PendingWorkLimits::new()
                    .with_pending_messages(pending_work_limit(10)),
                ..SpawnOpts::default()
            })
            .unwrap();
        assert!(table.send(&pid, Term::from(1i64)));
        assert!(table.send(&pid, Term::from(2i64)));

        let summary = table.process_summary(&pid).expect("resident process");
        assert_eq!(summary.pending_message_count, 2);
        assert_eq!(summary.pending_signal_count, 0);
        assert_eq!(summary.pending_message_limit, Some(10));
        assert_eq!(summary.pending_signal_limit, Some(50));
    }

    /// The full `DOP_SPAWN_REQUEST` option grammar, accepted and rejected rows
    /// side by side.
    ///
    /// The receiver's contract is a CLOSED set: it rejects what it does not
    /// fully understand rather than skipping it, so "spawned" and "badopt" are
    /// the only two answers and every row has to name which one it is. A table
    /// keeps the two halves in one place -- an option quietly moving from
    /// rejected to accepted (or back) is a one-line diff here rather than an
    /// absence nobody notices.
    ///
    /// `badopt` is emphatically not a framing fault: no row here may tear the
    /// connection down, which is why the assertion is on the outcome variant
    /// and not on an error type.
    ///
    /// OTP: `erts_parse_spawn_opts` (`erl_process.c:12222-12434`) called from
    /// `dist.c:2930` with `tag = NULL, message_opt = 0`.
    #[test]
    fn dist_spawn_opt_grammar_accepts_and_rejects_by_row() {
        fn atom(name: &str) -> Term {
            Term::atom(Atom::from_utf8(name.as_bytes()).expect("static atom"))
        }
        fn kv(key: &str, val: Term) -> Term {
            Term::tuple(vec![atom(key), val])
        }
        fn list(elems: Vec<Term>) -> Term {
            elems
                .into_iter()
                .rev()
                .fold(Term::nil(), |acc, e| Term::cons(e, acc))
        }

        // `H_MIN_SIZE`, the floor the post-loop max-vs-min check compares
        // against when the request names no `min_heap_size` of its own.
        let default_min_heap = crate::SpawnDefaults::default().min_heap_size;

        // (row name, opts term, spawned?)
        let rows: Vec<(&str, Term, bool)> = vec![
            // -- accepted ------------------------------------------------
            ("empty list", Term::nil(), true),
            ("[link]", list(vec![atom("link")]), true),
            ("[monitor]", list(vec![atom("monitor")]), true),
            (
                "[link, monitor]",
                list(vec![atom("link"), atom("monitor")]),
                true,
            ),
            (
                "duplicate link",
                list(vec![atom("link"), atom("link")]),
                true,
            ),
            (
                "{priority, low}",
                list(vec![kv("priority", atom("low"))]),
                true,
            ),
            (
                "{priority, normal}",
                list(vec![kv("priority", atom("normal"))]),
                true,
            ),
            (
                "{priority, high}",
                list(vec![kv("priority", atom("high"))]),
                true,
            ),
            (
                "{priority, max}",
                list(vec![kv("priority", atom("max"))]),
                true,
            ),
            (
                "{async_dist, true}",
                list(vec![kv("async_dist", atom("true"))]),
                true,
            ),
            (
                "{async_dist, false}",
                list(vec![kv("async_dist", atom("false"))]),
                true,
            ),
            (
                "{message_queue_data, off_heap}",
                list(vec![kv("message_queue_data", atom("off_heap"))]),
                true,
            ),
            (
                "{message_queue_data, on_heap}",
                list(vec![kv("message_queue_data", atom("on_heap"))]),
                true,
            ),
            (
                "{min_heap_size, 1000}",
                list(vec![kv("min_heap_size", Term::int(1000))]),
                true,
            ),
            (
                "{min_heap_size, 0} (clamped up, not rejected)",
                list(vec![kv("min_heap_size", Term::int(0))]),
                true,
            ),
            (
                "{max_heap_size, 0} disables the limit",
                list(vec![kv("max_heap_size", Term::int(0))]),
                true,
            ),
            (
                "{max_heap_size, N} above the min",
                list(vec![kv("max_heap_size", Term::int(100_000))]),
                true,
            ),
            (
                "{max_heap_size, #{size, kill, error_logger, include_shared_binaries}}",
                list(vec![kv(
                    "max_heap_size",
                    Term::map_from_pairs(vec![
                        (atom("size"), Term::int(100_000)),
                        (atom("kill"), atom("false")),
                        (atom("error_logger"), atom("false")),
                        (atom("include_shared_binaries"), atom("true")),
                    ]),
                )]),
                true,
            ),
            (
                "{min_bin_vheap_size, 1000}",
                list(vec![kv("min_bin_vheap_size", Term::int(1000))]),
                true,
            ),
            (
                "{fullsweep_after, 5}",
                list(vec![kv("fullsweep_after", Term::int(5))]),
                true,
            ),
            (
                "{scheduler, 0} is 'no binding'",
                list(vec![kv("scheduler", Term::int(0))]),
                true,
            ),
            (
                "{scheduler, 1} at the ceiling",
                list(vec![kv("scheduler", Term::int(1))]),
                true,
            ),
            ("{link, []}", list(vec![kv("link", Term::nil())]), true),
            (
                "{link, [priority]}",
                list(vec![kv("link", list(vec![atom("priority")]))]),
                true,
            ),
            (
                "{monitor, []}",
                list(vec![kv("monitor", Term::nil())]),
                true,
            ),
            (
                "{monitor, [priority]}",
                list(vec![kv("monitor", list(vec![atom("priority")]))]),
                true,
            ),
            (
                "{monitor, [{tag, T}]}",
                list(vec![kv(
                    "monitor",
                    list(vec![Term::tuple(vec![atom("tag"), atom("mytag")])]),
                )]),
                true,
            ),
            (
                "{monitor, [{alias, demonitor}]}",
                list(vec![kv(
                    "monitor",
                    list(vec![Term::tuple(vec![atom("alias"), atom("demonitor")])]),
                )]),
                true,
            ),
            // -- rejected ------------------------------------------------
            // Initiator-local: valid at `spawn_request/5`, never over the wire.
            (
                "{reply, error_only} is initiator-local",
                list(vec![kv("reply", atom("error_only"))]),
                false,
            ),
            (
                "{reply, yes} is initiator-local",
                list(vec![kv("reply", atom("yes"))]),
                false,
            ),
            (
                "{reply_tag, T} is initiator-local",
                list(vec![kv("reply_tag", atom("mytag"))]),
                false,
            ),
            ("unknown bare atom", list(vec![atom("sideways")]), false),
            (
                "unknown tuple key",
                list(vec![kv("sideways", Term::int(1))]),
                false,
            ),
            (
                "{priority, sideways}",
                list(vec![kv("priority", atom("sideways"))]),
                false,
            ),
            (
                "{async_dist, maybe}",
                list(vec![kv("async_dist", atom("maybe"))]),
                false,
            ),
            (
                "{message_queue_data, sideways}",
                list(vec![kv("message_queue_data", atom("sideways"))]),
                false,
            ),
            (
                "{min_heap_size, -1}",
                list(vec![kv("min_heap_size", Term::int(-1))]),
                false,
            ),
            (
                "{min_heap_size, non-integer}",
                list(vec![kv("min_heap_size", atom("big"))]),
                false,
            ),
            (
                "{min_bin_vheap_size, -1}",
                list(vec![kv("min_bin_vheap_size", Term::int(-1))]),
                false,
            ),
            (
                "{fullsweep_after, -1}",
                list(vec![kv("fullsweep_after", Term::int(-1))]),
                false,
            ),
            (
                "{scheduler, -1}",
                list(vec![kv("scheduler", Term::int(-1))]),
                false,
            ),
            (
                "{scheduler, N} above the ceiling",
                list(vec![kv("scheduler", Term::int(2))]),
                false,
            ),
            (
                "max_heap_size below min_heap_size",
                list(vec![kv(
                    "max_heap_size",
                    Term::int((default_min_heap - 1) as i64),
                )]),
                false,
            ),
            (
                "max_heap_size map without the mandatory size",
                list(vec![kv(
                    "max_heap_size",
                    Term::map_from_pairs(vec![(atom("kill"), atom("true"))]),
                )]),
                false,
            ),
            (
                "max_heap_size map with a non-boolean kill",
                list(vec![kv(
                    "max_heap_size",
                    Term::map_from_pairs(vec![
                        (atom("size"), Term::int(100_000)),
                        (atom("kill"), atom("maybe")),
                    ]),
                )]),
                false,
            ),
            (
                "{link, [sideways]}",
                list(vec![kv("link", list(vec![atom("sideways")]))]),
                false,
            ),
            (
                "{monitor, [sideways]}",
                list(vec![kv("monitor", list(vec![atom("sideways")]))]),
                false,
            ),
            (
                "{monitor, [{alias, sideways}]}",
                list(vec![kv(
                    "monitor",
                    list(vec![Term::tuple(vec![atom("alias"), atom("sideways")])]),
                )]),
                false,
            ),
            (
                "three-tuple option",
                list(vec![Term::tuple(vec![atom("link"), atom("a"), atom("b")])]),
                false,
            ),
            (
                "non-atom non-tuple element",
                list(vec![Term::int(42)]),
                false,
            ),
            (
                "improper option list",
                Term::cons(atom("link"), atom("sideways")),
                false,
            ),
            (
                "a bad option after a good one",
                list(vec![atom("link"), kv("reply", atom("yes"))]),
                false,
            ),
        ];

        for (name, opts, expect_spawned) in rows {
            let mut t = table();
            let module = t.atom_table.intern("mod").expect("intern mod");
            let function = t.atom_table.intern("fun").expect("intern fun");
            let remote = remote_parent_pid();
            let gl = remote.clone();
            let request_ref = DreamRef::external(
                ErlRef::new(Atom::known("peer@host"), 0, &[1]).expect("valid remote request ref"),
            );
            let outcome = t.apply_dist_spawn_request(
                &remote,
                &request_ref,
                gl,
                module,
                function,
                Vec::new(),
                &opts,
            );
            match (&outcome, expect_spawned) {
                (DistSpawnOutcome::Spawned { .. }, true) => {}
                (DistSpawnOutcome::BadOpt, false) => {}
                _ => panic!(
                    "{name}: expected {}, got {outcome:?}",
                    if expect_spawned { "Spawned" } else { "BadOpt" }
                ),
            }
        }
    }

    /// The accepted options that carry a value reach the child, not just the
    /// validator: a row the grammar admits but the spawn drops would pass the
    /// table above while doing nothing.
    #[test]
    fn accepted_dist_spawn_opts_reach_the_child() {
        fn atom(name: &str) -> Term {
            Term::atom(Atom::from_utf8(name.as_bytes()).expect("static atom"))
        }
        let opts = [
            Term::tuple(vec![atom("priority"), atom("high")]),
            Term::tuple(vec![atom("async_dist"), atom("true")]),
            Term::tuple(vec![atom("message_queue_data"), atom("off_heap")]),
            Term::tuple(vec![atom("fullsweep_after"), Term::int(5)]),
            Term::tuple(vec![atom("min_bin_vheap_size"), Term::int(50_000)]),
            Term::tuple(vec![atom("max_heap_size"), Term::int(100_000)]),
        ]
        .into_iter()
        .rev()
        .fold(Term::nil(), |acc, e| Term::cons(e, acc));

        let mut t = table();
        let module = t.atom_table.intern("mod").expect("intern mod");
        let function = t.atom_table.intern("fun").expect("intern fun");
        let remote = remote_parent_pid();
        let gl = remote.clone();
        let request_ref = DreamRef::external(
            ErlRef::new(Atom::known("peer@host"), 0, &[9]).expect("valid remote request ref"),
        );
        let DistSpawnOutcome::Spawned { child, .. } = t.apply_dist_spawn_request(
            &remote,
            &request_ref,
            gl,
            module,
            function,
            Vec::new(),
            &opts,
        ) else {
            panic!("every option in this list is inside the accepted set");
        };

        let flags = &t.get(&child).expect("child is resident").flags;
        assert_eq!(flags.priority, ProcessPriority::High);
        assert!(flags.async_dist, "{{async_dist, true}} reaches the child");
        assert!(flags.message_queue_data_off_heap);
        assert_eq!(flags.fullsweep_after, Some(5));
        assert_eq!(flags.min_bin_vheap_size, 75_113);
        assert_eq!(flags.max_heap_size, Some(100_000));
    }

    /// A `DOP_SPAWN_REQUEST` option list built from bare atoms.
    fn opts_atoms(names: &[&str]) -> Term {
        names.iter().rev().fold(Term::nil(), |acc, n| {
            Term::cons(
                Term::atom(Atom::from_utf8(n.as_bytes()).expect("static option atom")),
                acc,
            )
        })
    }

    /// A pid on a *remote* node, as carried by an inbound DOP_SPAWN_REQUEST.
    fn remote_parent_pid() -> Pid {
        let node = "peer@host".parse::<Atom>().expect("static atom is valid");
        Pid::external(ErlPid::new(node, 99, 0, 0))
    }

    /// REGRESSION (BEAM-compat): a SPAWN_REQUEST carrying the link option from
    /// a *remote* parent must spawn the child and record the link.
    ///
    /// Before this fix both SPAWN_REQUEST adapters called
    /// `try_spawn_link(remote_parent, ...)`, which requires the parent in the
    /// LOCAL table and so returned `Ok(None)` for every remote pid -- the link
    /// arm was rejected and `spawn_link(Node, M, F, A)` from a C BEAM peer
    /// never succeeded. `apply_dist_spawn_request` spawns unconditionally and
    /// records the remote parent in the child's link set.
    ///
    /// OTP: `erl_process.c::erl_create_process` creates the child and inserts a
    /// DIST_PROC link to the remote parent (~13061).
    #[test]
    fn apply_dist_spawn_request_with_remote_parent_links_child() {
        let mut t = table();
        let module = t.atom_table.intern("mod").expect("intern mod");
        let function = t.atom_table.intern("fun").expect("intern fun");
        let remote = remote_parent_pid();
        let gl = remote.clone();
        let request_ref = DreamRef::external(
            ErlRef::new(Atom::known("peer@host"), 0, &[1]).expect("valid remote request ref"),
        );

        // Sanity: the old path rejects a remote parent (the bug).
        assert_eq!(
            t.try_spawn_link(&remote, SpawnOpts::default()),
            Ok(None),
            "try_spawn_link must reject a remote parent (Ok(None)) -- the bug \
             that made remote spawn_link fail"
        );

        let outcome = t.apply_dist_spawn_request(
            &remote,
            &request_ref,
            gl,
            module.clone(),
            function.clone(),
            vec![Term::int(7)],
            &opts_atoms(&["link"]),
        );

        let DistSpawnOutcome::Spawned {
            child,
            link_setup,
            monitor_setup,
        } = outcome
        else {
            panic!("expected Spawned, got {outcome:?}");
        };
        assert!(
            link_setup,
            "link_setup must be true for a link spawn-request"
        );
        assert!(
            !monitor_setup,
            "monitor_setup must be false for a link-only spawn-request"
        );

        let proc = t.get(&child).expect("child must be in the table");
        assert!(
            proc.rare_opt().is_some_and(|r| r.links.contains(&remote)),
            "child's link set must contain the remote parent pid"
        );
        assert!(
            matches!(&proc.spawn_intent, Some(crate::process::SpawnIntent::Mfa { module: m, function: f, args })
                if *m == module && *f == function && args.len() == 1),
            "child must carry the MFA spawn intent from the request"
        );
        assert_eq!(
            proc.group_leader.as_ref(),
            Some(&remote),
            "child must run under the wire-supplied group leader"
        );
    }

    /// A SPAWN_REQUEST WITHOUT the link option spawns the child but records no
    /// link, and reports `link_setup = false`.
    #[test]
    fn apply_dist_spawn_request_no_link_records_no_link() {
        let mut t = table();
        let module = t.atom_table.intern("mod").expect("intern mod");
        let function = t.atom_table.intern("fun").expect("intern fun");
        let remote = remote_parent_pid();
        let gl = remote.clone();
        let request_ref = DreamRef::external(
            ErlRef::new(Atom::known("peer@host"), 0, &[1]).expect("valid remote request ref"),
        );

        let outcome = t.apply_dist_spawn_request(
            &remote,
            &request_ref,
            gl,
            module,
            function,
            Vec::new(),
            &Term::nil(),
        );

        let DistSpawnOutcome::Spawned {
            child,
            link_setup,
            monitor_setup,
        } = outcome
        else {
            panic!("expected Spawned, got {outcome:?}");
        };
        assert!(
            !link_setup,
            "no-link request must report link_setup = false"
        );
        assert!(
            !monitor_setup,
            "no-monitor request must report monitor_setup = false"
        );
        assert!(
            t.get(&child)
                .expect("child present")
                .rare_opt()
                .is_none_or(|r| r.links.is_empty()),
            "no-link spawn must leave the child's link set empty"
        );
        assert!(
            t.get(&child)
                .expect("child present")
                .rare_opt()
                .is_none_or(|r| r.monitors_in.is_empty()),
            "no-monitor spawn must leave the child's monitors_in empty"
        );
    }

    /// A SPAWN_REQUEST carrying the `monitor` option from a *remote* requester
    /// must spawn the child, record the remote requester as a watcher in the
    /// child's `monitors_in` (keyed on the spawn ref), and report
    /// `monitor_setup = true` (reply bit 1, `ERTS_DIST_SPAWN_FLAG_MONITOR`).
    ///
    /// OTP: `erl_process.c::erl_create_process` on `SPO_MONITOR` creates an
    /// `ERTS_MON_TYPE_DIST_PROC` monitor keyed on the spawn ref and inserts it
    /// into the child's `ERTS_P_MONITORS` (~13071-13083); the reply sets
    /// `dsflags |= ERTS_DIST_SPAWN_FLAG_MONITOR` (~13102).
    #[test]
    fn apply_dist_spawn_request_with_monitor_records_monitor_in() {
        let mut t = table();
        let module = t.atom_table.intern("mod").expect("intern mod");
        let function = t.atom_table.intern("fun").expect("intern fun");
        let remote = remote_parent_pid();
        let gl = remote.clone();
        let spawn_ref = DreamRef::external(
            ErlRef::new(Atom::known("peer@host"), 0, &[42]).expect("valid remote spawn ref"),
        );

        let outcome = t.apply_dist_spawn_request(
            &remote,
            &spawn_ref,
            gl,
            module,
            function,
            Vec::new(),
            &opts_atoms(&["monitor"]),
        );

        let DistSpawnOutcome::Spawned {
            child,
            link_setup,
            monitor_setup,
        } = outcome
        else {
            panic!("expected Spawned, got {outcome:?}");
        };
        assert!(
            monitor_setup,
            "monitor_setup must be true for a monitor spawn-request"
        );
        assert!(
            !link_setup,
            "monitor-only request must report link_setup = false"
        );

        // The child records the remote requester as a watcher keyed on the
        // spawn ref; the child's exit walk over monitors_in emits the DOWN.
        let proc = t.get(&child).expect("child must be in the table");
        assert_eq!(
            proc.rare_opt().and_then(|r| r.monitors_in.get(&spawn_ref)),
            Some(&remote),
            "child's monitors_in must map the spawn ref to the remote watcher"
        );
        // monitor-only must NOT record a link.
        assert!(
            proc.rare_opt().is_none_or(|r| r.links.is_empty()),
            "monitor-only spawn must leave the child's link set empty"
        );
    }

    /// A SPAWN_REQUEST carrying BOTH `link` and `monitor` records both: the
    /// remote parent in `links` AND the remote requester in `monitors_in`, and
    /// reports both flags set. OTP sets `SPO_LINK | SPO_MONITOR` and replies
    /// with both bits.
    #[test]
    fn apply_dist_spawn_request_with_link_and_monitor_records_both() {
        let mut t = table();
        let module = t.atom_table.intern("mod").expect("intern mod");
        let function = t.atom_table.intern("fun").expect("intern fun");
        let remote = remote_parent_pid();
        let gl = remote.clone();
        let spawn_ref = DreamRef::external(
            ErlRef::new(Atom::known("peer@host"), 0, &[7]).expect("valid remote spawn ref"),
        );

        let outcome = t.apply_dist_spawn_request(
            &remote,
            &spawn_ref,
            gl,
            module,
            function,
            Vec::new(),
            &opts_atoms(&["link", "monitor"]),
        );

        let DistSpawnOutcome::Spawned {
            child,
            link_setup,
            monitor_setup,
        } = outcome
        else {
            panic!("expected Spawned, got {outcome:?}");
        };
        assert!(link_setup && monitor_setup, "both flags must be set");

        let proc = t.get(&child).expect("child must be in the table");
        assert!(
            proc.rare_opt().is_some_and(|r| r.links.contains(&remote)),
            "[link, monitor] must record the remote parent in links"
        );
        assert_eq!(
            proc.rare_opt().and_then(|r| r.monitors_in.get(&spawn_ref)),
            Some(&remote),
            "[link, monitor] must record the remote watcher in monitors_in"
        );
    }

    /// `apply_dist_spawn_request` reports `Failed` (-> reply `system_limit`)
    /// when the `+P` table limit is hit.
    #[test]
    fn apply_dist_spawn_request_reports_failed_at_limit() {
        let mut t = table();
        t.set_max_processes(1);
        let module = t.atom_table.intern("mod").expect("intern mod");
        let function = t.atom_table.intern("fun").expect("intern fun");
        let remote = remote_parent_pid();
        let gl = remote.clone();
        let request_ref = DreamRef::external(
            ErlRef::new(Atom::known("peer@host"), 0, &[1]).expect("valid remote request ref"),
        );

        // Fill the table.
        t.try_spawn(SpawnOpts::default()).expect("fill spawn ok");

        let outcome = t.apply_dist_spawn_request(
            &remote,
            &request_ref,
            gl,
            module,
            function,
            Vec::new(),
            &opts_atoms(&["link"]),
        );
        assert!(
            matches!(outcome, DistSpawnOutcome::Failed),
            "spawn at the +P limit must report Failed, got {outcome:?}"
        );
    }

    /// A remote-linked child's exit at the process-table layer is clean: the
    /// child leaves the table and its remote-parent link triggers no panic
    /// (the local link-propagation loop skips the remote pid -- it has no local
    /// process to signal).
    ///
    /// This is the *process-table half* of the BEAM-compat contract. The
    /// reverse `DOP_EXIT` to the remote parent is NOT driven from here: it is
    /// the per-connection `DistLinkTable` (`links_to_notify`), a layer up in
    /// `dreamvm-distribution`, populated from `DistSpawnOutcome::link_setup`.
    /// That outbound-exit wiring is covered there
    /// (`dist_link_table.rs::link_table_notify_emits_dop_exit_per_peer` +
    /// the router `apply_spawn_request_with_link_*` tests that assert the
    /// surfaced `(child, remote_parent)` pair). This test only proves the local
    /// exit does not mishandle a remote link entry.
    ///
    /// OTP: `erts_link_dist_insert`; the reverse exit is
    /// `erts_proc_sig_send_dist_link_exit` on local-process death.
    #[test]
    fn remote_linked_child_exit_is_clean_at_table_layer() {
        let mut t = table();
        let module = t.atom_table.intern("mod").expect("intern mod");
        let function = t.atom_table.intern("fun").expect("intern fun");
        let remote = remote_parent_pid();
        let gl = remote.clone();
        let request_ref = DreamRef::external(
            ErlRef::new(Atom::known("peer@host"), 0, &[1]).expect("valid remote request ref"),
        );

        let DistSpawnOutcome::Spawned {
            child, link_setup, ..
        } = t.apply_dist_spawn_request(
            &remote,
            &request_ref,
            gl,
            module,
            function,
            Vec::new(),
            &opts_atoms(&["link"]),
        )
        else {
            panic!("spawn must succeed");
        };
        assert!(link_setup);
        assert!(
            t.get(&child)
                .expect("child present")
                .rare_opt()
                .is_some_and(|r| r.links.contains(&remote)),
            "child must hold the remote-parent link before exit"
        );

        // Child exits. The local link-propagation loop walks `proc.links` and
        // only signals links it finds in the LOCAL table; the remote parent is
        // not local, so it is skipped here (the outbound DOP_EXIT is the dist
        // layer's job). This must not panic and the child must be gone.
        t.exit_process(&child, ExitReason::from(Term::int(42)));
        assert!(
            t.get(&child).is_none(),
            "child must be removed from the table after exit"
        );
    }

    /// Spawning just below the limit must succeed.
    #[test]
    fn spawn_just_below_limit_succeeds() {
        let mut t = table();
        t.set_max_processes(5);

        // Spawn 4 -- all should succeed (4 < 5).
        for _ in 0..4 {
            t.try_spawn(SpawnOpts::default())
                .expect("spawn below limit ok");
        }
        // The 5th spawn lands exactly at the limit (len becomes 5 == max).
        // Note: at the check we have len=4 which is < 5, so this succeeds.
        t.try_spawn(SpawnOpts::default())
            .expect("spawn at limit ok");

        // The 6th should fail.
        assert!(
            t.try_spawn(SpawnOpts::default()).is_err(),
            "spawn beyond limit must fail"
        );
    }

    /// `set_max_processes` / `max_processes` round-trip.
    #[test]
    fn max_processes_default_and_setter() {
        let t = table();
        assert_eq!(
            t.max_processes(),
            ProcessTable::DEFAULT_MAX_PROCESSES,
            "default must match OTP ERTS_DEFAULT_MAX_PROCESSES"
        );

        t.set_max_processes(1024);
        assert_eq!(t.max_processes(), 1024);
    }

    #[test]
    fn runtime_limit_constructor_installs_both_policies_before_spawn() {
        let pending_limits = PendingWorkLimits::new()
            .with_pending_messages(PendingWorkLimit::new(5).unwrap())
            .with_pending_signals(PendingWorkLimit::new(7).unwrap());
        let pending_defaults = Arc::new(PendingWorkDefaultsStore::with_limits(pending_limits));
        let mut table = ProcessTable::new_with_runtime_limits(
            Arc::new(AtomTable::default()),
            Arc::new(SpawnDefaultsStore::new()),
            pending_defaults,
            crate::ProcessLimit::new(1).unwrap(),
        );

        assert!(table.is_empty());
        assert_eq!(table.max_processes(), 1);
        assert_eq!(table.pending_work_defaults().get(), pending_limits);
        table
            .try_spawn(SpawnOpts::default())
            .expect("the configured first slot is available");
        assert_eq!(
            table.try_spawn(SpawnOpts::default()),
            Err(SpawnLimitError),
            "the exact initial process limit governs the second reservation"
        );
    }

    #[test]
    fn shared_process_admission_is_vm_wide() {
        let atoms = Arc::new(AtomTable::default());
        let mut owner = ProcessTable::new(Arc::clone(&atoms));
        let mut sibling = sibling_table(&owner, atoms);
        owner.set_max_processes(2);

        owner.try_spawn(SpawnOpts::default()).expect("first slot");
        let second = sibling
            .try_spawn(SpawnOpts::default())
            .expect("second slot on sibling");
        assert_eq!(
            owner.try_spawn(SpawnOpts::default()),
            Err(SpawnLimitError),
            "a sibling reservation must consume the same VM-wide limit"
        );

        sibling.exit_process(&second, ExitReason::Normal);
        assert!(
            owner.try_spawn(SpawnOpts::default()).is_ok(),
            "a genuine exit must return one VM-wide admission slot"
        );
    }

    #[test]
    fn exit_contains_process_owned_destructor_panic_then_terminalizes() {
        let mut table = table();
        table.set_max_processes(1);
        let directory = table.pid_directory_handle();
        let pid = table.try_spawn(SpawnOpts::default()).unwrap();
        let observed_closing = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let trap = panic_on_drop_trap(&table, &pid, Arc::clone(&observed_closing));
        assert!(table.install_pending_trap(&pid, trap));

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            table.exit_process(&pid, ExitReason::Normal);
        }));

        assert!(result.is_err());
        assert!(observed_closing.load(std::sync::atomic::Ordering::Acquire));
        assert!(table.get(&pid).is_none());
        assert!(!table.live_set_handle().contains(&pid));
        let replacement = directory
            .reserve_fresh()
            .expect("exit releases one +P slot");
        assert_eq!(
            directory.reserve_fresh().unwrap_err(),
            crate::PidReserveError::ProcessLimit,
            "the panicking exit releases the slot exactly once"
        );
        drop(replacement);
    }

    #[test]
    fn halt_contains_process_owned_destructor_panic_then_terminalizes() {
        let mut table = table();
        table.set_max_processes(1);
        let directory = table.pid_directory_handle();
        let pid = table.try_spawn(SpawnOpts::default()).unwrap();
        let observed_closing = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let trap = panic_on_drop_trap(&table, &pid, Arc::clone(&observed_closing));
        assert!(table.install_pending_trap(&pid, trap));

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            table.remove_process_halted(&pid);
        }));

        assert!(result.is_err());
        assert!(observed_closing.load(std::sync::atomic::Ordering::Acquire));
        assert!(table.get(&pid).is_none());
        assert!(!table.live_set_handle().contains(&pid));
        let replacement = directory
            .reserve_fresh()
            .expect("halt releases one +P slot");
        assert_eq!(
            directory.reserve_fresh().unwrap_err(),
            crate::PidReserveError::ProcessLimit,
            "the panicking halt releases the slot exactly once"
        );
        drop(replacement);
    }

    #[test]
    fn table_teardown_contains_panic_and_terminalizes_every_resident() {
        let mut table = table();
        table.set_max_processes(2);
        let directory = table.pid_directory_handle();
        let live_set = table.live_set_handle();
        let panicking = table.try_spawn(SpawnOpts::default()).unwrap();
        let ordinary = table.try_spawn(SpawnOpts::default()).unwrap();
        let observed_closing = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let trap = panic_on_drop_trap(&table, &panicking, Arc::clone(&observed_closing));
        assert!(table.install_pending_trap(&panicking, trap));

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(table)));

        assert!(result.is_err());
        assert!(observed_closing.load(std::sync::atomic::Ordering::Acquire));
        assert!(!live_set.contains(&panicking));
        assert!(!live_set.contains(&ordinary));
        let first = directory.reserve_fresh().expect("first teardown slot");
        let second = directory.reserve_fresh().expect("second teardown slot");
        assert_eq!(
            directory.reserve_fresh().unwrap_err(),
            crate::PidReserveError::ProcessLimit,
            "teardown releases every slot exactly once before unwinding"
        );
        drop((first, second));
    }

    #[test]
    fn dropping_a_table_releases_only_its_resident_processes() {
        let atoms = Arc::new(AtomTable::default());
        let mut owner = ProcessTable::new(Arc::clone(&atoms));
        let mut sibling = sibling_table(&owner, atoms);
        owner.set_max_processes(2);

        owner.try_spawn(SpawnOpts::default()).expect("owner slot");
        sibling
            .try_spawn(SpawnOpts::default())
            .expect("sibling slot");
        assert_eq!(owner.try_spawn(SpawnOpts::default()), Err(SpawnLimitError));

        drop(sibling);
        assert!(
            owner.try_spawn(SpawnOpts::default()).is_ok(),
            "dropping a sibling must return its resident slots"
        );
    }

    #[test]
    fn installed_runtime_processes_participate_in_process_admission() {
        let mut table = table();
        table.set_max_processes(1);
        let number = table.arc_pid_gen().next();
        let pid = table
            .identity_domain()
            .mint_pid(number.id, number.serial)
            .expect("valid runtime helper pid");
        let process = Process::new_with_defaults(
            table.identity_domain().clone(),
            pid.clone(),
            SpawnOpts::default(),
            &table.spawn_defaults().get(),
        );

        table
            .try_install_process(process)
            .expect("runtime helper uses the only slot");
        assert_eq!(table.try_spawn(SpawnOpts::default()), Err(SpawnLimitError));

        table.exit_process(&pid, ExitReason::Normal);
        assert!(
            table.try_spawn(SpawnOpts::default()).is_ok(),
            "exiting the runtime helper must return its slot"
        );
    }

    // -----------------------------------------------------------------------
    // Cross-scheduler routing (multi-scheduler R2)
    // -----------------------------------------------------------------------

    /// No outbox installed (the N=1 default) -> every local-node pid is
    /// self-owned and a send never routes cross-scheduler. Byte-identical to R1.
    #[test]
    fn no_outbox_keeps_every_local_pid_self_owned() {
        let mut t = table();
        let pid = t.spawn(SpawnOpts::default());
        assert!(
            t.home_is_local(&pid),
            "with no outbox, a local-node pid must be self-owned"
        );
        let routed = t.try_route_cross_sched(CrossSchedSignal::Send {
            target: pid,
            msg: off(Term::from(1i64)),
            token: dreamvm_resources::StagedToken::Preserve,
            priority: false,
        });
        assert!(
            !routed,
            "with no outbox installed, no send may route cross-scheduler"
        );
    }

    /// Delivery may not fall back to the raw scheduler-control lane when exact
    /// routes have not been installed.
    #[test]
    fn cross_scheduler_send_does_not_use_raw_control_inbox() {
        use dreamvm_resources::cross_sched::Channel;

        let atoms = Arc::new(AtomTable::default());
        // Scheduler A (home 0) and scheduler B (home 1). Both on the same node
        // (`nonode@nohost`) -- the multi-scheduler case is same node, distinct
        // schedulers, exactly what a sibling-owned pid looks like.
        let mut sched_a = ProcessTable::new(Arc::clone(&atoms));
        let mut sched_b = sibling_table(&sched_a, atoms);

        // Each scheduler owns an inbox; the senders form the routing registry.
        let (a_tx, _a_rx) = Channel::<CrossSchedSignal>::new();
        let (b_tx, b_rx) = Channel::<CrossSchedSignal>::new();

        // The receiver lives on scheduler B.
        let receiver = sched_b.spawn(SpawnOpts::default());

        // A's outbox: home 0, senders [A, B], and a resolver that homes the
        // receiver on B (index 1) and everything else on A (index 0). This
        // stands in for the R6 home-from-pid encoding.
        let receiver_for_resolver = receiver.clone();
        sched_a.install_cross_sched_outbox(
            0,
            vec![a_tx, b_tx],
            Box::new(
                move |pid: &Pid| {
                    if *pid == receiver_for_resolver { 1 } else { 0 }
                },
            ),
        );

        // From A's perspective the receiver is NOT self-owned: it homes on B.
        assert!(
            !sched_a.home_is_local(&receiver),
            "a sibling-homed pid must report home_is_local == false on A"
        );

        // Route a send from A to the B-homed receiver. It must go onto B's inbox
        // and NOT be delivered into A's table (A does not even hold the pid).
        let msg = Term::from(42i64);
        let routed = sched_a.try_route_cross_sched(CrossSchedSignal::Send {
            target: receiver.clone(),
            msg: off(msg.clone()),
            token: dreamvm_resources::StagedToken::Preserve,
            priority: false,
        });
        assert!(!routed, "delivery requires the exact-route lane");
        assert!(
            sched_a.get(&receiver).is_none(),
            "the cross-scheduler target must not exist in A's table"
        );

        assert!(b_rx.drain().is_empty(), "the raw lane stays control-only");
        let proc = sched_b.get(&receiver).expect("receiver lives on B");
        assert!(proc.inbox.peek_all().is_empty());
    }

    #[test]
    fn exact_route_dead_target_preserves_observable_failure_variants() {
        let mut table = table();
        let dead = table
            .identity_domain()
            .mint_pid(98_765, 0)
            .expect("dead PID coordinates are valid in this VM");
        let requester = table.spawn(SpawnOpts::default());
        let _directory = table.pid_directory_handle().enable_inbox_routes();
        let routed_inboxes = install_test_routed_lanes(&mut table, 2);

        assert!(!table.try_route_cross_sched(CrossSchedSignal::GroupLeader {
            target: dead.clone(),
            group_leader: requester.clone(),
        }));
        assert!(!table.try_route_cross_sched(CrossSchedSignal::SystemTask {
            target: dead,
            requester,
            request_id: off(Term::from(1_i64)),
            task: dreamvm_resources::CrossSchedSystemTask::GarbageCollect { major: true },
        }));
        assert!(
            routed_inboxes
                .iter()
                .all(|receiver| receiver.drain().is_empty()),
            "failed exact-route admission cannot post a wake"
        );
    }

    /// With the shared `InboxDirectory` installed,
    /// a cross-scheduler Send STAGES directly into the receiver's producer (not
    /// onto the owning scheduler's inbox) and posts a payload-free `Wake` hint,
    /// FIFO-safe by construction and stable for the process generation.
    #[test]
    fn cross_scheduler_send_stages_into_producer_and_wakes_with_directory() {
        use dreamvm_resources::cross_sched::Channel;

        let atoms = Arc::new(AtomTable::default());
        let mut sched_a = ProcessTable::new(Arc::clone(&atoms));
        let mut sched_b = sibling_table(&sched_a, atoms);

        let (a_tx, _a_rx) = Channel::<CrossSchedSignal>::new();
        let (b_tx, b_rx) = Channel::<CrossSchedSignal>::new();

        let receiver = sched_b.spawn(SpawnOpts::default());

        // The shared producer directory: publish B's receiver so any scheduler
        // resolves its stable producer without B's &mut table.
        let dir = sched_a.pid_directory_handle().enable_inbox_routes();
        let receiver_producer = sched_b
            .get(&receiver)
            .expect("receiver on B")
            .inbox
            .producer();
        // Publish the receiver at home 1 (B) -- the Wake is posted to THIS home.
        seed_initial_test_route(&sched_a, &receiver, 1, Arc::clone(&receiver_producer));

        // A homes the receiver on B (index 1); install the SAME directory on A.
        let receiver_for_resolver = receiver.clone();
        sched_a.install_cross_sched_outbox(
            0,
            vec![a_tx, b_tx],
            Box::new(
                move |pid: &Pid| {
                    if *pid == receiver_for_resolver { 1 } else { 0 }
                },
            ),
        );
        let routed_inboxes = install_test_routed_lanes(&mut sched_a, 2);
        sched_a.install_inbox_directory(Arc::clone(&dir));

        // Route a Send from A. With a directory installed, delivery decouples:
        // STAGE into the receiver's producer, then a Wake hint to B (home 1).
        let msg = Term::from(42i64);
        let routed = sched_a.try_route_cross_sched(CrossSchedSignal::Send {
            target: receiver.clone(),
            msg: off(msg.clone()),
            token: dreamvm_resources::StagedToken::Preserve,
            priority: false,
        });
        assert!(routed, "a sibling-homed send must be handled");

        // B's inbox carries the Wake HINT, not the Send payload.
        assert!(b_rx.drain().is_empty(), "delivery bypasses the raw lane");
        let queued = routed_inboxes[1].drain();
        assert_eq!(queued.len(), 1, "exactly one Wake hint reaches B");
        match queued[0].signal() {
            CrossSchedSignal::Wake { target } => {
                assert_eq!(target, &receiver, "the Wake names the receiver")
            }
            other => panic!("expected a Wake hint, got {other:?}"),
        }
        #[cfg(feature = "test-observability")]
        {
            let snapshot = sched_a.authority_observation();
            assert_eq!(snapshot.staged_delivery_commits(), 1);
            assert_eq!(snapshot.exact_wake_posts(), 1);
            assert_eq!(snapshot.exact_wake_reposts(), 0);
            assert_eq!(snapshot.exact_delivery_wakes_conserve(), Some(true));
        }

        // The message is staged, not yet in the mailbox.
        assert_eq!(
            sched_b
                .get(&receiver)
                .expect("receiver")
                .inbox
                .message_len(),
            0,
            "the message is staged in the producer, not yet ingested"
        );

        // B ingests the receiver's producer (what the Wake drain arm drives): the
        // message is now in the receiver's mailbox, in arrival order.
        sched_b.ingest(&receiver);
        assert_eq!(
            sched_b.get(&receiver).expect("receiver").inbox.peek_all(),
            vec![msg],
            "the staged message is delivered into the mailbox on ingest"
        );
    }

    #[test]
    fn cross_scheduler_nif_send_reports_producer_admission_and_exit_race() {
        use dreamvm_resources::cross_sched::Channel;

        let atoms = Arc::new(AtomTable::default());
        let mut sched_a = ProcessTable::new(Arc::clone(&atoms));
        let mut sched_b = sibling_table(&sched_a, atoms);
        let caller = sched_a.spawn(SpawnOpts::default());
        let target = sched_b.spawn(SpawnOpts::default());
        let producer = sched_b.get(&target).unwrap().inbox.producer();
        let directory = sched_a.pid_directory_handle().enable_inbox_routes();
        seed_initial_test_route(&sched_a, &target, 1, Arc::clone(&producer));
        let (a_tx, _a_rx) = Channel::<CrossSchedSignal>::new();
        let (b_tx, b_rx) = Channel::<CrossSchedSignal>::new();
        let target_for_home = target.clone();
        sched_a.install_cross_sched_outbox(
            0,
            vec![a_tx, b_tx],
            Box::new(move |pid| usize::from(pid == &target_for_home)),
        );
        let routed_inboxes = install_test_routed_lanes(&mut sched_a, 2);
        sched_a.install_inbox_directory(directory);

        assert!(nif_send(&mut sched_a, &caller, &target, &Term::from(7_i64)));
        assert!(b_rx.drain().is_empty());
        assert!(matches!(
            routed_inboxes[1].drain().as_slice(),
            [routed] if matches!(routed.signal(), CrossSchedSignal::Wake { target: wake } if wake == &target)
        ));
        sched_b.ingest(&target);
        let process = sched_b.get_mut(&target).unwrap();
        assert_eq!(process.inbox.peek_current(), Some(&Term::from(7_i64)));
        assert_eq!(process.consume_current_msg_token(), MsgToken::Undefined);

        // Model target exit winning the producer-admission lock while a stale
        // directory clone still exists. Unlike BEAM's routed send, NIF send
        // must return false and must not post a wake.
        sched_b
            .get_mut(&target)
            .unwrap()
            .transition_to_exiting(ExitStatusReason { is_normal: true });
        assert!(!nif_send(
            &mut sched_a,
            &caller,
            &target,
            &Term::from(8_i64)
        ));
        assert!(routed_inboxes[1].drain().is_empty());

        // Halt removal drops the process while this test deliberately retains
        // both the directory entry and a cloned producer. Neither stale handle
        // may re-open admission or produce a wake.
        sched_b.remove_process_halted(&target);
        assert!(sched_b.get(&target).is_none());
        assert!(producer.reserve_nif_send().is_none());
        assert!(!nif_send(
            &mut sched_a,
            &caller,
            &target,
            &Term::from(9_i64)
        ));
        assert!(routed_inboxes[1].drain().is_empty());
    }

    #[test]
    fn monitor_losing_admission_to_closed_sibling_delivers_noproc_down() {
        use dreamvm_resources::cross_sched::Channel;

        let atoms = Arc::new(AtomTable::default());
        let mut sched_a = ProcessTable::new(Arc::clone(&atoms));
        let mut sched_b = sibling_table(&sched_a, atoms);
        let watcher = sched_a.spawn(SpawnOpts::default());
        let target = sched_b.spawn(SpawnOpts::default());
        let dir = sched_a.pid_directory_handle().enable_inbox_routes();
        seed_initial_test_route(
            &sched_a,
            &watcher,
            0,
            sched_a.get(&watcher).expect("watcher").inbox.producer(),
        );
        seed_initial_test_route(
            &sched_a,
            &target,
            1,
            sched_b.get(&target).expect("target").inbox.producer(),
        );
        let (a_tx, _a_rx) = Channel::<CrossSchedSignal>::new();
        let (b_tx, _b_rx) = Channel::<CrossSchedSignal>::new();
        let target_for_home = target.clone();
        sched_a.install_cross_sched_outbox(
            0,
            vec![a_tx, b_tx],
            Box::new(move |pid| usize::from(pid == &target_for_home)),
        );
        let _routed_inboxes = install_test_routed_lanes(&mut sched_a, 2);
        sched_a.install_inbox_directory(Arc::clone(&dir));

        // Keep the directory entry to model a sender that cloned the producer
        // just before exit removed the entry, but let closure win its staging
        // lock before the monitor attempts admission.
        let _ = sched_b
            .get(&target)
            .expect("target")
            .inbox
            .close_and_take_staged();
        let mref = sched_a
            .identity_domain()
            .mint_ref([91, 0, 0])
            .expect("valid local monitor ref");
        let registered_name = sched_a
            .atom_table()
            .intern("closing_name_target")
            .expect("atom cap");
        assert!(sched_a.try_route_cross_sched(CrossSchedSignal::Monitor {
            target: target.clone(),
            from: watcher.clone(),
            mref: mref.clone(),
            registered_name: Some(registered_name.clone()),
        }));

        sched_a.ingest(&watcher);
        let noproc = Term::atom_indexed(sched_a.atom_table().intern("noproc").expect("atom cap"));
        let downs = sched_a
            .get(&watcher)
            .expect("watcher remains alive")
            .inbox
            .signal_iter()
            .filter(|signal| {
                matches!(
                    signal,
                    Signal::Down {
                        ref_id,
                        object: crate::MonitorObject::Name { name, .. },
                        reason,
                    } if ref_id == &mref && name == &registered_name && reason == &noproc
                )
            })
            .count();
        assert_eq!(
            downs, 1,
            "closed-target name monitor preserves its object in the noproc DOWN"
        );
    }

    /// EEP-76 residual (N>1 cross-scheduler priority): a `CrossSchedSignal::Send`
    /// carrying `priority: true` (an `erlang:send(PrioAlias, Msg, [priority])`
    /// resolving to a SIBLING scheduler) must stage into the receiver's PRIORITY
    /// PREFIX, so on ingest it lands AHEAD of an ordinary message already queued
    /// -- not collapse to an ordinary tail append. Before the fix the flag was
    /// dropped at the seam and a sibling-scheduler priority send delivered
    /// ordinary (N=1 was exact; only N>1 lost it).
    #[test]
    fn cross_scheduler_priority_send_stages_into_the_priority_prefix() {
        use dreamvm_resources::cross_sched::Channel;

        let atoms = Arc::new(AtomTable::default());
        let mut sched_a = ProcessTable::new(Arc::clone(&atoms));
        let mut sched_b = sibling_table(&sched_a, atoms);

        let (a_tx, _a_rx) = Channel::<CrossSchedSignal>::new();
        let (b_tx, _b_rx) = Channel::<CrossSchedSignal>::new();

        let receiver = sched_b.spawn(SpawnOpts::default());

        // An ORDINARY message is already sitting in the receiver's mailbox.
        let ordinary = Term::from(1i64);
        assert!(sched_b.send(&receiver, ordinary.clone()));

        // Shared producer directory: publish B's receiver at home 1.
        let dir = sched_a.pid_directory_handle().enable_inbox_routes();
        let receiver_producer = sched_b
            .get(&receiver)
            .expect("receiver on B")
            .inbox
            .producer();
        seed_initial_test_route(&sched_a, &receiver, 1, Arc::clone(&receiver_producer));

        let receiver_for_resolver = receiver.clone();
        sched_a.install_cross_sched_outbox(
            0,
            vec![a_tx, b_tx],
            Box::new(
                move |pid: &Pid| {
                    if *pid == receiver_for_resolver { 1 } else { 0 }
                },
            ),
        );
        let _routed_inboxes = install_test_routed_lanes(&mut sched_a, 2);
        sched_a.install_inbox_directory(Arc::clone(&dir));

        // Route a PRIORITY Send from A -> stages into the receiver's producer.
        let prio_msg = Term::from(99i64);
        let routed = sched_a.try_route_cross_sched(CrossSchedSignal::Send {
            target: receiver.clone(),
            msg: off(prio_msg.clone()),
            token: dreamvm_resources::StagedToken::Preserve,
            priority: true,
        });
        assert!(routed, "a sibling-homed priority send must be handled");

        // B ingests: the priority message jumps AHEAD of the ordinary one.
        sched_b.ingest(&receiver);
        assert_eq!(
            sched_b.get(&receiver).expect("receiver").inbox.peek_all(),
            vec![prio_msg, ordinary],
            "the cross-scheduler priority send must land ahead of the ordinary \
             message already in the mailbox (priority prefix, not tail)"
        );
    }

    /// A target whose base home is this scheduler but whose static admission
    /// selected a sibling is not resident here. The base `home_of` result alone
    /// would direct-push locally, miss, and silently drop the message. The exact
    /// directory instead routes to the non-default resident's stable producer.
    #[test]
    fn nondefault_placement_overrides_pure_home_without_drop() {
        use dreamvm_resources::cross_sched::Channel;

        let atoms = Arc::new(AtomTable::default());
        let mut sched_a = ProcessTable::new(Arc::clone(&atoms));
        let mut sched_b = sibling_table(&sched_a, atoms);

        // The target actually lives on B; publish it in the shared directory at
        // home 1 (B) with its stable producer.
        let target = sched_b.spawn(SpawnOpts::default());
        let target_producer = sched_b.get(&target).expect("target on B").inbox.producer();
        let dir = sched_a.pid_directory_handle().enable_inbox_routes();
        seed_initial_test_route(&sched_a, &target, 1, Arc::clone(&target_producer));

        let (a_tx, _a_rx) = Channel::<CrossSchedSignal>::new();
        let (b_tx, b_rx) = Channel::<CrossSchedSignal>::new();

        // A's pure resolver homes every pid to A (index 0). The directory records
        // this target's explicit initial placement on B.
        sched_a.install_cross_sched_outbox(0, vec![a_tx, b_tx], Box::new(|_pid: &Pid| 0));
        let routed_inboxes = install_test_routed_lanes(&mut sched_a, 2);
        sched_a.install_inbox_directory(Arc::clone(&dir));

        // A `!`-send from A to the non-default target must not drop.
        let msg = Term::from(99i64);
        let out = sched_a.deliver_to_local_pid_routed(
            target.clone(),
            &msg,
            MsgToken::Undefined,
            true,
            false,
        );
        assert_eq!(
            out,
            Some(target.clone()),
            "the send is accepted, not dropped"
        );

        // A Wake hint reaches B (the target's real home), and the payload is staged
        // in the target's producer -- delivered on B's next ingest, not lost.
        assert_eq!(
            routed_inboxes[1].drain().len(),
            1,
            "one Wake reaches the target's real home"
        );
        assert!(b_rx.drain().is_empty());
        sched_b.ingest(&target);
        assert_eq!(
            sched_b.get(&target).expect("target").inbox.peek_all(),
            vec![msg],
            "the message reaches the placed target's mailbox (no drop)"
        );

        // Control: a target the directory does NOT hold is genuinely dead -> the
        // local push misses and the send is the OTP dead-pid no-op (None), NOT a
        // spurious reroute.
        let ghost = sched_a
            .identity_domain()
            .mint_pid(987_654, 0)
            .expect("valid absent local pid");
        assert_eq!(
            sched_a.deliver_to_local_pid_routed(
                ghost,
                &Term::from(1i64),
                MsgToken::Undefined,
                true,
                false
            ),
            None,
            "a truly-dead target (absent from the directory) stays an OTP no-op drop"
        );
    }

    /// Alias reply-routing across static placement: a `gen_server:call` reply is an
    /// alias-ref send (`Server ! {[alias|Ref], Reply}` -> the send TARGET is the
    /// alias `Ref`). When the alias owner was initially placed on a sibling, the
    /// reply must resolve the owner pid and route to its home (via the placement
    /// `home_of` + the decoupled producer directory), NOT to the arming scheduler /
    /// the owner's stale pure home. This is the seam the +S4 serving-saturation gate
    /// found misrouting a `{[alias|Ref], ok}` reply onto the WRONG process.
    ///
    /// Shape modelled: the owner `P`'s CURRENT home resolves to a sibling (B), and
    /// the reply is sent from the arming scheduler A (a DIFFERENT scheduler than P's
    /// home). The reply must land in P's mailbox on B -- never on a decoy resident on
    /// the arming scheduler A.
    #[test]
    fn alias_reply_to_nondefault_owner_routes_to_home_not_arming_scheduler() {
        use dreamvm_resources::cross_sched::Channel;
        let atoms = Arc::new(AtomTable::default());
        // A = the alias-arming / reply-sending scheduler (home 0).
        // B = the owner's initial non-default home (home 1).
        // Siblings share ONE `PidGenerator` (as `new_sibling` wires in production),
        // so pids are node-unique across the two tables -- a per-table generator
        // would mint COLLIDING pids and make the decoy/owner the same identity.
        let mut sched_a = ProcessTable::new(Arc::clone(&atoms));
        let mut sched_b = sibling_table(&sched_a, atoms);
        // One node-global alias table across both siblings (as `new_sibling` wires
        // it in production), so an alias armed by a process on B resolves from a send
        // running on A.
        sched_a.set_alias_registry(sched_b.alias_registry_handle());

        // The owner P lives on B. A decoy
        // D lives on A (the arming/sender scheduler) -- the reply must NOT land on it.
        let owner = sched_b.spawn(SpawnOpts::default());
        let decoy = sched_a.spawn(SpawnOpts::default());

        // Arm the alias: `alias_ref -> owner` in the shared node-global registry.
        let alias_ref = sched_a
            .identity_domain()
            .mint_ref([4242, 0, 0])
            .expect("valid local alias");
        sched_a.insert_alias(alias_ref.clone(), owner.clone());

        // Publish P's stable producer at its home (B, index 1).
        let dir = sched_a.pid_directory_handle().enable_inbox_routes();
        let owner_producer = sched_b.get(&owner).expect("owner on B").inbox.producer();
        seed_initial_test_route(&sched_a, &owner, 1, Arc::clone(&owner_producer));

        // A's outbox homes the owner on B (index 1) and everything else on A -- the
        // placement-aware resolver's answer for the owner.
        let (a_tx, _a_rx) = Channel::<CrossSchedSignal>::new();
        let (b_tx, b_rx) = Channel::<CrossSchedSignal>::new();
        let owner_for_resolver = owner.clone();
        sched_a.install_cross_sched_outbox(
            0,
            vec![a_tx, b_tx],
            Box::new(
                move |pid: &Pid| {
                    if *pid == owner_for_resolver { 1 } else { 0 }
                },
            ),
        );
        let routed_inboxes = install_test_routed_lanes(&mut sched_a, 2);
        sched_a.install_inbox_directory(Arc::clone(&dir));

        // The reply: `deliver_send` with the alias REF as the target (the gen:reply
        // shape). The payload is a distinctive int -- routing is target-driven, so
        // the tuple `{[alias|Ref], ok}` shape is orthogonal to which process it
        // reaches; the int makes the mailbox assertion crisp.
        let reply = Term::from(4242i64);
        let alias_term = Term::reference(alias_ref);
        let out = sched_a
            .deliver_send(&decoy, &alias_term, &reply, true)
            .expect("alias send is well-formed");
        assert_eq!(
            out,
            Some(owner.clone()),
            "the alias reply resolves the owner and is accepted (routed to B)"
        );

        // The reply was NOT delivered onto the arming scheduler's decoy.
        assert_eq!(
            sched_a.get(&decoy).expect("decoy on A").inbox.message_len(),
            0,
            "the reply must NOT land on a process resident on the arming scheduler"
        );

        // A Wake hint for the OWNER reached B (its current home), and the payload is
        // staged in the owner's producer -- delivered on B's next ingest.
        assert!(b_rx.drain().is_empty());
        let queued = routed_inboxes[1].drain();
        assert_eq!(queued.len(), 1, "exactly one Wake hint reaches B");
        match queued[0].signal() {
            CrossSchedSignal::Wake { target } => {
                assert_eq!(target, &owner, "the Wake names the alias owner")
            }
            other => panic!("expected a Wake hint for the owner, got {other:?}"),
        }
        sched_b.ingest(&owner);
        // RECEIVER-SIDE model: the reply arrives as an `AliasMsg` SIGNAL in the
        // placed owner's queue (converted at the owner's drain), not a committed
        // mailbox message. Routing correctness is what this test pins: the signal
        // reached the owner's producer on its CURRENT home, not the arming decoy.
        let owner_b = sched_b.get(&owner).expect("owner");
        assert!(
            owner_b.inbox.peek_all().is_empty(),
            "the reply is a signal, not yet a committed mailbox message"
        );
        match owner_b.inbox.signal_iter().next() {
            Some(crate::signal_queue::Signal::AliasMsg { msg, .. }) => assert_eq!(*msg, reply),
            other => panic!("expected the reply as an AliasMsg signal, got {other:?}"),
        }
    }

    /// Alias reply-routing when the pure home is local but explicit placement is
    /// remote: the pure resolver homes the owner on the
    /// SENDER's own scheduler (`home_of == our home`), so `home_is_local` is wrongly
    /// TRUE, yet the owner is absent here. The alias reply must reroute via the
    /// authoritative directory into the owner's stable
    /// producer, NOT direct-push-miss-and-drop (or land on a same-scheduler decoy).
    /// This is the alias-layer analogue of
    /// `nondefault_placement_overrides_pure_home_without_drop`.
    #[test]
    fn alias_reply_stale_pure_home_reroutes_via_directory() {
        use dreamvm_resources::cross_sched::Channel;
        let atoms = Arc::new(AtomTable::default());
        // Shared pid generator (see the sibling note in the test above): distinct
        // node-unique pids for the owner and the decoy.
        let mut sched_a = ProcessTable::new(Arc::clone(&atoms));
        let mut sched_b = sibling_table(&sched_a, atoms);
        sched_a.set_alias_registry(sched_b.alias_registry_handle());

        // The owner actually lives on B; a decoy lives on A (the sender).
        let owner = sched_b.spawn(SpawnOpts::default());
        let decoy = sched_a.spawn(SpawnOpts::default());

        let alias_ref = sched_a
            .identity_domain()
            .mint_ref([777, 0, 0])
            .expect("valid local alias");
        sched_a.insert_alias(alias_ref.clone(), owner.clone());

        let dir = sched_a.pid_directory_handle().enable_inbox_routes();
        let owner_producer = sched_b.get(&owner).expect("owner on B").inbox.producer();
        seed_initial_test_route(&sched_a, &owner, 1, Arc::clone(&owner_producer));

        let (a_tx, _a_rx) = Channel::<CrossSchedSignal>::new();
        let (b_tx, b_rx) = Channel::<CrossSchedSignal>::new();
        // The pure resolver homes every pid to A (index 0), while the exact
        // directory records this owner on B.
        sched_a.install_cross_sched_outbox(0, vec![a_tx, b_tx], Box::new(|_pid: &Pid| 0));
        let routed_inboxes = install_test_routed_lanes(&mut sched_a, 2);
        sched_a.install_inbox_directory(Arc::clone(&dir));

        let reply = Term::from(777i64);
        let alias_term = Term::reference(alias_ref);
        let out = sched_a
            .deliver_send(&decoy, &alias_term, &reply, true)
            .expect("alias send is well-formed");
        assert_eq!(
            out,
            Some(owner.clone()),
            "the alias reply is accepted (rerouted via the directory, not dropped)"
        );
        assert_eq!(
            sched_a.get(&decoy).expect("decoy on A").inbox.message_len(),
            0,
            "the reply must NOT land on a same-scheduler decoy"
        );

        // Wake reached B; ingest delivers the reply to the owner.
        assert_eq!(
            routed_inboxes[1].drain().len(),
            1,
            "one Wake reaches the owner's real home"
        );
        assert!(b_rx.drain().is_empty());
        sched_b.ingest(&owner);
        // RECEIVER-SIDE model: the reply arrives as an `AliasMsg` signal on the
        // placed owner's home (converted at its drain), not a committed
        // message and not on the same-scheduler decoy.
        let owner_b = sched_b.get(&owner).expect("owner");
        assert!(
            owner_b.inbox.peek_all().is_empty(),
            "the reply is a signal, not yet a committed mailbox message"
        );
        match owner_b.inbox.signal_iter().next() {
            Some(crate::signal_queue::Signal::AliasMsg { msg, .. }) => assert_eq!(*msg, reply),
            other => panic!("expected the reply as an AliasMsg signal, got {other:?}"),
        }
    }

    /// Decoupled delivery guards against the dual-path FIFO hazard:
    /// a sender that reached the receiver CROSS-SCHEDULER (staged an un-ingested
    /// message into its producer) and then takes a local resident path must
    /// keep its per-sender send order. The later same-scheduler send goes through
    /// `deliver_to_local_pid_routed`'s resident direct-push arm; without the
    /// ingest-before-push fold, that push lands AHEAD of the earlier staged entry
    /// (the next ingest folds the older one behind the newer -> a FIFO reorder).
    /// With the fold, the resident push observes the same ordered queue every
    /// other sender does, so send order survives the co-residency flip.
    ///
    /// This is the failing-test-first guard for the mechanism fix: it FAILS
    /// (mailbox `[2, 1]`) on the pre-fix `deliver_to_local_pid_routed` and PASSES
    /// (`[1, 2]`) with the ingest-before-push.
    #[test]
    fn resident_send_folds_staged_producer_first_preserving_sender_fifo() {
        use dreamvm_resources::cross_sched::Channel;

        let atoms = Arc::new(AtomTable::default());
        let mut sched_b = ProcessTable::new(atoms);

        // The receiver is resident on THIS scheduler (B).
        let receiver = sched_b.spawn(SpawnOpts::default());
        let receiver_producer = sched_b.get(&receiver).expect("receiver").inbox.producer();

        // Step 1 (the sender was cross-scheduler): a message from the sender was
        // STAGED into the receiver's stable producer, not yet ingested.
        // This is exactly the state `try_route_cross_sched` leaves behind.
        let msg1 = Term::from(1i64);
        receiver_producer.stage_message(msg1.clone(), None);

        // A directory + outbox are installed (N>1). The resolver homes the
        // receiver to THIS scheduler (index 0), and the receiver is physically
        // resident, so `home_is_local(receiver)` is true -> the resident
        // direct-push arm of `deliver_to_local_pid_routed` is taken.
        let dir = sched_b.pid_directory_handle().enable_inbox_routes();
        seed_initial_test_route(&sched_b, &receiver, 0, Arc::clone(&receiver_producer));
        let (b_tx, _b_rx) = Channel::<CrossSchedSignal>::new();
        sched_b.install_cross_sched_outbox(0, vec![b_tx], Box::new(|_pid: &Pid| 0));
        sched_b.install_inbox_directory(Arc::clone(&dir));

        // Step 2: a same-scheduler send of a second message via the resident arm.
        let msg2 = Term::from(2i64);
        let out = sched_b.deliver_to_local_pid_routed(
            receiver.clone(),
            &msg2,
            MsgToken::Undefined,
            true,
            false,
        );
        assert_eq!(out, Some(receiver.clone()), "the resident send is accepted");

        // The receiver observes the sender's two messages IN SEND ORDER. The
        // ingest-before-push folded the staged msg1 ahead of the direct-pushed
        // msg2; a final ingest is a no-op (nothing left staged).
        sched_b.ingest(&receiver);
        assert_eq!(
            sched_b.get(&receiver).expect("receiver").inbox.peek_all(),
            vec![msg1, msg2],
            "per-sender FIFO survives the cross->co-resident flip: staged msg1 \
             before direct-pushed msg2, never [2, 1]"
        );
    }

    /// Decoupled delivery, the SIGNAL path (the exit-walk monitor-DOWN site): a
    /// sender's message and its later signal share ONE per-sender arrival stream
    /// in BEAM, so a monitor-DOWN delivered to an observer that has an earlier
    /// still-staged message must land BEHIND that message. Without the
    /// ingest-before-push fold at the resident push_signal site, the DOWN folds
    /// AHEAD of the staged message -- the co-residency-flip signal-vs-message
    /// reorder (the gen:call-reply-vs-EXIT divergence class).
    ///
    /// Failing-test-first guard: inbox arrival order is `['s', 'm']` (DOWN before
    /// message) on the pre-fix push_signal path and `['m', 's']` with the fold.
    #[test]
    fn exit_walk_monitor_down_folds_staged_message_first_preserving_fifo() {
        use dreamvm_resources::cross_sched::Channel;

        let atoms = Arc::new(AtomTable::default());
        let mut sched = ProcessTable::new(atoms);

        // Observer monitors target; both resident on THIS scheduler.
        let observer = sched.spawn(SpawnOpts::default());
        let target = sched.spawn(SpawnOpts::default());
        let mref = sched
            .identity_domain()
            .mint_ref([7, 0, 0])
            .expect("valid local monitor ref");
        sched
            .monitor(&observer, &target, mref)
            .expect("monitor recorded");

        // A message from the (soon-to-exit) target's peer was STAGED into the
        // observer's producer cross-scheduler and not yet ingested.
        let observer_producer = sched.get(&observer).expect("observer").inbox.producer();
        observer_producer.stage_message(Term::from(1i64), None);

        // Directory + outbox installed (N>1). The resolver homes every pid to THIS
        // scheduler (index 0); the observer is resident, so the exit-walk's
        // monitor-DOWN takes the resident push_signal arm (not the cross route),
        // where the fold now runs.
        let dir = sched.pid_directory_handle().enable_inbox_routes();
        seed_initial_test_route(&sched, &observer, 0, Arc::clone(&observer_producer));
        let (tx, _rx) = Channel::<CrossSchedSignal>::new();
        sched.install_cross_sched_outbox(0, vec![tx], Box::new(|_pid: &Pid| 0));
        sched.install_inbox_directory(dir);

        // Target exits abnormally: the exit walk delivers a Signal::Down to the
        // resident observer.
        sched.exit_process(&target, ExitReason::Abnormal(Term::from(99i64)));

        // The observer observes the staged message AHEAD of the DOWN signal in one
        // arrival-ordered queue: ['m', 's'], never ['s', 'm'].
        assert_eq!(
            sched.get(&observer).expect("observer").inbox.entry_kinds(),
            vec!['m', 's'],
            "the monitor-DOWN folds BEHIND the earlier staged message (per-sender \
             message+signal FIFO across the co-residency flip), never ahead of it"
        );
    }

    /// A linked peer can be placed away from the scheduler its pid hashes to. The
    /// exit walk must use the live inbox directory in that case; the pure home
    /// resolver still points back at this table, where the peer is no longer
    /// resident. Dropping the linked EXIT here leaves trapping supervisors and
    /// OTP protocols such as `mod_esi` waiting forever for a child that is gone.
    #[test]
    fn link_exit_reaches_peer_on_nondefault_home() {
        use dreamvm_resources::cross_sched::Channel;

        let atoms = Arc::new(AtomTable::default());
        let mut sched_a = ProcessTable::new(Arc::clone(&atoms));
        let mut sched_b = sibling_table(&sched_a, atoms);

        let child = sched_a.spawn(SpawnOpts::default());
        let parent = sched_b.spawn(SpawnOpts::default());
        sched_a
            .get_mut(&child)
            .expect("child on A")
            .rare_mut()
            .links
            .insert(parent.clone());
        sched_b
            .get_mut(&parent)
            .expect("parent on B")
            .rare_mut()
            .links
            .insert(child.clone());

        let directory = sched_a.pid_directory_handle().enable_inbox_routes();
        let parent_producer = sched_b.get(&parent).expect("parent on B").inbox.producer();
        seed_initial_test_route(&sched_a, &parent, 1, parent_producer);

        let (a_tx, _a_rx) = Channel::<CrossSchedSignal>::new();
        let (b_tx, b_rx) = Channel::<CrossSchedSignal>::new();
        // The pure resolver says every pid belongs on A. The directory records
        // the parent's initial placement on B.
        sched_a.install_cross_sched_outbox(0, vec![a_tx, b_tx], Box::new(|_| 0));
        let routed_inboxes = install_test_routed_lanes(&mut sched_a, 2);
        sched_a.install_inbox_directory(directory);

        sched_a.exit_process(&child, ExitReason::Normal);

        assert_eq!(
            routed_inboxes[1].drain().len(),
            1,
            "the parent's current scheduler must receive a wake hint"
        );
        assert!(b_rx.drain().is_empty());
        sched_b.ingest(&parent);
        assert!(
            matches!(
                sched_b
                    .get(&parent)
                    .expect("parent remains alive")
                    .inbox
                    .signal_iter()
                    .next(),
                Some(crate::signal_queue::Signal::Exit { from, .. })
                    if from == &child
            ),
            "the placed parent must receive the linked child's EXIT signal"
        );
    }

    /// `pending_trap_count` counts exactly the processes parked on any in-flight
    /// trap (status `TrapWaiting` + a live `pending_trap`). A plain runnable
    /// process is not counted; parking one bumps the count; a second untrapped
    /// process does not.
    #[test]
    fn pending_trap_count_counts_only_trap_parked_processes() {
        let atoms = Arc::new(AtomTable::default());
        let mut table = ProcessTable::new(atoms);

        let idle = table.spawn(SpawnOpts::default());
        let worker = table.spawn(SpawnOpts::default());
        assert_eq!(
            table.pending_trap_count(),
            0,
            "no process is trap-parked yet"
        );

        let fut: crate::process::TrapFuture = Box::pin(async { Ok(Term::nil()) });
        assert!(table.install_pending_trap(&worker, fut));
        assert_eq!(
            table.pending_trap_count(),
            1,
            "parking `worker` on a trap makes the in-flight count 1"
        );

        // The idle process (Runnable, no pending_trap) is not counted.
        assert!(
            table.get(&idle).unwrap().pending_trap.is_none(),
            "the idle process is genuinely untrapped"
        );
        assert_eq!(
            table.pending_trap_count(),
            1,
            "an untrapped process does not inflate the in-flight count"
        );
    }

    #[test]
    fn pids_with_pending_introspect_returns_only_parked_requests() {
        let mut table = table();
        let requester = table.spawn(SpawnOpts::default());
        let empty = table.spawn(SpawnOpts::default());
        let parked = table.spawn(SpawnOpts::default());

        assert!(
            table.push_pending_introspect(
                &parked,
                crate::PendingIntrospect {
                    requester,
                    req_ref: table
                        .identity_domain()
                        .mint_ref([101, 0, 0])
                        .expect("valid introspection request ref"),
                    items: dreamvm_resources::cross_sched::IntrospectItems::CurrentStacktrace,
                    reply: dreamvm_resources::cross_sched::IntrospectReply::new(),
                }
            )
        );

        let pids = table.pids_with_pending_introspect();
        assert_eq!(pids, vec![parked]);
        assert!(
            !pids.contains(&empty),
            "processes with an unmaterialised rare state must not be reported"
        );
    }

    #[test]
    fn exit_resolves_every_accepted_pending_introspection_request() {
        use dreamvm_resources::cross_sched::{IntrospectItems, IntrospectReply};

        let mut table = table();
        let requester = table.spawn(SpawnOpts::default());
        let target = table.spawn(SpawnOpts::default());
        let detached = |term: Term| dreamvm_term::OffHeapTerm::detach(&term);
        let items = vec![
            IntrospectItems::CurrentStacktrace,
            IntrospectItems::Dictionary,
            IntrospectItems::DictionaryKey(detached(Term::int(7))),
            IntrospectItems::StackSize,
            IntrospectItems::CatchLevel,
            IntrospectItems::Label,
            IntrospectItems::Backtrace,
            IntrospectItems::CurrentFunction,
            IntrospectItems::CurrentLocation,
            IntrospectItems::GcInfo,
            IntrospectItems::CheckProcessCode(detached(Term::atom(erly_symbols::Atom::known(
                "sample_module",
            )))),
            IntrospectItems::KeyList(Vec::new()),
            IntrospectItems::OwnerLayer6(detached(Term::atom(erly_symbols::Atom::known("status")))),
        ];
        let mut replies = Vec::new();

        for (index, item) in items.into_iter().enumerate() {
            let reply = IntrospectReply::new();
            assert!(
                table.push_pending_introspect(
                    &target,
                    crate::PendingIntrospect {
                        requester: requester.clone(),
                        req_ref: table
                            .identity_domain()
                            .mint_ref([index as u32 + 200, 0, 0])
                            .expect("valid introspection request ref"),
                        items: item.clone(),
                        reply: reply.clone(),
                    }
                )
            );
            replies.push((item, reply));
        }

        table.exit_process(&target, ExitReason::Normal);

        for (item, reply) in replies {
            let result = reply
                .take()
                .unwrap_or_else(|| panic!("exit dropped accepted {item:?} request"));
            let expected = match item {
                IntrospectItems::CheckProcessCode(_) => "false",
                _ => "undefined",
            };
            assert!(
                matches!(result.view(), ReprView::Atom(atom) if atom.atom().as_str() == expected),
                "dead-target result for {item:?} must be {expected}, got {result:?}"
            );
        }
    }

    #[test]
    fn exiting_process_rejects_new_introspection_work() {
        use dreamvm_resources::cross_sched::{IntrospectItems, IntrospectReply};

        let mut table = table();
        let requester = table.spawn(SpawnOpts::default());
        let target = table.spawn(SpawnOpts::default());
        table
            .get_mut(&target)
            .unwrap()
            .transition_to_exiting(ExitStatusReason { is_normal: true });
        let reply = IntrospectReply::new();

        assert!(
            !table.push_pending_introspect(
                &target,
                crate::PendingIntrospect {
                    requester,
                    req_ref: table
                        .identity_domain()
                        .mint_ref([300, 0, 0])
                        .expect("valid introspection request ref"),
                    items: IntrospectItems::CurrentStacktrace,
                    reply: reply.clone(),
                }
            )
        );
        assert!(reply.take().is_none(), "rejected work owns no reply");
        assert!(
            table.pids_with_pending_introspect().is_empty(),
            "an exiting record must not be published as runnable work"
        );
    }

    #[test]
    fn pids_with_pending_traps_drains_published_candidates_once() {
        let mut table = table();
        let trap_ready = table.spawn(SpawnOpts::default());

        assert!(table.install_pending_trap(&trap_ready, Box::pin(async { Ok(Term::nil()) })));

        let pids = table.pids_with_pending_traps();
        assert_eq!(pids, vec![trap_ready]);
        assert!(
            table.pids_with_pending_traps().is_empty(),
            "published trap candidates are drained once"
        );
    }

    // -----------------------------------------------------------------------
    // sweep_self_mailbox: Keep / Remove / Forward over the running process's
    // own mailbox (the in-VM `receive Pat -> ... after 0` drain).
    // -----------------------------------------------------------------------

    /// Read the integer payloads of a process's mailbox in arrival order.
    fn mailbox_ints(t: &ProcessTable, pid: &Pid) -> Vec<i64> {
        t.get(pid)
            .expect("process present")
            .inbox
            .peek_all()
            .iter()
            .map(|term| match term.view() {
                ReprView::Int(n) => n,
                other => panic!("expected an int payload, got {other:?}"),
            })
            .collect()
    }

    #[test]
    fn sweep_self_mailbox_on_dead_pid_is_a_noop() {
        let mut t = table();
        // A pid that was never spawned (no table entry).
        let ghost = t.spawn(SpawnOpts::default());
        t.remove_process_halted(&ghost);

        let (fwd, rm) = t.sweep_self_mailbox(&ghost, |_| SweepAction::Remove);
        assert_eq!((fwd, rm), (0, 0), "absent process yields no work");
    }

    #[test]
    fn sweep_self_mailbox_all_keep_leaves_mailbox_untouched() {
        let mut t = table();
        let p = t.spawn(SpawnOpts::default());
        for n in [1, 2, 3] {
            t.send(&p, Term::from(n as i64));
        }

        let (fwd, rm) = t.sweep_self_mailbox(&p, |_| SweepAction::Keep);
        assert_eq!((fwd, rm), (0, 0), "all-Keep removes and forwards nothing");
        assert_eq!(
            mailbox_ints(&t, &p),
            vec![1, 2, 3],
            "all-Keep preserves the mailbox verbatim"
        );
    }

    #[test]
    fn sweep_self_mailbox_remove_drops_only_matched_keeps_order() {
        // Drop matched messages and keep the rest in receive order.
        let mut t = table();
        let p = t.spawn(SpawnOpts::default());
        for n in [1, 2, 3, 4, 5] {
            t.send(&p, Term::from(n as i64));
        }

        let (fwd, rm) = t.sweep_self_mailbox(&p, |term| match term.view() {
            ReprView::Int(n) if n % 2 == 0 => SweepAction::Remove,
            _ => SweepAction::Keep,
        });

        assert_eq!(fwd, 0, "no forwards");
        assert_eq!(rm, 2, "dropped 2 and 4");
        assert_eq!(
            mailbox_ints(&t, &p),
            vec![1, 3, 5],
            "kept odds retain receive order after the Remove sweep"
        );
    }

    #[test]
    fn sweep_self_mailbox_forward_delivers_to_target_and_excises_here() {
        // The inet `controlling_process/2` handoff shape: re-send buffered data
        // to the new owner, removing it from the old owner's mailbox.
        let mut t = table();
        let old_owner = t.spawn(SpawnOpts::default());
        let new_owner = t.spawn(SpawnOpts::default());

        for n in [10, 20, 30] {
            t.send(&old_owner, Term::from(n as i64));
        }

        // Forward 20 to the new owner; keep 10 and 30.
        let target = new_owner.clone();
        let (fwd, rm) = t.sweep_self_mailbox(&old_owner, move |term| match term.view() {
            ReprView::Int(20) => SweepAction::Forward(target.clone()),
            _ => SweepAction::Keep,
        });

        assert_eq!((fwd, rm), (1, 0), "one forward, no plain removes");
        assert_eq!(
            mailbox_ints(&t, &old_owner),
            vec![10, 30],
            "forwarded message left the old owner; the rest keep order"
        );
        assert_eq!(
            mailbox_ints(&t, &new_owner),
            vec![20],
            "the forwarded message was delivered to the new owner's mailbox"
        );
    }

    #[test]
    fn sweep_self_mailbox_forward_to_dead_pid_drops_silently() {
        // BEAM `!` to a dead pid is a silent no-op, never an error. A Forward
        // whose target has exited must drop the message without panicking and
        // must NOT be counted as forwarded.
        let mut t = table();
        let p = t.spawn(SpawnOpts::default());
        let dead = t.spawn(SpawnOpts::default());
        t.remove_process_halted(&dead); // dead is gone from the table

        t.send(&p, Term::from(7i64));

        let target = dead.clone();
        let (fwd, rm) = t.sweep_self_mailbox(&p, move |_| SweepAction::Forward(target.clone()));

        assert_eq!(
            (fwd, rm),
            (0, 0),
            "forward to a dead pid is dropped, not counted as forwarded"
        );
        assert!(
            mailbox_ints(&t, &p).is_empty(),
            "the message still left the sweeping process's mailbox"
        );
    }

    #[test]
    fn sweep_self_mailbox_interleaved_keep_remove_forward() {
        // All three actions in one pass, asserting both the surviving mailbox
        // order and the forward delivery.
        //
        //   1 -> Keep      2 -> Remove   3 -> Forward(dst)
        //   4 -> Keep      5 -> Remove   6 -> Forward(dst)
        let mut t = table();
        let src = t.spawn(SpawnOpts::default());
        let dst = t.spawn(SpawnOpts::default());
        for n in 1..=6 {
            t.send(&src, Term::from(n as i64));
        }

        let target = dst.clone();
        let (fwd, rm) = t.sweep_self_mailbox(&src, move |term| match term.view() {
            ReprView::Int(2) | ReprView::Int(5) => SweepAction::Remove,
            ReprView::Int(3) | ReprView::Int(6) => SweepAction::Forward(target.clone()),
            _ => SweepAction::Keep,
        });

        assert_eq!((fwd, rm), (2, 2), "two forwards, two removes");
        assert_eq!(
            mailbox_ints(&t, &src),
            vec![1, 4],
            "kept messages retain receive order across the mixed sweep"
        );
        assert_eq!(
            mailbox_ints(&t, &dst),
            vec![3, 6],
            "forwards delivered to the target in receive order"
        );
    }

    #[test]
    fn sweep_self_mailbox_carries_tokens_with_their_messages() {
        // A sweep removes each message's seq-trace token with it and leaves
        // surviving messages' tokens attached. Give the surviving message a
        // distinguishing token and verify it remains attached.
        let mut t = table();
        let p = t.spawn(SpawnOpts::default());
        {
            let proc = t.get_mut(&p).expect("present");
            for n in [1, 2, 3, 4] {
                let token = (n == 2).then(|| crate::process::SeqTraceToken {
                    label: Term::int(99),
                    ..crate::process::SeqTraceToken::default()
                });
                proc.push_with_token(Term::from(n as i64), token);
            }
        }

        // Remove the first and third messages.
        t.sweep_self_mailbox(&p, |term| match term.view() {
            ReprView::Int(1) | ReprView::Int(3) => SweepAction::Remove,
            _ => SweepAction::Keep,
        });

        let proc_after = t.get(&p).expect("present");
        assert_eq!(
            proc_after.inbox.message_len(),
            2,
            "two messages survive (2 and 4)"
        );
        // Message 2 is now the 0th surviving message and keeps its token.
        let tok = proc_after
            .inbox
            .message_token(0)
            .expect("a 0th surviving message");
        assert_eq!(
            tok.expect("token travelled with its message").label,
            Term::int(99),
            "the surviving message keeps its own token across the sweep"
        );
        // Message 4 (1st surviving) never carried a token.
        assert!(
            proc_after
                .inbox
                .message_token(1)
                .expect("a 1st surviving message")
                .is_none(),
            "an untokened message stays untokened"
        );
    }

    // -----------------------------------------------------------------------
    // pending_dist_* GC rootset (compile-enforced via exhaustive destructure)
    // -----------------------------------------------------------------------

    fn dist_spawn_cleanup(peer: &NodeName) -> DistSpawnCleanupState {
        DistSpawnCleanupState {
            peer_node: peer.clone(),
            link: true,
            monitor: true,
            abandoned: true,
            exit_reason: None,
        }
    }

    #[test]
    fn refused_dist_spawn_reply_needs_no_child_and_installs_no_relationships() {
        let mut table = table();
        let requester = table.spawn(SpawnOpts::default());
        let request_ref = table
            .identity_domain()
            .mint_ref([19, 0, 0])
            .expect("valid local request ref");
        let peer = NodeName::parse("peer@host").expect("valid node name");
        assert!(table.record_dist_spawn_reply_state(
            &requester,
            request_ref.clone(),
            DistSpawnReplyState {
                peer_node: peer,
                reply_tag: off(Term::atom(Atom::known("spawn_reply"))),
                no_smsg: false,
                no_emsg: false,
                link: true,
                monitor: true,
                monitor_tag: None,
            },
        ));

        let outcome = table.apply_dist_spawn_reply(DistSpawnReplyInput {
            requester: requester.clone(),
            request_ref: request_ref.clone(),
            result: DistSpawnReplyResult::Refused("system_limit".to_owned()),
            // Even a malformed peer confirmation cannot install a
            // relationship when the typed result carries no child.
            link_confirmed: true,
            monitor_confirmed: true,
        });

        assert_eq!(outcome.delivered_to, Some(requester.clone()));
        assert!(outcome.actions.is_empty());
        let process = table.get(&requester).expect("requester remains live");
        assert!(
            process
                .rare_opt()
                .is_none_or(|rare| rare.links.is_empty() && rare.monitors_out.is_empty())
        );
        let message = process
            .inbox
            .peek_current()
            .expect("refusal reply reaches the requester");
        let ReprView::Tuple(fields) = message.view() else {
            panic!("spawn refusal must be a tuple");
        };
        assert_eq!(fields.len(), 4);
        assert!(matches!(
            fields[2].view(),
            ReprView::Atom(atom) if atom.atom().as_str() == "error"
        ));
        assert!(matches!(
            fields[3].view(),
            ReprView::Atom(atom) if atom.atom().as_str() == "system_limit"
        ));
    }

    #[test]
    fn dist_spawn_cleanup_budget_quarantines_without_eviction() {
        let mut table = table();
        table.set_dist_spawn_cleanup_limit(
            DistributedSpawnCleanupLimit::new(2).expect("non-zero test limit"),
        );
        let peer = NodeName::parse("peer@host").expect("valid node name");
        let domain = table.identity_domain().clone();
        let pid = |id| domain.mint_pid(id, 0).expect("valid local requester");
        let reference = |id| {
            domain
                .mint_ref([id, 0, 0])
                .expect("valid local request ref")
        };

        assert!(table.record_dist_spawn_cleanup(pid(1), reference(1), dist_spawn_cleanup(&peer)));
        assert!(table.record_dist_spawn_cleanup(pid(2), reference(2), dist_spawn_cleanup(&peer)));
        assert!(!table.record_dist_spawn_cleanup(pid(3), reference(3), dist_spawn_cleanup(&peer)));
        assert_eq!(table.dist_spawn_cleanup_len(), 2);
        assert!(table.has_dist_spawn_cleanup(&pid(1), &reference(1)));
        assert!(table.has_dist_spawn_cleanup(&pid(2), &reference(2)));
        assert!(!table.has_dist_spawn_cleanup(&pid(3), &reference(3)));
        assert_eq!(
            table.take_dist_spawn_cleanup_quarantines(),
            vec![peer.clone()]
        );
        assert!(table.take_dist_spawn_cleanup_quarantines().is_empty());

        // Draining the notification does not reopen admission before the
        // connection's node-down is applied.
        assert!(!table.record_dist_spawn_cleanup(pid(4), reference(4), dist_spawn_cleanup(&peer)));
        assert_eq!(table.dist_spawn_cleanup_len(), 2);

        table.drop_dist_spawn_cleanup_for_node(&peer);
        assert_eq!(table.dist_spawn_cleanup_len(), 0);
        assert!(table.record_dist_spawn_cleanup(pid(5), reference(5), dist_spawn_cleanup(&peer)));
    }

    #[test]
    fn applied_nodedown_prevents_later_process_exit_from_recreating_cleanup() {
        let mut table = table();
        let requester = table.spawn(SpawnOpts::default());
        let request_ref = table
            .identity_domain()
            .mint_ref([20, 0, 0])
            .expect("valid local request ref");
        let peer = NodeName::parse("peer@host").expect("valid node name");
        assert!(table.record_dist_spawn_reply_state(
            &requester,
            request_ref.clone(),
            DistSpawnReplyState {
                peer_node: peer.clone(),
                reply_tag: off(Term::from(0i64)),
                no_smsg: false,
                no_emsg: false,
                link: true,
                monitor: true,
                monitor_tag: None,
            },
        ));

        table.resolve_dist_spawn_nodedown(&peer);
        assert!(!table.has_dist_spawn_reply_state(&requester, &request_ref));
        table.exit_process(&requester, ExitReason::Normal);

        assert_eq!(table.dist_spawn_cleanup_len(), 0);
        assert!(!table.dist_spawn_cleanup_peer_quarantined(&peer));

        let mut full_atom_table = ProcessTable::new(Arc::new(AtomTable::new(0)));
        let requester = full_atom_table.spawn(SpawnOpts::default());
        let request_ref = full_atom_table
            .identity_domain()
            .mint_ref([21, 0, 0])
            .expect("valid local request ref");
        assert!(full_atom_table.record_dist_spawn_reply_state(
            &requester,
            request_ref.clone(),
            DistSpawnReplyState {
                peer_node: peer.clone(),
                reply_tag: off(Term::from(0i64)),
                no_smsg: false,
                no_emsg: false,
                link: true,
                monitor: true,
                monitor_tag: None,
            },
        ));
        full_atom_table.resolve_dist_spawn_nodedown(&peer);
        assert!(!full_atom_table.has_dist_spawn_reply_state(&requester, &request_ref));
        assert_eq!(full_atom_table.dist_spawn_cleanup_len(), 0);
    }

    // Explicit suspension.

    #[test]
    fn parked_receive_is_held_with_ordered_mailbox_until_last_resume() {
        let mut t = table();
        let suspender = t.spawn(SpawnOpts::default());
        let other_suspender = t.spawn(SpawnOpts::default());
        let target = t.spawn(SpawnOpts::default());
        t.get_mut(&target).unwrap().status = ProcessStatus::Waiting;

        assert_eq!(t.suspend_target(&suspender, &target), 1);
        assert_eq!(t.suspend_target(&suspender, &target), 2);
        assert_eq!(t.suspend_target(&other_suspender, &target), 3);
        assert_eq!(t.get(&target).unwrap().status, ProcessStatus::Suspended);

        assert!(t.send(&target, Term::from(1_i64)));
        assert!(t.send(&target, Term::from(2_i64)));
        let target_process = t.get(&target).unwrap();
        assert_eq!(target_process.status, ProcessStatus::Suspended);
        assert_eq!(
            target_process.inbox.peek_all(),
            vec![Term::from(1_i64), Term::from(2_i64)]
        );
        assert!(t.take_pending_wakeups().is_empty());

        assert_eq!(t.resume_target(&suspender, &target), Some(2));
        assert_eq!(t.get(&target).unwrap().status, ProcessStatus::Suspended);
        assert!(t.take_pending_wakeups().is_empty());

        assert_eq!(t.resume_target(&suspender, &target), Some(1));
        assert_eq!(t.get(&target).unwrap().status, ProcessStatus::Suspended);
        assert!(t.take_pending_wakeups().is_empty());

        assert_eq!(t.resume_target(&other_suspender, &target), Some(0));
        assert_eq!(t.get(&target).unwrap().status, ProcessStatus::Runnable);
        assert_eq!(t.take_pending_wakeups(), vec![target]);
    }

    #[test]
    fn explicit_suspend_does_not_rewrite_special_park_protocols() {
        for status in [ProcessStatus::TrapWaiting, ProcessStatus::Hibernated] {
            let mut t = table();
            let suspender = t.spawn(SpawnOpts::default());
            let target = t.spawn(SpawnOpts::default());
            t.get_mut(&target).unwrap().status = status.clone();

            assert_eq!(t.suspend_target(&suspender, &target), 1);
            assert_eq!(t.get(&target).unwrap().status, status);
            assert_eq!(t.resume_target(&suspender, &target), Some(0));
        }
    }

    // -----------------------------------------------------------------------
    // Port-keyed `busy_dist_port` suspend / resume (distribution back-pressure)
    // -----------------------------------------------------------------------

    /// A sender parked on a busy dist port leaves the run queue (Suspended); when
    /// the port drains, EVERY sender parked on it resumes at once (Runnable +
    /// pushed onto `pending_wakeups`). The port-keyed resume-all semantics.
    #[test]
    fn dist_port_park_suspends_then_resume_all_releases() {
        let mut t = table();
        let port = t
            .identity_domain()
            .mint_port(42)
            .expect("valid local dist port");
        let a = t.spawn(SpawnOpts::default());
        let b = t.spawn(SpawnOpts::default());

        t.suspend_on_dist_port(&a, &port);
        t.suspend_on_dist_port(&b, &port);
        assert_eq!(t.get(&a).unwrap().status, ProcessStatus::Suspended);
        assert_eq!(t.get(&b).unwrap().status, ProcessStatus::Suspended);
        // Nothing schedulable while parked.
        assert!(t.take_pending_wakeups().is_empty());

        t.resume_dist_port(&port);
        assert_eq!(t.get(&a).unwrap().status, ProcessStatus::Runnable);
        assert_eq!(t.get(&b).unwrap().status, ProcessStatus::Runnable);
        let woken = t.take_pending_wakeups();
        assert!(woken.contains(&a) && woken.contains(&b), "both resumed");
        // Idempotent: the port's set is consumed; a second resume is a no-op.
        t.resume_dist_port(&port);
        assert!(t.take_pending_wakeups().is_empty());
    }

    /// Resuming one busy port does not release a sender parked on a DIFFERENT
    /// still-busy port.
    #[test]
    fn dist_port_resume_only_clears_its_own_port() {
        let mut t = table();
        let port_a = t
            .identity_domain()
            .mint_port(1)
            .expect("valid first local dist port");
        let port_b = t
            .identity_domain()
            .mint_port(2)
            .expect("valid second local dist port");
        let p = t.spawn(SpawnOpts::default());

        t.suspend_on_dist_port(&p, &port_a);
        t.resume_dist_port(&port_b); // unrelated port
        assert_eq!(
            t.get(&p).unwrap().status,
            ProcessStatus::Suspended,
            "still parked on port_a"
        );
        assert!(t.take_pending_wakeups().is_empty());

        t.resume_dist_port(&port_a);
        assert_eq!(t.get(&p).unwrap().status, ProcessStatus::Runnable);
    }

    /// A dist park and an explicit `suspend_process/1` suspend are independent
    /// holds: the process stays off the run queue until BOTH clear, regardless of
    /// which is released first.
    #[test]
    fn dist_park_and_suspend_process_are_independent_holds() {
        let mut t = table();
        let port = t
            .identity_domain()
            .mint_port(9)
            .expect("valid local dist port");
        let suspender = t.spawn(SpawnOpts::default());
        let target = t.spawn(SpawnOpts::default());

        t.suspend_target(&suspender, &target); // explicit hold
        t.suspend_on_dist_port(&target, &port); // dist hold
        assert_eq!(t.get(&target).unwrap().status, ProcessStatus::Suspended);

        // Release the dist hold first: the explicit suspend still holds it.
        t.resume_dist_port(&port);
        assert_eq!(
            t.get(&target).unwrap().status,
            ProcessStatus::Suspended,
            "explicit suspend_process hold remains"
        );
        assert!(t.take_pending_wakeups().is_empty());

        // Release the explicit hold: now fully clear -> runnable.
        assert_eq!(t.resume_target(&suspender, &target), Some(0));
        assert_eq!(t.get(&target).unwrap().status, ProcessStatus::Runnable);
        assert!(t.take_pending_wakeups().contains(&target));
    }

    /// The reverse-order release of the two independent holds also only resumes
    /// once both clear (guards the `resume_target` / `release_suspend_of`
    /// combined-predicate change).
    #[test]
    fn suspend_process_resume_does_not_release_a_dist_park() {
        let mut t = table();
        let port = t
            .identity_domain()
            .mint_port(11)
            .expect("valid local dist port");
        let suspender = t.spawn(SpawnOpts::default());
        let target = t.spawn(SpawnOpts::default());

        t.suspend_target(&suspender, &target);
        t.suspend_on_dist_port(&target, &port);

        // Release the explicit hold first: the dist park still holds it.
        assert_eq!(t.resume_target(&suspender, &target), Some(0));
        assert_eq!(
            t.get(&target).unwrap().status,
            ProcessStatus::Suspended,
            "dist park hold remains"
        );
        assert!(t.take_pending_wakeups().is_empty());

        t.resume_dist_port(&port);
        assert_eq!(t.get(&target).unwrap().status, ProcessStatus::Runnable);
        assert!(t.take_pending_wakeups().contains(&target));
    }

    /// Parking the same `(port, sender)` twice is idempotent (one hold), and a
    /// single resume clears it.
    #[test]
    fn dist_port_park_is_idempotent() {
        let mut t = table();
        let port = t
            .identity_domain()
            .mint_port(5)
            .expect("valid local dist port");
        let p = t.spawn(SpawnOpts::default());

        t.suspend_on_dist_port(&p, &port);
        t.suspend_on_dist_port(&p, &port); // no-op second park
        assert_eq!(t.get(&p).unwrap().status, ProcessStatus::Suspended);

        t.resume_dist_port(&port);
        assert_eq!(t.get(&p).unwrap().status, ProcessStatus::Runnable);
    }

    /// A sender that exits while parked is dropped from the port's parked set, so
    /// a later `resume_dist_port` never touches a dangling pid (no panic, no
    /// spurious wakeup).
    #[test]
    fn exiting_sender_is_removed_from_dist_park_set() {
        let mut t = table();
        let port = t
            .identity_domain()
            .mint_port(7)
            .expect("valid local dist port");
        let doomed = t.spawn(SpawnOpts::default());
        let survivor = t.spawn(SpawnOpts::default());

        t.suspend_on_dist_port(&doomed, &port);
        t.suspend_on_dist_port(&survivor, &port);

        t.exit_process(&doomed, ExitReason::Normal);

        // The surviving sender still resumes; the dead one is simply gone.
        t.resume_dist_port(&port);
        assert_eq!(t.get(&survivor).unwrap().status, ProcessStatus::Runnable);
        let woken = t.take_pending_wakeups();
        assert!(woken.contains(&survivor));
        assert!(!woken.contains(&doomed), "dead sender not woken");
    }

    /// Resuming a port with no parked senders is a no-op.
    #[test]
    fn resume_unknown_dist_port_is_noop() {
        let mut t = table();
        let port = t
            .identity_domain()
            .mint_port(99)
            .expect("valid unknown local dist port");
        t.resume_dist_port(&port);
        assert!(t.take_pending_wakeups().is_empty());
    }

    /// A dynamic distribution restart must not inherit any scheduler-owned
    /// wire work or connection-adjacent relationship index from the prior
    /// incarnation. Seed every current class explicitly so extending this
    /// inventory requires an equally explicit reset-test update.
    #[test]
    fn distribution_incarnation_reset_clears_every_pending_artifact_class() {
        let mut t = table();
        let peer_node = NodeName::parse("peer@host").expect("valid peer node");
        let peer_atom = "peer@host".parse::<Atom>().expect("valid peer atom");
        let domain = t.identity_domain().clone();
        let local = domain.mint_pid(1, 0).expect("valid local pid");
        let remote = Pid::external(ErlPid::new(peer_atom, 2, 0, 1));
        let reference = |id| domain.mint_ref([id, 0, 0]).expect("valid local ref");
        t.set_dist_spawn_cleanup_limit(
            DistributedSpawnCleanupLimit::new(1).expect("non-zero cleanup limit"),
        );

        t.pending_dist_sends.push(PendingDistSend::new(
            DistSendTarget::Pid(remote.clone()),
            local.clone(),
            off(Term::int(1)),
            None,
        ));
        t.pending_dist_monitors.push(PendingDistMonitor {
            watcher: local.clone(),
            target: DistMonitorTarget::Pid(remote.clone()),
            ref_: reference(2),
        });
        let channel_monitor = pending_remote_call(&t, 3);
        t.establish_off_vm_remote_channel_monitor(&channel_monitor);
        t.pending_off_vm_remote_channel_monitors
            .push(channel_monitor);
        t.pending_off_vm_remote_channel_demonitors
            .push(PendingOffVmRemoteChannelDemonitor {
                target_node: peer_node.clone(),
                ref_: reference(4),
            });
        t.bind_inbound_dist_name_monitor(peer_node.clone(), reference(5), local.clone());
        t.pending_dist_demonitors.push(PendingDistDemonitor {
            watcher: local.clone(),
            target: DistMonitorTarget::Pid(remote.clone()),
            ref_: reference(6),
        });
        t.pending_dist_links.push(PendingDistLink {
            target_node: peer_node.clone(),
            local: local.clone(),
            remote: remote.clone(),
        });
        t.pending_dist_exits.push(PendingDistExit {
            target_node: peer_node.clone(),
            from: local.clone(),
            to: DistExitTarget::Pid(remote.clone()),
            reason: off(Term::atom(Atom::known("shutdown"))),
            priority: false,
        });
        t.pending_dist_link_exits.push(PendingDistLinkExit {
            pid: local.clone(),
            reason: off(Term::atom(Atom::known("normal"))),
            trace_token: None,
        });
        t.pending_dist_relationship_noprocs
            .push(PendingDistRelationshipNoproc::Link {
                local: local.clone(),
                remote: remote.clone(),
            });
        t.pending_dist_relationship_noprocs
            .push(PendingDistRelationshipNoproc::Monitor {
                local: local.clone(),
                watcher: remote.clone(),
                ref_: reference(7),
            });
        t.pending_dist_unlinks.push(PendingDistUnlink {
            target_node: peer_node.clone(),
            id: 8,
            local: local.clone(),
            remote: remote.clone(),
        });
        t.pending_dist_spawn_requests.push(PendingDistSpawnRequest {
            target_node: peer_node.clone(),
            from: local.clone(),
            group_leader: local.clone(),
            module: Atom::known("erlang"),
            function: Atom::known("apply"),
            arity: 0,
            args: off(Term::nil()),
            request_ref: reference(9),
            options: off(opts_atoms(&["link", "monitor"])),
        });
        t.pending_dist_spawn_links.push(PendingDistSpawnLink {
            peer_node: peer_node.clone(),
            requester: local.clone(),
            child: remote.clone(),
            outcome: DistSpawnLinkOutcome::Bind,
        });
        t.pending_dist_spawn_req_replies
            .push(PendingDistSpawnReply {
                peer_node,
                to: remote,
                request_id: reference(10),
                result: Some(local),
                error_reason: String::new(),
                link_setup: true,
                monitor_setup: true,
            });
        assert!(t.record_dist_spawn_cleanup(
            domain.mint_pid(11, 0).expect("valid local requester"),
            reference(11),
            dist_spawn_cleanup(&NodeName::parse("retained@host").expect("valid retained peer")),
        ));
        assert!(!t.record_dist_spawn_cleanup(
            domain.mint_pid(12, 0).expect("valid local requester"),
            reference(12),
            dist_spawn_cleanup(
                &NodeName::parse("quarantined@host").expect("valid quarantine peer")
            ),
        ));

        assert_eq!(t.pending_dist_sends.len(), 1);
        assert_eq!(t.pending_dist_monitors.len(), 1);
        assert_eq!(t.pending_off_vm_remote_channel_monitors.len(), 1);
        assert_eq!(t.established_off_vm_remote_channel_monitors.len(), 1);
        assert_eq!(t.pending_off_vm_remote_channel_demonitors.len(), 1);
        assert_eq!(t.pending_dist_name_monitor_binds.len(), 1);
        assert_eq!(
            t.inbound_dist_name_monitors
                .read()
                .expect("inbound name-monitor registry")
                .len(),
            1
        );
        assert_eq!(t.pending_dist_demonitors.len(), 1);
        assert_eq!(t.pending_dist_links.len(), 1);
        assert_eq!(t.pending_dist_exits.len(), 1);
        assert_eq!(t.pending_dist_link_exits.len(), 1);
        assert_eq!(t.pending_dist_relationship_noprocs.len(), 2);
        assert_eq!(t.pending_dist_unlinks.len(), 1);
        assert_eq!(t.pending_dist_spawn_requests.len(), 1);
        assert_eq!(t.pending_dist_spawn_links.len(), 1);
        assert_eq!(t.dist_spawn_cleanup_len(), 1);
        assert!(t.dist_spawn_cleanup_peer_quarantined(
            &NodeName::parse("quarantined@host").expect("valid quarantine peer")
        ));
        assert_eq!(t.pending_dist_spawn_req_replies.len(), 1);

        t.clear_pending_distribution_incarnation();

        assert!(t.pending_dist_sends.is_empty());
        assert!(t.pending_dist_monitors.is_empty());
        assert!(t.pending_off_vm_remote_channel_monitors.is_empty());
        assert!(t.established_off_vm_remote_channel_monitors.is_empty());
        assert!(t.pending_off_vm_remote_channel_demonitors.is_empty());
        assert!(t.pending_dist_name_monitor_binds.is_empty());
        assert!(
            t.inbound_dist_name_monitors
                .read()
                .expect("inbound name-monitor registry")
                .is_empty()
        );
        assert!(t.pending_dist_demonitors.is_empty());
        assert!(t.pending_dist_links.is_empty());
        assert!(t.pending_dist_exits.is_empty());
        assert!(t.pending_dist_link_exits.is_empty());
        assert!(t.pending_dist_relationship_noprocs.is_empty());
        assert!(t.pending_dist_unlinks.is_empty());
        assert!(t.pending_dist_spawn_requests.is_empty());
        assert!(t.pending_dist_spawn_links.is_empty());
        assert_eq!(t.dist_spawn_cleanup_len(), 0);
        assert!(t.dist_spawn_cleanup_quarantined_peers().is_empty());
        assert!(t.take_dist_spawn_cleanup_quarantines().is_empty());
        assert!(t.pending_dist_spawn_req_replies.is_empty());
    }

    /// Pending distribution payloads own detached copies, so process GC has no
    /// table-global term roots to rewrite.
    #[test]
    fn pending_dist_payloads_are_detached_and_not_process_roots() {
        let mut t = table();
        let msg = Term::int(1001);
        let exit_reason = Term::int(1002);
        let linkexit_reason = Term::int(1003);
        let spawn_args = Term::int(1004);
        let spawn_link_reason = Term::cons(Term::int(1005), Term::nil());
        let domain = t.identity_domain().clone();
        let local = |id| domain.mint_pid(id, 0).expect("valid local pid");
        let remote = |id| Pid::external(ErlPid::new(Atom::known("n@h"), id, 0, 1));
        t.pending_dist_sends.push(PendingDistSend::new(
            DistSendTarget::Pid(remote(1)),
            local(2),
            off(msg.clone()),
            None,
        ));
        t.pending_dist_exits.push(PendingDistExit {
            target_node: NodeName::parse("n@h").unwrap(),
            from: local(3),
            to: DistExitTarget::Pid(remote(4)),
            reason: off(exit_reason.clone()),
            priority: false,
        });
        t.pending_dist_link_exits.push(PendingDistLinkExit {
            pid: local(5),
            reason: off(linkexit_reason.clone()),
            trace_token: None,
        });
        t.pending_dist_spawn_requests.push(PendingDistSpawnRequest {
            target_node: NodeName::parse("n@h").unwrap(),
            from: local(6),
            group_leader: local(7),
            module: "m".parse().expect("atom"),
            function: "f".parse().expect("atom"),
            arity: 0,
            args: off(spawn_args.clone()),
            request_ref: domain
                .mint_ref([1, 0, 0])
                .expect("valid local spawn-request ref"),
            options: off(opts_atoms(&["monitor"])),
        });
        t.pending_dist_spawn_links.push(PendingDistSpawnLink {
            peer_node: NodeName::parse("n@h").unwrap(),
            requester: local(8),
            child: remote(9),
            outcome: DistSpawnLinkOutcome::Exit(off(spawn_link_reason.clone())),
        });

        let _authorities = t.gc_root_authorities();
        assert_eq!(t.pending_dist_sends[0].msg, msg);
        assert_eq!(t.pending_dist_exits[0].reason, exit_reason);
        assert_eq!(t.pending_dist_link_exits[0].reason, linkexit_reason);
        assert_eq!(t.pending_dist_spawn_requests[0].args, spawn_args);
        assert!(matches!(
            &t.pending_dist_spawn_links[0].outcome,
            DistSpawnLinkOutcome::Exit(reason)
                if reason.as_term() == &spawn_link_reason
        ));

        let p = t.spawn(SpawnOpts::default());
        assert!(t.get_mut(&p).is_some());
    }

    #[test]
    fn bare_process_state_mints_its_complete_root_authorities() {
        let mut state = process_state();
        let domain = state.identity_domain().clone();
        let from = domain.mint_pid(1, 0).expect("valid local pid");
        let target = Pid::external(ErlPid::new(Atom::known("peer@host"), 2, 0, 1));
        let message = Term::cons(Term::int(41), Term::nil());
        state.pending_dist_sends.push(PendingDistSend::new(
            DistSendTarget::Pid(target),
            from,
            off(message.clone()),
            None,
        ));

        let ProcessStateRootAuthorities {
            detached,
            outbound_distribution,
            timer_payloads,
        } = state.gc_root_authorities();
        detached.retain();
        outbound_distribution.retain();
        timer_payloads.retain();

        assert_eq!(state.pending_dist_sends[0].msg, message);
    }

    #[test]
    fn process_table_composes_state_and_table_root_authorities() {
        let mut table = table();
        let pid = table.spawn(SpawnOpts::default());
        let monitor_ref = table.mint_ref();
        let tag = Term::cons(Term::int(42), Term::nil());
        table.monitor_tags.insert(monitor_ref, off(tag.clone()));

        let ProcessTableRootAuthorities { detached, state } = table.gc_root_authorities();
        detached.retain();
        let ProcessStateRootAuthorities {
            detached,
            outbound_distribution,
            timer_payloads,
        } = state;
        detached.retain();
        outbound_distribution.retain();
        timer_payloads.retain();

        assert!(table.get(&pid).is_some());
        assert_eq!(table.monitor_tags.values().next(), Some(&off(tag)));
    }
}

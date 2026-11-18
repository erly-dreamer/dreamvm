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
//! The selected owner-exit walk coordinates the BEAM exit sequence:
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

use std::num::NonZeroUsize;
use std::sync::{Arc, RwLock};

use crate::inbox_directory::InboxDirectory;
#[cfg(feature = "test-observability")]
use crate::message_observation::{MessageCounters, MessageSnapshot};
use dreamvm_atom_table::AtomTable;

use dreamvm_bif_traits::{ExportLookup, LocalPidDomain, TraceCodeBarrier};

use dreamvm_resources::cross_sched::Sender as CrossSchedSenderT;
use dreamvm_resources::cross_sched::{CrossSchedSignal, CrossSchedulerActivity};

use crate::dist_signal::{DistOutboxClaim, DistSignalSeq, Stamped};
use dreamvm_resources::{OwnedBatchQueue, PreparedOwnedBatch};

/// A cross-scheduler inbox sender carrying [`CrossSchedSignal`] (multi-scheduler R2).
type CrossSchedSender = CrossSchedSenderT<CrossSchedSignal>;

/// A delivery-wake sender carrying one exact route observation.
type RoutedCrossSchedSender = CrossSchedSenderT<crate::RoutedPidSignal>;

type ArrivalCrossSchedSender = CrossSchedSenderT<crate::ArrivalWakeNotice>;

/// Exact process-alias destination admitted for one selected inbound exit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectedInboundAliasExitTarget {
    owner: Pid,
    priority: bool,
}

impl SelectedInboundAliasExitTarget {
    /// Consume the snapshot into its resident route and priority decision.
    #[doc(hidden)]
    pub fn into_parts(self) -> (Pid, bool) {
        (self.owner, self.priority)
    }
}

/// Resolve the static scheduler chosen for a process at initial placement.
type PlacementHomeResolver = Box<dyn Fn(&Pid) -> Option<usize> + Send + Sync>;

use dreamvm_gc::OwnedTermFanout;
use dreamvm_term::{
    AtomIndex, LocalPidIdentityKey, LocalRefIdentityKey, Pid, Port as DreamPort, Ref as DreamRef,
    VmIdentityDomain,
};

use dreamvm_term::{
    ExecutionWord, OwnedTerm, OwnedTermCohort, SchedulerTermLease, TermDomainOwner,
    VmIdentityRuntimeOwner, VmWireIdentity,
};
use dreamvm_timer::{TimerRootAuthority, TimerWheel};
use erly_symbols::{Atom, NodeName};

use crate::PortMonitorOut;
use crate::alias_registry::{CompletionSender, SharedAliasRegistry};

#[cfg(all(
    feature = "alias-owner-bench",
    not(test),
    not(feature = "test-observability")
))]
pub(crate) mod alias_owner_perf;
mod inbound_name_monitors;
use crate::dist_spawn_cleanup_limit::DistributedSpawnCleanupLimit;
use crate::live_set::{DirectoryGeneration, PublicationPhase, RouteEpoch, SharedLiveSet};
use crate::name_registry::{RegisteredId, SharedNameRegistry};
use crate::pending_work_limits::{
    PendingWorkDefaultsCache, PendingWorkDefaultsStore, PendingWorkKind, PendingWorkLimit,
};
use crate::pid_directory::{
    FreshPidReservation, PidActivationError, PidDirectory, PidMigrationError, ResidentCloseClaim,
    ResolvedPidRoute, ResolvedPidRouteState,
};
use crate::pid_gen::PidGenerator;
use crate::process::{
    ExitStatusReason, FiberCallTarget, FiberPark, OutgoingMonitorTarget, PidRegistrySet,
    PortRegistryMap, Process, ProcessPriority, ProcessStatus, SpawnDefaultsStore, SpawnOpts,
    TrapFuture, process_status_atom_name,
};
use inbound_name_monitors::InboundDistNameMonitors;

#[cfg(feature = "test-observability")]
thread_local! {
    static FAIL_NEXT_SELECTED_OWNER_EXIT_MONITOR_TAG_RESERVATION: Cell<bool> = const {
        Cell::new(false)
    };
}

#[cfg(test)]
thread_local! {
    static PANIC_BEFORE_HALTED_CLOSE_CLAIM: Cell<bool> = const { Cell::new(false) };
}

use crate::process::{PendingInternalSystemTask, PreparedResidentSeqTraceExit, ProcessAdmission};
use crate::process_services::{self, ProcessServices};
use crate::resident_owner::ResidentOwner;
use crate::signal_queue::Signal;

use crate::signals::{ExitReason, MonitorRef, SignalDispatch};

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
/// The scheduler validates the selected inbound request before child admission.
/// `link` and `monitor`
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

// ---------------------------------------------------------------------------
// DistSpawnOutcome -- transport-neutral result of applying a remote
// DOP_SPAWN_REQUEST to the local process table.
// ---------------------------------------------------------------------------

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
/// `spawned_as` maps to OTP's "Spawned as" line and `reductions` to
/// "Reductions". `stack_heap_words` reports live heap words under the
/// crashdump's "Stack+heap" field; DREAM accounts for its interpreter stack
/// separately, so this is not OTP's allocated-area measure.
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
    /// Live B5 heap words across the young and old generations at snapshot
    /// time. This excludes the interpreter stack; the crashdump emits the
    /// value under OTP's "Stack+heap" field without claiming identical
    /// allocated-area accounting.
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
    Pid {
        /// Remote process identifier.
        pid: Pid,
        /// Whether the `[priority]` send option (EEP-76) was passed.
        priority: bool,
    },
    /// `{Name, Node}` tuple-target: route via `DreamNode::send_reg`.
    ///
    /// `name` and `node` are atom indices in the shared `AtomTable`. The
    /// daemon resolves them to `&str` at drain time.
    RegName {
        /// The registered name on the remote node.
        name: AtomIndex,
        /// The remote node name.
        node: AtomIndex,
        /// Whether the `[priority]` send option (EEP-76) was passed.
        priority: bool,
    },
    /// A remote process alias ref: route via `DreamNode::send_alias`.
    ///
    /// Prepared when the alias target's node differs from the local node.
    /// The alias ref was minted by a process on a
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
    #[allow(
        dead_code,
        reason = "This exhaustive ownership contract is checked by compilation, not execution."
    )]
    fn assert_detached_root_contract(&self) {
        match self {
            Self::Pid { pid, priority } => {
                let _: &Pid = pid;
                let _: &bool = priority;
            }
            Self::RegName {
                name,
                node,
                priority,
            } => {
                let _: &AtomIndex = name;
                let _: &AtomIndex = node;
                let _: &bool = priority;
            }
            Self::AliasRef { alias, priority } => {
                let _: &DreamRef = alias;
                let _: &bool = priority;
            }
        }
    }
}

/// One selected outbound distribution send with canonical owned roots.
///
/// The scheduler queues this only after ordinary and sequential SEND trace
/// events commit. The node driver later consumes the message and optional
/// token directly into ETF without reconstructing a resident or legacy term.
#[derive(Debug)]
#[doc(hidden)]
#[must_use = "an owned distribution send must route or retire"]
pub struct PendingOwnedDistSend {
    target: DistSendTarget,
    original_connection_id: Option<u64>,
    from: Pid,
    payload: crate::ResidentOwnedSendPayload,
    purpose: Option<PendingOwnedDistSendPurpose>,
}

/// Why one selected monitored channel alias could not become visible.
#[doc(hidden)]
pub enum SelectedMonitoredChannelAliasAdmissionFailure {
    /// Registry storage rejected before mutation.
    Retry(CompletionSender),
    /// The target was already dead or either identity was foreign.
    NoProc(CompletionSender),
}

#[derive(Debug)]
enum PendingOwnedDistSendPurpose {
    NativeFiberSend {
        receipt: DreamRef,
        generation: crate::DirectoryGeneration,
    },
    FiberGenCall {
        reply_ref: DreamRef,
    },
    OffVmCall {
        reply_ref: DreamRef,
    },
}

impl PendingOwnedDistSend {
    /// Borrow the rootless route for connection prewarming.
    #[doc(hidden)]
    pub fn target(&self) -> &DistSendTarget {
        &self.target
    }

    /// Connection selected before the original send became visible.
    #[doc(hidden)]
    pub fn original_connection_id(&self) -> Option<u64> {
        self.original_connection_id
    }

    /// Borrow the cancellation identity of one off-VM call send.
    #[doc(hidden)]
    pub fn off_vm_call_ref(&self) -> Option<&DreamRef> {
        match &self.purpose {
            Some(PendingOwnedDistSendPurpose::OffVmCall { reply_ref }) => Some(reply_ref),
            Some(
                PendingOwnedDistSendPurpose::FiberGenCall { .. }
                | PendingOwnedDistSendPurpose::NativeFiberSend { .. },
            )
            | None => None,
        }
    }

    /// Borrow the original ordinary native-fiber send completion receipt.
    #[doc(hidden)]
    pub fn native_fiber_send_receipt(&self) -> Option<(&DreamRef, crate::DirectoryGeneration)> {
        match &self.purpose {
            Some(PendingOwnedDistSendPurpose::NativeFiberSend {
                receipt,
                generation,
            }) => Some((receipt, *generation)),
            _ => None,
        }
    }

    /// Consume the exact route and owned wire sources.
    #[doc(hidden)]
    pub fn into_parts(self) -> (DistSendTarget, Pid, crate::ResidentOwnedSendPayload) {
        let Self {
            target,
            original_connection_id: _,
            from,
            payload,
            purpose: _,
        } = self;
        (target, from, payload)
    }
}

/// Allocation-complete queue admission for one selected distribution send.
#[doc(hidden)]
#[derive(Debug)]
#[must_use = "a selected distribution admission must commit or retire"]
pub struct PreparedOwnedDistSendAdmission {
    target: DistSendTarget,
    original_connection_id: Option<u64>,
    from: Pid,
    purpose: Option<PendingOwnedDistSendPurpose>,
}

impl PreparedOwnedDistSendAdmission {
    /// Retain the original ordinary native-fiber acknowledgment until wire admission.
    #[doc(hidden)]
    pub fn retain_native_fiber_send_receipt(
        &mut self,
        receipt: DreamRef,
        generation: crate::DirectoryGeneration,
    ) {
        assert!(
            self.purpose.is_none(),
            "an ordinary send has no prior call purpose"
        );
        self.purpose = Some(PendingOwnedDistSendPurpose::NativeFiberSend {
            receipt,
            generation,
        });
    }
}

/// One allocation-admitted, rootless remote group-leader control operation.
///
/// The canonical identities travel unchanged to the peer encoder. Admission
/// reserves the current outbox slot before the issuing call returns `true`.
#[doc(hidden)]
#[derive(Debug)]
pub struct PendingDistGroupLeader {
    /// The node that owns the target process.
    pub target_node: NodeName,
    /// Canonical leader identity, the `From` field of `DOP_GROUP_LEADER`.
    pub leader: Pid,
    /// Canonical target identity, the `To` field of `DOP_GROUP_LEADER`.
    pub target: Pid,
    /// Exact issuing process, retained for output-queue suspension.
    pub requester: Pid,
    /// Unique admission completion owned by the current native trap.
    pub completion: dreamvm_resources::group_leader::GroupLeaderAdmissionAck,
}

impl PendingDistGroupLeader {
    fn assert_gc_field_contract(&self) {
        let Self {
            target_node,
            leader,
            target,
            requester,
            completion,
        } = self;
        let _: &NodeName = target_node;
        let _: &Pid = leader;
        let _: &Pid = target;
        let _: &Pid = requester;
        let _: &dreamvm_resources::group_leader::GroupLeaderAdmissionAck = completion;
    }
}

/// Allocation-complete queue admission for one selected remote `exit/2`.
#[doc(hidden)]
#[must_use = "a selected distribution exit admission must commit or retire"]
pub struct PreparedOwnedDistExitAdmission {
    target_node: NodeName,
    from: Pid,
    to: DistExitTarget,
    priority: bool,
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
    #[allow(
        dead_code,
        reason = "This exhaustive ownership contract is checked by compilation, not execution."
    )]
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
    #[allow(
        dead_code,
        reason = "This exhaustive ownership contract is checked by compilation, not execution."
    )]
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
    /// Original physical connection, selected at admission or first cold flush.
    pub connection_epoch: Option<dreamvm_term::VmNodeConnectionEpoch>,
    /// The local watcher pid (the caller of `erlang:monitor/2`).
    pub watcher: Pid,
    /// The remote pid or registered-name target, retaining its semantic role.
    pub target: DistMonitorTarget,
    /// The monitor reference. Identifies this monitor in the
    /// connection's `local_monitors` table; same ref is used by the
    /// later `DOP_MONITOR_P_EXIT` / nodedown DOWN delivery.
    pub ref_: DreamRef,
}

/// Allocation-complete selected admission for one remote process monitor.
#[doc(hidden)]
#[must_use = "a selected monitor admission must commit or retire"]
pub struct PreparedSelectedDistMonitorAdmission(PendingDistMonitor);

/// Allocation-complete selected admission for one remote process demonitor.
#[doc(hidden)]
#[must_use = "a selected demonitor admission must commit or retire"]
pub struct PreparedSelectedDistDemonitorAdmission(
    PreparedOwnedBatch<Stamped<PendingDistDemonitor>>,
);

/// Allocation-complete selected admission for one remote process link.
#[doc(hidden)]
#[must_use = "a selected link admission must commit or retire"]
pub struct PreparedSelectedDistLinkAdmission(PendingDistLink);

/// Allocation-complete selected admission for one remote process unlink.
#[doc(hidden)]
#[must_use = "a selected unlink admission must commit or retire"]
pub struct PreparedSelectedDistUnlinkAdmission(PendingDistUnlink);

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
    #[allow(
        dead_code,
        reason = "This exhaustive ownership contract is checked by compilation, not execution."
    )]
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
#[derive(Debug)]
#[allow(
    clippy::large_enum_variant,
    reason = "the prepared call payload and send admission move together without allocating at publication"
)]
pub enum OffVmRemoteAction {
    /// Wait only; the eventual monitor exit is the completion.
    MonitorOnly,

    /// Publish one selected canonical request through the prepared send FIFO
    /// only after monitor establishment.
    Call {
        /// Canonical request payload retained across monitor transport retry.
        payload: crate::ResidentOwnedSendPayload,
        /// Allocation-complete selected distribution send admission.
        admission: PreparedOwnedDistSendAdmission,
    },
}

impl OffVmRemoteAction {
    #[allow(
        dead_code,
        reason = "This exhaustive ownership contract is checked by compilation, not execution."
    )]
    fn assert_detached_root_contract(&self) {
        match self {
            Self::MonitorOnly => {}

            Self::Call { payload, admission } => {
                let _: &crate::ResidentOwnedSendPayload = payload;
                let _: &PreparedOwnedDistSendAdmission = admission;
            }
        }
    }
}

/// One off-VM channel monitor waiting for distribution establishment.
///
/// The same `ref_` is the distribution monitor ref and, for a call action, the
/// `[alias | Ref]` reply tag carried inside its request envelope.
#[derive(Debug)]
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
    #[allow(
        dead_code,
        reason = "This exhaustive ownership contract is checked by compilation, not execution."
    )]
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
    #[allow(
        dead_code,
        reason = "This exhaustive ownership contract is checked by compilation, not execution."
    )]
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
    #[allow(
        dead_code,
        reason = "This exhaustive ownership contract is checked by compilation, not execution."
    )]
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
    #[allow(
        dead_code,
        reason = "This exhaustive ownership contract is checked by compilation, not execution."
    )]
    fn assert_detached_root_contract(&self) {
        let Self {
            connection_epoch,
            watcher,
            target,
            ref_,
        } = self;
        let _: &Option<dreamvm_term::VmNodeConnectionEpoch> = connection_epoch;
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
    #[allow(
        dead_code,
        reason = "This exhaustive ownership contract is checked by compilation, not execution."
    )]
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

type SharedInboundDistNameMonitors = Arc<RwLock<InboundDistNameMonitors>>;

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
    #[allow(
        dead_code,
        reason = "This exhaustive ownership contract is checked by compilation, not execution."
    )]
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
    #[allow(
        dead_code,
        reason = "This exhaustive ownership contract is checked by compilation, not execution."
    )]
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

pub struct PendingDistExit {
    /// The remote node's name. Resolved at drain time against the peer pool.
    pub target_node: NodeName,
    /// The signalling process (the `exit/2` caller).
    pub from: Pid,
    /// The remote process (pid) or alias (ref) receiving the exit2 signal.
    pub to: DistExitTarget,

    /// Move-only selected reason consumed by the destination connection.
    pub reason: dreamvm_term::OwnedTerm,
    /// Sender token propagated on the remote exit signal.
    pub trace_token: Option<crate::OwnedSeqTraceToken>,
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
    #[allow(
        dead_code,
        reason = "This exhaustive ownership contract is checked by compilation, not execution."
    )]
    fn assert_detached_root_contract(&self) {
        let Self {
            target_node,
            from,
            to,
            reason,

            trace_token,
            priority,
        } = self;
        let _: &NodeName = target_node;
        let _: &Pid = from;
        let _: &DistExitTarget = to;

        let _: &dreamvm_term::OwnedTerm = reason;

        let _: &Option<crate::OwnedSeqTraceToken> = trace_token;
        let _: &bool = priority;
        let _: fn(&DistExitTarget) = DistExitTarget::assert_detached_root_contract;
    }
}

/// One pending reverse `DOP_EXIT` (link-death) to every remote node that
/// linked to a now-dead local process.
///
/// Produced by the selected owner-exit relationship walk for a dying process on a
/// node that holds a distribution identity. The exit walk runs at the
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

pub struct PendingDistLinkExit {
    /// The dying local process whose death must back-propagate to remote linkers.
    pub pid: Pid,

    /// Move-only selected reason consumed by the destination connection.
    pub reason: dreamvm_term::OwnedTerm,

    /// Move-only selected token consumed beside the reason at the connection.
    pub trace_token: Option<crate::OwnedSeqTraceToken>,
}

impl PendingDistLinkExit {
    /// This pending link exit owns a detached reason and trace token, and has
    /// no process-GC roots.
    /// Exhaustive destructure matches the pending-send proof and preserves the
    /// rootset safety property (a new field fails to compile until rooted).
    #[allow(
        dead_code,
        reason = "This exhaustive ownership contract is checked by compilation, not execution."
    )]
    fn assert_detached_root_contract(&self) {
        let Self {
            pid,
            reason,
            trace_token,
        } = self;
        let _: &Pid = pid;

        let _: &dreamvm_term::OwnedTerm = reason;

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
    /// A remote process tried to monitor an absent local registered name.
    MonitorName {
        /// The exact watched name from the wire monitor request.
        name: Atom,
        /// The remote process that requested the monitor.
        watcher: Pid,
        /// The exact connection-owned monitor reference to retire.
        ref_: DreamRef,
    },
}

impl PendingDistRelationshipNoproc {
    #[allow(
        dead_code,
        reason = "This exhaustive ownership contract is checked by compilation, not execution."
    )]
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
            Self::MonitorName {
                name,
                watcher,
                ref_,
            } => {
                let _: &Atom = name;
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
    #[allow(
        dead_code,
        reason = "This exhaustive ownership contract is checked by compilation, not execution."
    )]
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
#[derive(Debug)]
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

    /// Canonical selected failure atom. Success carries `undefined` only as a
    /// scalar placeholder which never reaches the wire result arm.
    pub error_reason: erly_symbols::Atom,
    /// Whether a link was established between the requester and the new process.
    pub link_setup: bool,
    /// Whether a monitor (remote requester -> new child) was established. The
    /// daemon inserts the connection-level `dist_monitors` entry (keyed on
    /// `request_id`) when this is `true`, mirroring the `link_setup` ->
    /// `dist_links` insert. Reply bit 1 (`ERTS_DIST_SPAWN_FLAG_MONITOR`).
    pub monitor_setup: bool,
    /// Exact stamped reply token, with an immutable arbitrary label owner.
    pub trace_token: Option<crate::OwnedSeqTraceToken>,
}

impl PendingDistSpawnReply {
    /// No collectable `Term`: node-string, pids, ref, an optional pid, a
    /// default-runtime reason `String` or selected canonical reason `Atom`, and
    /// two bools plus the original immutable token label owner. Exhaustive destructure follows the other pending-record
    /// proofs.
    #[allow(
        dead_code,
        reason = "This exhaustive ownership contract is checked by compilation, not execution."
    )]
    fn assert_detached_root_contract(&self) {
        let Self {
            peer_node,
            to,
            request_id,
            result,
            error_reason,
            link_setup,
            monitor_setup,
            trace_token,
        } = self;
        let _: &NodeName = peer_node;
        let _: &Pid = to;
        let _: &DreamRef = request_id;
        let _: &Option<Pid> = result;

        let _: &erly_symbols::Atom = error_reason;
        let _: &bool = link_setup;
        let _: &bool = monitor_setup;
        let _: &Option<crate::OwnedSeqTraceToken> = trace_token;
    }
}

/// Allocation-complete selected seat for one inbound spawn reply.
///
/// Preparation occurs before any child or relationship becomes visible. The
/// seat remains private until [`ProcessState::commit_selected_dist_spawn_reply`]
/// joins it to the node-facing FIFO without allocating.
#[doc(hidden)]
#[must_use = "a selected spawn-reply seat must be filled or explicitly dropped"]
pub struct SelectedDistSpawnReplyAdmission(PreparedOwnedBatch<Stamped<PendingDistSpawnReply>>);

/// One filled selected spawn reply ready for allocation-free FIFO commit.
#[doc(hidden)]
#[must_use = "a prepared selected spawn reply must be committed or explicitly dropped"]
pub struct PreparedSelectedDistSpawnReply(PreparedOwnedBatch<Stamped<PendingDistSpawnReply>>);

impl SelectedDistSpawnReplyAdmission {
    /// Fill the exact preallocated seat without touching the destination FIFO.
    #[doc(hidden)]
    pub fn fill(mut self, reply: PendingDistSpawnReply) -> PreparedSelectedDistSpawnReply {
        self.0.push_prepared(Stamped::unstamped(reply));
        PreparedSelectedDistSpawnReply(self.0)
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
#[derive(Debug)]

pub struct PendingDistSpawnRequest {
    /// The target node name (e.g. `"node@host"`). Resolved at drain time.
    pub target_node: NodeName,
    /// Exact original connection, bound once when a live peer is selected.
    pub connection_epoch: Option<dreamvm_term::VmNodeConnectionEpoch>,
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

    /// Move-only selected argument list consumed by the destination connection.
    pub args: dreamvm_term::OwnedTerm,
    /// The correlation reference. The calling process receives
    /// `{spawn_reply, Ref, ok, Pid}` once the remote side replies. This ref
    /// is generated by the BIF before queuing.
    pub request_ref: DreamRef,

    /// Move-only selected wire option list consumed beside the arguments.
    pub options: dreamvm_term::OwnedTerm,
    /// Exact final argument-send token, with its original detached label.
    pub trace_token: Option<crate::OwnedSeqTraceToken>,
}

#[cfg(any(test, feature = "test-observability"))]
std::thread_local! {
    static REJECT_NEXT_DIST_SPAWN_ABANDON: Cell<bool> = const { Cell::new(false) };
}

/// Detached sources withdrawn by one selected spawn abandonment.
///
/// Its preadmitted backing survives until the resident lease has ended.
#[doc(hidden)]
pub struct DistSpawnAbandonRetirement(Vec<DistSpawnAbandonSources>);

struct DistSpawnAbandonSources {
    reply: Option<DistSpawnReplyState>,
    requests: Vec<PendingDistSpawnRequest>,
    previous_cleanup: Option<DistSpawnCleanupState>,
}

impl DistSpawnAbandonRetirement {
    /// Whether no source has been withdrawn into this admitted owner.
    #[doc(hidden)]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.iter().all(|sources| {
            sources.reply.is_none()
                && sources.requests.is_empty()
                && sources.previous_cleanup.is_none()
        })
    }

    /// Retain the exact withdrawn reply state in the admitted seat.
    #[doc(hidden)]
    pub fn retain_reply(&mut self, reply: DistSpawnReplyState) {
        let sources = self.0.first_mut().expect("one admitted abandonment");
        assert!(sources.reply.is_none());
        sources.reply = Some(reply);
    }

    /// Retire every original source while containing the first incident.
    #[doc(hidden)]
    pub fn retire(self) -> std::thread::Result<()> {
        let mut first = None;
        for sources in self.0 {
            if let Some(reply) = sources.reply {
                let DistSpawnReplyState {
                    reply_tag,
                    monitor_tag,
                    ..
                } = reply;
                retain_first_selected_incident(
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(reply_tag))),
                    &mut first,
                );
                retain_first_selected_incident(
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(monitor_tag))),
                    &mut first,
                );
            }
            for request in sources.requests {
                let PendingDistSpawnRequest {
                    args,
                    options,
                    trace_token,
                    ..
                } = request;
                retain_first_selected_incident(
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(args))),
                    &mut first,
                );
                retain_first_selected_incident(
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(options))),
                    &mut first,
                );
                retain_first_selected_incident(
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(trace_token))),
                    &mut first,
                );
            }
            if let Some(cleanup) = sources.previous_cleanup {
                let DistSpawnCleanupState { exit_reason, .. } = cleanup;
                retain_first_selected_incident(
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(exit_reason))),
                    &mut first,
                );
            }
        }
        first.map_or(Ok(()), Err)
    }
}

impl PendingDistSpawnRequest {
    /// This pending request owns detached arguments and has no process-GC roots.
    /// Exhaustive destructure matches the pending-send proof and preserves the
    /// rootset safety property. Every field is bound explicitly so adding a raw
    /// term forces this boundary to be reviewed.
    #[allow(
        dead_code,
        reason = "This exhaustive ownership contract is checked by compilation, not execution."
    )]
    fn assert_detached_root_contract(&self) {
        let Self {
            target_node,
            connection_epoch,
            from,
            group_leader,
            module,
            function,
            arity,
            args,
            request_ref,
            options,
            trace_token,
        } = self;
        let _: &NodeName = target_node;
        let _: &Option<dreamvm_term::VmNodeConnectionEpoch> = connection_epoch;
        let _: &Pid = from;
        let _: &Pid = group_leader;
        let _: &erly_symbols::Atom = module;
        let _: &erly_symbols::Atom = function;
        let _: &u32 = arity;

        let _: &dreamvm_term::OwnedTerm = args;
        let _: &DreamRef = request_ref;

        let _: &dreamvm_term::OwnedTerm = options;
        let _: &Option<crate::OwnedSeqTraceToken> = trace_token;
    }
}

/// Scheduler-resolved local half of a successful distributed spawn link.
///
/// A normal reply establishes the connection-side `(requester, child)` link.
/// An abandoned link request instead sends the newly-created child a link exit
/// with reason `abandoned`, matching OTP's delayed abandoned-link cleanup.
#[derive(Debug)]

pub struct PendingDistSpawnLink {
    /// Remote peer that owns the spawned child.
    pub peer_node: NodeName,
    /// Original connection that accepted this distributed spawn.
    pub connection_epoch: Option<dreamvm_term::VmNodeConnectionEpoch>,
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
/// (`DistLocalMonitorTable::entries_on_nodedown_borrowed`) cannot see the monitor and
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
    /// Original connection whose successful reply installs this monitor.
    pub connection_epoch: Option<dreamvm_term::VmNodeConnectionEpoch>,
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
    #[allow(
        dead_code,
        reason = "This exhaustive ownership contract is checked by compilation, not execution."
    )]
    fn assert_detached_root_contract(&self) {
        let Self {
            peer_node,
            connection_epoch,
            watcher,
            child,
            ref_,
        } = self;
        let _: &NodeName = peer_node;
        let _: &Option<dreamvm_term::VmNodeConnectionEpoch> = connection_epoch;
        let _: &Pid = watcher;
        let _: &Pid = child;
        let _: &DreamRef = ref_;
    }
}

/// Connection action for a successful distributed-spawn link reply.
#[derive(Debug)]

pub enum DistSpawnLinkOutcome {
    /// Retain the confirmed initiator-side link.
    Bind,
    /// Reject the confirmed link with an ordinary link exit carrying this
    /// reason (`abandoned`, or the requester's actual process-exit reason).
    ///
    /// The daemon can claim this record after the requester's process heap has
    /// collected or disappeared. The reason therefore owns an independent
    /// graph rather than borrowing the heap that produced it.
    Exit(dreamvm_term::OwnedTerm),
}

impl DistSpawnLinkOutcome {
    #[allow(
        dead_code,
        reason = "This exhaustive ownership contract is checked by compilation, not execution."
    )]
    fn assert_detached_root_contract(&self) {
        match self {
            Self::Bind => {}
            Self::Exit(reason) => {
                let _: &dreamvm_term::OwnedTerm = reason;
            }
        }
    }
}

/// Connection work produced by an initiator-side distributed-spawn reply.
#[derive(Debug)]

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
    #[allow(
        dead_code,
        reason = "This exhaustive ownership contract is checked by compilation, not execution."
    )]
    fn assert_detached_root_contract(&self) {
        let Self {
            peer_node,
            connection_epoch,
            requester,
            child,
            outcome,
        } = self;
        let _: &NodeName = peer_node;
        let _: &Option<dreamvm_term::VmNodeConnectionEpoch> = connection_epoch;
        let _: &Pid = requester;
        let _: &Pid = child;
        let _: &DistSpawnLinkOutcome = outcome;
        let _: fn(&DistSpawnLinkOutcome) = DistSpawnLinkOutcome::assert_detached_root_contract;
    }
}

/// Cleanup retained after a spawn requester abandons or exits while its wire
/// request can still produce a successful linked/monitored child.
#[derive(Debug)]

pub struct DistSpawnCleanupState {
    /// Peer that owns the possible child and pending relationship.
    pub peer_node: NodeName,
    /// Exact original connection, bound once when a live peer is selected.
    pub connection_epoch: Option<dreamvm_term::VmNodeConnectionEpoch>,
    /// Whether a successful reply confirms a target-side link.
    pub link: bool,
    /// Whether a successful reply confirms a target-side monitor.
    pub monitor: bool,
    /// Explicit `spawn_request_abandon/1`; link cleanup uses `abandoned`.
    pub abandoned: bool,

    /// Move-only selected requester-exit reason retained for a late child.
    pub exit_reason: Option<dreamvm_term::OwnedTerm>,
}

impl DistSpawnCleanupState {
    #[allow(
        dead_code,
        reason = "This exhaustive ownership contract is checked by compilation, not execution."
    )]
    fn assert_detached_root_contract(&self) {
        let Self {
            peer_node,
            connection_epoch,
            link,
            monitor,
            abandoned,
            exit_reason,
        } = self;
        let _: &NodeName = peer_node;
        let _: &Option<dreamvm_term::VmNodeConnectionEpoch> = connection_epoch;
        let _: &bool = link;
        let _: &bool = monitor;
        let _: &bool = abandoned;

        let _: &Option<dreamvm_term::OwnedTerm> = exit_reason;
    }
}

/// Allocation-complete selected claim of one late distributed-spawn reply.
///
/// The VM-shared cleanup entry is removed only after every required scheduler
/// queue has admitted its exact action. Dropping the claim before commit owns
/// and retires the cleanup sources without recreating the registry entry.
#[doc(hidden)]
#[must_use = "a claimed late spawn reply must publish or retire"]
pub struct PreparedSelectedDistSpawnLateReply {
    cleanup: DistSpawnCleanupState,
    demonitor: Option<PreparedSelectedDistDemonitorAdmission>,
}

/// Capacity held across selected owner-exit mutation for late-spawn cleanup.
struct PreparedSelectedDistSpawnCleanupReservation {
    registry: Arc<DistSpawnCleanupRegistry>,
    remaining: usize,
}

impl Drop for PreparedSelectedDistSpawnCleanupReservation {
    fn drop(&mut self) {
        if self.remaining == 0 {
            return;
        }
        let mut registry = self
            .registry
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        registry.selected_reserved_entries = registry
            .selected_reserved_entries
            .checked_sub(self.remaining)
            .expect("one selected cleanup reservation releases its exact remainder");
    }
}

impl PreparedSelectedDistSpawnLateReply {
    /// Split the claimed cleanup and its allocation-complete demonitor action.
    #[doc(hidden)]
    pub fn into_parts(
        self,
    ) -> (
        DistSpawnCleanupState,
        Option<PreparedSelectedDistDemonitorAdmission>,
    ) {
        (self.cleanup, self.demonitor)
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
    quarantined_peers:
        HashMap<(NodeName, Option<dreamvm_term::VmNodeConnectionEpoch>), HashSet<usize>>,
    pending_quarantines: HashSet<(NodeName, Option<dreamvm_term::VmNodeConnectionEpoch>)>,

    selected_reserved_entries: usize,
}

impl DistSpawnCleanupRegistryState {
    #[allow(
        dead_code,
        reason = "This exhaustive ownership contract is checked by compilation, not execution."
    )]
    fn assert_detached_root_contract(&self) {
        let Self {
            entries,
            scheduler_shards,
            quarantined_peers,
            pending_quarantines,

            selected_reserved_entries,
        } = self;
        let _: &HashMap<(LocalPidIdentityKey, LocalRefIdentityKey), DistSpawnCleanupState> =
            entries;
        let _: &usize = scheduler_shards;
        let _: &HashMap<(NodeName, Option<dreamvm_term::VmNodeConnectionEpoch>), HashSet<usize>> =
            quarantined_peers;
        let _: &HashSet<(NodeName, Option<dreamvm_term::VmNodeConnectionEpoch>)> =
            pending_quarantines;

        let _: &usize = selected_reserved_entries;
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

            selected_reserved_entries: 0,
        }
    }
}

/// Bounded VM-shared store for late distributed-spawn relationship cleanup.
pub struct DistSpawnCleanupRegistry {
    limit: DistributedSpawnCleanupLimit,
    inner: std::sync::Mutex<DistSpawnCleanupRegistryState>,
}

impl DistSpawnCleanupRegistry {
    #[allow(
        dead_code,
        reason = "This exhaustive ownership contract is checked by compilation, not execution."
    )]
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
/// The reply and monitor tags retain canonical `OwnedTerm` owners across the
/// request/reply round trip. They do not borrow the initiating process heap.
#[derive(Debug)]

pub struct DistSpawnReplyState {
    /// Peer node the request was sent to; retained for exit/disconnect cleanup.
    pub peer_node: NodeName,
    /// Exact original connection, bound once when a live peer is selected.
    pub connection_epoch: Option<dreamvm_term::VmNodeConnectionEpoch>,

    /// Move-only selected reply tag retained by the exact requester.
    pub reply_tag: dreamvm_term::OwnedTerm,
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

    /// Move-only selected DOWN tag installed only on a confirming reply.
    pub monitor_tag: Option<dreamvm_term::OwnedTerm>,
}

impl DistSpawnReplyState {
    #[allow(
        dead_code,
        reason = "This exhaustive ownership contract is checked by compilation, not execution."
    )]
    pub(crate) fn assert_detached_root_contract(&self) {
        let Self {
            peer_node,
            connection_epoch,
            reply_tag,
            no_smsg,
            no_emsg,
            link,
            monitor,
            monitor_tag,
        } = self;
        let _: &NodeName = peer_node;
        let _: &Option<dreamvm_term::VmNodeConnectionEpoch> = connection_epoch;

        let _: &dreamvm_term::OwnedTerm = reply_tag;
        let _: &bool = no_smsg;
        let _: &bool = no_emsg;
        let _: &bool = link;
        let _: &bool = monitor;

        let _: &Option<dreamvm_term::OwnedTerm> = monitor_tag;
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

type StoredProcess = ProcessAdmission;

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

    /// Retain the provenance-bearing PID stored by every process.
    fn pids(&self) -> impl Iterator<Item = Pid> + '_ {
        self.inner
            .values()
            .map(|process| stored_process(process).pid.clone())
    }

    /// Lend `(&Pid, &Process)`; the packed map key carries no domain.
    fn iter(&self) -> impl Iterator<Item = (&Pid, &Process)> + '_ {
        self.inner.values().map(|process| {
            let process = stored_process(process);
            (&process.pid, process)
        })
    }

    fn heap_observation(&self, pid: &Pid) -> Option<crate::process::ProcessHeapObservation> {
        self.inner
            .get(&Self::key(pid.id(), pid.serial()))
            .map(stored_heap_observation)
    }
}

fn stored_process(stored: &StoredProcess) -> &Process {
    stored.process()
}

fn stored_process_mut(stored: &mut StoredProcess) -> &mut Process {
    stored.process_mut()
}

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

    fn prepare_publish(&mut self, pid: &Pid) -> Result<bool, std::collections::TryReserveError> {
        let key = LocalPidMap::key(pid.id(), pid.serial());
        if self.seen.contains(&key) {
            return Ok(false);
        }
        self.seen.try_reserve(1)?;
        self.order.try_reserve(1)?;
        Ok(true)
    }

    fn commit_prepared(&mut self, pid: &Pid, insert: bool) {
        if !insert {
            return;
        }
        let inserted = self.seen.insert(LocalPidMap::key(pid.id(), pid.serial()));
        assert!(inserted, "one prepared pending PID publishes exactly once");
        self.order.push(pid.clone());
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

/// Rearm the complete original recipient cohort after storage admission.
#[doc(hidden)]
#[allow(clippy::result_unit_err)]
pub fn rearm_recipient_timers(owner: &mut impl ResidentOwner, pid: &Pid) -> Result<(), ()> {
    let count = owner
        .with_resident(pid, Process::recipient_paused_timer_count)
        .ok_or(())?;
    let mut timers = Vec::new();
    timers.try_reserve_exact(count).map_err(|_| ())?;
    owner
        .state_mut()
        .timers_mut()
        .reserve_selected_insertions(count)?;
    owner
        .with_resident_mut(pid, |process| {
            process.take_recipient_paused_timers(&mut timers)
        })
        .ok_or(())?;
    timers.sort_unstable_by_key(|timer| (timer.remaining_ms(), timer.sequence()));
    let now = dreamvm_timer::now_ms();
    for timer in timers {
        let kind = timer.kind();
        let reference = owner
            .state_mut()
            .timers_mut()
            .commit_selected_rearm(timer, now)
            .expect("complete recipient rearm capacity is preadmitted");
        if kind == dreamvm_timer::DeliveryKind::ReceiveTimeout {
            owner.with_resident_mut(pid, |process| {
                assert!(
                    process.receive_timer.replace(reference).is_none(),
                    "one original paused receive"
                );
                assert!(process.receive_timed_out.is_none());
            });
            continue;
        }
        let wheel = owner.state_mut().timers_mut().retirement_receipt();
        let retirement = owner
            .with_resident_mut(pid, |process| {
                process.commit_recipient_bif_timer(
                    reference.clone(),
                    crate::ResidentBifTimer::Active { wheel },
                );
                process.recipient_bif_timer_retirement()
            })
            .expect("original recipient survives local timer rearm");
        owner
            .state_mut()
            .timers_mut()
            .attach_recipient_retirement(&reference, retirement);
    }
    Ok(())
}

/// Preadmitted rootless cancellation tied to one exact original wheel.
#[doc(hidden)]
pub struct PreparedResidentTimerCancellation {
    pub(crate) timer_ref: DreamRef,
    pub(crate) home: usize,
    pub(crate) sender: CrossSchedSender,
    pub(crate) batch: Option<PreparedOwnedBatch<CrossSchedSignal>>,
    pub(crate) retirement: dreamvm_timer::TimerWheelRetirementReceipt,
}

impl PreparedResidentTimerCancellation {
    pub(crate) fn assert_detached_root_contract(&self) {
        let Self {
            timer_ref,
            home,
            sender,
            batch,
            retirement,
        } = self;
        let _: &DreamRef = timer_ref;
        let _: &usize = home;
        let _: &CrossSchedSender = sender;
        let _: &Option<PreparedOwnedBatch<CrossSchedSignal>> = batch;
        let _: &dreamvm_timer::TimerWheelRetirementReceipt = retirement;
        let _: fn(&CrossSchedSignal) = CrossSchedSignal::assert_detached_root_contract;
    }

    pub(crate) fn commit(&mut self) -> Result<bool, ()> {
        let batch = self.batch.take().ok_or(())?;
        match self.sender.begin_prepared_commit(batch) {
            Ok(commit) => {
                commit.commit();
                Ok(true)
            }
            Err(batch) if self.retirement.is_retired() => {
                drop(batch);
                Ok(false)
            }
            Err(batch) => {
                self.batch = Some(batch);
                Err(())
            }
        }
    }
}

/// One preadmitted pause request to an existing original timer home.
#[doc(hidden)]
pub struct PreparedResidentTimerPause {
    reference: DreamRef,
    home: usize,
    sender: CrossSchedSender,
    batch: Option<PreparedOwnedBatch<CrossSchedSignal>>,
    retirement: dreamvm_timer::TimerWheelRetirementReceipt,
    wait: dreamvm_resources::SelectedTimerPauseWait,
}

impl PreparedResidentTimerPause {
    pub fn reference(&self) -> &DreamRef {
        &self.reference
    }

    /// Commit only the original prepared control, retaining alive-home refusal.
    ///
    /// # Errors
    ///
    /// Returns refusal while a live original home cannot admit the control.
    /// The unchanged prepared batch remains owned by this receipt for retry.
    #[allow(clippy::result_unit_err)]
    pub fn commit(&mut self) -> Result<Option<usize>, ()> {
        let Some(batch) = self.batch.take() else {
            return Ok(None);
        };
        match self.sender.begin_prepared_commit(batch) {
            Ok(commit) => {
                commit.commit();
                Ok(Some(self.home))
            }
            Err(batch) if self.retirement.is_retired() => {
                drop(batch);
                Ok(None)
            }
            Err(batch) => {
                self.batch = Some(batch);
                Err(())
            }
        }
    }

    /// Closure alone is not proof that the original wheel has retired.
    pub fn try_take(&mut self) -> dreamvm_resources::SelectedTimerPausePoll {
        match self.wait.try_take() {
            dreamvm_resources::SelectedTimerPausePoll::Closed if self.retirement.is_retired() => {
                dreamvm_resources::SelectedTimerPausePoll::Ready(None)
            }
            dreamvm_resources::SelectedTimerPausePoll::Closed => {
                dreamvm_resources::SelectedTimerPausePoll::Pending
            }
            result => result,
        }
    }

    pub(crate) fn assert_detached_root_contract(&self) {
        let Self {
            reference,
            home,
            sender,
            batch,
            retirement,
            wait,
        } = self;
        let _: &DreamRef = reference;
        let _: &usize = home;
        let _: &CrossSchedSender = sender;
        let _: &Option<PreparedOwnedBatch<CrossSchedSignal>> = batch;
        let _: &dreamvm_timer::TimerWheelRetirementReceipt = retirement;
        let _: &dreamvm_resources::SelectedTimerPauseWait = wait;
        let _: fn(&CrossSchedSignal) = CrossSchedSignal::assert_detached_root_contract;
        let _: fn(&dreamvm_timer::PausedTimer) =
            dreamvm_timer::PausedTimer::assert_detached_root_contract;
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

    /// Selected outbound sends awaiting the node driver's owned ETF terminal.
    pending_owned_dist_sends: Vec<Stamped<PendingOwnedDistSend>>,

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
    pending_dist_monitors: Vec<Stamped<PendingDistMonitor>>,

    /// Off-VM channel monitors awaiting distribution establishment.
    pending_off_vm_remote_channel_monitors: Vec<Stamped<PendingOffVmRemoteChannelMonitor>>,

    /// Off-VM channel monitors established on a live connection.
    established_off_vm_remote_channel_monitors:
        HashMap<LocalRefIdentityKey, EstablishedOffVmRemoteChannelMonitor>,

    /// Established off-VM channel monitors whose local alias was consumed and
    /// whose connection monitor must now be retired.
    pending_off_vm_remote_channel_demonitors: Vec<Stamped<PendingOffVmRemoteChannelDemonitor>>,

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

    pending_dist_demonitors: OwnedBatchQueue<Stamped<PendingDistDemonitor>>,

    /// Pending outbound `DOP_LINK` requests accumulated by `erlang:link/1,2`
    /// when the target pid lives on a remote node. The BIF has already added
    /// the local link half (`caller.links`); the daemon drains this via
    /// [`ProcessState::take_pending_dist_links`] and routes each via
    /// `DreamNode::send_link` (wire frame + connection `dist_links` insert).
    pending_dist_links: Vec<Stamped<PendingDistLink>>,

    /// Pending outbound `DOP_EXIT2` requests accumulated by `erlang:exit/2`
    /// when the target pid lives on a remote node. Mirrors
    /// `pending_dist_links`; drained via
    /// [`ProcessTable::take_pending_dist_exits`].
    pending_dist_exits: Vec<Stamped<PendingDistExit>>,
    /// Identity-only group-leader controls awaiting the node driver.
    pending_dist_group_leaders: Vec<Stamped<PendingDistGroupLeader>>,

    pending_dist_link_exits: OwnedBatchQueue<Stamped<PendingDistLinkExit>>,

    pending_dist_relationship_noprocs: OwnedBatchQueue<Stamped<PendingDistRelationshipNoproc>>,

    /// Pending outbound `DOP_UNLINK_ID` requests accumulated by
    /// `erlang:unlink/1` when the target pid lives on a remote node. The link
    /// stays in the caller's `links` set until the inbound `UNLINK_ID_ACK`
    /// arrives. Drained via [`ProcessState::take_pending_dist_unlinks`].
    pending_dist_unlinks: Vec<Stamped<PendingDistUnlink>>,

    /// Pending outbound `DOP_SPAWN_REQUEST` requests accumulated by
    /// `erts_internal:dist_spawn_request/4` when the target is a remote
    /// node. Mirrors the `pending_dist_monitors` queue pattern.
    pending_dist_spawn_requests: Vec<Stamped<PendingDistSpawnRequest>>,

    /// Successful distributed-spawn links awaiting connection-side bind or an
    /// abandoned-link cleanup exit.
    pending_dist_spawn_links: Vec<Stamped<PendingDistSpawnLink>>,

    /// Successful distributed-spawn monitors awaiting the connection-side
    /// record that makes them visible to the node-down fan-out.
    pending_dist_spawn_monitors: Vec<Stamped<PendingDistSpawnMonitor>>,

    /// VM-shared post-requester cleanup for late distributed-spawn replies.
    dist_spawn_cleanup: Arc<DistSpawnCleanupRegistry>,

    pending_dist_spawn_req_replies: OwnedBatchQueue<Stamped<PendingDistSpawnReply>>,

    /// Source of [`DistSignalSeq`]: one non-atomic increment per committed
    /// outbound distribution signal, so a claim can merge the category queues
    /// back into the order this scheduler's processes produced them.
    next_dist_signal_seq: u64,

    /// Node-global process alias table.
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
    /// parallel protocol consolidation in `mix compile`. The table is one shared
    /// `Arc<RwLock<AliasRegistry>>` installed into every sibling, exactly like
    /// the node-global name registry. Resolution then routes the owner pid
    /// through the cross-scheduler send seam so a sibling-owned owner still
    /// receives the message.
    ///
    /// OTP: OTP's `erl_proc_sig_queue` alias handling; the
    /// `ERTS_ML_FLG_SPAWN_LINK` / `alias` flag in `ErtsMonLnkNode`. BEAM's alias
    /// is node-global (the owner is identified by a node-wide pid).
    ///
    /// Entries are removed when the alias is explicitly unaliased
    /// (`erlang:unalias/1`), when the monitor is demonitored with flush, or when
    /// the owner process exits.
    clock_monitors: Arc<crate::clock_monitor::ClockMonitorRegistry>,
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

    /// Per-node timer wheel backing `erlang:start_timer/3,4`,
    /// `erlang:cancel_timer/1,2`, and `erlang:read_timer/1,2`.
    ///
    /// Timer BIFs (in `dreamvm-bif-erlang`) register, cancel, and inspect
    /// timers through call-scoped [`crate::ResidentOps`]. The scheduler drives
    /// expiry by taking due entries from the wheel, publishing each selected
    /// delivery, and scheduling the target through its signal wake boundary.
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

    trace_code_barrier: Option<TraceCodeBarrier>,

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
    /// sibling scheduler reports `false`. Selected publication retains the
    /// exact sibling route before staging its control and arrival notice.
    cross_sched: Option<CrossSchedOutbox>,

    /// The cross-scheduler addressing facade over this table's shared live-set
    /// publication shards. `None` at `+S 1`, where the resident `&mut` delivery
    /// path is authoritative and route storage stays disabled. `Some` when the
    /// scheduler set enables routes at N>1. Fresh publication and exit change
    /// liveness plus the `(home, producer)` route together.
    inbox_directory: Option<Arc<InboxDirectory>>,

    /// Caller-thread message counters read only after this table's drive stops.
    #[cfg(feature = "test-observability")]
    message_observation: MessageCounters,

    /// Non-cloneable lifetime of this scheduler's complete process heaps.
    term_domain_lease: SchedulerTermLease,

    /// Owner retained only by standalone process-state compositions.
    _standalone_term_domain_owner: Option<TermDomainOwner>,

    /// Identity runtime owner retained only by standalone compositions.
    _standalone_identity_runtime_owner: Option<VmIdentityRuntimeOwner>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SelectedOwnerExitReasonKind {
    Normal,
    SystemLimit,
    Kill,
    LinkedKill,
    Abnormal,
}

impl SelectedOwnerExitReasonKind {
    fn portable(self) -> Option<OwnedTerm> {
        let atom = match self {
            Self::Normal => erly_symbols::Atom::known("normal"),
            Self::SystemLimit => erly_symbols::Atom::known("system_limit"),
            Self::Kill => erly_symbols::Atom::known("killed"),
            Self::LinkedKill => erly_symbols::Atom::known("kill"),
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

/// Exact selected source roles for one owner-exit detach transaction.
#[doc(hidden)]
pub struct SelectedOwnerExitDetachRequest {
    roots: Vec<ExecutionWord>,
    destination_arities: Vec<NonZeroUsize>,
    system_task_roots: Vec<ExecutionWord>,
}

impl SelectedOwnerExitDetachRequest {
    /// Split reason roles and ordered system-task identifiers.
    #[doc(hidden)]
    pub fn into_parts(self) -> (Vec<ExecutionWord>, Vec<NonZeroUsize>, Vec<ExecutionWord>) {
        (self.roots, self.destination_arities, self.system_task_roots)
    }
}

/// Immutable results of one selected owner-exit detach transaction.
#[doc(hidden)]
pub struct SelectedOwnerExitDetachedTerms {
    reason_fanout: Option<OwnedTermFanout>,
    system_task_ids: Option<OwnedTermCohort>,
}

impl SelectedOwnerExitDetachedTerms {
    /// Join independently detached reason and system-task cohorts.
    #[doc(hidden)]
    pub fn new(
        reason_fanout: Option<OwnedTermFanout>,
        system_task_ids: Option<OwnedTermCohort>,
    ) -> Self {
        Self {
            reason_fanout,
            system_task_ids,
        }
    }

    fn into_parts(self) -> (Option<OwnedTermFanout>, Option<OwnedTermCohort>) {
        (self.reason_fanout, self.system_task_ids)
    }
}

/// Supplemental move-only reason roles selected by scheduler-owned holders.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)]
pub struct SelectedOwnerExitSupplementalRoles {
    startup_close: bool,
    rust_host_callback: bool,
    rust_host_attachment: bool,
}

impl SelectedOwnerExitSupplementalRoles {
    /// Describe the exact holder-side consumers of the source reason.
    #[doc(hidden)]
    pub const fn new(
        startup_close: bool,
        rust_host_callback: bool,
        rust_host_attachment: bool,
    ) -> Self {
        Self {
            startup_close,
            rust_host_callback,
            rust_host_attachment,
        }
    }

    const fn count(self) -> usize {
        self.startup_close as usize
            + self.rust_host_callback as usize
            + self.rust_host_attachment as usize
    }
}

macro_rules! selected_owned_reason_role {
    ($name:ident) => {
        #[doc(hidden)]
        pub struct $name(OwnedTerm);

        impl $name {
            /// Seal one already-detached source as this exact reason role.
            #[doc(hidden)]
            pub fn from_owned(reason: OwnedTerm) -> Self {
                Self(reason)
            }

            /// Consume this exact role into its destination-owned carrier.
            #[doc(hidden)]
            pub fn into_owned(self) -> OwnedTerm {
                self.0
            }
        }
    };
}

selected_owned_reason_role!(SelectedStartupCloseReason);
selected_owned_reason_role!(SelectedRustHostCallbackReason);
selected_owned_reason_role!(SelectedRustHostAttachmentReason);

enum SelectedOwnerExitDestination {
    External,
    Trace,
    StartupClose,
    RustHostCallback,
    RustHostAttachment,
    Link(Pid),
    Monitor {
        reference: DreamRef,
        object: crate::MonitorObject,
    },
    Distribution,
    DistSpawnCleanup(usize),
    OffVm,
}

enum SelectedOwnerExitPublication {
    FixedRecipe(
        Option<PreparedResidentDeliveryRoute>,
        crate::inbox::PreparedResidentSignalBatch,
    ),
    OwnerReasonRecipe(
        Option<PreparedResidentDeliveryRoute>,
        crate::inbox::PreparedResidentSignalBatch,
    ),
    Identity(
        Option<PreparedResidentDeliveryRoute>,
        crate::inbox::PreparedResidentSignalBatch,
    ),
}

struct SelectedOwnerExitPublicationRoute {
    producer: Arc<crate::ArrivalIngress>,
    wake: SelectedOwnerExitWake,
}

/// Allocation-complete stable destination and wake for one selected delivery.
#[doc(hidden)]
#[allow(
    clippy::large_enum_variant,
    reason = "the prepared stable route and wake remain direct allocation-complete publication carriers"
)]
enum PreparedResidentDeliveryTarget {
    Routed(SelectedOwnerExitPublicationRoute),
    OwnerLocal(Pid),
}

/// Allocation-complete stable destination for one selected delivery.
#[doc(hidden)]
pub struct PreparedResidentDeliveryRoute(PreparedResidentDeliveryTarget);

/// Preallocated arrival wake for a mailbox-mode transition. Preparing it
/// does not install the target's lazily created ingress.
#[doc(hidden)]
pub struct PreparedMailboxModeWake(Option<SelectedOwnerExitWake>);

impl PreparedMailboxModeWake {
    pub(crate) fn matches_ingress(&self, ingress: &Arc<crate::ArrivalIngress>) -> bool {
        match &self.0 {
            Some(SelectedOwnerExitWake::Local { route, .. }) => route.same_arrival_ingress(ingress),
            Some(SelectedOwnerExitWake::Routed { .. }) | None => false,
        }
    }
}

/// Exact off-VM channel completion reserved for one selected monitor exit.
///
/// The reservation blocks replies and competing terminal monitor events while
/// the scheduler builds the canonical reason owner. Dropping an unpublished
/// preparation restores the completion route without changing relationship
/// bookkeeping.
#[doc(hidden)]
#[must_use = "a prepared channel monitor exit must commit or restore"]
pub struct PreparedSelectedChannelMonitorDown {
    alias: DreamRef,
    reservation: crate::SelectedChannelAliasReservation,
}

/// Allocation-complete selected response for one inbound relationship that
/// cannot reach a live local process.
#[doc(hidden)]
#[must_use = "a prepared relationship response must publish or retire"]
pub struct PreparedDistRelationshipNoproc(
    PreparedOwnedBatch<Stamped<PendingDistRelationshipNoproc>>,
);

/// Allocation-complete selected binding for one inbound registered-name monitor.
#[doc(hidden)]
#[must_use = "an unpublished name-monitor binding must commit or roll back"]
pub struct PreparedDistNameMonitorBind {
    registry: SharedInboundDistNameMonitors,
    key: Option<(NodeName, DreamRef)>,
    target: Pid,
    pending: Option<PendingDistNameMonitorBind>,
}

/// Exact selected name-monitor binding preparation failure.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PreparedDistNameMonitorBindFailure {
    /// A destination store rejected capacity.
    Storage,
    /// The connection ref already names an admitted relationship.
    Occupied,
}

impl Drop for PreparedDistNameMonitorBind {
    fn drop(&mut self) {
        let Some(key) = self.key.take() else {
            return;
        };
        let mut registry = self
            .registry
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if registry
            .get(&key)
            .is_some_and(|target| target == &self.target)
        {
            registry.remove(&key);
        }
    }
}

/// Selected port-exit preparation outcome which never consumes its source.
#[doc(hidden)]
#[must_use = "a port-exit reason must publish or retire under containment"]
#[allow(
    clippy::large_enum_variant,
    reason = "the ready variant retains its complete route and signal batch without a later allocation"
)]
pub enum PreparedResidentPortExit {
    /// The stable target, signal entry, and wake are allocation-complete.
    Ready(PreparedResidentPortExitDelivery),
    /// The target is no longer live; the borrowed reason remains at source.
    Missing,
    /// Route or carrier reservation rejected before source cloning.
    Retry,
}

/// Allocation-complete selected port exit and its lexical self-drain duty.
#[doc(hidden)]
#[must_use = "a prepared port exit must commit or retire"]
pub struct PreparedResidentPortExitDelivery {
    delivery: PreparedResidentSignalDelivery,
    drain_self_after_publication: bool,
}

/// Result of one selected port-exit publication.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct PreparedResidentPortExitCommit {
    published: bool,
    drain_self: bool,
}

impl PreparedResidentPortExitCommit {
    /// Whether the exact target producer accepted the signal.
    #[must_use]
    pub fn published(self) -> bool {
        self.published
    }

    /// Whether the lexical caller must drain its own newly published signal
    /// before executing another BEAM instruction.
    #[must_use]
    pub fn must_drain_self(self) -> bool {
        self.published && self.drain_self
    }
}

/// Heap-independent selected exit-trace destination sampled before retry.
#[doc(hidden)]
pub struct SelectedExitTraceRequest {
    destination: SelectedExitTraceDestination,
    timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
}

enum SelectedExitTraceDestination {
    Process(Pid),
    Port(DreamPort),
    Module {
        module: erly_symbols::Atom,
        state: OwnedTerm,
        flags: u32,
    },
}

#[allow(
    clippy::large_enum_variant,
    reason = "the prepared process route and trace timestamp keep their independent qualification"
)]
enum SelectedPreparedExitRoute {
    Process(
        PreparedResidentDeliveryRoute,
        dreamvm_trace::message::TraceTimestampSnapshot,
    ),
    Port(DreamPort, dreamvm_trace::message::TraceTimestampSnapshot),
    Module {
        module: erly_symbols::Atom,
        state: OwnedTerm,
        flags: u32,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    },
}

/// One ordered selected process-exit route with its own detached reason.
#[doc(hidden)]
#[must_use = "a prepared exit trace must publish or retire"]
#[allow(
    clippy::large_enum_variant,
    reason = "the prepared process publication stays allocation-complete while port sources retain their own carrier"
)]
pub enum SelectedPreparedExitTrace {
    Process(PreparedResidentSignalDelivery),
    /// A custom tracer retains its exact state and detached exit reason until
    /// the scheduler admits and invokes its callback outside resident guards.
    Module {
        /// The registered tracer module.
        module: erly_symbols::Atom,
        /// The original immutable tracer state.
        state: OwnedTerm,
        /// The flags captured with this route.
        flags: u32,
        /// The exact exit event and its detached reason.
        parts: crate::inbox::ResidentTracePortParts,
    },
    Port {
        port: DreamPort,
        parts: crate::inbox::ResidentTracePortParts,
    },
}

impl SelectedPreparedExitTrace {
    fn replace_reason(&mut self, reason: OwnedTerm) {
        match self {
            Self::Process(delivery) => {
                debug_assert!(delivery.owns_selected_exit_trace_reason());
                delivery.replace_selected_exit_trace_reason(reason);
            }
            Self::Port {
                parts: crate::inbox::ResidentTracePortParts::Exit { reason: held, .. },
                ..
            }
            | Self::Module {
                parts: crate::inbox::ResidentTracePortParts::Exit { reason: held, .. },
                ..
            } => {
                drop(core::mem::replace(held, reason));
            }
            Self::Port { .. } | Self::Module { .. } => {
                unreachable!("one port exit trace retains an exit event")
            }
        }
    }
}

impl SelectedExitTraceRequest {
    /// Retain one exact process tracer and pre-close timestamp observation.
    #[doc(hidden)]
    pub fn new(tracer: Pid, timestamp: dreamvm_trace::message::TraceTimestampSnapshot) -> Self {
        Self {
            destination: SelectedExitTraceDestination::Process(tracer),
            timestamp,
        }
    }

    /// Retain an exact selected IP tracer port as one ordered exit route.
    #[doc(hidden)]
    pub fn port(
        tracer: DreamPort,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Self {
        Self {
            destination: SelectedExitTraceDestination::Port(tracer),
            timestamp,
        }
    }

    /// Retain one custom tracer state in the same ordered exit fanout.
    /// No callback executes until the scheduler consumes the prepared route.
    #[doc(hidden)]
    pub fn module(
        module: erly_symbols::Atom,
        state: OwnedTerm,
        flags: u32,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Self {
        Self {
            destination: SelectedExitTraceDestination::Module {
                module,
                state,
                flags,
            },
            timestamp,
        }
    }

    fn snapshot_parts(
        &self,
    ) -> (
        SelectedExitTraceDestination,
        dreamvm_trace::message::TraceTimestampSnapshot,
    ) {
        let destination = match &self.destination {
            SelectedExitTraceDestination::Process(pid) => {
                SelectedExitTraceDestination::Process(pid.clone())
            }
            SelectedExitTraceDestination::Port(port) => {
                SelectedExitTraceDestination::Port(port.clone())
            }
            SelectedExitTraceDestination::Module {
                module,
                state,
                flags,
            } => SelectedExitTraceDestination::Module {
                module: module.clone(),
                state: state.clone(),
                flags: *flags,
            },
        };
        (destination, self.timestamp)
    }
}

enum PreparedResidentDeliveryBatch {
    Message(crate::inbox::PreparedResidentMessageBatch),
    Signal(crate::inbox::PreparedResidentSignalBatch),
    SystemTaskReply(crate::inbox::PreparedResidentSystemTaskReplyBatch),
    CallTrace(crate::inbox::PreparedResidentCallTraceBatch),
    SendTrace(crate::inbox::PreparedResidentSendTraceBatch),
    SeqTraceSend(crate::inbox::PreparedResidentSeqTraceSendBatch),
    ExitTrace(crate::inbox::PreparedResidentExitTraceBatch),
    SeqTraceReceive(crate::inbox::PreparedResidentSeqTraceReceiveBatch),
}

impl PreparedResidentDeliveryBatch {
    fn into_owner_local(self) -> crate::PreparedOwnerLocalArrivalBatch {
        let (batch, messages, signals, high_priority_signals, staged_system_task_work) = match self
        {
            Self::Message(prepared) => {
                let monitors = prepared.monitor_prefix_len();
                (
                    prepared
                        .try_into_batch()
                        .unwrap_or_else(|_| panic!("a prepared message retains its exact cohort")),
                    1,
                    monitors,
                    0,
                    0,
                )
            }
            Self::Signal(prepared) => {
                let signals = 1 + prepared.monitor_prefix_len();
                let high_priority = usize::from(prepared.is_high_priority());
                let staged_system_task_work = usize::from(prepared.is_staged_system_task_work());
                (
                    prepared
                        .try_into_batch()
                        .unwrap_or_else(|_| panic!("a prepared signal retains its exact cohort")),
                    0,
                    signals,
                    high_priority,
                    staged_system_task_work,
                )
            }
            Self::SystemTaskReply(prepared) => (
                prepared.try_into_batch().unwrap_or_else(|_| {
                    panic!("one prepared system-task reply retains its exact slot")
                }),
                1,
                0,
                0,
                0,
            ),
            Self::CallTrace(prepared) => (
                prepared
                    .try_into_batch()
                    .unwrap_or_else(|_| panic!("one prepared call trace retains its exact slot")),
                1,
                0,
                0,
                0,
            ),
            Self::SendTrace(prepared) => (
                prepared
                    .try_into_batch()
                    .unwrap_or_else(|_| panic!("one prepared send trace retains its exact slot")),
                1,
                0,
                0,
                0,
            ),
            Self::SeqTraceSend(prepared) => (
                prepared.try_into_batch().unwrap_or_else(|_| {
                    panic!("one prepared sequential send retains its exact slot")
                }),
                1,
                0,
                0,
                0,
            ),
            Self::ExitTrace(prepared) => (
                prepared
                    .try_into_batch()
                    .unwrap_or_else(|_| panic!("one prepared exit trace retains its exact slot")),
                1,
                0,
                0,
                0,
            ),
            Self::SeqTraceReceive(prepared) => (
                prepared.try_into_batch().unwrap_or_else(|_| {
                    panic!("one prepared sequential receive retains its exact slot")
                }),
                1,
                0,
                0,
                0,
            ),
        };
        crate::PreparedOwnerLocalArrivalBatch::from_batch(
            batch,
            messages,
            signals,
            high_priority_signals,
            staged_system_task_work,
        )
    }
}

/// One selected arrival publication with its allocation-complete destination.
#[doc(hidden)]
#[must_use = "a prepared resident delivery must commit or retire"]
pub struct PreparedResidentSignalDelivery {
    route: PreparedResidentDeliveryTarget,
    batch: PreparedResidentDeliveryBatch,
}

/// One signal or source-free message with its local Action storage admitted.
/// Routed deliveries retain their original producer and wake transaction.
#[doc(hidden)]
#[must_use = "a prepared resident delivery must commit or retire"]
pub struct PreparedResidentDeliveryCommit<Local> {
    delivery: PreparedResidentSignalDelivery,
    local: Option<(Local, Option<crate::PreparedOwnerLocalArrivalStorage>)>,
}

impl<Local> PreparedResidentDeliveryCommit<Local> {
    /// Commit the original delivery after its producer has accepted the effect.
    ///
    /// # Errors
    /// Returns an exact postpublication incident for the original caller owner.
    #[doc(hidden)]
    pub fn commit(
        self,
        owner: &mut impl ResidentOwner<PreparedOwnerLocalArrival = Local>,
    ) -> std::thread::Result<bool> {
        let Self { delivery, local } = self;
        let Some((prepared, mut storage)) = local else {
            return commit_prepared_resident_signal_delivery(owner, delivery);
        };
        let PreparedResidentSignalDelivery { route: _, batch } = delivery;
        let batch = batch.into_owner_local();
        match owner.commit_prepared_owner_local_arrival(prepared, batch, &mut storage)? {
            crate::OwnerLocalArrivalCommit::Accepted => Ok(true),
            crate::OwnerLocalArrivalCommit::Rejected(batch) => {
                drop(batch);
                Ok(false)
            }
        }
    }
}

impl PreparedResidentSignalDelivery {
    /// Inspect the original alias and priority purpose of a selected send.
    #[doc(hidden)]
    pub fn selected_send_copy_shape(&self) -> (Option<&DreamRef>, bool) {
        match &self.batch {
            PreparedResidentDeliveryBatch::Message(batch) => {
                (None, batch.selected_send_message().selected_send_priority())
            }
            PreparedResidentDeliveryBatch::Signal(batch) => {
                let (alias, priority) = batch.selected_send_recipe().selected_send_alias_shape();
                (Some(alias), priority)
            }
            _ => unreachable!("selected send retains its original delivery"),
        }
    }
    /// Whether this selected delivery still carries its captured token.
    #[doc(hidden)]
    pub fn selected_send_has_token(&self) -> bool {
        match &self.batch {
            PreparedResidentDeliveryBatch::Message(batch) => {
                batch.selected_send_message().selected_send_has_token()
            }
            PreparedResidentDeliveryBatch::Signal(batch) => {
                batch.selected_send_recipe().selected_send_has_token()
            }
            _ => unreachable!("selected send retains its original delivery"),
        }
    }
    /// Withdraw the exact selected-send sources for bounded preparation.
    #[doc(hidden)]
    pub fn take_selected_send_roles(&mut self) -> Vec<dreamvm_term::OwnedTerm> {
        match &mut self.batch {
            PreparedResidentDeliveryBatch::Message(batch) => {
                batch.selected_send_message_mut().take_selected_send_roles()
            }
            PreparedResidentDeliveryBatch::Signal(batch) => {
                batch.selected_send_recipe_mut().take_selected_send_roles()
            }
            _ => unreachable!("selected send retains its original delivery"),
        }
    }

    /// Restore the original or prepared roles before publication.
    #[doc(hidden)]
    pub fn restore_selected_send_roles(&mut self, roles: Vec<dreamvm_term::OwnedTerm>) {
        match &mut self.batch {
            PreparedResidentDeliveryBatch::Message(batch) => batch
                .selected_send_message_mut()
                .restore_selected_send_roles(roles),
            PreparedResidentDeliveryBatch::Signal(batch) => batch
                .selected_send_recipe_mut()
                .restore_selected_send_roles(roles),
            _ => unreachable!("selected send retains its original delivery"),
        }
    }

    /// Reset a stale token after its label enters postlease retirement.
    #[doc(hidden)]
    pub fn reset_selected_send_token(&mut self) {
        match &mut self.batch {
            PreparedResidentDeliveryBatch::Message(batch) => batch
                .selected_send_message_mut()
                .reset_selected_send_token(),
            PreparedResidentDeliveryBatch::Signal(batch) => {
                batch.selected_send_recipe_mut().reset_selected_send_token()
            }
            _ => unreachable!("selected send retains its original delivery"),
        }
    }
    /// Whether this delivery carries a signal rather than a message.
    #[doc(hidden)]
    pub fn is_signal_delivery(&self) -> bool {
        matches!(self.batch, PreparedResidentDeliveryBatch::Signal(_))
    }

    /// Reserve one ordered MONITOR prefix before this delivery's actual effect.
    /// Refusal preserves the original delivery and leaves publication unchanged.
    #[doc(hidden)]
    #[allow(clippy::result_unit_err)]
    pub fn prepend_process_monitor(
        &mut self,
        reference: DreamRef,
        observer: Pid,
        name: Option<AtomIndex>,
    ) -> Result<(), ()> {
        let signal = Signal::Monitor {
            ref_id: reference,
            by: observer,
            registered_name: name,
        };
        match &mut self.batch {
            PreparedResidentDeliveryBatch::Message(batch) => batch.prepend_monitor(signal),
            PreparedResidentDeliveryBatch::Signal(batch) => batch.prepend_monitor(signal),
            _ => unreachable!("only an ordered message or process signal carries MONITOR"),
        }
        .map_err(|_| ())
    }

    /// Prepend the noproc result of a pending monitor whose target is absent.
    #[doc(hidden)]
    #[allow(clippy::result_unit_err)]
    pub fn prepend_process_monitor_down(
        &mut self,
        reference: DreamRef,
        object: crate::MonitorObject,
    ) -> Result<(), ()> {
        let mut roots = OwnedTermCohort::reserve_exact_storage(1).map_err(|_| ())?;
        roots.push(OwnedTerm::portable_atom(Atom::known("noproc")));
        let roots = OwnedTermCohort::from_preallocated(roots).map_err(|_| ())?;
        let recipe = crate::ResidentSignalPublicationRecipe::down(reference, object, roots)
            .expect("one pending monitor owns one noproc reason");
        let prefix = crate::inbox::PreparedResidentSignalBatch::try_recipe(recipe)
            .map_err(|_| ())?
            .into_uncommitted_entry()
            .expect("a prepared monitor DOWN has one entry");
        match &mut self.batch {
            PreparedResidentDeliveryBatch::Message(batch) => batch.prepend_monitor_down(prefix),
            PreparedResidentDeliveryBatch::Signal(batch) => batch.prepend_monitor_down(prefix),
            _ => unreachable!("only an ordered process effect carries a monitor result"),
        }
        .map_err(|_| ())
    }

    /// Return a refused delivery to its original one-effect shape.
    #[doc(hidden)]
    pub fn remove_process_monitor_prefix(&mut self) {
        match &mut self.batch {
            PreparedResidentDeliveryBatch::Message(batch) => batch.remove_monitor_prefix(),
            PreparedResidentDeliveryBatch::Signal(batch) => batch.remove_monitor_prefix(),
            _ => unreachable!("only a message or process signal carries MONITOR"),
        }
    }

    /// Admit fresh owner-local message claim storage before publishing an
    /// effect. Routed deliveries and other batch kinds keep their existing
    /// admission path.
    #[doc(hidden)]
    #[allow(clippy::result_unit_err)]
    pub fn prepare_owner_local_message_storage(&mut self) -> Result<(), ()> {
        if !matches!(&self.route, PreparedResidentDeliveryTarget::OwnerLocal(_)) {
            return Ok(());
        }
        let PreparedResidentDeliveryBatch::Message(message) = &mut self.batch else {
            return Ok(());
        };
        message.prepare_owner_local_storage()
    }

    /// Admit owner-local action and storage before a source-free native effect.
    /// A vanished recipient returns `None` without publication. Routed targets
    /// retain their existing allocation-complete preparation unchanged.
    ///
    /// # Errors
    /// Refuses capacity before the source effect can run.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "the native producer maps pre-effect storage refusal to its original terminal"
    )]
    pub fn prepare_source_free_message_commit<O: ResidentOwner>(
        mut self,
        owner: &mut O,
    ) -> Result<Option<PreparedResidentDeliveryCommit<O::PreparedOwnerLocalArrival>>, ()> {
        assert!(
            matches!(self.batch, PreparedResidentDeliveryBatch::Message(_)),
            "source-free preadmission owns one message"
        );
        let local = if let PreparedResidentDeliveryTarget::OwnerLocal(target) = &self.route {
            let storage = match &mut self.batch {
                PreparedResidentDeliveryBatch::Message(message) => {
                    message.take_owner_local_storage()
                }
                _ => unreachable!("source-free preadmission owns one message"),
            };
            let storage = match storage {
                Some(storage) => storage,
                None => crate::PreparedOwnerLocalArrivalStorage::try_new().map_err(|_| ())?,
            };
            let Some(prepared) = owner.prepare_owner_local_arrival(target)? else {
                return Ok(None);
            };
            Some((prepared, Some(storage)))
        } else {
            None
        };
        Ok(Some(PreparedResidentDeliveryCommit {
            delivery: self,
            local,
        }))
    }
    /// Admit local Action storage before publishing a retained signal.
    /// Refusal leaves the producer's original semantic source unchanged.
    #[doc(hidden)]
    #[allow(clippy::result_unit_err)]
    pub fn prepare_signal_commit<O: ResidentOwner>(
        self,
        owner: &mut O,
    ) -> Result<Option<PreparedResidentDeliveryCommit<O::PreparedOwnerLocalArrival>>, ()> {
        assert!(matches!(
            self.batch,
            PreparedResidentDeliveryBatch::Signal(_)
        ));
        let local = if let PreparedResidentDeliveryTarget::OwnerLocal(target) = &self.route {
            let storage = crate::PreparedOwnerLocalArrivalStorage::try_new().map_err(|_| ())?;
            let Some(prepared) = owner.prepare_owner_local_arrival(target)? else {
                return Ok(None);
            };
            Some((prepared, Some(storage)))
        } else {
            None
        };
        Ok(Some(PreparedResidentDeliveryCommit {
            delivery: self,
            local,
        }))
    }

    /// Borrow the exact PID of this original admitted delivery target.
    #[doc(hidden)]
    #[must_use]
    pub fn destination_pid(&self) -> &Pid {
        match &self.route {
            PreparedResidentDeliveryTarget::OwnerLocal(pid) => pid,
            PreparedResidentDeliveryTarget::Routed(target) => match &target.wake {
                SelectedOwnerExitWake::Local { route, .. }
                | SelectedOwnerExitWake::Routed { route, .. } => route.key().pid(),
            },
        }
    }

    /// Complete the default tracer clock without replacing its admitted route.
    #[doc(hidden)]
    pub fn select_call_trace_timestamp(
        &mut self,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) {
        let PreparedResidentDeliveryBatch::CallTrace(batch) = &mut self.batch else {
            unreachable!("clock completion belongs to the original call trace batch");
        };
        batch.select_timestamp(timestamp);
    }

    /// Select the live result on one prepared liveness reply.
    #[doc(hidden)]
    pub fn mark_process_liveness_alive(&mut self) {
        let PreparedResidentDeliveryBatch::Signal(batch) = &mut self.batch else {
            unreachable!("a prepared liveness reply retains one identity signal")
        };
        batch.mark_process_liveness_alive();
    }

    /// Select scalar native metadata before publishing its exact caller reply.
    #[doc(hidden)]
    pub fn select_native_info_snapshot(&mut self, value: Option<crate::NativeResidentSnapshot>) {
        let PreparedResidentDeliveryBatch::Signal(batch) = &mut self.batch else {
            unreachable!("a native diagnostic reply retains one identity signal")
        };
        batch.select_native_info_snapshot(value);
    }

    /// Select the owner result of an admitted suspension reply.
    #[doc(hidden)]
    pub fn select_process_suspension_result(
        &mut self,
        result: dreamvm_resources::ProcessSuspensionResult,
    ) {
        let PreparedResidentDeliveryBatch::Signal(batch) = &mut self.batch else {
            unreachable!("a suspension reply retains one identity signal")
        };
        batch.select_process_suspension_result(result);
    }

    /// Select the scalar status of the already admitted asynchronous tag reply.
    #[doc(hidden)]
    pub fn select_suspension_tag_status(&mut self, status: erly_symbols::Atom) {
        let PreparedResidentDeliveryBatch::SystemTaskReply(batch) = &mut self.batch else {
            unreachable!("a prepared suspension tag retains one canonical caller reply")
        };
        batch.select_suspension_status(status);
    }

    /// Attach the original flag/value cohort after request allocation completes.
    #[doc(hidden)]
    pub fn retain_process_flag_inputs(
        &mut self,
        source: std::sync::Arc<dreamvm_term::OwnedTermCohort>,
    ) {
        match &mut self.batch {
            PreparedResidentDeliveryBatch::Signal(batch) => {
                batch.retain_process_flag_inputs(source)
            }
            PreparedResidentDeliveryBatch::SystemTaskReply(batch) => {
                batch.retain_process_flag_inputs(source)
            }
            _ => unreachable!("original flag inputs follow their request and reply"),
        }
    }

    /// Select the previous save-calls depth in the preadmitted caller reply.
    #[doc(hidden)]
    pub fn select_process_flag_previous(&mut self, previous: usize) {
        let PreparedResidentDeliveryBatch::SystemTaskReply(batch) = &mut self.batch else {
            unreachable!("a process flag reply retains one destination build")
        };
        batch.select_process_flag_previous(previous);
    }

    /// Refuse one debugger query through its original prepared reply.
    #[doc(hidden)]
    pub fn select_debugger_context_unavailable(&mut self) {
        let PreparedResidentDeliveryBatch::Signal(batch) = &mut self.batch else {
            unreachable!("a debugger refusal retains one signal batch")
        };
        batch.select_debugger_context_unavailable();
    }

    /// Select immutable trace state before the reply enters caller ingress.
    #[doc(hidden)]
    pub fn select_trace_info_result(
        &mut self,
        snapshot: Result<
            dreamvm_resources::ResidentTraceInfoSnapshot,
            dreamvm_resources::ResidentTraceInfoFailure,
        >,
    ) {
        let PreparedResidentDeliveryBatch::Signal(batch) = &mut self.batch else {
            unreachable!("an introspection reply retains one signal batch")
        };
        batch.select_trace_info_result(snapshot);
    }

    /// Whether this request returns through the caller's real BEAM receive.
    #[doc(hidden)]
    pub fn is_process_info_message(&self) -> bool {
        matches!(&self.batch, PreparedResidentDeliveryBatch::SystemTaskReply(batch) if batch.is_process_info())
    }

    /// Select the same-backing ordinary reply after detached promotion.
    #[doc(hidden)]
    pub fn select_process_info_message(&mut self, result: OwnedTerm) {
        let PreparedResidentDeliveryBatch::SystemTaskReply(batch) = &mut self.batch else {
            unreachable!("the canonical query retains its ordinary reply")
        };
        batch.select_process_info_result(result);
    }

    /// Select one served introspection result immediately before publication.
    #[doc(hidden)]
    pub fn select_introspect_result(&mut self, result: dreamvm_term::DetachedTerm) {
        let PreparedResidentDeliveryBatch::Signal(batch) = &mut self.batch else {
            unreachable!("a prepared introspection reply retains one identity signal")
        };
        batch.select_introspect_result(result);
    }

    fn owns_selected_exit_trace_reason(&self) -> bool {
        matches!(
            &self.batch,
            PreparedResidentDeliveryBatch::ExitTrace(batch)
                if batch.owns_selected_owner_exit_reason()
        )
    }

    fn replace_selected_exit_trace_reason(&mut self, reason: OwnedTerm) {
        let PreparedResidentDeliveryBatch::ExitTrace(batch) = &mut self.batch else {
            unreachable!("one selected exit-trace delivery retains its recipe")
        };
        batch.replace_selected_owner_exit_reason(reason);
    }
}

impl std::fmt::Debug for PreparedResidentSignalDelivery {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PreparedResidentSignalDelivery")
            .finish_non_exhaustive()
    }
}

/// Failure to seal one destination-neutral system-task reply batch.
#[doc(hidden)]
pub struct PreparedResidentSystemTaskReplyFailure(
    crate::inbox::ResidentSystemTaskReplyRecipeFailure,
);

impl PreparedResidentSystemTaskReplyFailure {
    /// Recover the exact request identifier.
    #[doc(hidden)]
    pub fn into_request_id(self) -> OwnedTerm {
        self.0.into_request_id()
    }
}

/// Failure to seal one destination-neutral selected call-trace batch.
#[doc(hidden)]
pub struct PreparedResidentCallTraceFailure(crate::inbox::ResidentCallTraceRecipeFailure);

impl PreparedResidentCallTraceFailure {
    /// Recover the exact unconsumed event recipe.
    #[doc(hidden)]
    pub fn into_recipe(self) -> crate::ResidentCallTraceRecipe {
        self.0.into_recipe()
    }
}

/// Failure to seal one destination-neutral selected send-trace batch.
#[doc(hidden)]
pub struct PreparedResidentSendTraceFailure(crate::inbox::ResidentSendTraceRecipeFailure);

impl PreparedResidentSendTraceFailure {
    /// Recover the exact unconsumed event recipe.
    #[doc(hidden)]
    pub fn into_recipe(self) -> crate::ResidentSendTraceRecipe {
        self.0.into_recipe()
    }
}

/// Failure to seal one destination-neutral selected seq SEND batch.
#[doc(hidden)]
pub struct PreparedResidentSeqTraceSendFailure(crate::inbox::ResidentSeqTraceSendRecipeFailure);

impl PreparedResidentSeqTraceSendFailure {
    /// Recover the exact unconsumed event recipe.
    #[doc(hidden)]
    pub fn into_recipe(self) -> crate::ResidentSeqTraceSendRecipe {
        self.0.into_recipe()
    }
}

/// Failure to seal one destination-neutral selected exit-trace batch.
#[doc(hidden)]
pub struct PreparedResidentExitTraceFailure(crate::inbox::ResidentExitTraceRecipeFailure);

impl PreparedResidentExitTraceFailure {
    /// Recover the exact unconsumed trace reason.
    #[doc(hidden)]
    pub fn into_reason(self) -> OwnedTerm {
        self.0.into_reason()
    }
}

/// Failure to seal one destination-neutral receive-trace batch.
#[doc(hidden)]
pub struct PreparedResidentSeqTraceReceiveFailure(
    crate::inbox::ResidentSeqTraceReceiveRecipeFailure,
);

impl PreparedResidentSeqTraceReceiveFailure {
    /// Recover the exact unconsumed event recipe.
    #[doc(hidden)]
    pub fn into_recipe(self) -> crate::ResidentSeqTraceReceiveRecipe {
        self.0.into_recipe()
    }
}

/// Scoped commit of one original admitted local arrival batch.
#[doc(hidden)]
pub struct SameOwnerMessageArrivalCommitLoan<'a> {
    producer: &'a Arc<crate::ArrivalIngress>,
    message: &'a mut Option<crate::inbox::PreparedResidentMessageBatch>,
    claim: &'a mut Option<crate::inbox::ArrivalWakeClaim>,
}

impl SameOwnerMessageArrivalCommitLoan<'_> {
    /// Admit and publish after graph staging completes. The callback must be
    /// allocation-free and cannot unwind after installing receiver roots.
    pub fn commit_with(
        self,
        message: crate::inbox::PreparedResidentMessageBatch,
        publish: impl FnOnce() -> bool,
    ) -> bool {
        let commit = match self
            .producer
            .begin_prepared_resident_message_commit_recover(message)
        {
            Ok(commit) => commit,
            Err(message) => {
                *self.message = Some(message);
                return false;
            }
        };
        if !publish() {
            *self.message = Some(commit.into_uncommitted_message());
            return false;
        }
        *self.claim = commit.commit();
        true
    }
}

impl PreparedResidentDeliveryRoute {
    /// Lend a quiet local route through direct Inbox publication.
    /// Routed arrivals retain their producer lock until the callback returns,
    /// so no concurrent arrival can precede the direct publication. The
    /// callback must also qualify the stopped receiver's own empty frontier.
    #[doc(hidden)]
    pub fn with_quiet_owner_local_message_copy<O: ResidentOwner, R>(
        &self,
        owner: &mut O,
        publish: impl FnOnce(&mut O, Pid, O::PreparedOwnerLocalArrival) -> R,
    ) -> Option<R> {
        let (target, ingress) = match &self.0 {
            PreparedResidentDeliveryTarget::OwnerLocal(target) => (target, None),
            PreparedResidentDeliveryTarget::Routed(SelectedOwnerExitPublicationRoute {
                producer,
                wake: SelectedOwnerExitWake::Local { route, .. },
            }) => (route.key().pid(), Some(producer)),
            _ => return None,
        };
        let attempt = || {
            let action = owner.prepare_owner_local_arrival(target).ok()??;
            Some(publish(owner, target.clone(), action))
        };
        match ingress {
            Some(ingress) => ingress.with_quiet_owner_local_arrival(attempt).flatten(),
            None => attempt(),
        }
    }

    /// Observe the exact original destination of a local routed arrival.
    #[doc(hidden)]
    pub fn same_owner_arrival_pid(&self) -> Option<&Pid> {
        match &self.0 {
            PreparedResidentDeliveryTarget::Routed(SelectedOwnerExitPublicationRoute {
                wake: SelectedOwnerExitWake::Local { route, .. },
                ..
            }) => Some(route.key().pid()),
            _ => None,
        }
    }

    /// Lend the original local ingress admission while a stopped peer is borrowed.
    /// The callback commits the queue only after installing receiver-owned roots.
    /// Wake qualification follows restoration of that original peer body.
    /// # Errors
    /// Refusal preserves the original route and message batch.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal retains original route and batch"
    )]
    pub fn with_same_owner_message_arrival<O: ResidentOwner>(
        self,
        owner: &mut O,
        visit: impl FnOnce(&mut O, &Pid, SameOwnerMessageArrivalCommitLoan<'_>) -> bool,
    ) -> std::thread::Result<Result<bool, (Self, Option<crate::inbox::PreparedResidentMessageBatch>)>>
    {
        let PreparedResidentDeliveryTarget::Routed(SelectedOwnerExitPublicationRoute {
            producer,
            wake:
                SelectedOwnerExitWake::Local {
                    route,
                    action,
                    storage,
                },
        }) = self.0
        else {
            return Ok(Err((self, None)));
        };
        let recover = |route, action, storage, message| {
            (
                Self(PreparedResidentDeliveryTarget::Routed(
                    SelectedOwnerExitPublicationRoute {
                        producer: Arc::clone(&producer),
                        wake: SelectedOwnerExitWake::Local {
                            route,
                            action,
                            storage,
                        },
                    },
                )),
                message,
            )
        };
        let mut message = None;
        let mut claim = None;
        let accepted = visit(
            owner,
            route.key().pid(),
            SameOwnerMessageArrivalCommitLoan {
                producer: &producer,
                message: &mut message,
                claim: &mut claim,
            },
        );
        if !accepted {
            return Ok(Err(recover(route, action, storage, message.take())));
        }
        assert!(
            message.is_none(),
            "accepted copy commits its original arrival"
        );
        qualify_selected_local_arrival(owner, route, action, storage, claim)?;
        Ok(Ok(true))
    }

    /// Bind one root-free untrappable hard-purge kill to this stable route.
    ///
    /// The route is recovered unchanged if the signal batch reservation fails,
    /// so a caller can prepare a complete victim batch before publishing any
    /// exit.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "failure retains the exact stable route or immutable source recipe for retry and retirement"
    )]
    pub fn prepare_hard_purge_kill(
        self,
        from: Pid,
    ) -> Result<PreparedResidentSignalDelivery, PreparedResidentDeliveryRoute> {
        let recipe = crate::ResidentSignalPublicationRecipe::kill_exit(
            from, None, None, false, false, false,
        )
        .expect("a scalar hard-purge kill has no resident root roles");
        self.prepare_signal_recipe_recover(recipe)
            .map_err(|(route, _recipe)| route)
    }

    /// Prepare one allocation-complete identity signal along this route.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal returns the original route"
    )]
    pub fn prepare_identity(
        self,
        signal: crate::Signal,
    ) -> Result<PreparedResidentSignalDelivery, PreparedResidentDeliveryRoute> {
        let batch = match crate::inbox::PreparedResidentSignalBatch::try_identity(signal) {
            Ok(batch) => batch,
            Err(_) => return Err(self),
        };
        Ok(PreparedResidentSignalDelivery {
            route: self.0,
            batch: PreparedResidentDeliveryBatch::Signal(batch),
        })
    }

    /// Prepare one identity signal along this route, mapping refusal to unit.
    #[doc(hidden)]
    #[allow(clippy::result_unit_err)]
    pub fn prepare_identity_unit(
        self,
        signal: crate::Signal,
    ) -> Result<PreparedResidentSignalDelivery, ()> {
        self.prepare_identity(signal).map_err(|_| ())
    }

    /// Prepare one identity signal along this route, recovering the payload on refusal.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal returns the original payload and route"
    )]
    pub fn prepare_identity_recover<T>(
        self,
        signal: crate::Signal,
        recover: impl FnOnce(crate::Signal) -> T,
    ) -> Result<PreparedResidentSignalDelivery, (PreparedResidentDeliveryRoute, T)> {
        let batch = match crate::inbox::PreparedResidentSignalBatch::try_identity_recover(signal) {
            Ok(batch) => batch,
            Err((_, signal)) => return Err((self, recover(signal))),
        };
        Ok(PreparedResidentSignalDelivery {
            route: self.0,
            batch: PreparedResidentDeliveryBatch::Signal(batch),
        })
    }

    /// Bind the original source-free primitive connect effect without losing it
    /// when signal carrier admission refuses.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal returns the original grant and route"
    )]
    pub fn prepare_primitive_port_connect_grant(
        self,
        grant: dreamvm_resources::inet_control::SelectedPrimitivePortConnectGrant,
    ) -> Result<
        PreparedResidentSignalDelivery,
        (
            PreparedResidentDeliveryRoute,
            dreamvm_resources::inet_control::SelectedPrimitivePortConnectGrant,
        ),
    > {
        self.prepare_identity_recover(
            crate::Signal::PrimitivePortConnectGrant { grant },
            |signal| match signal {
                crate::Signal::PrimitivePortConnectGrant { grant } => grant,
                _ => unreachable!("inet grant recovery preserves its exact signal"),
            },
        )
    }

    /// Bind one selected classic-inet owner grant without losing its passive
    /// provider source when signal-carrier allocation refuses admission.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "failure retains the exact stable route or immutable source recipe for retry and retirement"
    )]
    pub fn prepare_inet_control_owner_grant(
        self,
        grant: dreamvm_resources::inet_control::SelectedInetControlGrant,
    ) -> Result<
        PreparedResidentSignalDelivery,
        (
            PreparedResidentDeliveryRoute,
            dreamvm_resources::inet_control::SelectedInetControlGrant,
        ),
    > {
        self.prepare_identity_recover(crate::Signal::InetControlOwnerGrant { grant }, |signal| {
            match signal {
                crate::Signal::InetControlOwnerGrant { grant } => grant,
                _ => unreachable!("inet grant recovery preserves its exact signal"),
            }
        })
    }

    /// Bind one allocation-complete inbound distribution link signal.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "failure retains the exact stable route or immutable source recipe for retry and retirement"
    )]
    pub fn prepare_dist_link(
        self,
        from: Pid,
    ) -> Result<PreparedResidentSignalDelivery, PreparedResidentDeliveryRoute> {
        self.prepare_identity(crate::Signal::link(from))
    }

    /// Bind one allocation-complete link with its canonical session snapshot.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "failure retains the exact stable route or immutable source recipe for retry and retirement"
    )]
    pub fn prepare_selected_traced_link(
        self,
        from: Pid,
        inheritance: dreamvm_trace::registry::SelectedLinkTraceInheritance,
    ) -> Result<PreparedResidentSignalDelivery, PreparedResidentDeliveryRoute> {
        self.prepare_identity(crate::Signal::link_with_trace(from, inheritance))
    }

    /// Bind one allocation-complete inbound distribution unlink signal.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "failure retains the exact stable route or immutable source recipe for retry and retirement"
    )]
    pub fn prepare_dist_unlink(
        self,
        from: Pid,
        id: u64,
    ) -> Result<PreparedResidentSignalDelivery, PreparedResidentDeliveryRoute> {
        self.prepare_identity(crate::Signal::Unlink { from, id })
    }

    /// Bind one allocation-complete inbound distribution unlink acknowledgement.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "failure retains the exact stable route or immutable source recipe for retry and retirement"
    )]
    pub fn prepare_dist_unlink_ack(
        self,
        from: Pid,
        id: u64,
    ) -> Result<PreparedResidentSignalDelivery, PreparedResidentDeliveryRoute> {
        self.prepare_identity(crate::Signal::UnlinkAck { from, id })
    }

    /// Bind one allocation-complete inbound distribution group-leader signal.
    ///
    /// The route and its boxed identity signal are both prepared before the
    /// caller removes the durable distribution front. No process heap root is
    /// involved because both identities are canonical pids.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "failure retains the exact stable route or immutable source recipe for retry and retirement"
    )]
    pub fn prepare_dist_group_leader(
        self,
        new_leader: Pid,
    ) -> Result<PreparedResidentSignalDelivery, PreparedResidentDeliveryRoute> {
        self.prepare_identity(crate::Signal::SetGroupLeader { new_leader })
    }

    /// Bind one source-conserving resident user message to this stable route.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "failure retains the exact stable route or immutable source recipe for retry and retirement"
    )]
    pub fn prepare_user_message(
        self,
        message: crate::ResidentStagedMessage,
    ) -> Result<PreparedResidentSignalDelivery, crate::ResidentStagedMessage> {
        let batch = crate::inbox::PreparedResidentMessageBatch::try_new(message)?;
        Ok(PreparedResidentSignalDelivery {
            route: self.0,
            batch: PreparedResidentDeliveryBatch::Message(batch),
        })
    }

    /// Bind one local user message while retaining the exact route on retry.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "failure retains the exact stable route or immutable source recipe for retry and retirement"
    )]
    pub fn prepare_user_message_recover(
        self,
        message: crate::ResidentStagedMessage,
    ) -> Result<
        PreparedResidentSignalDelivery,
        (PreparedResidentDeliveryRoute, crate::ResidentStagedMessage),
    > {
        let batch = match crate::inbox::PreparedResidentMessageBatch::try_new(message) {
            Ok(batch) => batch,
            Err(message) => return Err((self, message)),
        };
        Ok(PreparedResidentSignalDelivery {
            route: self.0,
            batch: PreparedResidentDeliveryBatch::Message(batch),
        })
    }

    /// Bind one destination-neutral resident signal recipe to this route.
    ///
    /// The selected send terminal uses this only for process-alias delivery.
    /// The alias identity remains in the signal until receiver-side
    /// revalidation, matching OTP's arrival-ordered alias conversion.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "failure retains the exact stable route or immutable source recipe for retry and retirement"
    )]
    pub fn prepare_signal_recipe(
        self,
        recipe: crate::ResidentSignalPublicationRecipe,
    ) -> Result<PreparedResidentSignalDelivery, crate::ResidentSignalPublicationRecipe> {
        let batch = crate::inbox::PreparedResidentSignalBatch::try_recipe_recover(recipe)?;
        Ok(PreparedResidentSignalDelivery {
            route: self.0,
            batch: PreparedResidentDeliveryBatch::Signal(batch),
        })
    }

    /// Bind one resident signal while retaining the exact route on retry.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "failure retains the exact stable route or immutable source recipe for retry and retirement"
    )]
    pub fn prepare_signal_recipe_recover(
        self,
        recipe: crate::ResidentSignalPublicationRecipe,
    ) -> Result<
        PreparedResidentSignalDelivery,
        (
            PreparedResidentDeliveryRoute,
            crate::ResidentSignalPublicationRecipe,
        ),
    > {
        let batch = match crate::inbox::PreparedResidentSignalBatch::try_recipe_recover(recipe) {
            Ok(batch) => batch,
            Err(recipe) => return Err((self, recipe)),
        };
        Ok(PreparedResidentSignalDelivery {
            route: self.0,
            batch: PreparedResidentDeliveryBatch::Signal(batch),
        })
    }

    /// Bind one allocation-complete process-monitor establishment signal.
    ///
    /// The caller prepares this route before the sender's monitor origin or
    /// message becomes visible. Publication is therefore allocation-free and
    /// the exact target route remains stable across the common send cutoff.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "the caller maps opaque preparation refusal to its selected operation terminal"
    )]
    pub fn prepare_process_monitor(
        self,
        ref_id: dreamvm_term::Ref,
        by: dreamvm_term::Pid,
    ) -> Result<PreparedResidentSignalDelivery, ()> {
        self.prepare_process_monitor_with_name(ref_id, by, None)
    }

    /// Bind one allocation-complete process-monitor establishment signal while
    /// preserving the registered name used by the originating monitor.
    ///
    /// Cross-scheduler monitor delivery must retain that name so a later DOWN
    /// reports `{Name, Node}` rather than the resolved pid. The optional name
    /// is identity-only and adds no resident root role.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "the caller maps opaque preparation refusal to its selected operation terminal"
    )]
    pub fn prepare_process_monitor_with_name(
        self,
        ref_id: dreamvm_term::Ref,
        by: dreamvm_term::Pid,
        registered_name: Option<dreamvm_term::AtomIndex>,
    ) -> Result<PreparedResidentSignalDelivery, ()> {
        self.prepare_identity_unit(crate::Signal::Monitor {
            ref_id,
            by,
            registered_name,
        })
    }

    /// Bind one allocation-complete process-monitor teardown signal.
    ///
    /// Gen-call retains this batch beside its wait so timeout, reply, DOWN,
    /// and send-abort cleanup never allocate or perform a second target read.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "the caller maps opaque preparation refusal to its selected operation terminal"
    )]
    pub fn prepare_process_demonitor(
        self,
        ref_id: dreamvm_term::Ref,
    ) -> Result<PreparedResidentSignalDelivery, ()> {
        self.prepare_identity_unit(crate::Signal::Demonitor { ref_id })
    }

    /// Bind one default-undefined native snapshot to the stable caller route.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "the caller maps opaque preparation refusal to its selected operation terminal"
    )]
    pub fn prepare_native_info_reply(
        self,
        fence: crate::process_bif::SelectedNativeInfoReplyFence,
    ) -> Result<PreparedResidentSignalDelivery, ()> {
        self.prepare_identity_unit(crate::Signal::NativeInfoReply { fence })
    }

    /// Admit one source-free native diagnostic request at the target owner.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "the caller maps opaque preparation refusal to its selected operation terminal"
    )]
    pub fn prepare_native_info_request(
        self,
        reply: PreparedResidentSignalDelivery,
    ) -> Result<PreparedResidentSignalDelivery, ()> {
        self.prepare_identity_unit(crate::Signal::NativeInfoRequest { reply })
    }

    /// Bind one default-false liveness reply to this stable caller route.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "the caller maps opaque preparation refusal to its selected operation terminal"
    )]
    pub fn prepare_process_liveness_reply(
        self,
        ack: dreamvm_resources::ProcessLivenessAck,
    ) -> Result<PreparedResidentSignalDelivery, ()> {
        self.prepare_identity_unit(crate::Signal::ProcessLivenessReply {
            fence: ack.into_reply_fence(),
        })
    }

    /// Admit one default-dead control reply into the caller's ordered ingress.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "the caller maps opaque preparation refusal to its selected operation terminal"
    )]
    pub fn prepare_process_suspension_reply(
        self,
        target: Pid,
        control: crate::signal_queue::ProcessSuspensionControl,
        ack: dreamvm_resources::ProcessSuspensionAck,
    ) -> Result<PreparedResidentSignalDelivery, ()> {
        let mut fence = ack.into_reply_fence();
        fence.select(
            if matches!(
                control,
                crate::signal_queue::ProcessSuspensionControl::Suspend {
                    increment: false,
                    asynchronous: true
                }
            ) {
                dreamvm_resources::ProcessSuspensionResult::DeadUnlessSuspending
            } else {
                dreamvm_resources::ProcessSuspensionResult::Badarg
            },
        );
        self.prepare_identity_unit(crate::Signal::ProcessSuspensionReply {
            target,
            control,
            fence,
        })
    }

    /// Bind one detached timer arm to this exact recipient ingress.
    #[doc(hidden)]
    #[allow(clippy::result_unit_err)]
    pub fn prepare_recipient_timer_arm(
        self,
        deadline: u64,
        payload: OwnedTerm,
        kind: dreamvm_timer::DeliveryKind,
        ack: dreamvm_resources::SelectedTimerArmAck,
    ) -> Result<PreparedResidentSignalDelivery, ()> {
        self.prepare_identity_unit(crate::Signal::RecipientTimerArm {
            deadline,
            payload,
            kind,
            ack,
        })
    }

    /// Admit one exact target-owned suspension request and its caller replies.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "the caller maps opaque preparation refusal to its selected operation terminal"
    )]
    pub fn prepare_process_suspension_request(
        self,
        requester: Pid,
        control: crate::signal_queue::ProcessSuspensionControl,
        reply: PreparedResidentSignalDelivery,
        tag_reply: Option<PreparedResidentSignalDelivery>,
    ) -> Result<PreparedResidentSignalDelivery, ()> {
        self.prepare_identity_unit(crate::Signal::ProcessSuspensionRequest {
            requester,
            control,
            reply,
            tag_reply,
        })
    }

    /// Admit a rootless sequential-token reset and its ordered caller reply.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "the caller maps opaque preparation refusal to its selected operation terminal"
    )]
    pub fn prepare_reset_seq_trace_request(
        self,
        reply: PreparedResidentSignalDelivery,
    ) -> Result<PreparedResidentSignalDelivery, ()> {
        self.prepare_identity_unit(crate::Signal::ResetSeqTrace { reply })
    }

    /// Bind one ordered liveness request to this stable target route.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "the caller maps opaque preparation refusal to its selected operation terminal"
    )]
    pub fn prepare_process_liveness_request(
        self,
        reply: PreparedResidentSignalDelivery,
    ) -> Result<PreparedResidentSignalDelivery, ()> {
        self.prepare_identity_unit(crate::Signal::ProcessBooleanQuery {
            query: crate::signal_queue::ProcessBooleanQuery::Alive,
            reply,
        })
    }

    /// Bind a group-leader mutation to its preadmitted ordered caller reply.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "the caller maps opaque preparation refusal to its selected operation terminal"
    )]
    pub fn prepare_group_leader_request(
        self,
        new_leader: Pid,
        reply: PreparedResidentSignalDelivery,
    ) -> Result<PreparedResidentSignalDelivery, ()> {
        self.prepare_identity_unit(crate::Signal::GroupLeaderRequest { new_leader, reply })
    }

    /// Bind a scalar owner query to its stable ordered reply route.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "the caller maps opaque preparation refusal to its selected operation terminal"
    )]
    pub fn prepare_process_boolean_query(
        self,
        query: crate::ProcessBooleanQuery,
        reply: PreparedResidentSignalDelivery,
    ) -> Result<PreparedResidentSignalDelivery, ()> {
        self.prepare_identity_unit(crate::Signal::ProcessBooleanQuery { query, reply })
    }

    /// Bind one save-calls mutation to its preadmitted ordered reply.
    #[doc(hidden)]
    #[allow(clippy::result_unit_err)]
    pub fn prepare_process_flag_request(
        self,
        save_calls: Option<usize>,
        reply: PreparedResidentSignalDelivery,
    ) -> Result<PreparedResidentSignalDelivery, ()> {
        self.prepare_identity_unit(crate::Signal::ProcessFlagRequest { save_calls, reply })
    }

    /// Bind one VM-private canonical system task to this stable target route.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "the caller maps opaque preparation refusal to its selected operation terminal"
    )]
    pub fn prepare_internal_system_task_request(
        self,
        kind: crate::SystemTaskKind,
        reply: PreparedResidentSignalDelivery,
    ) -> Result<PreparedResidentSignalDelivery, ()> {
        self.prepare_identity_unit(crate::Signal::InternalSystemTask { kind, reply })
    }

    /// Prepare one retired literal source for this exact target generation.
    ///
    /// # Errors
    ///
    /// Returns the exact source, family, and receipt when signal storage is refused.
    #[doc(hidden)]
    pub fn prepare_literal_area_release_request(
        self,
        area: dreamvm_term::ResidentLiteralArea,
        kind: crate::RuntimeLiteralReleaseKind,
        completion: crate::LiteralReleaseCompletionReceipt,
    ) -> Result<
        PreparedResidentSignalDelivery,
        (
            dreamvm_term::ResidentLiteralArea,
            crate::RuntimeLiteralReleaseKind,
            crate::LiteralReleaseCompletionReceipt,
        ),
    > {
        match self.prepare_identity_recover(
            crate::Signal::LiteralRelease {
                area,
                kind,
                frontier: None,
                completion,
            },
            |signal| match signal {
                crate::Signal::LiteralRelease {
                    area,
                    kind,
                    frontier: _,
                    completion,
                } => (area, kind, completion),
                _ => unreachable!("literal release preparation retains its exact carrier"),
            },
        ) {
            Ok(delivery) => Ok(delivery),
            Err((_, carrier)) => Err(carrier),
        }
    }

    /// Bind one default-`undefined` introspection reply to this caller route.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "the caller maps opaque preparation refusal to its selected operation terminal"
    )]
    pub fn prepare_introspect_reply(
        self,
        ack: dreamvm_resources::ResidentIntrospectReplyAck,
    ) -> Result<PreparedResidentSignalDelivery, ()> {
        self.prepare_identity_unit(crate::Signal::IntrospectReply {
            fence: ack.into_reply_fence(),
        })
    }

    /// Bind one parsed selected trace change to this exact stable target route.
    ///
    /// The request retains its session and immutable tracer state through
    /// queued ingress. No flag or registry effect is published by preparation.
    ///
    /// # Errors
    ///
    /// Returns the exact request when signal storage refuses admission. Its
    /// unique acknowledgement remains armed for caller retry or retirement.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal returns the complete move-only request"
    )]
    pub fn prepare_selected_trace_change(
        self,
        request: crate::SelectedTraceChangeRequest,
    ) -> Result<PreparedResidentSignalDelivery, crate::SelectedTraceChangeRequest> {
        match self.prepare_identity_recover(
            crate::Signal::SelectedTraceChange { request },
            |signal| match signal {
                crate::Signal::SelectedTraceChange { request } => request,
                _ => unreachable!("trace preparation preserves its exact signal purpose"),
            },
        ) {
            Ok(delivery) => Ok(delivery),
            Err((_, request)) => Err(request),
        }
    }

    /// Bind one ordered introspection request to this stable target route.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "the caller maps opaque preparation refusal to its selected operation terminal"
    )]
    pub fn prepare_introspect_request(
        self,
        items: dreamvm_resources::IntrospectItems,
        reply: PreparedResidentSignalDelivery,
        observe_self_as_running: bool,
    ) -> Result<PreparedResidentSignalDelivery, ()> {
        self.prepare_identity_unit(crate::Signal::IntrospectRequest {
            items,
            reply,
            observe_self_as_running,
        })
    }

    /// Bind one resident system-task signal to this stable route.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "the caller maps opaque preparation refusal to its selected operation terminal"
    )]
    pub fn prepare_system_task(
        self,
        roots: OwnedTermCohort,
        requester: Pid,
        kind: crate::SystemTaskKind,
        failure: Option<PreparedResidentSignalDelivery>,
    ) -> Result<PreparedResidentSignalDelivery, ()> {
        let recipe = crate::ResidentSignalPublicationRecipe::system_task(roots, requester, kind)
            .map_err(|_| ())?;
        let batch =
            crate::inbox::PreparedResidentSignalBatch::try_system_task_request(recipe, failure)
                .map_err(|_| ())?;
        Ok(PreparedResidentSignalDelivery {
            route: self.0,
            batch: PreparedResidentDeliveryBatch::Signal(batch),
        })
    }

    /// Bind one destination-built system-task reply to this stable route.
    #[doc(hidden)]
    pub fn prepare_system_task_reply(
        self,
        request_id: OwnedTerm,
        kind: &crate::SystemTaskKind,
        result: bool,
    ) -> Result<PreparedResidentSignalDelivery, PreparedResidentSystemTaskReplyFailure> {
        let batch =
            crate::inbox::PreparedResidentSystemTaskReplyBatch::try_new(request_id, kind, result)
                .map_err(PreparedResidentSystemTaskReplyFailure)?;
        Ok(PreparedResidentSignalDelivery {
            route: self.0,
            batch: PreparedResidentDeliveryBatch::SystemTaskReply(batch),
        })
    }

    /// Admit a tuple reply containing only the final unrestricted async tag.
    #[doc(hidden)]
    pub fn prepare_suspension_tag_reply(
        self,
        tag: OwnedTerm,
        status: erly_symbols::Atom,
    ) -> Result<PreparedResidentSignalDelivery, PreparedResidentSystemTaskReplyFailure> {
        let batch =
            crate::inbox::PreparedResidentSystemTaskReplyBatch::try_suspension_tag(tag, status)
                .map_err(PreparedResidentSystemTaskReplyFailure)?;
        Ok(PreparedResidentSignalDelivery {
            route: self.0,
            batch: PreparedResidentDeliveryBatch::SystemTaskReply(batch),
        })
    }

    /// Prepare the ordinary `{Ref, Result}` reply for an ordered flag request.
    #[doc(hidden)]
    #[allow(clippy::result_unit_err)]
    pub fn prepare_process_flag_reply(
        self,
        reference: dreamvm_term::Ref,
    ) -> Result<PreparedResidentSignalDelivery, ()> {
        let batch =
            crate::inbox::PreparedResidentSystemTaskReplyBatch::try_process_flag(reference)?;
        Ok(PreparedResidentSignalDelivery {
            route: self.0,
            batch: PreparedResidentDeliveryBatch::SystemTaskReply(batch),
        })
    }

    /// Prepare the ordinary `{Ref, Value}` reply before request visibility.
    #[doc(hidden)]
    #[allow(clippy::result_unit_err)]
    pub fn prepare_process_info_reply(
        self,
        reference: dreamvm_term::Ref,
    ) -> Result<PreparedResidentSignalDelivery, ()> {
        let batch =
            crate::inbox::PreparedResidentSystemTaskReplyBatch::try_process_info(reference)?;
        Ok(PreparedResidentSignalDelivery {
            route: self.0,
            batch: PreparedResidentDeliveryBatch::SystemTaskReply(batch),
        })
    }

    /// Place the implicit receive boundary in the caller's original FIFO.
    #[doc(hidden)]
    #[allow(clippy::result_unit_err)]
    pub fn prepare_implicit_receive_marker(
        self,
        reference: dreamvm_term::Ref,
    ) -> Result<PreparedResidentSignalDelivery, ()> {
        self.prepare_identity_unit(crate::Signal::ImplicitReceiveMarker { reference })
    }

    /// Bind one destination-built selected call trace to this stable route.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "failure retains the exact stable route or immutable source recipe for retry and retirement"
    )]
    pub fn prepare_call_trace(
        self,
        recipe: crate::ResidentCallTraceRecipe,
    ) -> Result<PreparedResidentSignalDelivery, PreparedResidentCallTraceFailure> {
        let batch = crate::inbox::PreparedResidentCallTraceBatch::try_new(recipe)
            .map_err(PreparedResidentCallTraceFailure)?;
        Ok(PreparedResidentSignalDelivery {
            route: self.0,
            batch: PreparedResidentDeliveryBatch::CallTrace(batch),
        })
    }

    /// Bind one destination-built selected ordinary send trace to this route.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "failure retains the exact stable route or immutable source recipe for retry and retirement"
    )]
    pub fn prepare_send_trace(
        self,
        recipe: crate::ResidentSendTraceRecipe,
    ) -> Result<PreparedResidentSignalDelivery, PreparedResidentSendTraceFailure> {
        let batch = crate::inbox::PreparedResidentSendTraceBatch::try_new(recipe)
            .map_err(PreparedResidentSendTraceFailure)?;
        Ok(PreparedResidentSignalDelivery {
            route: self.0,
            batch: PreparedResidentDeliveryBatch::SendTrace(batch),
        })
    }

    /// Bind one destination-built ordinary receive event to this route.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "failure retains the exact stable route or immutable source recipe for retry and retirement"
    )]
    pub fn prepare_receive_trace(
        self,
        message: OwnedTerm,
        tracee: Pid,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Result<PreparedResidentSignalDelivery, PreparedResidentSendTraceFailure> {
        self.prepare_send_trace(crate::ResidentSendTraceRecipe::receive(
            message, tracee, timestamp,
        ))
    }

    /// Bind one destination-built selected sequential SEND to this route.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "failure retains the exact stable route or immutable source recipe for retry and retirement"
    )]
    pub fn prepare_seq_trace_send(
        self,
        recipe: crate::ResidentSeqTraceSendRecipe,
    ) -> Result<PreparedResidentSignalDelivery, PreparedResidentSeqTraceSendFailure> {
        let batch = crate::inbox::PreparedResidentSeqTraceSendBatch::try_new(recipe)
            .map_err(PreparedResidentSeqTraceSendFailure)?;
        Ok(PreparedResidentSignalDelivery {
            route: self.0,
            batch: PreparedResidentDeliveryBatch::SeqTraceSend(batch),
        })
    }

    /// Bind one destination-built selected process-exit trace to this route.
    #[doc(hidden)]
    pub fn prepare_exit_trace(
        self,
        reason: OwnedTerm,
        tracee: Pid,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Result<PreparedResidentSignalDelivery, PreparedResidentExitTraceFailure> {
        let batch =
            crate::inbox::PreparedResidentExitTraceBatch::try_new(reason, tracee, timestamp)
                .map_err(PreparedResidentExitTraceFailure)?;
        Ok(PreparedResidentSignalDelivery {
            route: self.0,
            batch: PreparedResidentDeliveryBatch::ExitTrace(batch),
        })
    }

    /// Bind one destination-built sequential-trace receive event to this route.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "failure retains the exact stable route or immutable source recipe for retry and retirement"
    )]
    pub fn prepare_seq_trace_receive(
        self,
        recipe: crate::ResidentSeqTraceReceiveRecipe,
    ) -> Result<PreparedResidentSignalDelivery, PreparedResidentSeqTraceReceiveFailure> {
        let batch = crate::inbox::PreparedResidentSeqTraceReceiveBatch::try_new(recipe)
            .map_err(PreparedResidentSeqTraceReceiveFailure)?;
        Ok(PreparedResidentSignalDelivery {
            route: self.0,
            batch: PreparedResidentDeliveryBatch::SeqTraceReceive(batch),
        })
    }
}

#[allow(
    clippy::large_enum_variant,
    reason = "origin-gone delivery is prepared before owner-exit lifecycle mutation and needs no later allocation"
)]
enum SelectedOwnerExitSuspendRelease {
    OwnerLocal {
        target: Pid,
        generation: DirectoryGeneration,
    },
    OriginGone(PreparedResidentSignalDelivery),
    Local {
        target: Pid,
        wake: PreparedResidentPostleaseReconcile,
    },
    Routed {
        home: usize,
        batch: PreparedOwnedBatch<crate::RoutedPidSignal>,
    },
}

/// Why an exact selected publication route could not be admitted.
#[doc(hidden)]
pub enum SelectedOwnerExitRoutePrepareError {
    /// The prepublication route batch could not reserve its storage.
    Storage,
    /// The directory, home, or ingress no longer satisfies its route contract.
    Unavailable,
}

enum SelectedOwnerExitWake {
    Local {
        route: ResolvedPidRoute,
        action: crate::PreparedArrivalOwnerAction,
        storage: crate::inbox::PreparedArrivalOwnerClaimStorage,
    },
    Routed {
        home: usize,
        route: ResolvedPidRoute,
        action: crate::PreparedArrivalOwnerAction,
        storage: crate::inbox::PreparedArrivalOwnerClaimStorage,
        batch: PreparedOwnedBatch<crate::ArrivalWakeNotice>,
    },
}

/// Allocation-complete exact-route request for one scheduler-owned resident
/// reconciliation after a durable publication or lifecycle mutation.
///
/// The route observation retains the destination's directory generation,
/// route epoch, and stable ingress cell. The receiving scheduler must
/// revalidate it before committing the request to its pre-reserved resident
/// action index. This carrier owns no process root and is intentionally
/// move-only.
#[doc(hidden)]
#[must_use = "a prepared resident reconciliation must be committed or dropped"]
pub struct PreparedResidentPostleaseReconcile {
    route: ResolvedPidRoute,
    cause: ResidentPostleaseReconcileCause,
}

/// Identity-only semantic work carried into one exact resident transaction.
#[doc(hidden)]
pub enum ResidentPostleaseReconcileCause {
    /// Remove one exact exiting resident's suspend hold.
    ReleaseSuspend { suspender: Pid },
    /// Remove one exact distribution-port busy hold.
    ReleaseDistBusyHold { port: DreamPort },
    /// Resume one exact waiter whose module-autoload flight completed.
    AutoloadReady,
}

impl PreparedResidentPostleaseReconcile {
    pub fn release_suspend(route: ResolvedPidRoute, suspender: Pid) -> Self {
        Self {
            route,
            cause: ResidentPostleaseReconcileCause::ReleaseSuspend { suspender },
        }
    }

    pub fn autoload_ready(route: ResolvedPidRoute) -> Self {
        Self {
            route,
            cause: ResidentPostleaseReconcileCause::AutoloadReady,
        }
    }

    pub(crate) fn release_dist_busy_hold(route: ResolvedPidRoute, port: DreamPort) -> Self {
        Self {
            route,
            cause: ResidentPostleaseReconcileCause::ReleaseDistBusyHold { port },
        }
    }

    /// Borrow the exact route observation retained by this request.
    #[must_use]
    pub fn route(&self) -> &ResolvedPidRoute {
        &self.route
    }

    /// Borrow the semantic cause retained by this request.
    #[must_use]
    pub fn cause(&self) -> &ResidentPostleaseReconcileCause {
        &self.cause
    }

    /// Consume this request into its exact route observation.
    #[must_use]
    pub fn into_parts(self) -> (ResolvedPidRoute, ResidentPostleaseReconcileCause) {
        (self.route, self.cause)
    }
}

struct SelectedOwnerExitSnapshot {
    links: Vec<Pid>,
    monitors_in: Vec<(DreamRef, Pid, crate::MonitorObject)>,
    monitors_out: Vec<(DreamRef, OutgoingMonitorTarget)>,
    port_monitors_out: Vec<(DreamRef, PortMonitorOut)>,
    suspended_by: Vec<Pid>,
    suspending: Vec<Pid>,
    suspending_remote: Vec<Pid>,
    dist_busy_ports: Vec<DreamPort>,
    fiber_apply_runner: Option<Pid>,
    trace: Option<PreparedResidentSeqTraceExit>,
    queued_relationships: Vec<crate::inbox::SelectedQueuedExitRelationship>,
    system_tasks: Vec<SelectedOwnerExitSystemTask>,
    queued_system_tasks: Vec<crate::inbox::SelectedQueuedExitSystemTask>,
    queued_reply_order: Vec<crate::inbox::SelectedQueuedExitReplyOrder>,
    queued_process_liveness_count: usize,
    queued_introspect_count: usize,
    queued_trace_change_count: usize,
    pending_introspect_count: usize,
    pending_system_gc_count: usize,
    pending_system_code_check_count: usize,
    pending_internal_system_task_count: usize,
    pending_system_code_check_offset: usize,
    pending_dist_spawn_request_refs: Vec<DreamRef>,
    dist_spawn_replies: Vec<SelectedOwnerExitDistSpawnReplySnapshot>,
    selected_monitor_tag_refs: Vec<DreamRef>,
    mailbox_await_cleanup: Option<crate::SelectedMailboxAwaitCleanupSnapshot>,
}

#[derive(Clone)]
struct SelectedOwnerExitDistSpawnReplySnapshot {
    request_ref: DreamRef,
    peer_node: NodeName,
    connection_epoch: Option<dreamvm_term::VmNodeConnectionEpoch>,
    link: bool,
    monitor: bool,
    unsent: bool,
}

struct SelectedOwnerExitDistSpawnReply {
    snapshot: SelectedOwnerExitDistSpawnReplySnapshot,
    cleanup: Option<DistSpawnCleanupState>,
    state: Option<DistSpawnReplyState>,
}

struct SelectedOwnerExitSystemTask {
    request_id: crate::inbox::SelectedSystemTaskRequestId,
    requester: Pid,
    kind: crate::SystemTaskKind,
}

struct SelectedOwnerExitDetached {
    external_reason: OwnedTerm,
    startup_close_reason: Option<SelectedStartupCloseReason>,
    rust_host_callback_reason: Option<SelectedRustHostCallbackReason>,
    rust_host_attachment_reason: Option<SelectedRustHostAttachmentReason>,
    publications: Vec<SelectedOwnerExitPublication>,
    dist_link_exit: Option<PendingDistLinkExit>,
    off_vm_reasons: Vec<OwnedTerm>,
    dist_relationship_noprocs: PreparedOwnedBatch<Stamped<PendingDistRelationshipNoproc>>,
    dist_link_exit_batch: PreparedOwnedBatch<Stamped<PendingDistLinkExit>>,
    dist_demonitors: PreparedOwnedBatch<Stamped<PendingDistDemonitor>>,
    dist_spawn_replies: Vec<SelectedOwnerExitDistSpawnReply>,
    queued_system_task_failures: Vec<Option<PreparedResidentSignalDelivery>>,
    system_task_failures: Vec<PreparedResidentSignalDelivery>,
    pending_system_code_check_failures: Vec<Option<PreparedResidentSignalDelivery>>,
    process_liveness_failures: Vec<PreparedResidentSignalDelivery>,
    pending_internal_system_task_failures: Vec<PendingInternalSystemTask>,
    introspect_failures: Vec<PreparedResidentSignalDelivery>,
    exit_traces: Vec<SelectedPreparedExitTrace>,
}

enum SelectedOwnerExitPrepareCause<DetachError> {
    Storage,
    Detach(DetachError),
    Replacement { retryable: bool },
}

/// Typed selected owner-exit preparation failure before lifecycle mutation.
#[derive(Debug)]
#[doc(hidden)]
pub enum SelectedOwnerExitPrepareError<DetachError> {
    /// The canonical lifecycle control has not admitted this unchanged source.
    Lifecycle(crate::PidReserveError),
    /// Exact retained role storage could not be reserved.
    Storage,
    /// The source graph could not detach into every destination cohort.
    Detach {
        /// Exact lower fanout rejection.
        error: DetachError,
    },
    /// A rootless preselection replacement retained its exact source.
    Replacement {
        /// Whether bounded storage release can make a retry succeed.
        retryable: bool,
    },
}

impl<DetachError> SelectedOwnerExitPrepareError<DetachError> {
    /// Recover the optional lower detach rejection.
    ///
    /// The caller retains the borrowed source reason across every rejected
    /// preparation boundary, so this error never needs a second root carrier.
    #[doc(hidden)]
    pub fn into_parts(self) -> Option<DetachError> {
        match self {
            Self::Storage | Self::Lifecycle(_) => None,
            Self::Detach { error } => Some(error),
            Self::Replacement { retryable: _ } => None,
        }
    }

    /// Classify a purpose-bound preselection replacement rejection.
    #[doc(hidden)]
    pub fn replacement_retryable(&self) -> Option<bool> {
        match self {
            Self::Replacement { retryable, .. } => Some(*retryable),
            Self::Storage | Self::Lifecycle(_) | Self::Detach { .. } => None,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn replace_selected_owner_exit_reason_owners(
    replacement: OwnedTerm,
    external: &mut OwnedTerm,
    startup: Option<&mut SelectedStartupCloseReason>,
    callback: Option<&mut SelectedRustHostCallbackReason>,
    attachment: Option<&mut SelectedRustHostAttachmentReason>,
    publications: &mut [SelectedOwnerExitPublication],
    dist_link_exit: &mut Option<PendingDistLinkExit>,
    off_vm_reasons: &mut [OwnedTerm],
    dist_spawn_replies: &mut [SelectedOwnerExitDistSpawnReply],
    exit_traces: &mut [SelectedPreparedExitTrace],
) -> Result<(), SelectedOwnerExitReasonReplacementFailure> {
    let recipe_count = publications
        .iter()
        .filter(|publication| {
            matches!(
                publication,
                SelectedOwnerExitPublication::OwnerReasonRecipe(_, _)
            )
        })
        .count();
    let supplemental_count = usize::from(startup.is_some())
        + usize::from(callback.is_some())
        + usize::from(attachment.is_some());
    let destination_count = 1usize
        .checked_add(supplemental_count)
        .and_then(|count| count.checked_add(recipe_count))
        .and_then(|count| count.checked_add(usize::from(dist_link_exit.is_some())))
        .and_then(|count| count.checked_add(off_vm_reasons.len()))
        .and_then(|count| {
            count.checked_add(
                dist_spawn_replies
                    .iter()
                    .filter(|reply| reply.cleanup.is_some())
                    .count(),
            )
        })
        .and_then(|count| count.checked_add(exit_traces.len()))
        .expect("one resident exit destination census fits usize");
    let mut arities = Vec::new();
    if arities.try_reserve_exact(destination_count).is_err()
        || arities.capacity() != destination_count
    {
        return Err(SelectedOwnerExitReasonReplacementFailure::Storage { replacement });
    }
    arities.resize(
        destination_count,
        NonZeroUsize::new(1).expect("replacement destinations retain one reason"),
    );
    let fanout = dreamvm_gc::fanout_replacement_owner_exit_reason(replacement, &arities)
        .map_err(SelectedOwnerExitReasonReplacementFailure::Fanout)?;
    let mut replacements = fanout.into_cohorts();
    drop(core::mem::replace(
        external,
        one_owned_role(
            replacements
                .next()
                .expect("external cleanup has one replacement reason"),
        ),
    ));
    if let Some(reason) = startup {
        drop(core::mem::replace(
            &mut reason.0,
            one_owned_role(
                replacements
                    .next()
                    .expect("startup has one replacement reason"),
            ),
        ));
    }
    if let Some(reason) = callback {
        drop(core::mem::replace(
            &mut reason.0,
            one_owned_role(
                replacements
                    .next()
                    .expect("host callback has one replacement reason"),
            ),
        ));
    }
    if let Some(reason) = attachment {
        drop(core::mem::replace(
            &mut reason.0,
            one_owned_role(
                replacements
                    .next()
                    .expect("host attachment has one replacement reason"),
            ),
        ));
    }
    for publication in publications {
        if let SelectedOwnerExitPublication::OwnerReasonRecipe(_, recipe) = publication {
            assert!(
                recipe.owns_selected_owner_exit_reason(),
                "the replacement census contains only established owner reasons"
            );
            recipe.replace_selected_owner_exit_reason(
                replacements
                    .next()
                    .expect("each owner-reason recipe has one replacement"),
            );
        }
    }
    if let Some(dist) = dist_link_exit {
        drop(core::mem::replace(
            &mut dist.reason,
            one_owned_role(
                replacements
                    .next()
                    .expect("distribution has one replacement reason"),
            ),
        ));
    }
    for reason in off_vm_reasons {
        drop(core::mem::replace(
            reason,
            one_owned_role(
                replacements
                    .next()
                    .expect("off-VM caller has one replacement reason"),
            ),
        ));
    }
    for reply in dist_spawn_replies {
        let Some(cleanup) = reply.cleanup.as_mut() else {
            continue;
        };
        let reason = cleanup
            .exit_reason
            .as_mut()
            .expect("requester-exit cleanup retains one replacement reason");
        drop(core::mem::replace(
            reason,
            one_owned_role(
                replacements
                    .next()
                    .expect("each late spawn cleanup has one replacement reason"),
            ),
        ));
    }
    for exit_trace in exit_traces {
        exit_trace.replace_reason(one_owned_role(
            replacements
                .next()
                .expect("selected exit trace has one replacement reason"),
        ));
    }
    assert!(
        replacements.next().is_none(),
        "the replacement fanout has no surplus destination"
    );
    Ok(())
}

/// Move-only selected owner-exit effects after one successful source fanout.
#[doc(hidden)]
pub struct PreparedSelectedOwnerExit(pub(crate) Box<[Option<PreparedSelectedOwnerExitInner>; 1]>);

const _: () = assert!(core::mem::size_of::<PreparedSelectedOwnerExit>() <= 16);

impl std::ops::Deref for PreparedSelectedOwnerExit {
    type Target = PreparedSelectedOwnerExitInner;

    #[inline]
    fn deref(&self) -> &Self::Target {
        self.0[0]
            .as_ref()
            .expect("prepared selected owner exit contains inner state")
    }
}

impl std::ops::DerefMut for PreparedSelectedOwnerExit {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.0[0]
            .as_mut()
            .expect("prepared selected owner exit contains inner state")
    }
}

pub struct PreparedSelectedOwnerExitInner {
    timer_cancellations: Option<Box<[Option<PreparedResidentTimerCancellation>; 3]>>,
    local_recipient_timer_refs: Vec<DreamRef>,
    recipient_timer_cancellations: Vec<PreparedResidentTimerCancellation>,
    pid: Pid,
    close: ResidentStateClose,
    external_reason: Option<OwnedTerm>,
    startup_close_reason: Option<SelectedStartupCloseReason>,
    rust_host_callback_reason: Option<SelectedRustHostCallbackReason>,
    rust_host_attachment_reason: Option<SelectedRustHostAttachmentReason>,
    publications: Vec<SelectedOwnerExitPublication>,
    dist_link_exit: Option<PendingDistLinkExit>,
    off_vm_reasons: Vec<OwnedTerm>,
    dist_relationship_noprocs: PreparedOwnedBatch<Stamped<PendingDistRelationshipNoproc>>,
    dist_link_exit_batch: PreparedOwnedBatch<Stamped<PendingDistLinkExit>>,
    dist_demonitors: PreparedOwnedBatch<Stamped<PendingDistDemonitor>>,
    dist_wire_identity: Option<VmWireIdentity>,
    monitors_out: Vec<(DreamRef, OutgoingMonitorTarget)>,
    mailbox_await_cleanup: Option<crate::SelectedMailboxAwaitCleanupSnapshot>,
    port_monitors_out: Vec<(DreamRef, PortMonitorOut)>,
    suspended_by: Vec<Pid>,
    suspend_releases: Vec<SelectedOwnerExitSuspendRelease>,
    dist_busy_ports: Vec<DreamPort>,
    fiber_apply_cancel: PreparedOwnedBatch<Pid>,
    queued_reply_order: Vec<crate::inbox::SelectedQueuedExitReplyOrder>,
    queued_system_task_failures: Vec<Option<PreparedResidentSignalDelivery>>,
    system_task_failures: Vec<PreparedResidentSignalDelivery>,
    system_task_id_retirements: Vec<OwnedTerm>,
    pending_system_code_check_failures: Vec<Option<PreparedResidentSignalDelivery>>,
    process_liveness_failures: Vec<PreparedResidentSignalDelivery>,
    pending_internal_system_task_failures: Vec<PendingInternalSystemTask>,
    introspect_failures: Vec<PreparedResidentSignalDelivery>,
    introspect_retirements: Vec<crate::inbox::RetiredSelectedIntrospectRequest>,
    trace_change_retirements: Vec<crate::SelectedTraceChangeRequest>,
    exit_traces: Vec<SelectedPreparedExitTrace>,
    lifecycle: Option<PreparedSelectedOwnerExitLifecycle>,
}

struct PreparedSelectedOwnerExitLifecycle {
    status_reason: ExitStatusReason,
    trace: Option<PreparedResidentSeqTraceExit>,
    queued_relationships: Vec<crate::inbox::SelectedQueuedExitRelationship>,
    queued_system_tasks: Vec<crate::inbox::SelectedQueuedExitSystemTask>,
    queued_process_liveness_count: usize,
    pending_internal_system_task_count: usize,
    queued_introspect_count: usize,
    queued_trace_change_count: usize,
    pending_introspect_count: usize,
    pending_system_gc_count: usize,
    pending_system_code_check_count: usize,
    pending_dist_spawn_request_refs: Vec<DreamRef>,
    dist_spawn_replies: Vec<SelectedOwnerExitDistSpawnReply>,
    selected_monitor_tag_refs: Vec<DreamRef>,
    selected_monitor_tags: Vec<OwnedTerm>,
    dist_spawn_cleanup_reservation: PreparedSelectedDistSpawnCleanupReservation,
}

/// Recoverable failure before a deferred terminal adopts a new reason.
#[doc(hidden)]
pub enum SelectedOwnerExitReasonReplacementFailure {
    /// Exact one-role destination census storage was unavailable.
    Storage { replacement: OwnedTerm },
    /// The lower sealed-owner fanout rejected without consuming the reason.
    Fanout(dreamvm_gc::ReplacementOwnerExitFanoutFailure),
}

impl SelectedOwnerExitReasonReplacementFailure {
    /// Whether retrying after bounded storage becomes available is lawful.
    #[doc(hidden)]
    pub fn is_retryable_storage(&self) -> bool {
        match self {
            Self::Storage { .. } => true,
            Self::Fanout(failure) => matches!(
                failure.rejection(),
                dreamvm_gc::ReplacementOwnerExitFanoutRejection::Storage
            ),
        }
    }

    /// Recover the intact replacement reason for a later bounded retry.
    #[doc(hidden)]
    pub fn into_replacement(self) -> OwnedTerm {
        match self {
            Self::Storage { replacement } => replacement,
            Self::Fanout(failure) => failure.into_parts().0,
        }
    }
}

impl PreparedSelectedOwnerExitInner {
    /// Whether this prepared exit retains the exact resident close authority.
    ///
    /// The scheduler uses this narrow predicate to keep a resident withdrawn
    /// after the directory generation has entered `Closing`. It exposes no
    /// directory mutation or claim-consumption surface.
    #[doc(hidden)]
    pub fn matches_resident_close(
        &self,
        directory: &Arc<PidDirectory>,
        pid: &Pid,
        generation: DirectoryGeneration,
    ) -> bool {
        self.close
            .directory
            .as_ref()
            .is_some_and(|claim| claim.matches(directory, pid, generation))
    }

    /// Whether an unconsumed captured caller retains this exact alias.
    #[doc(hidden)]
    pub fn has_closed_caller_alias(&self, alias: &dreamvm_term::Ref) -> bool {
        self.close
            .off_vm_callers
            .iter()
            .any(|seat| &seat.alias == alias && seat.sender.is_some())
    }

    /// Consume the sole sender for an exact captured caller alias.
    /// The reason slot remains present for ordered terminal retirement.
    #[doc(hidden)]
    pub fn take_closed_caller_alias(
        &mut self,
        alias: &dreamvm_term::Ref,
    ) -> Option<CompletionSender> {
        self.close
            .off_vm_callers
            .iter_mut()
            .find(|seat| &seat.alias == alias)
            .and_then(|seat| seat.sender.take())
    }

    /// Replace every still-parked deferred reason owner exactly once.
    ///
    /// Startup and live-host supplemental roles have already been consumed by
    /// terminal selection before a callback may defer. This census therefore
    /// covers only the prepared transaction's remaining destinations: external
    /// cleanup, established local link/monitor recipes, distribution, and
    /// off-VM callers. Fixed queued `noproc` replies and identity signals are
    /// deliberately excluded. Lifecycle commit may already have consumed its
    /// queued spawn cleanup; those published effects are not replaced or
    /// committed again.
    #[doc(hidden)]
    pub fn replace_deferred_reason(
        &mut self,
        replacement: OwnedTerm,
    ) -> Result<(), SelectedOwnerExitReasonReplacementFailure> {
        assert!(
            self.startup_close_reason.is_none()
                && self.rust_host_callback_reason.is_none()
                && self.rust_host_attachment_reason.is_none(),
            "deferred replacement begins after supplemental roles are consumed"
        );
        self.replace_reason_owners(replacement, false)
    }

    fn replace_reason_owners(
        &mut self,
        replacement: OwnedTerm,
        include_supplemental: bool,
    ) -> Result<(), SelectedOwnerExitReasonReplacementFailure> {
        let external = self
            .external_reason
            .as_mut()
            .expect("a prepared owner exit retains external cleanup");
        let startup = include_supplemental
            .then_some(&mut self.startup_close_reason)
            .and_then(Option::as_mut);
        let callback = include_supplemental
            .then_some(&mut self.rust_host_callback_reason)
            .and_then(Option::as_mut);
        let attachment = include_supplemental
            .then_some(&mut self.rust_host_attachment_reason)
            .and_then(Option::as_mut);
        let dist_spawn_replies = match self.lifecycle.as_mut() {
            Some(lifecycle) => lifecycle.dist_spawn_replies.as_mut_slice(),
            // Deferred callbacks retain the external publication owners after
            // lifecycle commit consumes queued spawn cleanup. Only those
            // still-owned destinations can adopt the callback's final reason.
            None if !include_supplemental => &mut [],
            None => panic!("preselection replacement precedes selected lifecycle commit"),
        };
        replace_selected_owner_exit_reason_owners(
            replacement,
            external,
            startup,
            callback,
            attachment,
            &mut self.publications,
            &mut self.dist_link_exit,
            &mut self.off_vm_reasons,
            dist_spawn_replies,
            &mut self.exit_traces,
        )
    }

    /// Take the exact selected process-trace delivery before external cleanup.
    #[doc(hidden)]
    pub fn exit_trace_count(&self) -> usize {
        self.exit_traces.len()
    }

    /// Take every ordered selected process-trace route before external cleanup.
    #[doc(hidden)]
    pub fn take_exit_traces(&mut self) -> Vec<SelectedPreparedExitTrace> {
        core::mem::take(&mut self.exit_traces)
    }

    /// Take the exact startup close reason, when that role was requested.
    #[doc(hidden)]
    pub fn take_startup_close_reason(&mut self) -> Option<SelectedStartupCloseReason> {
        self.startup_close_reason.take()
    }

    /// Take the exact reason passed to one live Rust-host callback.
    #[doc(hidden)]
    pub fn take_rust_host_callback_reason(&mut self) -> Option<SelectedRustHostCallbackReason> {
        self.rust_host_callback_reason.take()
    }

    /// Take the exact reason retained by one Rust-host terminal attachment.
    #[doc(hidden)]
    pub fn take_rust_host_attachment_reason(&mut self) -> Option<SelectedRustHostAttachmentReason> {
        self.rust_host_attachment_reason.take()
    }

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

/// One captured caller retains its original alias and sole completion sender.
#[doc(hidden)]
pub struct SelectedClosedCaller {
    pub(crate) alias: dreamvm_term::Ref,
    pub(crate) sender: Option<CompletionSender>,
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
    off_vm_callers: Vec<SelectedClosedCaller>,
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

    /// Number of exact selected completion reasons the close must own.
    #[doc(hidden)]
    pub fn off_vm_caller_count(&self) -> usize {
        self.off_vm_callers.len()
    }

    /// Notify every selected off-VM caller with its move-only reason owner.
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
                if let Some(sender) = caller.sender {
                    sender.server_down_owned(reason);
                } else {
                    drop(reason);
                }
            }));
            retain_first_selected_incident(notified, &mut first);
        }
        first.map_or(Ok(()), Err)
    }
}

fn one_owned_role(cohort: OwnedTermCohort) -> OwnedTerm {
    assert_eq!(cohort.len(), 1, "one owner-exit role retains one term");
    cohort
        .into_terms()
        .next()
        .expect("a one-role cohort is nonempty")
}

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
        SelectedOwnerExitReasonKind::Kill => crate::ResidentSignalPublicationRecipe::killed_exit(
            from, roots, trace, true, false, false,
        ),
        SelectedOwnerExitReasonKind::LinkedKill => {
            crate::ResidentSignalPublicationRecipe::kill_exit(
                from, roots, trace, true, false, false,
            )
        }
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
#[doc(hidden)]
#[allow(
    clippy::too_many_arguments,
    reason = "source reason, trace roles, detach authority and terminal handoff remain independently qualified"
)]
pub fn prepare_selected_owner_exit<DetachError>(
    owner: &mut impl ResidentOwner,
    pid: &Pid,
    reason: &ExitReason,
    generation: DirectoryGeneration,
    supplemental: SelectedOwnerExitSupplementalRoles,
    trace_lifecycle: &mut Option<dreamvm_resources::trace_lifecycle::TraceLifecyclePermit>,
    exit_traces: &mut Vec<SelectedExitTraceRequest>,
    preselection_replacement: &mut Option<OwnedTerm>,
    preselection_status: Option<ExitStatusReason>,
    detach: impl FnOnce(
        &SchedulerTermLease,
        SelectedOwnerExitDetachRequest,
    ) -> Result<SelectedOwnerExitDetachedTerms, DetachError>,
    handoff: impl FnOnce(PreparedSelectedOwnerExit),
) -> Result<bool, SelectedOwnerExitPrepareError<DetachError>> {
    let exact_pid = match owner.resident_pid(pid) {
        Some(pid) => pid,
        None => return Ok(false),
    };
    let mut storage = Vec::new();
    storage
        .try_reserve_exact(1)
        .map_err(|_| SelectedOwnerExitPrepareError::Storage)?;
    if storage.capacity() != 1 {
        return Err(SelectedOwnerExitPrepareError::Storage);
    }
    storage.push(None);
    let mut exit_box: Box<[Option<PreparedSelectedOwnerExitInner>; 1]> = storage
        .into_boxed_slice()
        .try_into()
        .unwrap_or_else(|_| unreachable!("exact singleton exit box"));
    if trace_lifecycle.is_none() {
        *trace_lifecycle = owner
            .state()
            .pid_directory
            .try_admit_lifecycle()
            .map_err(SelectedOwnerExitPrepareError::Lifecycle)?;
    }
    let pending_dist_spawn_request_count = owner
        .state()
        .pending_dist_spawn_requests
        .iter()
        .filter(|request| request.from == exact_pid)
        .count();
    let mut pending_dist_spawn_request_refs = Vec::new();
    pending_dist_spawn_request_refs
        .try_reserve_exact(pending_dist_spawn_request_count)
        .map_err(|_| SelectedOwnerExitPrepareError::Storage)?;
    pending_dist_spawn_request_refs.extend(
        owner
            .state()
            .pending_dist_spawn_requests
            .iter()
            .filter(|request| request.from == exact_pid)
            .map(|request| request.request_ref.clone()),
    );
    let status_reason = preselection_status.unwrap_or_else(|| reason.as_exit_status());
    let (kind, abnormal_reason) = match &reason {
        ExitReason::Normal => (SelectedOwnerExitReasonKind::Normal, None),
        ExitReason::SystemLimit => (SelectedOwnerExitReasonKind::SystemLimit, None),
        ExitReason::Kill | ExitReason::Killed => (SelectedOwnerExitReasonKind::Kill, None),
        ExitReason::LinkedKill => (SelectedOwnerExitReasonKind::LinkedKill, None),
        ExitReason::Abnormal(reason) => {
            (SelectedOwnerExitReasonKind::Abnormal, Some(reason.word()))
        }
    };
    let local_node = AtomIndex::pack(owner.state().local_node().clone(), 0, 0);
    let snapshot = owner
        .with_resident(&exact_pid, |process| {
            let queued_relationships = process.prepare_selected_exit_relationships()?;
            let queued_system_tasks = process.prepare_selected_exit_system_tasks()?;
            let queued_reply_order = process.prepare_selected_exit_reply_order()?;
            let queued_process_liveness_count =
                process.prepare_selected_exit_process_liveness_count();
            let queued_trace_change_count =
                process.inbox.prepare_selected_exit_trace_change_count();
            let (queued_introspect_count, pending_introspect_count) =
                process.prepare_selected_exit_introspect_counts();
            let pending_system_gc_count = process
                .rare_opt()
                .map_or(0, |rare| rare.pending_system_gc.len());
            let pending_system_code_check_count = process
                .rare_opt()
                .map_or(0, |rare| rare.pending_system_code_checks.len());
            let pending_internal_system_task_count = process
                .rare_opt()
                .map_or(0, |rare| rare.pending_internal_system_tasks.len());
            let pending_system_code_check_offset = queued_system_tasks
                .len()
                .checked_add(pending_system_gc_count)
                .expect("live system-task vectors fit in one address space");
            let mut system_tasks = Vec::new();
            system_tasks.try_reserve_exact(queued_system_tasks.len())?;
            system_tasks.extend(queued_system_tasks.iter().map(|task| {
                SelectedOwnerExitSystemTask {
                    request_id: crate::inbox::SelectedSystemTaskRequestId::Resident(
                        task.request_id,
                    ),
                    requester: task.requester.clone(),
                    kind: task.kind.clone(),
                }
            }));
            if let Some(rare) = process.rare_opt() {
                system_tasks.try_reserve_exact(pending_system_gc_count)?;
                system_tasks.extend(rare.pending_system_gc.iter().map(|task| {
                    SelectedOwnerExitSystemTask {
                        request_id: crate::inbox::SelectedSystemTaskRequestId::from_original(
                            &task.request_id,
                        ),
                        requester: task.requester.clone(),
                        kind: crate::SystemTaskKind::GarbageCollect {
                            mode: crate::GcRequest::Major,
                        },
                    }
                }));
                system_tasks.try_reserve_exact(pending_system_code_check_count)?;
                system_tasks.extend(rare.pending_system_code_checks.iter().map(|task| {
                    SelectedOwnerExitSystemTask {
                        request_id: crate::inbox::SelectedSystemTaskRequestId::from_original(
                            &task.request_id,
                        ),
                        requester: task.requester.clone(),
                        kind: crate::SystemTaskKind::CheckProcessCode {
                            module: task.module.clone(),
                        },
                    }
                }));
            }
            let mut links = process
                .rare_opt()
                .map_or_else(Vec::new, |rare| rare.links.sorted_values());
            for queued in &queued_relationships {
                if let crate::inbox::SelectedQueuedExitRelationship::Unlink { from, .. } = queued {
                    let unlinking_back = process
                        .rare_opt()
                        .is_some_and(|rare| rare.links_unlinking.contains_key(from));
                    if !unlinking_back {
                        links.retain(|linked| linked != from);
                    }
                }
            }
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
                    // An unpublished local request has no target half to
                    // withdraw. Its origin and options retire with this body.
                    .filter(|(reference, _)| {
                        rare.pending_local_monitor.as_ref() != Some(*reference)
                    })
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
            let suspending = process
                .rare_opt()
                .map_or_else(Vec::new, |rare| rare.suspending.keys().cloned().collect());
            let suspending_remote = process.rare_opt().map_or_else(Vec::new, |rare| {
                rare.suspending_remote.iter().cloned().collect()
            });
            let dist_busy_ports = process.rare_opt().map_or_else(Vec::new, |rare| {
                rare.dist_busy_ports.iter().cloned().collect()
            });
            let fiber_apply_runner = process.fiber_park().and_then(|park| match park {
                FiberPark::EvalPending { runner, .. } => runner.clone(),
                _ => None,
            });
            let dist_spawn_reply_count = process
                .rare_opt()
                .map_or(0, |rare| rare.dist_spawn_reply_state.len());
            let mut dist_spawn_replies = Vec::new();
            dist_spawn_replies.try_reserve_exact(dist_spawn_reply_count)?;
            if let Some(rare) = process.rare_opt() {
                dist_spawn_replies.extend(rare.dist_spawn_reply_state.iter().map(
                    |(request_ref, state)| SelectedOwnerExitDistSpawnReplySnapshot {
                        request_ref: request_ref.clone(),
                        peer_node: state.peer_node.clone(),
                        connection_epoch: state.connection_epoch.clone(),
                        link: state.link,
                        monitor: state.monitor,
                        unsent: pending_dist_spawn_request_refs.contains(request_ref),
                    },
                ));
            }
            let selected_monitor_tag_count = process
                .rare_opt()
                .map_or(0, |rare| rare.selected_monitor_tags.len());
            let mut selected_monitor_tag_refs = Vec::new();
            selected_monitor_tag_refs.try_reserve_exact(selected_monitor_tag_count)?;
            if let Some(rare) = process.rare_opt() {
                selected_monitor_tag_refs.extend(
                    rare.selected_monitor_tags
                        .iter()
                        .map(|(reference, _)| reference.clone()),
                );
            }
            Ok::<_, std::collections::TryReserveError>(SelectedOwnerExitSnapshot {
                links,
                monitors_in,
                monitors_out,
                port_monitors_out,
                suspended_by,
                suspending,
                suspending_remote,
                dist_busy_ports,
                fiber_apply_runner,
                trace: process.prepare_resident_seq_trace_for_exit(),
                queued_relationships,
                system_tasks,
                queued_system_tasks,
                queued_reply_order,
                queued_process_liveness_count,
                queued_introspect_count,
                queued_trace_change_count,
                pending_introspect_count,
                pending_system_gc_count,
                pending_system_code_check_count,
                pending_internal_system_task_count,
                pending_system_code_check_offset,
                pending_dist_spawn_request_refs,
                dist_spawn_replies,
                selected_monitor_tag_refs,
                mailbox_await_cleanup: process.selected_mailbox_await_status().and_then(
                    |(generation, _)| process.selected_mailbox_await_cleanup_snapshot(generation),
                ),
            })
        })
        .expect("the exact selected resident remains present during preflight");
    let snapshot = match snapshot {
        Ok(snapshot) => snapshot,
        Err(_) => return Err(SelectedOwnerExitPrepareError::Storage),
    };
    let timers = owner
        .with_resident(&exact_pid, Process::prepare_recipient_active_timer_snapshot)
        .ok_or(SelectedOwnerExitPrepareError::Storage)?
        .map_err(|_| SelectedOwnerExitPrepareError::Storage)?;
    let mut local_recipient_timer_refs = Vec::new();
    let mut recipient_timer_cancellations = Vec::new();
    local_recipient_timer_refs
        .try_reserve_exact(timers.len())
        .map_err(|_| SelectedOwnerExitPrepareError::Storage)?;
    recipient_timer_cancellations
        .try_reserve_exact(timers.len())
        .map_err(|_| SelectedOwnerExitPrepareError::Storage)?;
    for (reference, retirement) in timers {
        if retirement.is_retired() {
            continue;
        }
        if dreamvm_timer::arming_home_of_ref(&reference).unwrap_or(0)
            == owner.state().cross_sched_home().unwrap_or(0)
        {
            local_recipient_timer_refs.push(reference);
        } else {
            recipient_timer_cancellations.push(
                owner
                    .state()
                    .prepare_recipient_timer_cancellation(&exact_pid, reference, retirement)
                    .map_err(|_| SelectedOwnerExitPrepareError::Storage)?,
            );
        }
    }
    let introspect_retirement_count = snapshot
        .queued_introspect_count
        .checked_add(snapshot.pending_introspect_count)
        .ok_or(SelectedOwnerExitPrepareError::Storage)?;
    let mut trace_change_retirements = Vec::new();
    trace_change_retirements
        .try_reserve_exact(snapshot.queued_trace_change_count)
        .map_err(|_| SelectedOwnerExitPrepareError::Storage)?;
    let mut introspect_retirements = Vec::new();
    introspect_retirements
        .try_reserve_exact(introspect_retirement_count)
        .map_err(|_| SelectedOwnerExitPrepareError::Storage)?;
    // Origin monitors on a local target are retired by publishing a demonitor
    // to the target, which may be homed on another scheduler.
    let local_monitor_targets: Vec<&Pid> = snapshot
        .monitors_out
        .iter()
        .filter_map(|(_, target)| target.process_pid())
        .filter(|target| {
            **target != exact_pid && target.local_parts(&owner.state().identity_domain).is_some()
        })
        .collect();
    let local_relationship_publications =
        snapshot
            .queued_relationships
            .iter()
            .filter_map(|queued| match queued {
                crate::inbox::SelectedQueuedExitRelationship::Link { from }
                | crate::inbox::SelectedQueuedExitRelationship::Unlink { from, .. }
                | crate::inbox::SelectedQueuedExitRelationship::Monitor { by: from, .. }
                    if from.local_parts(&owner.state().identity_domain).is_some() =>
                {
                    Some(from)
                }
                _ => None,
            });
    let publication_count = snapshot
        .links
        .len()
        .checked_add(snapshot.monitors_in.len())
        .and_then(|count| count.checked_add(local_monitor_targets.len()))
        .and_then(|count| {
            count.checked_add(
                snapshot
                    .queued_relationships
                    .iter()
                    .filter(|queued| match queued {
                        crate::inbox::SelectedQueuedExitRelationship::Link { from }
                        | crate::inbox::SelectedQueuedExitRelationship::Unlink { from, .. }
                        | crate::inbox::SelectedQueuedExitRelationship::Monitor {
                            by: from, ..
                        } => from.local_parts(&owner.state().identity_domain).is_some(),
                        _ => false,
                    })
                    .count(),
            )
        })
        .ok_or(SelectedOwnerExitPrepareError::Storage)?;
    let mut publication_routes = Vec::new();
    publication_routes
        .try_reserve_exact(publication_count)
        .map_err(|_| SelectedOwnerExitPrepareError::Storage)?;
    for target in local_relationship_publications
        .chain(snapshot.links.iter())
        .chain(snapshot.monitors_in.iter().map(|(_, observer, _)| observer))
        .chain(local_monitor_targets.iter().copied())
    {
        publication_routes.push(
            owner
                .state()
                .prepare_resident_delivery_route(target)
                .map_err(|_| SelectedOwnerExitPrepareError::Storage)?,
        );
    }
    let mut publication_routes = publication_routes.into_iter();
    let mut system_task_routes = Vec::new();
    system_task_routes
        .try_reserve_exact(snapshot.system_tasks.len())
        .map_err(|_| SelectedOwnerExitPrepareError::Storage)?;
    for task in &snapshot.system_tasks {
        system_task_routes.push(
            owner
                .state()
                .prepare_resident_delivery_route(&task.requester)
                .map_err(|_| SelectedOwnerExitPrepareError::Storage)?,
        );
    }
    let mut system_task_routes = system_task_routes.into_iter();
    let mut prepared_exit_traces = Vec::new();
    prepared_exit_traces
        .try_reserve_exact(exit_traces.len())
        .map_err(|_| SelectedOwnerExitPrepareError::Storage)?;
    for request in exit_traces.iter() {
        let (destination, timestamp) = request.snapshot_parts();
        match destination {
            SelectedExitTraceDestination::Process(tracer) => {
                if let Some(route) = owner
                    .state()
                    .prepare_resident_delivery_route(&tracer)
                    .map_err(|_| SelectedOwnerExitPrepareError::Storage)?
                {
                    prepared_exit_traces.push(SelectedPreparedExitRoute::Process(route, timestamp));
                }
            }
            SelectedExitTraceDestination::Port(port) => {
                prepared_exit_traces.push(SelectedPreparedExitRoute::Port(port, timestamp));
            }
            SelectedExitTraceDestination::Module {
                module,
                state,
                flags,
            } => {
                prepared_exit_traces.push(SelectedPreparedExitRoute::Module {
                    module,
                    state,
                    flags,
                    timestamp,
                });
            }
        }
    }
    let mut prepared_exit_traces = prepared_exit_traces.into_iter();
    let suspend_release_count = snapshot
        .suspending
        .len()
        .checked_add(snapshot.suspending_remote.len())
        .and_then(|count| count.checked_add(snapshot.suspended_by.len()))
        .ok_or(SelectedOwnerExitPrepareError::Storage)?;
    let mut suspend_releases = Vec::new();
    suspend_releases
        .try_reserve_exact(suspend_release_count)
        .map_err(|_| SelectedOwnerExitPrepareError::Storage)?;
    for target in snapshot
        .suspending
        .iter()
        .chain(snapshot.suspending_remote.iter())
    {
        if let Some(release) = owner
            .state()
            .prepare_selected_owner_exit_suspend_release(&exact_pid, target)
            .map_err(|_| SelectedOwnerExitPrepareError::Storage)?
        {
            suspend_releases.push(release);
        }
    }
    for suspender in &snapshot.suspended_by {
        if let Some(route) = owner
            .state()
            .prepare_resident_delivery_route(suspender)
            .map_err(|_| SelectedOwnerExitPrepareError::Storage)?
        {
            let batch = crate::inbox::PreparedResidentSignalBatch::try_identity(
                crate::Signal::SuspendTargetGone {
                    target: exact_pid.clone(),
                },
            )
            .map_err(|_| SelectedOwnerExitPrepareError::Storage)?;
            suspend_releases.push(SelectedOwnerExitSuspendRelease::OriginGone(
                PreparedResidentSignalDelivery {
                    route: route.0,
                    batch: PreparedResidentDeliveryBatch::Signal(batch),
                },
            ));
        }
    }
    let mut fiber_apply_cancel =
        PreparedOwnedBatch::try_with_capacity(usize::from(snapshot.fiber_apply_runner.is_some()))
            .map_err(|_| SelectedOwnerExitPrepareError::Storage)?;
    if let Some(runner) = snapshot.fiber_apply_runner.as_ref() {
        fiber_apply_cancel.push_prepared(runner.clone());
    }
    let dist_spawn_cleanup_count = snapshot
        .dist_spawn_replies
        .iter()
        .filter(|reply| !reply.unsent && (reply.link || reply.monitor))
        .count();
    let dist_spawn_cleanup_reservation = owner
        .state()
        .try_reserve_selected_dist_spawn_cleanup(dist_spawn_cleanup_count)
        .map_err(|_| SelectedOwnerExitPrepareError::Storage)?;
    let distributed = owner.state().has_distribution_identity();
    let dist_wire_identity = distributed
        .then(|| owner.state().identity_domain.active_wire_identity().ok())
        .flatten();
    let identity_domain = owner.state().identity_domain.clone();
    // `system_limit` is the selected containment terminal for an exhausted
    // representation bound. Keep its second preparation rootless: retaining
    // a sequence-trace label here could reproduce the same failed inverse
    // detach and turn one bounded escalation into an unfinishable retry.
    let trace_parts = if kind == SelectedOwnerExitReasonKind::SystemLimit {
        None
    } else {
        snapshot.trace.as_ref().map(|trace| trace.fanout_parts())
    };
    let mut system_task_id_retirements = Vec::new();
    system_task_id_retirements
        .try_reserve_exact(
            snapshot
                .system_tasks
                .iter()
                .filter(|task| {
                    matches!(
                        task.request_id,
                        crate::inbox::SelectedSystemTaskRequestId::Owned(_)
                    )
                })
                .count(),
        )
        .map_err(|_| SelectedOwnerExitPrepareError::Storage)?;
    let mut selected_monitor_tags = Vec::new();
    #[cfg(feature = "test-observability")]
    if FAIL_NEXT_SELECTED_OWNER_EXIT_MONITOR_TAG_RESERVATION.with(|failure| failure.replace(false))
    {
        return Err(SelectedOwnerExitPrepareError::Storage);
    }
    selected_monitor_tags
        .try_reserve_exact(snapshot.selected_monitor_tag_refs.len())
        .map_err(|_| SelectedOwnerExitPrepareError::Storage)?;
    let mut detach = Some(detach);
    let prepared_close = owner
        .with_resident_and_state_mut(&exact_pid, |state, process| {
            state.prepare_selected_resident_close(
                &exact_pid,
                false,
                trace_lifecycle,
                |term_domain_lease, off_vm_count| {
                    let mut publications = Vec::new();
                    publications
                        .try_reserve_exact(publication_count)
                        .map_err(|_| SelectedOwnerExitPrepareCause::Storage)?;
                    let dist_cleanup_count = snapshot
                        .queued_relationships
                        .iter()
                        .filter(|queued| match queued {
                            crate::inbox::SelectedQueuedExitRelationship::Link { from }
                            | crate::inbox::SelectedQueuedExitRelationship::Monitor {
                                by: from,
                                ..
                            } => from.local_parts(&identity_domain).is_none(),
                            _ => false,
                        })
                        .count();
                    let mut dist_relationship_noprocs = Vec::new();
                    dist_relationship_noprocs
                        .try_reserve_exact(dist_cleanup_count)
                        .map_err(|_| SelectedOwnerExitPrepareCause::Storage)?;
                    let mut off_vm_reasons = Vec::new();
                    off_vm_reasons
                        .try_reserve_exact(off_vm_count)
                        .map_err(|_| SelectedOwnerExitPrepareCause::Storage)?;
                    let mut dist_spawn_replies = Vec::new();
                    dist_spawn_replies
                        .try_reserve_exact(snapshot.dist_spawn_replies.len())
                        .map_err(|_| SelectedOwnerExitPrepareCause::Storage)?;
                    for reply in &snapshot.dist_spawn_replies {
                        let needs_cleanup = !reply.unsent && (reply.link || reply.monitor);
                        let cleanup =
                            if needs_cleanup && kind != SelectedOwnerExitReasonKind::Abnormal {
                                Some(DistSpawnCleanupState {
                                    peer_node: reply.peer_node.clone(),
                                    connection_epoch: reply.connection_epoch.clone(),
                                    link: reply.link,
                                    monitor: reply.monitor,
                                    abandoned: false,
                                    exit_reason: Some(
                                        kind.portable()
                                            .ok_or(SelectedOwnerExitPrepareCause::Storage)?,
                                    ),
                                })
                            } else {
                                None
                            };
                        dist_spawn_replies.push(SelectedOwnerExitDistSpawnReply {
                            snapshot: reply.clone(),
                            cleanup,
                            state: None,
                        });
                    }

                    let noproc_cohort = || {
                        let mut roles = OwnedTermCohort::reserve_exact_storage(1)
                            .map_err(|_| SelectedOwnerExitPrepareCause::Storage)?;
                        roles.push(OwnedTerm::portable_atom(erly_symbols::Atom::known(
                            "noproc",
                        )));
                        OwnedTermCohort::from_preallocated(roles)
                            .map_err(|_| SelectedOwnerExitPrepareCause::Storage)
                    };
                    for queued in &snapshot.queued_relationships {
                        match queued {
                            crate::inbox::SelectedQueuedExitRelationship::Link { from } => {
                                if from.local_parts(&identity_domain).is_some() {
                                    publications.push(SelectedOwnerExitPublication::FixedRecipe(
                                publication_routes.next().expect(
                                    "each local queued relationship retains one prepared route",
                                ),
                                crate::inbox::PreparedResidentSignalBatch::try_recipe(
                                    crate::ResidentSignalPublicationRecipe::abnormal_exit(
                                        exact_pid.clone(),
                                        noproc_cohort()?,
                                        None,
                                        true,
                                        false,
                                        false,
                                    )
                                    .expect("noproc link cleanup retains one reason"),
                                )
                                .map_err(|_| SelectedOwnerExitPrepareCause::Storage)?,
                            ));
                                } else {
                                    dist_relationship_noprocs.push(Stamped::unstamped(
                                        PendingDistRelationshipNoproc::Link {
                                            local: exact_pid.clone(),
                                            remote: from.clone(),
                                        },
                                    ));
                                }
                            }
                            crate::inbox::SelectedQueuedExitRelationship::Unlink { from, id } => {
                                if from.local_parts(&identity_domain).is_some() {
                                    publications.push(SelectedOwnerExitPublication::Identity(
                                publication_routes.next().expect(
                                    "each local queued relationship retains one prepared route",
                                ),
                                crate::inbox::PreparedResidentSignalBatch::try_identity(
                                    Signal::UnlinkAck {
                                        from: exact_pid.clone(),
                                        id: *id,
                                    },
                                )
                                .map_err(|_| SelectedOwnerExitPrepareCause::Storage)?,
                            ));
                                }
                                // The selected connection owns the remote
                                // DOP_UNLINK_ID_ACK. It removes the exact dist-link
                                // pair and emits the acknowledgement before admitting
                                // this event, so exit cleanup only releases the event.
                            }
                            crate::inbox::SelectedQueuedExitRelationship::Monitor {
                                ref_id,
                                by,
                                registered_name,
                            } => {
                                let object = registered_name.clone().map_or_else(
                                    || crate::MonitorObject::Pid(exact_pid.clone()),
                                    |name| crate::MonitorObject::Name {
                                        name,
                                        node: local_node.clone(),
                                    },
                                );
                                if by.local_parts(&identity_domain).is_some() {
                                    publications.push(SelectedOwnerExitPublication::FixedRecipe(
                                publication_routes.next().expect(
                                    "each local queued relationship retains one prepared route",
                                ),
                                crate::inbox::PreparedResidentSignalBatch::try_recipe(
                                    crate::ResidentSignalPublicationRecipe::down(
                                        ref_id.clone(),
                                        object,
                                        noproc_cohort()?,
                                    )
                                    .expect("noproc monitor cleanup retains one reason"),
                                )
                                .map_err(|_| SelectedOwnerExitPrepareCause::Storage)?,
                            ));
                                } else {
                                    dist_relationship_noprocs.push(Stamped::unstamped(
                                        PendingDistRelationshipNoproc::Monitor {
                                            local: exact_pid.clone(),
                                            watcher: by.clone(),
                                            ref_: ref_id.clone(),
                                        },
                                    ));
                                }
                            }
                            crate::inbox::SelectedQueuedExitRelationship::UnlinkAck
                            | crate::inbox::SelectedQueuedExitRelationship::Demonitor => {}
                        }
                    }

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
                            .checked_add(prepared_exit_traces.len())
                            .and_then(|count| count.checked_add(supplemental.count()))
                            .and_then(|count| count.checked_add(snapshot.links.len()))
                            .and_then(|count| count.checked_add(snapshot.monitors_in.len()))
                            .and_then(|count| count.checked_add(usize::from(distributed)))
                            .and_then(|count| count.checked_add(dist_spawn_cleanup_count))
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
                            std::iter::repeat_with(|| SelectedOwnerExitDestination::Trace)
                                .take(prepared_exit_traces.len()),
                        );
                        if supplemental.startup_close {
                            destinations.push(SelectedOwnerExitDestination::StartupClose);
                        }
                        if supplemental.rust_host_callback {
                            destinations.push(SelectedOwnerExitDestination::RustHostCallback);
                        }
                        if supplemental.rust_host_attachment {
                            destinations.push(SelectedOwnerExitDestination::RustHostAttachment);
                        }
                        destinations.extend(
                            snapshot
                                .links
                                .iter()
                                .cloned()
                                .map(SelectedOwnerExitDestination::Link),
                        );
                        destinations.extend(snapshot.monitors_in.iter().map(
                            |(reference, _, object)| SelectedOwnerExitDestination::Monitor {
                                reference: reference.clone(),
                                object: object.clone(),
                            },
                        ));
                        if distributed {
                            destinations.push(SelectedOwnerExitDestination::Distribution);
                        }
                        destinations.extend(
                            dist_spawn_replies
                                .iter()
                                .enumerate()
                                .filter(|(_, reply)| {
                                    !reply.snapshot.unsent
                                        && (reply.snapshot.link || reply.snapshot.monitor)
                                })
                                .map(|(index, _)| {
                                    SelectedOwnerExitDestination::DistSpawnCleanup(index)
                                }),
                        );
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
                    let root_count =
                        usize::from(abnormal_reason.is_some()) + usize::from(trace_parts.is_some());
                    roots
                        .try_reserve_exact(root_count)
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
                        arities.push(
                            NonZeroUsize::new(arity).expect("owner-exit arities are nonzero"),
                        );
                    }

                    let mut system_task_roots = Vec::new();
                    system_task_roots
                        .try_reserve_exact(snapshot.system_tasks.len())
                        .map_err(|_| SelectedOwnerExitPrepareCause::Storage)?;
                    system_task_roots.extend(
                        snapshot
                            .system_tasks
                            .iter()
                            .filter_map(|task| task.request_id.resident_word()),
                    );
                    let (fanout, system_task_ids) =
                        if destinations.is_empty() && system_task_roots.is_empty() {
                            (None, None)
                        } else {
                            detach
                                .take()
                                .expect("one owner-exit preparation detaches its sources once")(
                                term_domain_lease,
                                SelectedOwnerExitDetachRequest {
                                    roots,
                                    destination_arities: arities,
                                    system_task_roots,
                                },
                            )
                            .map_err(SelectedOwnerExitPrepareCause::Detach)?
                            .into_parts()
                        };
                    let mut cohorts = fanout.map(OwnedTermFanout::into_cohorts);
                    let mut system_task_ids = system_task_ids.map(OwnedTermCohort::into_terms);
                    let mut queued_system_task_failures = Vec::new();
                    queued_system_task_failures
                        .try_reserve_exact(snapshot.queued_system_tasks.len())
                        .map_err(|_| SelectedOwnerExitPrepareCause::Storage)?;
                    let mut system_task_failures = Vec::new();
                    system_task_failures
                        .try_reserve_exact(snapshot.pending_system_gc_count)
                        .map_err(|_| SelectedOwnerExitPrepareCause::Storage)?;
                    let mut pending_system_code_check_failures = Vec::new();
                    pending_system_code_check_failures
                        .try_reserve_exact(snapshot.pending_system_code_check_count)
                        .map_err(|_| SelectedOwnerExitPrepareCause::Storage)?;
                    for (index, task) in snapshot.system_tasks.iter().enumerate() {
                        let request_id = match &task.request_id {
                            crate::inbox::SelectedSystemTaskRequestId::Resident(_) => {
                                system_task_ids.as_mut().and_then(Iterator::next).expect(
                                    "each resident system task detaches one request identifier",
                                )
                            }
                            crate::inbox::SelectedSystemTaskRequestId::Owned(owned) => {
                                owned.clone()
                            }
                        };
                        let failure = system_task_routes
                            .next()
                            .expect("each selected system task retains one prepared route")
                            .map(|route| {
                                route.prepare_system_task_reply(request_id, &task.kind, false)
                            })
                            .transpose()
                            .map_err(|_| SelectedOwnerExitPrepareCause::Storage)?;
                        if index < snapshot.queued_system_tasks.len() {
                            queued_system_task_failures.push(failure);
                        } else if index < snapshot.pending_system_code_check_offset {
                            if let Some(failure) = failure {
                                system_task_failures.push(failure);
                            }
                        } else {
                            pending_system_code_check_failures.push(failure);
                        }
                    }
                    assert_eq!(
                        pending_system_code_check_failures.len(),
                        snapshot.pending_system_code_check_count,
                        "owner exit retains one public CPC publication slot per accepted request"
                    );
                    assert!(
                        system_task_ids
                            .as_mut()
                            .is_none_or(|request_ids| request_ids.next().is_none()),
                        "the system-task detach has no surplus request identifier"
                    );
                    assert!(
                        system_task_routes.next().is_none(),
                        "every system task consumes one prepared route"
                    );
                    let mut process_liveness_failures = Vec::new();
                    process_liveness_failures
                        .try_reserve_exact(snapshot.queued_process_liveness_count)
                        .map_err(|_| SelectedOwnerExitPrepareCause::Storage)?;
                    let mut pending_internal_system_task_failures = Vec::new();
                    pending_internal_system_task_failures
                        .try_reserve_exact(snapshot.pending_internal_system_task_count)
                        .map_err(|_| SelectedOwnerExitPrepareCause::Storage)?;
                    let mut introspect_failures = Vec::new();
                    introspect_failures
                        .try_reserve_exact(
                            snapshot
                                .queued_introspect_count
                                .checked_add(snapshot.pending_introspect_count)
                                .ok_or(SelectedOwnerExitPrepareCause::Storage)?,
                        )
                        .map_err(|_| SelectedOwnerExitPrepareCause::Storage)?;
                    let trace_metadata = trace_parts.as_ref().map(|(_, metadata)| metadata.clone());
                    let mut external_reason = kind.portable();
                    let mut exit_trace_deliveries = Vec::new();
                    exit_trace_deliveries
                        .try_reserve_exact(prepared_exit_traces.len())
                        .map_err(|_| SelectedOwnerExitPrepareCause::Storage)?;
                    if kind != SelectedOwnerExitReasonKind::Abnormal {
                        for route in prepared_exit_traces.by_ref() {
                            let reason = kind
                                .portable()
                                .expect("a scalar exit has one portable trace reason");
                            exit_trace_deliveries.push(match route {
                                SelectedPreparedExitRoute::Process(route, timestamp) => {
                                    SelectedPreparedExitTrace::Process(
                                        route
                                            .prepare_exit_trace(
                                                reason,
                                                exact_pid.clone(),
                                                timestamp,
                                            )
                                            .map_err(|_| SelectedOwnerExitPrepareCause::Storage)?,
                                    )
                                }
                                SelectedPreparedExitRoute::Module {
                                    module,
                                    state,
                                    flags,
                                    timestamp,
                                } => SelectedPreparedExitTrace::Module {
                                    module,
                                    state,
                                    flags,
                                    parts: crate::inbox::ResidentTracePortParts::Exit {
                                        tracee: exact_pid.clone(),
                                        reason,
                                        timestamp,
                                    },
                                },
                                SelectedPreparedExitRoute::Port(port, timestamp) => {
                                    SelectedPreparedExitTrace::Port {
                                        port,
                                        parts: crate::inbox::ResidentTracePortParts::Exit {
                                            tracee: exact_pid.clone(),
                                            reason,
                                            timestamp,
                                        },
                                    }
                                }
                            });
                        }
                    }
                    let mut startup_close_reason = if supplemental.startup_close {
                        kind.portable().map(SelectedStartupCloseReason)
                    } else {
                        None
                    };
                    let mut rust_host_callback_reason = if supplemental.rust_host_callback {
                        kind.portable().map(SelectedRustHostCallbackReason)
                    } else {
                        None
                    };
                    let mut rust_host_attachment_reason = if supplemental.rust_host_attachment {
                        kind.portable().map(SelectedRustHostAttachmentReason)
                    } else {
                        None
                    };
                    let mut dist_link_exit =
                        if distributed && kind != SelectedOwnerExitReasonKind::Abnormal {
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
                            SelectedOwnerExitDestination::Trace => {
                                let route = prepared_exit_traces
                                    .next()
                                    .expect("each trace destination retains one prepared route");
                                let reason = one_owned_role(cohort);
                                exit_trace_deliveries.push(match route {
                                    SelectedPreparedExitRoute::Process(route, timestamp) => {
                                        SelectedPreparedExitTrace::Process(
                                            route
                                                .prepare_exit_trace(
                                                    reason,
                                                    exact_pid.clone(),
                                                    timestamp,
                                                )
                                                .map_err(|_| {
                                                    SelectedOwnerExitPrepareCause::Storage
                                                })?,
                                        )
                                    }
                                    SelectedPreparedExitRoute::Module {
                                        module,
                                        state,
                                        flags,
                                        timestamp,
                                    } => SelectedPreparedExitTrace::Module {
                                        module,
                                        state,
                                        flags,
                                        parts: crate::inbox::ResidentTracePortParts::Exit {
                                            tracee: exact_pid.clone(),
                                            reason,
                                            timestamp,
                                        },
                                    },
                                    SelectedPreparedExitRoute::Port(port, timestamp) => {
                                        SelectedPreparedExitTrace::Port {
                                            port,
                                            parts: crate::inbox::ResidentTracePortParts::Exit {
                                                tracee: exact_pid.clone(),
                                                reason,
                                                timestamp,
                                            },
                                        }
                                    }
                                });
                            }
                            SelectedOwnerExitDestination::StartupClose => {
                                startup_close_reason =
                                    Some(SelectedStartupCloseReason(one_owned_role(cohort)));
                            }
                            SelectedOwnerExitDestination::RustHostCallback => {
                                rust_host_callback_reason =
                                    Some(SelectedRustHostCallbackReason(one_owned_role(cohort)));
                            }
                            SelectedOwnerExitDestination::RustHostAttachment => {
                                rust_host_attachment_reason =
                                    Some(SelectedRustHostAttachmentReason(one_owned_role(cohort)));
                            }
                            SelectedOwnerExitDestination::Link(_target) => {
                                let recipe = selected_link_exit_recipe(
                                    kind,
                                    exact_pid.clone(),
                                    Some(cohort),
                                    trace_metadata.clone(),
                                );
                                publications.push(SelectedOwnerExitPublication::OwnerReasonRecipe(
                                    publication_routes
                                        .next()
                                        .expect("each established link retains one prepared route"),
                                    crate::inbox::PreparedResidentSignalBatch::try_recipe(recipe)
                                        .map_err(|_| SelectedOwnerExitPrepareCause::Storage)?,
                                ));
                            }
                            SelectedOwnerExitDestination::Monitor { reference, object } => {
                                let recipe = crate::ResidentSignalPublicationRecipe::down(
                                    reference, object, cohort,
                                )
                                .expect("a monitor destination retains one reason role");
                                publications.push(SelectedOwnerExitPublication::OwnerReasonRecipe(
                                    publication_routes
                                        .next()
                                        .expect("each inbound monitor retains one prepared route"),
                                    crate::inbox::PreparedResidentSignalBatch::try_recipe(recipe)
                                        .map_err(|_| SelectedOwnerExitPrepareCause::Storage)?,
                                ));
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
                            SelectedOwnerExitDestination::DistSpawnCleanup(index) => {
                                let reply = dist_spawn_replies.get_mut(index).expect(
                                    "each cleanup destination retains its reply census entry",
                                );
                                debug_assert!(reply.cleanup.is_none());
                                reply.cleanup = Some(DistSpawnCleanupState {
                                    peer_node: reply.snapshot.peer_node.clone(),
                                    connection_epoch: reply.snapshot.connection_epoch.clone(),
                                    link: reply.snapshot.link,
                                    monitor: reply.snapshot.monitor,
                                    abandoned: false,
                                    exit_reason: Some(one_owned_role(cohort)),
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
                        for _target in &snapshot.links {
                            publications.push(SelectedOwnerExitPublication::OwnerReasonRecipe(
                                publication_routes
                                    .next()
                                    .expect("each established link retains one prepared route"),
                                crate::inbox::PreparedResidentSignalBatch::try_recipe(
                                    selected_link_exit_recipe(kind, exact_pid.clone(), None, None),
                                )
                                .map_err(|_| SelectedOwnerExitPrepareCause::Storage)?,
                            ));
                        }
                    }
                    if kind != SelectedOwnerExitReasonKind::Abnormal {
                        for (reference, _observer, object) in &snapshot.monitors_in {
                            let recipe = crate::ResidentSignalPublicationRecipe::down(
                                reference.clone(),
                                object.clone(),
                                kind.scalar_cohort()
                                    .map_err(|_| SelectedOwnerExitPrepareCause::Storage)?,
                            )
                            .expect("a scalar monitor reason has one exact root");
                            publications.push(SelectedOwnerExitPublication::OwnerReasonRecipe(
                                publication_routes
                                    .next()
                                    .expect("each inbound monitor retains one prepared route"),
                                crate::inbox::PreparedResidentSignalBatch::try_recipe(recipe)
                                    .map_err(|_| SelectedOwnerExitPrepareCause::Storage)?,
                            ));
                        }
                    }
                    for (reference, target) in &snapshot.monitors_out {
                        let Some(target) = target.process_pid() else {
                            continue;
                        };
                        if *target == exact_pid || target.local_parts(&identity_domain).is_none() {
                            continue;
                        }
                        publications.push(SelectedOwnerExitPublication::Identity(
                            publication_routes
                                .next()
                                .expect("each local origin monitor retains one prepared route"),
                            crate::inbox::PreparedResidentSignalBatch::try_identity(
                                Signal::Demonitor {
                                    ref_id: reference.clone(),
                                },
                            )
                            .map_err(|_| SelectedOwnerExitPrepareCause::Storage)?,
                        ));
                    }
                    assert!(
                        publication_routes.next().is_none(),
                        "every local owner-exit destination consumes one prepared route"
                    );
                    let dist_relationship_noprocs =
                        PreparedOwnedBatch::try_from_vec(dist_relationship_noprocs)
                            .map_err(|_| SelectedOwnerExitPrepareCause::Storage)?;
                    let dist_link_exit_batch =
                        PreparedOwnedBatch::try_with_capacity(usize::from(distributed))
                            .map_err(|_| SelectedOwnerExitPrepareCause::Storage)?;
                    let remote_monitor_count = snapshot
                        .monitors_out
                        .iter()
                        .filter(|(_, target)| {
                            target
                                .process_pid()
                                .is_none_or(|target| target.local_parts(&identity_domain).is_none())
                        })
                        .count();
                    let dist_demonitors =
                        PreparedOwnedBatch::try_with_capacity(remote_monitor_count)
                            .map_err(|_| SelectedOwnerExitPrepareCause::Storage)?;
                    let mut detached = SelectedOwnerExitDetached {
                        external_reason: external_reason
                            .expect("every owner exit retains one external cleanup reason"),
                        startup_close_reason,
                        rust_host_callback_reason,
                        rust_host_attachment_reason,
                        publications,
                        dist_link_exit,
                        off_vm_reasons,
                        dist_relationship_noprocs,
                        dist_link_exit_batch,
                        dist_demonitors,
                        dist_spawn_replies,
                        queued_system_task_failures,
                        system_task_failures,
                        pending_system_code_check_failures,
                        process_liveness_failures,
                        pending_internal_system_task_failures,
                        introspect_failures,
                        exit_traces: exit_trace_deliveries,
                    };
                    if let Some(replacement) = preselection_replacement.take()
                        && let Err(failure) = replace_selected_owner_exit_reason_owners(
                            replacement,
                            &mut detached.external_reason,
                            detached.startup_close_reason.as_mut(),
                            detached.rust_host_callback_reason.as_mut(),
                            detached.rust_host_attachment_reason.as_mut(),
                            &mut detached.publications,
                            &mut detached.dist_link_exit,
                            &mut detached.off_vm_reasons,
                            &mut detached.dist_spawn_replies,
                            &mut detached.exit_traces,
                        )
                    {
                        let retryable = failure.is_retryable_storage();
                        *preselection_replacement = Some(failure.into_replacement());
                        return Err(SelectedOwnerExitPrepareCause::Replacement { retryable });
                    }
                    let mut off_vm_callers = Vec::new();
                    off_vm_callers
                        .try_reserve_exact(off_vm_count)
                        .map_err(|_| SelectedOwnerExitPrepareCause::Storage)?;
                    Ok((detached, off_vm_callers))
                },
                || {
                    let claim = process
                        .take_generation_claim()
                        .expect("a selected resident owns its published generation");
                    assert_eq!(claim.generation(), generation);
                    claim
                },
            )
        })
        .expect("the selected resident remains owned during close preparation");
    let (close, detached) = match prepared_close {
        Ok(prepared) => prepared,
        Err(SelectedOwnerExitPrepareCause::Storage) => {
            return Err(SelectedOwnerExitPrepareError::Storage);
        }
        Err(SelectedOwnerExitPrepareCause::Detach(error)) => {
            return Err(SelectedOwnerExitPrepareError::Detach { error });
        }
        Err(SelectedOwnerExitPrepareCause::Replacement { retryable }) => {
            return Err(SelectedOwnerExitPrepareError::Replacement { retryable });
        }
    };
    exit_traces.clear();

    exit_box[0] = Some(PreparedSelectedOwnerExitInner {
        timer_cancellations: None,
        local_recipient_timer_refs,
        recipient_timer_cancellations,
        pid: exact_pid,
        close,
        external_reason: Some(detached.external_reason),
        startup_close_reason: detached.startup_close_reason,
        rust_host_callback_reason: detached.rust_host_callback_reason,
        rust_host_attachment_reason: detached.rust_host_attachment_reason,
        publications: detached.publications,
        dist_link_exit: detached.dist_link_exit,
        off_vm_reasons: detached.off_vm_reasons,
        dist_relationship_noprocs: detached.dist_relationship_noprocs,
        dist_link_exit_batch: detached.dist_link_exit_batch,
        dist_demonitors: detached.dist_demonitors,
        dist_wire_identity,
        monitors_out: snapshot.monitors_out,
        mailbox_await_cleanup: snapshot.mailbox_await_cleanup,
        port_monitors_out: snapshot.port_monitors_out,
        suspended_by: snapshot.suspended_by,
        suspend_releases,
        dist_busy_ports: snapshot.dist_busy_ports,
        fiber_apply_cancel,
        queued_reply_order: snapshot.queued_reply_order,
        queued_system_task_failures: detached.queued_system_task_failures,
        system_task_failures: detached.system_task_failures,
        system_task_id_retirements,
        pending_system_code_check_failures: detached.pending_system_code_check_failures,
        process_liveness_failures: detached.process_liveness_failures,
        pending_internal_system_task_failures: detached.pending_internal_system_task_failures,
        introspect_failures: detached.introspect_failures,
        introspect_retirements,
        trace_change_retirements,
        exit_traces: detached.exit_traces,
        lifecycle: Some(PreparedSelectedOwnerExitLifecycle {
            status_reason,
            trace: snapshot.trace,
            queued_relationships: snapshot.queued_relationships,
            queued_system_tasks: snapshot.queued_system_tasks,
            queued_process_liveness_count: snapshot.queued_process_liveness_count,
            queued_introspect_count: snapshot.queued_introspect_count,
            queued_trace_change_count: snapshot.queued_trace_change_count,
            pending_introspect_count: snapshot.pending_introspect_count,
            pending_system_gc_count: snapshot.pending_system_gc_count,
            pending_system_code_check_count: snapshot.pending_system_code_check_count,
            pending_internal_system_task_count: snapshot.pending_internal_system_task_count,
            pending_dist_spawn_request_refs: snapshot.pending_dist_spawn_request_refs,
            dist_spawn_replies: detached.dist_spawn_replies,
            selected_monitor_tag_refs: snapshot.selected_monitor_tag_refs,
            selected_monitor_tags,
            dist_spawn_cleanup_reservation,
        }),
    });
    handoff(PreparedSelectedOwnerExit(exit_box));
    Ok(true)
}

/// Commit process-local lifecycle state after the close carrier is armed.
///
/// Preparation returns the complete directory close and destination carriers
/// before this mutation begins. The scheduler must retain that close in an
/// unwind guard while calling this function, so a relationship or status
/// invariant can only redirect the already-owned transaction to containment.
#[doc(hidden)]
pub fn commit_prepared_selected_owner_exit_lifecycle(
    owner: &mut impl ResidentOwner,
    prepared: &mut PreparedSelectedOwnerExit,
) -> std::thread::Result<()> {
    let PreparedSelectedOwnerExitInner {
        ref mut timer_cancellations,
        ref mut system_task_id_retirements,
        ref pid,
        ref mut process_liveness_failures,
        ref mut pending_internal_system_task_failures,
        ref mut introspect_failures,
        ref mut introspect_retirements,
        ref mut trace_change_retirements,
        lifecycle: ref mut lifecycle_slot,
        ..
    } = *prepared.0[0]
        .as_mut()
        .expect("prepared selected owner exit contains inner state");
    let lifecycle = lifecycle_slot
        .as_mut()
        .expect("one prepared owner exit commits lifecycle once");
    let mut first = None;
    for request_ref in &lifecycle.pending_dist_spawn_request_refs {
        let position = owner
            .state()
            .pending_dist_spawn_requests
            .iter()
            .position(|request| request.from == *pid && request.request_ref == *request_ref)
            .expect("the selected owner-exit request census remains exact until commit");
        let request = owner
            .state_mut()
            .pending_dist_spawn_requests
            .remove(position);
        retain_first_selected_incident(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(request))),
            &mut first,
        );
    }
    owner
        .with_resident_mut(pid, |process| {
            process.commit_selected_exit_process_liveness(
                lifecycle.queued_process_liveness_count,
                lifecycle.pending_internal_system_task_count,
                process_liveness_failures,
                pending_internal_system_task_failures,
            );
            process.inbox.commit_selected_exit_trace_changes(
                lifecycle.queued_trace_change_count,
                trace_change_retirements,
            );
            process.commit_selected_exit_introspect(
                lifecycle.queued_introspect_count,
                lifecycle.pending_introspect_count,
                introspect_retirements,
            );
            process.commit_selected_exit_system_tasks(&lifecycle.queued_system_tasks);
            let observed_pending_gc = process
                .rare_opt()
                .map_or(0, |rare| rare.pending_system_gc.len());
            let observed_pending_code = process
                .rare_opt()
                .map_or(0, |rare| rare.pending_system_code_checks.len());
            assert_eq!(
                observed_pending_gc, lifecycle.pending_system_gc_count,
                "selected exit commits the exact pending system-GC census"
            );
            assert_eq!(
                observed_pending_code, lifecycle.pending_system_code_check_count,
                "selected exit commits the exact pending code-check census"
            );
            if observed_pending_gc != 0 || observed_pending_code != 0 {
                let rare = process.rare_mut();
                let owned = rare
                    .pending_system_gc
                    .iter()
                    .filter(|task| {
                        matches!(task.request_id, crate::PendingSystemTaskRequestId::Owned(_))
                    })
                    .count()
                    + rare
                        .pending_system_code_checks
                        .iter()
                        .filter(|task| {
                            matches!(task.request_id, crate::PendingSystemTaskRequestId::Owned(_))
                        })
                        .count();
                assert!(
                    system_task_id_retirements
                        .capacity()
                        .saturating_sub(system_task_id_retirements.len())
                        >= owned,
                    "selected exit preadmits every original owned pending identifier"
                );
                for task in rare.pending_system_gc.drain(..) {
                    if let crate::PendingSystemTaskRequestId::Owned(owned) = task.request_id {
                        system_task_id_retirements.push(owned);
                    }
                }
                for task in rare.pending_system_code_checks.drain(..) {
                    if let crate::PendingSystemTaskRequestId::Owned(owned) = task.request_id {
                        system_task_id_retirements.push(owned);
                    }
                }
            }
            for queued in &lifecycle.queued_relationships {
                if let crate::inbox::SelectedQueuedExitRelationship::Unlink { from, .. } = queued {
                    let unlinking_back = process
                        .rare_opt()
                        .is_some_and(|rare| rare.links_unlinking.contains_key(from));
                    if !unlinking_back {
                        let rare = process.rare_mut();
                        rare.links.remove(from);
                        rare.priority_links.remove(from);
                    }
                }
            }
            process.commit_selected_exit_relationships(&lifecycle.queued_relationships);
            if let Some(trace) = lifecycle.trace.take() {
                process.commit_resident_seq_trace_for_exit(trace);
            }
            if !lifecycle.dist_spawn_replies.is_empty()
                || !lifecycle.selected_monitor_tag_refs.is_empty()
            {
                let rare = process
                    .rare_opt_mut()
                    .expect("the selected owner-exit cold-state census remains resident");
                for reply in &mut lifecycle.dist_spawn_replies {
                    let state = rare
                        .dist_spawn_reply_state
                        .remove(&reply.snapshot.request_ref)
                        .expect("the selected owner-exit reply-state census remains exact");
                    assert_eq!(state.peer_node, reply.snapshot.peer_node);
                    assert_eq!(state.link, reply.snapshot.link);
                    assert_eq!(state.monitor, reply.snapshot.monitor);
                    reply.state = Some(state);
                }
                for reference in &lifecycle.selected_monitor_tag_refs {
                    lifecycle.selected_monitor_tags.push(
                        rare.selected_monitor_tags
                            .remove(reference)
                            .expect("the selected owner-exit monitor-tag census remains exact"),
                    );
                }
            }
            assert!(
                timer_cancellations.is_none(),
                "one selected close withdraws original timer custody once"
            );
            *timer_cancellations = process.take_prepared_timer_cancellations_for_close();
            process.transition_to_exiting(lifecycle.status_reason.clone());
        })
        .expect("the selected resident remains seated until lifecycle commit");
    for reply in &mut lifecycle.dist_spawn_replies {
        let state = reply
            .state
            .take()
            .expect("the selected owner-exit commit withdraws every reply owner once");
        retain_first_selected_incident(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(state))),
            &mut first,
        );
        if let Some(cleanup) = reply.cleanup.take()
            && let Err(cleanup) = owner.state().commit_selected_dist_spawn_cleanup(
                &mut lifecycle.dist_spawn_cleanup_reservation,
                pid.clone(),
                reply.snapshot.request_ref.clone(),
                cleanup,
            )
        {
            retain_first_selected_incident(
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(cleanup))),
                &mut first,
            );
        }
    }
    for tag in lifecycle.selected_monitor_tags.drain(..) {
        retain_first_selected_incident(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(tag))),
            &mut first,
        );
    }
    for retired in trace_change_retirements.drain(..) {
        let crate::SelectedTraceChangeRequest {
            request,
            session,
            admission,
            probe,
            ack,
        } = retired;
        let retired = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            drop((request, session));
        }));
        let probe_retired = probe.map_or(Ok(()), |probe| probe.retire());
        let admission_retired = admission.map_or(Ok(()), |admission| admission.retire());
        let outcome = if retired.is_ok() && probe_retired.is_ok() && admission_retired.is_ok() {
            dreamvm_error::SelectedTraceChangeOutcome::TargetGone
        } else {
            dreamvm_error::SelectedTraceChangeOutcome::Retired
        };
        retain_first_selected_incident(retired, &mut first);
        retain_first_selected_incident(probe_retired, &mut first);
        retain_first_selected_incident(admission_retired, &mut first);
        retain_first_selected_incident(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| ack.complete(outcome))),
            &mut first,
        );
    }
    for retired in introspect_retirements.drain(..) {
        let (reply, source_drop) = retired.into_parts();
        introspect_failures.push(reply);
        retain_first_selected_incident(source_drop, &mut first);
    }
    *lifecycle_slot = None;
    first.map_or(Ok(()), Err)
}

/// Publish one fully prepared selected owner-exit relationship transaction.
///
/// Scheduler-owned ports, sockets, ETS, and resource hooks run first while
/// borrowing [`PreparedSelectedOwnerExit::external_reason`]. This terminal
/// then retires process-owned relationship halves, stages every destination
/// recipe through its exact arrival route, and consumes the close authority.
#[doc(hidden)]
pub(super) fn retire_caught_incident_contained(payload: Box<dyn std::any::Any + Send>) {
    if let Err(replacement) =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(payload)))
    {
        std::mem::forget(replacement);
    }
}

pub(super) fn retain_first_selected_incident<T>(
    result: std::thread::Result<T>,
    first: &mut Option<Box<dyn std::any::Any + Send>>,
) {
    if let Err(payload) = result {
        if first.is_none() {
            *first = Some(payload);
        } else {
            retire_caught_incident_contained(payload);
        }
    }
}

#[doc(hidden)]
pub fn commit_selected_owner_exit(
    owner: &mut impl ResidentOwner,
    prepared: PreparedSelectedOwnerExit,
) -> (ResidentRetirement, std::thread::Result<()>) {
    if prepared.lifecycle.is_some()
        || prepared.startup_close_reason.is_some()
        || prepared.rust_host_callback_reason.is_some()
        || prepared.rust_host_attachment_reason.is_some()
    {
        return contain_prepared_selected_owner_exit(owner, prepared);
    }
    let [inner] = *prepared.0;
    let PreparedSelectedOwnerExitInner {
        timer_cancellations,
        local_recipient_timer_refs,
        recipient_timer_cancellations,
        pid,
        mut close,
        external_reason: _,
        startup_close_reason: _,
        rust_host_callback_reason: _,
        rust_host_attachment_reason: _,
        publications,
        dist_link_exit,
        off_vm_reasons,
        dist_relationship_noprocs,
        mut dist_link_exit_batch,
        mut dist_demonitors,
        dist_wire_identity,
        monitors_out,
        mailbox_await_cleanup,
        port_monitors_out: _,
        suspended_by,
        suspend_releases,
        dist_busy_ports,
        fiber_apply_cancel,
        queued_reply_order,
        queued_system_task_failures,
        system_task_failures,
        system_task_id_retirements,
        pending_system_code_check_failures,
        process_liveness_failures,
        pending_internal_system_task_failures,
        introspect_failures,
        introspect_retirements,
        trace_change_retirements,
        exit_traces,
        lifecycle: _,
    } = inner.expect("prepared selected owner exit contains inner state");
    assert!(
        trace_change_retirements.is_empty(),
        "committed exit retires every trace-change transfer before publication"
    );
    assert!(
        introspect_retirements.is_empty(),
        "committed owner exit retires every introspection source before publication"
    );

    let mut incident = None;
    for original in system_task_id_retirements {
        retain_first_selected_incident(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(original))),
            &mut incident,
        );
    }
    for failure in introspect_failures {
        let published = commit_prepared_resident_signal_delivery(owner, failure);
        retain_first_selected_incident(published, &mut incident);
    }
    for trace in exit_traces {
        match trace {
            SelectedPreparedExitTrace::Process(trace) => {
                let published = commit_prepared_resident_signal_delivery(owner, trace);
                retain_first_selected_incident(published, &mut incident);
            }
            SelectedPreparedExitTrace::Port { .. } | SelectedPreparedExitTrace::Module { .. } => {
                retain_first_selected_incident(
                    Err::<(), _>(Box::new(
                        "selected port exit trace requires scheduler port authority",
                    ) as Box<dyn std::any::Any + Send>),
                    &mut incident,
                )
            }
        }
    }
    let cleanup = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        cleanup_prepared_selected_owner_exit_metadata(
            owner,
            &pid,
            &monitors_out,
            mailbox_await_cleanup,
            timer_cancellations,
            local_recipient_timer_refs,
            recipient_timer_cancellations,
            suspended_by,
            suspend_releases,
            dist_busy_ports,
            fiber_apply_cancel,
            &mut dist_demonitors,
        )
    }));
    let cleanup = match cleanup {
        Ok(cleanup) => cleanup,
        Err(incident) => Err(incident),
    };
    retain_first_selected_incident(cleanup, &mut incident);

    let mut queued_system_tasks = queued_system_task_failures.into_iter();
    let mut queued_boolean = process_liveness_failures.into_iter();
    for position in queued_reply_order {
        let published = match position {
            crate::inbox::SelectedQueuedExitReplyOrder::SystemTask => queued_system_tasks
                .next()
                .expect("owner-exit order retains each queued public system task")
                .map(|failure| commit_prepared_resident_signal_delivery(owner, failure)),
            crate::inbox::SelectedQueuedExitReplyOrder::ProcessLiveness => {
                Some(commit_prepared_resident_signal_delivery(
                    owner,
                    queued_boolean
                        .next()
                        .expect("owner-exit order retains each queued Boolean reply"),
                ))
            }
        };
        if let Some(published) = published {
            retain_first_selected_incident(published, &mut incident);
        }
    }
    assert!(
        queued_system_tasks.next().is_none(),
        "owner-exit order consumes every queued public system task"
    );
    assert!(
        queued_boolean.next().is_none(),
        "owner-exit order consumes every queued Boolean reply"
    );
    for failure in system_task_failures {
        let published = commit_prepared_resident_signal_delivery(owner, failure);
        retain_first_selected_incident(published, &mut incident);
    }
    let public_code_count = pending_system_code_check_failures.len();
    let mut internal_code = pending_internal_system_task_failures.into_iter().peekable();
    for (public_index, failure) in pending_system_code_check_failures.into_iter().enumerate() {
        while internal_code
            .peek()
            .is_some_and(|request| request.public_predecessors() == public_index)
        {
            let request = internal_code
                .next()
                .expect("peeked owner-exit internal CPC");
            let published = complete_internal_system_task_on_exit(owner, request);
            retain_first_selected_incident(published, &mut incident);
        }
        if let Some(failure) = failure {
            let published = commit_prepared_resident_signal_delivery(owner, failure);
            retain_first_selected_incident(published, &mut incident);
        }
    }
    for request in internal_code {
        debug_assert_eq!(request.public_predecessors(), public_code_count);
        let published = complete_internal_system_task_on_exit(owner, request);
        retain_first_selected_incident(published, &mut incident);
    }
    for publication in publications {
        let published = match publication {
            SelectedOwnerExitPublication::FixedRecipe(route, signal)
            | SelectedOwnerExitPublication::OwnerReasonRecipe(route, signal)
            | SelectedOwnerExitPublication::Identity(route, signal) => {
                commit_prepared_selected_owner_exit_publication(owner, route, signal)
            }
        };
        retain_first_selected_incident(published, &mut incident);
    }
    let same_dist_incarnation = dist_wire_identity.as_ref().is_some_and(|prepared| {
        owner
            .state()
            .identity_domain
            .active_wire_identity()
            .as_ref()
            == Ok(prepared)
    });
    if same_dist_incarnation {
        owner
            .state_mut()
            .commit_selected_owner_exit_dist_relationship_noprocs(dist_relationship_noprocs);
        if let Some(pending) = dist_link_exit
            && let Err(pending) =
                dist_link_exit_batch.try_push_prepared(Stamped::unstamped(pending))
        {
            drop(pending);
        }
        owner
            .state_mut()
            .commit_selected_owner_exit_dist_link_exits(dist_link_exit_batch);
        owner
            .state_mut()
            .commit_selected_owner_exit_dist_demonitors(dist_demonitors);
    } else {
        drop(dist_relationship_noprocs);
        drop(dist_link_exit);
        drop(dist_link_exit_batch);
        drop(dist_demonitors);
    }
    let notification = close.notify_off_vm_callers_owned(off_vm_reasons);
    retain_first_selected_incident(notification, &mut incident);
    (
        ResidentRetirement {
            pid,
            directory: close.take_directory_claim(),
        },
        incident.map_or(Ok(()), Err),
    )
}

fn complete_internal_system_task_on_exit(
    owner: &mut impl ResidentOwner,
    request: PendingInternalSystemTask,
) -> std::thread::Result<()> {
    match request {
        PendingInternalSystemTask::CodeCheck(request) => {
            commit_prepared_resident_signal_delivery(owner, request.reply).map(|_| ())
        }
        PendingInternalSystemTask::LiteralRelease(request) => {
            // The original queue still owns the source. Dropping this accepted
            // carrier does not complete it; the release driver observes this
            // exact directory cell become Dead only after CloseTransaction has
            // destroyed the process heap.
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(request)))
        }
        PendingInternalSystemTask::MessageQueueDataConversion(_) => Ok(()),
    }
}

/// Retire process-owned reciprocal metadata before publishing exit carriers.
///
/// Both the ordinary and structurally contained terminals must release these
/// global and peer-local halves. Both ordinary and contained closes then stage
/// the complete prepared relationship retirement so peer halves cannot leak.
#[allow(
    clippy::too_many_arguments,
    reason = "each preprepared relationship, suspension, distribution and fiber cleanup carrier retains its own role"
)]
fn cleanup_prepared_selected_owner_exit_metadata(
    owner: &mut impl ResidentOwner,
    pid: &Pid,
    monitors_out: &[(DreamRef, OutgoingMonitorTarget)],
    mailbox_await_cleanup: Option<crate::SelectedMailboxAwaitCleanupSnapshot>,
    mut timer_cancellations: Option<Box<[Option<PreparedResidentTimerCancellation>; 3]>>,
    local_recipient_timer_refs: Vec<DreamRef>,
    mut recipient_timer_cancellations: Vec<PreparedResidentTimerCancellation>,
    suspended_by: Vec<Pid>,
    suspend_releases: Vec<SelectedOwnerExitSuspendRelease>,
    dist_busy_ports: Vec<DreamPort>,
    fiber_apply_cancel: PreparedOwnedBatch<Pid>,
    dist_demonitors: &mut PreparedOwnedBatch<Stamped<PendingDistDemonitor>>,
) -> std::thread::Result<()> {
    let moved_await_cancellation = mailbox_await_cleanup
        .as_ref()
        .and_then(|cleanup| cleanup.timeout_ref.as_ref())
        .is_some_and(|reference| {
            timer_cancellations.as_ref().is_some_and(|entries| {
                entries
                    .iter()
                    .flatten()
                    .any(|entry| entry.timer_ref == *reference)
            })
        });
    let mut incident = None;
    let now = dreamvm_timer::now_ms();
    for reference in local_recipient_timer_refs {
        let _ = owner.state_mut().timers_mut().cancel(&reference, now);
    }
    let mut recipient_cancellation_refused = false;
    for entry in &mut recipient_timer_cancellations {
        match entry.commit() {
            Ok(true) => owner.state().wake_timer_cancellation_home(entry.home),
            Ok(false) => {}
            Err(()) => {
                recipient_cancellation_refused = true;
                break;
            }
        }
    }
    if recipient_cancellation_refused {
        // Match the original moved-receive cancellation containment: retain
        // every original remaining carrier as the incident, rather than
        // declaring an alive wheel retired when its queue closes.
        retain_first_selected_incident(
            Err::<(), _>(Box::new(recipient_timer_cancellations) as Box<dyn std::any::Any + Send>),
            &mut incident,
        );
    }
    let mut cancellation_refused = false;
    if let Some(entries) = timer_cancellations.as_mut() {
        for slot in entries.iter_mut() {
            let Some(mut entry) = slot.take() else {
                continue;
            };
            match entry.commit() {
                Ok(true) => owner.state().wake_timer_cancellation_home(entry.home),
                Ok(false) => {}
                Err(()) => {
                    *slot = Some(entry);
                    cancellation_refused = true;
                    break;
                }
            }
        }
    }
    if cancellation_refused {
        // Accepted prefix slots stay empty. Retain original remaining custody
        // as the first incident while every unrelated close effect completes.
        retain_first_selected_incident(
            Err::<(), _>(Box::new(timer_cancellations.take()) as Box<dyn std::any::Any + Send>),
            &mut incident,
        );
    }
    owner.commit_prepared_fiber_apply_cancels(fiber_apply_cancel);
    owner
        .state()
        .inbound_dist_name_monitors
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .remove_target(pid);

    let mut cancelled_mailbox_monitor = None;
    if let Some(cleanup) = mailbox_await_cleanup {
        if !moved_await_cancellation && let Some(timer) = cleanup.timeout_ref.as_ref() {
            owner.state_mut().cancel_receive_timer_ref(timer);
        }
        if cleanup
            .target
            .local_parts(&owner.state().identity_domain)
            .is_none()
            && let Some(send) = owner.state_mut().cancel_pending_owned_mailbox_await(
                pid,
                &cleanup.target,
                &cleanup.monitor,
                &cleanup.reply_alias,
            )
        {
            cancelled_mailbox_monitor = Some(cleanup.monitor);
            retain_first_selected_incident(
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(send))),
                &mut incident,
            );
        }
    }

    for (reference, target) in monitors_out {
        if matches!(target, OutgoingMonitorTarget::TimeOffset) {
            let registry = owner.state().clock_monitor_registry();
            let locator = {
                let mut cohort = registry.lock();
                if cohort
                    .prepare_remove(pid, reference)
                    .expect("insertion reserves every terminal withdrawal generation")
                {
                    Some(cohort.remove_prepared(pid, reference))
                } else {
                    None
                }
            };
            retain_first_selected_incident(
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(locator))),
                &mut incident,
            );
            continue;
        }

        if target
            .process_pid()
            .is_some_and(|target| target.local_parts(&owner.state().identity_domain).is_some())
        {
            continue;
        }
        if cancelled_mailbox_monitor.as_ref() == Some(reference) {
            continue;
        }
        let server = match target {
            OutgoingMonitorTarget::TimeOffset => {
                unreachable!("clock locator cleanup precedes remote mapping")
            }
            OutgoingMonitorTarget::Pid(target) => FiberCallTarget::Pid(target.clone()),
            OutgoingMonitorTarget::Name { name, node, .. } => FiberCallTarget::RemoteName {
                name: name.clone(),
                node: node.clone(),
            },
        };
        if let Some(send) = owner
            .state_mut()
            .cancel_pending_owned_dist_gen_call(pid, &server, reference)
        {
            retain_first_selected_incident(
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(send))),
                &mut incident,
            );
            continue;
        }
        let target = match target {
            OutgoingMonitorTarget::TimeOffset => {
                unreachable!("clock locator cleanup precedes remote mapping")
            }
            OutgoingMonitorTarget::Pid(target) => DistMonitorTarget::Pid(target.clone()),
            OutgoingMonitorTarget::Name { name, node, .. } => DistMonitorTarget::Name {
                node: node.atom().clone(),
                name: name.atom().clone(),
            },
        };
        if !owner
            .state_mut()
            .cancel_pending_dist_monitor(pid, &target, reference)
        {
            let pending = PendingDistDemonitor {
                watcher: pid.clone(),
                target,
                ref_: reference.clone(),
            };
            if let Err(pending) = dist_demonitors.try_push_prepared(Stamped::unstamped(pending)) {
                drop(pending);
            }
        }
    }

    for release in suspend_releases {
        let released = commit_selected_owner_exit_suspend_release(owner, pid, release);
        retain_first_selected_incident(released, &mut incident);
    }
    let state = owner.state_mut();
    for port in dist_busy_ports {
        if let Some(set) = state.dist_port_suspends.get_mut(&port) {
            set.remove(pid);
            if set.is_empty() {
                state.dist_port_suspends.remove(&port);
            }
        }
    }
    for suspender in suspended_by {
        owner.with_resident_mut(&suspender, |process| {
            if let Some(rare) = process.rare_opt_mut() {
                rare.suspending.remove(pid);
                rare.active_suspends.remove(pid);
            }
        });
    }
    incident.map_or(Ok(()), Err)
}

/// Consume one structurally failed prepared exit while retiring peers.
///
/// Preparation has already claimed the exact directory generation and
/// transitioned the resident to `Exiting`. If a later scheduler-only
/// invariant prevents the prepared carriers from being published, dropping
/// that claim would leave the PID permanently `Closing`. This containment
/// terminal uses the already complete relationship fanout to retire peer link
/// and monitor halves, while scheduler-only supplemental policy remains
/// suppressed. The same physical close authority then makes the resident
/// `Dead` exactly once.
#[doc(hidden)]
pub fn contain_prepared_selected_owner_exit(
    owner: &mut impl ResidentOwner,
    mut prepared: PreparedSelectedOwnerExit,
) -> (ResidentRetirement, std::thread::Result<()>) {
    if prepared.timer_cancellations.is_none() {
        prepared.timer_cancellations = owner
            .with_resident_mut(
                &prepared.pid,
                Process::take_prepared_timer_cancellations_for_close,
            )
            .flatten();
    }
    drop(prepared.lifecycle.take());
    drop(prepared.take_startup_close_reason());
    drop(prepared.take_rust_host_callback_reason());
    drop(prepared.take_rust_host_attachment_reason());
    commit_selected_owner_exit(owner, prepared)
}

/// The canonical destination classification for one direct PID send.
///
/// Local missing destinations remain distinct from foreign identities, which
/// require distribution admission. A live local route retains its original
/// generation pin and exact ingress preparation.
#[doc(hidden)]
#[allow(
    clippy::large_enum_variant,
    reason = "the short-lived local route retains its original ingress preparation without allocating on every send"
)]
pub enum PreparedDirectPidDeliveryRoute {
    /// This PID is not classified as local by the canonical directory.
    Foreign,
    /// The original local destination, or an absent local destination.
    Local(Option<PreparedResidentDeliveryRoute>),
}

/// Result of resolving one exact target from a literal-release snapshot.
#[doc(hidden)]
#[allow(
    clippy::large_enum_variant,
    reason = "the ready route retains its exact generation and prepared ingress inline without another allocation"
)]
pub enum PreparedLiteralReleaseRoute {
    /// The original generation remains live and owns this prepared route.
    Ready(PreparedResidentDeliveryRoute),
    /// The exact captured route cell completed its resident terminal.
    Dead,
    /// The original generation is Closing, moving, unavailable, or refused.
    Retry,
}

impl ProcessState {
    /// Prepare the exact wake that a conversion may need if an ingress exists
    /// at the final admission boundary. No ingress is installed by this call.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "route and wake admission both retain the same conversion retry"
    )]
    pub fn prepare_mailbox_mode_wake(&self, target: &Pid) -> Result<PreparedMailboxModeWake, ()> {
        match self.pid_directory.resolve_route(target) {
            Ok(route) => self
                .prepare_selected_resolved_wake(route, false)
                .map(|wake| PreparedMailboxModeWake(Some(wake)))
                .map_err(|_| ()),
            Err(crate::PidMigrationError::RoutesDisabled) => Ok(PreparedMailboxModeWake(None)),
            Err(_) => Err(()),
        }
    }
    /// Fail the next selected owner-exit monitor-tag reservation on this
    /// thread before the resident close becomes visible.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_force_next_selected_owner_exit_monitor_tag_reservation_failure(&self) {
        FAIL_NEXT_SELECTED_OWNER_EXIT_MONITOR_TAG_RESERVATION.with(|failure| failure.set(true));
    }

    /// Whether this thread still has an armed owner-exit reservation failure.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    #[must_use]
    pub fn test_selected_owner_exit_monitor_tag_reservation_failure_pending(&self) -> bool {
        FAIL_NEXT_SELECTED_OWNER_EXIT_MONITOR_TAG_RESERVATION.with(Cell::get)
    }

    /// Resolve one live selected destination and prebuild its exact wake.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "the caller maps route or reservation refusal to its selected lifecycle terminal"
    )]
    pub fn prepare_resident_delivery_route(
        &self,
        target: &Pid,
    ) -> Result<Option<PreparedResidentDeliveryRoute>, ()> {
        self.prepare_direct_pid_delivery_route(target)
            .map(|route| match route {
                PreparedDirectPidDeliveryRoute::Foreign => None,
                PreparedDirectPidDeliveryRoute::Local(route) => route,
            })
    }

    /// Resolve a literal-release target through its captured PID generation.
    ///
    /// A bare PID lookup is insufficient here: the original route cell may
    /// still be Closing after live visibility has ended. Only that exact cell
    /// reaching Dead completes a missing target.
    #[doc(hidden)]
    pub fn prepare_literal_release_route(
        &self,
        target: &crate::LiteralReleaseTarget,
    ) -> PreparedLiteralReleaseRoute {
        if target.is_dead() {
            return PreparedLiteralReleaseRoute::Dead;
        }
        let route = match self.pid_directory.resolve_route(target.pid()) {
            Ok(route) if target.matches_route(&route, target.pid()) => route,
            Ok(_) => {
                return if target.is_dead() {
                    PreparedLiteralReleaseRoute::Dead
                } else {
                    PreparedLiteralReleaseRoute::Retry
                };
            }
            Err(crate::PidMigrationError::RoutesDisabled) => {
                if self.pid_directory.directory_generation(target.pid())
                    == Some(target.generation())
                {
                    return PreparedLiteralReleaseRoute::Ready(PreparedResidentDeliveryRoute(
                        PreparedResidentDeliveryTarget::OwnerLocal(target.pid().clone()),
                    ));
                }
                return if target.is_dead() {
                    PreparedLiteralReleaseRoute::Dead
                } else {
                    PreparedLiteralReleaseRoute::Retry
                };
            }
            Err(crate::PidMigrationError::ForeignPid) => return PreparedLiteralReleaseRoute::Retry,
            Err(_) => {
                return if target.is_dead() {
                    PreparedLiteralReleaseRoute::Dead
                } else {
                    PreparedLiteralReleaseRoute::Retry
                };
            }
        };
        match self.prepare_selected_resolved_publication_route(route, false) {
            Ok(Some(route)) => PreparedLiteralReleaseRoute::Ready(PreparedResidentDeliveryRoute(
                PreparedResidentDeliveryTarget::Routed(route),
            )),
            Ok(None) | Err(_) => {
                if target.is_dead() {
                    PreparedLiteralReleaseRoute::Dead
                } else {
                    PreparedLiteralReleaseRoute::Retry
                }
            }
        }
    }

    /// Classify and prepare a direct PID destination from one canonical route
    /// observation. Publication still revalidates the original ingress epoch.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "the caller retains its whole send transaction on admission refusal"
    )]
    pub fn prepare_direct_pid_delivery_route(
        &self,
        target: &Pid,
    ) -> Result<PreparedDirectPidDeliveryRoute, ()> {
        let route = match self.pid_directory.resolve_route(target) {
            Err(crate::PidMigrationError::RoutesDisabled) => {
                Ok(self.pid_directory.live_set().contains(target).then(|| {
                    PreparedResidentDeliveryRoute(PreparedResidentDeliveryTarget::OwnerLocal(
                        target.clone(),
                    ))
                }))
            }
            Ok(route) => self
                .prepare_selected_resolved_publication_route(route, false)
                .map(|route| {
                    route.map(|route| {
                        PreparedResidentDeliveryRoute(PreparedResidentDeliveryTarget::Routed(route))
                    })
                })
                .map_err(|_| ()),
            Err(crate::PidMigrationError::ForeignPid) => {
                return Ok(PreparedDirectPidDeliveryRoute::Foreign);
            }
            Err(crate::PidMigrationError::NotLive | crate::PidMigrationError::StaleGeneration) => {
                Ok(None)
            }
            Err(_) => Err(()),
        }?;
        Ok(PreparedDirectPidDeliveryRoute::Local(route))
    }

    /// Prepare a print event route while retaining storage and route-contract failures.
    #[doc(hidden)]
    pub fn prepare_selected_seq_trace_print_route(
        &self,
        target: &Pid,
    ) -> Result<Option<PreparedResidentDeliveryRoute>, SelectedOwnerExitRoutePrepareError> {
        match self.pid_directory.resolve_route(target) {
            Err(crate::PidMigrationError::RoutesDisabled) => {
                Ok(self.pid_directory.live_set().contains(target).then(|| {
                    PreparedResidentDeliveryRoute(PreparedResidentDeliveryTarget::OwnerLocal(
                        target.clone(),
                    ))
                }))
            }
            Ok(route) => self
                .prepare_selected_resolved_publication_route(route, false)
                .map(|route| {
                    route.map(|route| {
                        PreparedResidentDeliveryRoute(PreparedResidentDeliveryTarget::Routed(route))
                    })
                }),
            Err(
                crate::PidMigrationError::ForeignPid
                | crate::PidMigrationError::NotLive
                | crate::PidMigrationError::StaleGeneration,
            ) => Ok(None),
            Err(_) => Err(SelectedOwnerExitRoutePrepareError::Unavailable),
        }
    }

    /// Prepare a response which may be committed by another resident owner.
    ///
    /// Shared-route runtimes always reserve a typed notice to the destination
    /// home, including when that home is local to the preparation site. The
    /// response can therefore cross inside its request without retaining the
    /// preparation owner's local-commit assumption. A routes-disabled
    /// single-owner runtime keeps the direct owner-local holder.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "the caller maps route or reservation refusal to its selected lifecycle terminal"
    )]
    pub fn prepare_transferable_resident_delivery_route(
        &self,
        target: &Pid,
    ) -> Result<Option<PreparedResidentDeliveryRoute>, ()> {
        match self.pid_directory.resolve_route(target) {
            Err(crate::PidMigrationError::RoutesDisabled) => {
                Ok(self.pid_directory.live_set().contains(target).then(|| {
                    PreparedResidentDeliveryRoute(PreparedResidentDeliveryTarget::OwnerLocal(
                        target.clone(),
                    ))
                }))
            }
            Ok(route) => self
                .prepare_selected_resolved_publication_route(route, true)
                .map(|route| {
                    route.map(|route| {
                        PreparedResidentDeliveryRoute(PreparedResidentDeliveryTarget::Routed(route))
                    })
                })
                .map_err(|_| ()),
            Err(
                crate::PidMigrationError::ForeignPid
                | crate::PidMigrationError::NotLive
                | crate::PidMigrationError::StaleGeneration,
            ) => Ok(None),
            Err(_) => Err(()),
        }
    }

    /// Reserve one exact relationship-noproc publication before signal work.
    #[doc(hidden)]
    pub fn prepare_dist_relationship_noproc(
        &self,
        pending: PendingDistRelationshipNoproc,
    ) -> Result<PreparedDistRelationshipNoproc, PendingDistRelationshipNoproc> {
        let mut batch = match PreparedOwnedBatch::try_with_capacity(1) {
            Ok(batch) => batch,
            Err(_) => return Err(pending),
        };
        batch.push_prepared(Stamped::unstamped(pending));
        Ok(PreparedDistRelationshipNoproc(batch))
    }

    /// Publish one allocation-complete relationship-noproc response.
    #[doc(hidden)]
    pub fn commit_dist_relationship_noproc(&mut self, pending: PreparedDistRelationshipNoproc) {
        let mut batch = pending.0;
        self.stamp_batch(&mut batch);
        self.pending_dist_relationship_noprocs
            .commit_prepared(batch);
    }

    /// Reserve and install one rollback-safe registered-name monitor binding.
    ///
    /// The shared ref index is visible before the resident signal so a later
    /// demonitor can never miss the selected target. Dropping the preparation
    /// removes that exact reservation; commit publishes its pre-reserved daemon
    /// bind without another allocation.
    #[doc(hidden)]
    pub fn prepare_inbound_dist_name_monitor_bind(
        &mut self,
        peer_node: NodeName,
        ref_: DreamRef,
        target: Pid,
    ) -> Result<PreparedDistNameMonitorBind, PreparedDistNameMonitorBindFailure> {
        self.pending_dist_name_monitor_binds
            .try_reserve(1)
            .map_err(|_| PreparedDistNameMonitorBindFailure::Storage)?;
        let key = (peer_node.clone(), ref_.clone());
        {
            let mut registry = self
                .inbound_dist_name_monitors
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            registry.try_insert_fresh(key.clone(), target.clone())?;
        }
        Ok(PreparedDistNameMonitorBind {
            registry: Arc::clone(&self.inbound_dist_name_monitors),
            key: Some(key),
            target: target.clone(),
            pending: Some(PendingDistNameMonitorBind {
                peer_node,
                ref_,
                target,
            }),
        })
    }

    /// Publish one prepared registered-name monitor binding.
    #[doc(hidden)]
    pub fn commit_inbound_dist_name_monitor_bind(
        &mut self,
        mut prepared: PreparedDistNameMonitorBind,
    ) {
        let pending = prepared
            .pending
            .take()
            .expect("one prepared name monitor retains one daemon binding");
        self.pending_dist_name_monitor_binds.push(pending);
        prepared.key.take();
    }

    /// Read the process originally selected by one inbound name monitor.
    #[doc(hidden)]
    pub fn inbound_dist_name_monitor_target(
        &self,
        peer_node: &NodeName,
        ref_: &DreamRef,
    ) -> Option<Pid> {
        self.inbound_dist_name_monitors
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&(peer_node.clone(), ref_.clone()))
            .cloned()
    }

    /// Retire one exact inbound name-monitor binding after signal preparation.
    #[doc(hidden)]
    pub fn commit_inbound_dist_name_demonitor(
        &mut self,
        peer_node: &NodeName,
        ref_: &DreamRef,
        target: &Pid,
    ) -> bool {
        let key = (peer_node.clone(), ref_.clone());
        let mut registry = self
            .inbound_dist_name_monitors
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if registry.get(&key).is_none_or(|bound| bound != target) {
            return false;
        }
        registry.remove(&key);
        true
    }

    /// Retire one exact pending spawn-monitor backstop after its DOWN commits.
    #[doc(hidden)]
    pub fn commit_selected_nodedown_spawn_monitor(
        &mut self,
        pending: &PendingDistSpawnMonitor,
    ) -> bool {
        let Some(at) = self.pending_dist_spawn_monitors.iter().position(|entry| {
            entry.peer_node == pending.peer_node
                && entry.watcher == pending.watcher
                && entry.child == pending.child
                && entry.ref_ == pending.ref_
        }) else {
            return false;
        };
        self.pending_dist_spawn_monitors.remove(at);
        true
    }

    /// Prepare one selected port exit against the target's arrival authority.
    ///
    /// Route, wake, queue, and owned-reason cohort reservations all precede
    /// the destructive port close. A dead or retrying target leaves the exact
    /// reason in the borrowed port-close source, without a compatibility
    /// `Term` bridge. The retained self-drain bit records only scheduling duty;
    /// it owns no body, argument, or process root.
    #[doc(hidden)]
    pub fn prepare_resident_port_exit(
        &self,
        target: &Pid,
        sender: &Pid,
        from: &dreamvm_term::Port,
        reason: crate::PreparedResidentPortExitReason<'_>,
    ) -> PreparedResidentPortExit {
        let route = match self.prepare_resident_delivery_route(target) {
            Ok(Some(route)) => route,
            Ok(None) => return PreparedResidentPortExit::Missing,
            Err(()) => return PreparedResidentPortExit::Retry,
        };
        let batch = match crate::inbox::PreparedResidentSignalBatch::try_port_exit(from, reason) {
            Ok(batch) => batch,
            Err(()) => return PreparedResidentPortExit::Retry,
        };
        PreparedResidentPortExit::Ready(PreparedResidentPortExitDelivery {
            delivery: PreparedResidentSignalDelivery {
                route: route.0,
                batch: PreparedResidentDeliveryBatch::Signal(batch),
            },
            drain_self_after_publication: target == sender,
        })
    }

    // Reuse the coherent route observation and its generation pin. Opening
    // ingress below still revalidates the exact cell and epoch before admission.
    // A PendingSpawn route can be superseded by activation between resolution
    // and admission; in that one same-epoch transition, discard this unadmitted
    // preparation and rebuild it from the current Active observation.
    fn prepare_selected_resolved_publication_route(
        &self,
        route: ResolvedPidRoute,
        transferable: bool,
    ) -> Result<Option<SelectedOwnerExitPublicationRoute>, SelectedOwnerExitRoutePrepareError> {
        let wake = self.prepare_selected_resolved_wake(route, transferable)?;
        let ingress_route = match &wake {
            SelectedOwnerExitWake::Local { route, .. }
            | SelectedOwnerExitWake::Routed { route, .. } => route,
        };
        let producer = match ingress_route.open_arrival_ingress() {
            Ok(producer) => producer,
            Err(crate::PidMigrationError::NotLive | crate::PidMigrationError::StaleGeneration) => {
                return Ok(None);
            }
            Err(crate::PidMigrationError::NotActive | crate::PidMigrationError::StaleEpoch) => {
                // A retained route can lose its epoch before close withdraws
                // it. Death is an absent destination, never storage refusal.
                if matches!(
                    self.pid_directory.re_resolve_route(ingress_route),
                    crate::PidRouteRelation::NotLive | crate::PidRouteRelation::StaleGeneration
                ) {
                    return Ok(None);
                }
                let refreshed = match ingress_route.state() {
                    ResolvedPidRouteState::PendingSpawn { home } => {
                        match self.pid_directory.re_resolve_route(ingress_route) {
                            crate::PidRouteRelation::Superseded { current }
                                if current.key() == ingress_route.key()
                                    && current.same_arrival_cell(ingress_route)
                                    && current.state()
                                        == (ResolvedPidRouteState::Active { home }) =>
                            {
                                Some(current)
                            }
                            _ => None,
                        }
                    }
                    ResolvedPidRouteState::Active { .. } | ResolvedPidRouteState::Moving { .. } => {
                        None
                    }
                };
                if let Some(current) = refreshed {
                    drop(wake);
                    return self.prepare_selected_resolved_publication_route(current, transferable);
                }
                return Err(SelectedOwnerExitRoutePrepareError::Unavailable);
            }
            Err(_) => return Err(SelectedOwnerExitRoutePrepareError::Unavailable),
        };
        Ok(Some(SelectedOwnerExitPublicationRoute { producer, wake }))
    }

    fn prepare_selected_resolved_wake(
        &self,
        route: ResolvedPidRoute,
        transferable: bool,
    ) -> Result<SelectedOwnerExitWake, SelectedOwnerExitRoutePrepareError> {
        let storage = crate::inbox::PreparedArrivalOwnerClaimStorage::try_new()
            .map_err(|_| SelectedOwnerExitRoutePrepareError::Storage)?;
        let action = crate::PreparedArrivalOwnerAction::new(route.clone());
        let wake = if let Some(outbox) = self.cross_sched.as_ref() {
            let Some(home) = outbox.prepared_signal_home(&route) else {
                return Err(SelectedOwnerExitRoutePrepareError::Unavailable);
            };
            if home == outbox.home && !transferable {
                SelectedOwnerExitWake::Local {
                    route,
                    action,
                    storage,
                }
            } else {
                if outbox
                    .arrival_senders
                    .as_ref()
                    .and_then(|senders| senders.get(home))
                    .is_none()
                {
                    return Err(SelectedOwnerExitRoutePrepareError::Unavailable);
                }
                let batch = PreparedOwnedBatch::try_with_capacity(1)
                    .map_err(|_| SelectedOwnerExitRoutePrepareError::Storage)?;
                SelectedOwnerExitWake::Routed {
                    home,
                    route,
                    action,
                    storage,
                    batch,
                }
            }
        } else {
            SelectedOwnerExitWake::Local {
                route,
                action,
                storage,
            }
        };
        Ok(wake)
    }

    fn prepare_selected_owner_exit_suspend_release(
        &self,
        suspender: &Pid,
        target: &Pid,
    ) -> Result<Option<SelectedOwnerExitSuspendRelease>, SelectedOwnerExitRoutePrepareError> {
        let route = match self.pid_directory.resolve_route(target) {
            Ok(route) => route,
            Err(crate::PidMigrationError::RoutesDisabled) => {
                return Ok(self
                    .pid_directory
                    .directory_generation(target)
                    .map(|generation| SelectedOwnerExitSuspendRelease::OwnerLocal {
                        target: target.clone(),
                        generation,
                    }));
            }
            Err(crate::PidMigrationError::NotLive | crate::PidMigrationError::StaleGeneration) => {
                return Ok(None);
            }
            Err(_) => return Err(SelectedOwnerExitRoutePrepareError::Unavailable),
        };
        let Some(outbox) = self.cross_sched.as_ref() else {
            return Ok(Some(SelectedOwnerExitSuspendRelease::Local {
                target: target.clone(),
                wake: PreparedResidentPostleaseReconcile::release_suspend(route, suspender.clone()),
            }));
        };
        let Some(home) = outbox.prepared_signal_home(&route) else {
            return Err(SelectedOwnerExitRoutePrepareError::Unavailable);
        };
        if home == outbox.home {
            return Ok(Some(SelectedOwnerExitSuspendRelease::Local {
                target: target.clone(),
                wake: PreparedResidentPostleaseReconcile::release_suspend(route, suspender.clone()),
            }));
        }
        if outbox
            .routed_senders
            .as_ref()
            .and_then(|senders| senders.get(home))
            .is_none()
        {
            return Err(SelectedOwnerExitRoutePrepareError::Unavailable);
        }
        let routed = crate::RoutedPidSignal::new(
            route,
            CrossSchedSignal::ReleaseSuspend {
                target: target.clone(),
                suspender: suspender.clone(),
            },
        )
        .map_err(|_| SelectedOwnerExitRoutePrepareError::Unavailable)?;
        let mut batch = PreparedOwnedBatch::try_with_capacity(1)
            .map_err(|_| SelectedOwnerExitRoutePrepareError::Storage)?;
        batch.push_prepared(routed);
        Ok(Some(SelectedOwnerExitSuspendRelease::Routed {
            home,
            batch,
        }))
    }
}

/// Commit one prepared owner-exit carrier through either the routed arrival
/// authority or the routes-disabled owner-local authority selected at
/// preflight. A destination which became unavailable retires the uncommitted
/// carrier without replaying owner-exit preparation.
fn commit_prepared_selected_owner_exit_publication(
    owner: &mut impl ResidentOwner,
    route: Option<PreparedResidentDeliveryRoute>,
    signal: crate::inbox::PreparedResidentSignalBatch,
) -> std::thread::Result<bool> {
    let Some(PreparedResidentDeliveryRoute(route)) = route else {
        let mut first = None;
        if let Some(entry) = signal.into_uncommitted_entry() {
            retire_unpublished_selected_signal_entry(owner, entry, &mut first);
        }
        return first.map_or(Ok(false), Err);
    };
    commit_prepared_resident_signal_delivery(
        owner,
        PreparedResidentSignalDelivery {
            route,
            batch: PreparedResidentDeliveryBatch::Signal(signal),
        },
    )
}

/// Original clock notification with all owner-local seats admitted before commit.
#[doc(hidden)]
pub struct PreparedTimeOffsetDelivery<P> {
    delivery: PreparedResidentSignalDelivery,
    local: Option<P>,
    storage: Option<crate::PreparedOwnerLocalArrivalStorage>,
}

/// Admit the exact original notification before taking the clock cohort guard.
#[doc(hidden)]
#[allow(
    clippy::result_large_err,
    reason = "refusal returns the original route and offset recipe"
)]
pub fn prepare_time_offset_delivery<O: ResidentOwner>(
    owner: &mut O,
    route: PreparedResidentDeliveryRoute,
    recipe: crate::ResidentSignalPublicationRecipe,
) -> Result<
    PreparedTimeOffsetDelivery<O::PreparedOwnerLocalArrival>,
    (
        PreparedResidentDeliveryRoute,
        crate::ResidentSignalPublicationRecipe,
    ),
> {
    assert!(
        recipe.time_offset_reference().is_some(),
        "clock preparation keeps its exact recipe"
    );
    let (local, storage) = match &route.0 {
        PreparedResidentDeliveryTarget::OwnerLocal(target) => {
            let storage = match crate::PreparedOwnerLocalArrivalStorage::try_new() {
                Ok(storage) => storage,
                Err(_) => return Err((route, recipe)),
            };
            let local = match owner.prepare_owner_local_arrival(target) {
                Ok(Some(local)) => local,
                Ok(None) | Err(()) => return Err((route, recipe)),
            };
            (Some(local), Some(storage))
        }
        PreparedResidentDeliveryTarget::Routed(_) => (None, None),
    };
    route
        .prepare_signal_recipe_recover(recipe)
        .map(|delivery| PreparedTimeOffsetDelivery {
            delivery,
            local,
            storage,
        })
}

/// Original notification terminal, completed only after releasing cohort locks.
#[doc(hidden)]
#[must_use]
pub struct DeferredTimeOffsetDelivery {
    accepted: bool,
    local: Option<(
        ResolvedPidRoute,
        crate::PreparedArrivalOwnerAction,
        crate::inbox::PreparedArrivalOwnerClaimStorage,
        Option<crate::ArrivalWakeClaim>,
    )>,
    home: Option<usize>,
    activity: bool,
    signal: Option<crate::inbox::PreparedResidentSignalBatch>,
    rejected_local: Option<crate::PreparedOwnerLocalArrivalBatch>,
    claim: Option<crate::ArrivalWakeClaim>,
    notices: Option<PreparedOwnedBatch<crate::ArrivalWakeNotice>>,
    storage: Option<crate::PreparedOwnerLocalArrivalStorage>,
    incident: Option<Box<dyn std::any::Any + Send>>,
}

impl DeferredTimeOffsetDelivery {
    fn empty() -> Self {
        Self {
            accepted: false,
            local: None,
            home: None,
            activity: false,
            signal: None,
            rejected_local: None,
            claim: None,
            notices: None,
            storage: None,
            incident: None,
        }
    }

    /// Complete the original wake and independently retire unused sources offlocks.
    ///
    /// # Errors
    /// Returns the first captured wake or retirement panic after attempting
    /// every independent cleanup owned by this delivery.
    pub fn finish(mut self, owner: &mut impl ResidentOwner) -> std::thread::Result<bool> {
        let mut first = self.incident.take();
        if let Some((route, action, storage, claim)) = self.local.take() {
            let qualified = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                qualify_selected_local_arrival(owner, route, action, storage, claim)
            }));
            match qualified {
                Ok(result) => retain_first_selected_incident(result, &mut first),
                Err(incident) => retain_first_selected_incident::<()>(Err(incident), &mut first),
            }
        }
        let home = self.home.take();
        if self.activity || home.is_some() {
            let notified = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                owner.state().cross_sched.as_ref().and_then(|outbox| {
                    outbox.record_activity();
                    home.and_then(|home| outbox.finish_prepared_arrival_notice(home))
                })
            }));
            match notified {
                Ok(Some(incident)) | Err(incident) => {
                    retain_first_selected_incident::<()>(Err(incident), &mut first)
                }
                Ok(None) => {}
            }
        }
        if let Some(signal) = self.signal.take()
            && let Some(entry) = signal.into_uncommitted_entry()
        {
            retire_unpublished_selected_signal_entry(owner, entry, &mut first);
        }
        if let Some(batch) = self.rejected_local.take() {
            for entry in batch.into_entries() {
                retire_unpublished_selected_signal_entry(owner, entry, &mut first);
            }
        }
        if let Some(claim) = self.claim.take() {
            for entry in claim.retire_claimed() {
                retire_unpublished_selected_signal_entry(owner, entry, &mut first);
            }
        }
        retain_first_selected_incident(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self.notices.take()))),
            &mut first,
        );
        retain_first_selected_incident(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self.storage.take()))),
            &mut first,
        );
        first.map_or(Ok(self.accepted), Err)
    }
}

impl Drop for DeferredTimeOffsetDelivery {
    fn drop(&mut self) {
        // Accepted tokens must be finished by the synchronous update owner
        // after unlocking, including on its incident path. This fallback only
        // contains remaining sources; it cannot discharge a local Action.
        macro_rules! retire {
            ($field:ident) => {
                if let Err(secondary) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        drop(self.$field.take())
                    }))
                {
                    std::mem::forget(secondary);
                }
            };
        }
        retire!(local);
        retire!(signal);
        retire!(rejected_local);
        retire!(claim);
        retire!(notices);
        retire!(storage);
        retire!(incident);
    }
}

/// Enqueue the original preadmitted CHANGE source without invoking wake callbacks.
#[doc(hidden)]
pub fn enqueue_prepared_time_offset_delivery<O: ResidentOwner>(
    owner: &mut O,
    prepared: PreparedTimeOffsetDelivery<O::PreparedOwnerLocalArrival>,
) -> DeferredTimeOffsetDelivery {
    let PreparedTimeOffsetDelivery {
        delivery,
        local,
        mut storage,
    } = prepared;
    let PreparedResidentSignalDelivery { route, batch } = delivery;
    let mut deferred = DeferredTimeOffsetDelivery::empty();
    match route {
        PreparedResidentDeliveryTarget::OwnerLocal(_) => {
            let result = owner.commit_prepared_owner_local_arrival(
                local.expect("original clock local seat remains admitted"),
                batch.into_owner_local(),
                &mut storage,
            );
            deferred.storage = storage;
            match result {
                Ok(crate::OwnerLocalArrivalCommit::Accepted) => deferred.accepted = true,
                Ok(crate::OwnerLocalArrivalCommit::Rejected(batch)) => {
                    deferred.rejected_local = Some(batch)
                }
                Err(incident) => deferred.incident = Some(incident),
            }
        }
        PreparedResidentDeliveryTarget::Routed(SelectedOwnerExitPublicationRoute {
            producer,
            wake,
        }) => {
            let PreparedResidentDeliveryBatch::Signal(signal) = batch else {
                unreachable!("clock delivery keeps one signal recipe");
            };
            match wake {
                SelectedOwnerExitWake::Local {
                    route,
                    action,
                    storage,
                } => match producer.begin_prepared_resident_signal_commit(signal) {
                    Ok(commit) => {
                        deferred.accepted = true;
                        deferred.local = Some((route, action, storage, commit.commit()));
                    }
                    Err(signal) => deferred.signal = Some(signal),
                },
                SelectedOwnerExitWake::Routed {
                    home,
                    route,
                    action,
                    storage,
                    batch,
                } => {
                    let sender = owner
                        .state()
                        .cross_sched
                        .as_ref()
                        .and_then(|outbox| outbox.arrival_sender(home));
                    let Some(sender) = sender else {
                        deferred.signal = Some(signal);
                        deferred.notices = Some(batch);
                        return deferred;
                    };
                    match sender.begin_prepared_commit(batch) {
                        Err(batch) => {
                            deferred.signal = Some(signal);
                            deferred.notices = Some(batch);
                        }
                        Ok(mut notice_commit) => {
                            match producer.begin_prepared_resident_signal_commit(signal) {
                                Err(signal) => {
                                    deferred.signal = Some(signal);
                                }
                                Ok(commit) => {
                                    deferred.accepted = true;
                                    deferred.activity = true;
                                    if let Some(claim) = commit.commit() {
                                        match claim.into_notice_recover(route, action, storage) {
                                            Err(claim) => deferred.claim = Some(claim),
                                            Ok(notice) => {
                                                notice_commit.try_push_prepared(notice).unwrap_or_else(|_| panic!("original clock notice owns its exact FIFO seat"));
                                                notice_commit.commit();
                                                deferred.home = Some(home);
                                                return deferred;
                                            }
                                        }
                                    }
                                }
                            }
                            // An uncommitted notice batch is source-free and empty.
                        }
                    }
                }
            }
        }
    }
    deferred
}

/// Commit one stable selected delivery and its wake as one admission unit.
#[doc(hidden)]
pub fn commit_prepared_resident_signal_delivery(
    owner: &mut impl ResidentOwner,
    mut delivery: PreparedResidentSignalDelivery,
) -> std::thread::Result<bool> {
    // Target execution and exit cleanup restore the original owner before this
    // publication. Inputs retire even when the requester no longer exists.
    let mut first = None;
    if let PreparedResidentDeliveryBatch::SystemTaskReply(batch) = &mut delivery.batch
        && let Some(inputs) = batch.take_process_flag_inputs()
    {
        retain_first_selected_incident(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(inputs))),
            &mut first,
        );
    }
    let result = commit_prepared_resident_signal_delivery_after_source(owner, delivery);
    let accepted = match result {
        Ok(accepted) => accepted,
        Err(incident) => {
            retain_first_selected_incident(Err::<(), _>(incident), &mut first);
            false
        }
    };
    first.map_or(Ok(accepted), Err)
}

fn commit_prepared_resident_signal_delivery_after_source(
    owner: &mut impl ResidentOwner,
    delivery: PreparedResidentSignalDelivery,
) -> std::thread::Result<bool> {
    let PreparedResidentSignalDelivery { route, mut batch } = delivery;
    let route = match route {
        PreparedResidentDeliveryTarget::Routed(route) => route,
        PreparedResidentDeliveryTarget::OwnerLocal(target) => {
            let prepared_storage = match &mut batch {
                PreparedResidentDeliveryBatch::Message(batch) => batch.take_owner_local_storage(),
                PreparedResidentDeliveryBatch::SystemTaskReply(batch) => {
                    batch.take_owner_local_storage()
                }
                _ => None,
            };
            let publication = if let Some(storage) = prepared_storage {
                match owner.prepare_owner_local_arrival(&target) {
                    Ok(Some(prepared)) => owner.commit_prepared_owner_local_arrival(
                        prepared,
                        batch.into_owner_local(),
                        &mut Some(storage),
                    ),
                    // The resident action index was admitted with the target.
                    // A closed caller retires this already complete reply.
                    Ok(None) => Ok(crate::OwnerLocalArrivalCommit::Rejected(
                        batch.into_owner_local(),
                    )),
                    Err(()) => panic!("an admitted reply retains its resident action slot"),
                }
            } else {
                owner.commit_owner_local_arrival(&target, batch.into_owner_local())
            };
            return match publication {
                Ok(crate::OwnerLocalArrivalCommit::Accepted) => Ok(true),
                Ok(crate::OwnerLocalArrivalCommit::Rejected(batch)) => {
                    let mut first = None;
                    for entry in batch.into_entries() {
                        retire_unpublished_selected_signal_entry(owner, entry, &mut first);
                    }
                    first.map_or(Ok(false), Err)
                }
                Err(incident) => Err(incident),
            };
        }
    };
    match batch {
        PreparedResidentDeliveryBatch::Message(message) => {
            commit_selected_resident_message(owner, route, message)
        }
        PreparedResidentDeliveryBatch::Signal(signal) => {
            commit_selected_owner_exit_publication(owner, Some(route), signal)
        }
        PreparedResidentDeliveryBatch::SystemTaskReply(reply) => {
            commit_selected_entry(owner, route, reply.try_into_batch())
        }
        PreparedResidentDeliveryBatch::CallTrace(trace) => {
            commit_selected_entry(owner, route, trace.try_into_batch())
        }
        PreparedResidentDeliveryBatch::SendTrace(trace) => {
            commit_selected_entry(owner, route, trace.try_into_batch())
        }
        PreparedResidentDeliveryBatch::SeqTraceSend(trace) => {
            commit_selected_entry(owner, route, trace.try_into_batch())
        }
        PreparedResidentDeliveryBatch::ExitTrace(trace) => {
            commit_selected_entry(owner, route, trace.try_into_batch())
        }
        PreparedResidentDeliveryBatch::SeqTraceReceive(trace) => {
            commit_selected_entry(owner, route, trace.try_into_batch())
        }
    }
}

/// Commit a message or process signal while retaining its complete source on refusal.
#[doc(hidden)]
pub fn commit_prepared_resident_delivery_recover(
    owner: &mut impl ResidentOwner,
    delivery: PreparedResidentSignalDelivery,
) -> std::thread::Result<Result<bool, PreparedResidentSignalDelivery>> {
    if matches!(&delivery.batch, PreparedResidentDeliveryBatch::Message(_)) {
        return commit_prepared_resident_message_delivery_with(owner, delivery, || true);
    }
    use PreparedResidentLinkDeliveryCommit as Commit;
    let result = commit_prepared_rootless_signal_delivery_with(owner, delivery, None, |_| {})?;
    Ok(match result {
        Commit::Settled => Ok(true),
        Commit::Rejected(delivery) | Commit::Retry(delivery) | Commit::Revoked(delivery) => {
            Err(delivery)
        }
    })
}

/// Publish a prepared user message only after its original source admission commits.
/// Refusal returns the same delivery with its original storage and message owner.
/// The callback runs under the exact ingress guard or owner-local resident loan.
/// It must be allocation-free and must not unwind after publishing effects.
#[doc(hidden)]
pub fn commit_prepared_resident_message_delivery_with(
    owner: &mut impl ResidentOwner,
    delivery: PreparedResidentSignalDelivery,
    publish: impl FnOnce() -> bool,
) -> std::thread::Result<Result<bool, PreparedResidentSignalDelivery>> {
    commit_prepared_resident_message_delivery_inner(
        owner,
        delivery,
        false,
        || publish().then_some(()),
        None,
    )
}

/// Commit a selected routed user message and expose its accepted mode before
/// wake qualification. The output remains empty on prepublication refusal.
#[doc(hidden)]
pub fn commit_selected_resident_message_delivery_with<G>(
    owner: &mut impl ResidentOwner,
    delivery: PreparedResidentSignalDelivery,
    force_fragment: bool,
    publish: impl FnOnce() -> Option<G>,
    accepted_mode: &mut Option<crate::InboxMessageDataMode>,
) -> std::thread::Result<Result<bool, PreparedResidentSignalDelivery>> {
    commit_prepared_resident_message_delivery_inner(
        owner,
        delivery,
        force_fragment,
        publish,
        Some(accepted_mode),
    )
}

fn commit_prepared_resident_message_delivery_inner<G>(
    owner: &mut impl ResidentOwner,
    delivery: PreparedResidentSignalDelivery,
    force_fragment: bool,
    publish: impl FnOnce() -> Option<G>,
    accepted_mode: Option<&mut Option<crate::InboxMessageDataMode>>,
) -> std::thread::Result<Result<bool, PreparedResidentSignalDelivery>> {
    let PreparedResidentSignalDelivery { route, batch } = delivery;
    let PreparedResidentDeliveryBatch::Message(mut message) = batch else {
        panic!("message source coupling requires one prepared user message");
    };
    let rejected = |route, message| PreparedResidentSignalDelivery {
        route,
        batch: PreparedResidentDeliveryBatch::Message(message),
    };
    let route = match route {
        PreparedResidentDeliveryTarget::OwnerLocal(target) => {
            let prepared = match owner.prepare_owner_local_arrival(&target) {
                Ok(Some(prepared)) => prepared,
                _ => {
                    return Ok(Err(rejected(
                        PreparedResidentDeliveryTarget::OwnerLocal(target),
                        message,
                    )));
                }
            };
            let mut storage = match message.take_owner_local_storage() {
                Some(storage) => Some(storage),
                None => match crate::PreparedOwnerLocalArrivalStorage::try_new() {
                    Ok(storage) => Some(storage),
                    Err(_) => {
                        return Ok(Err(rejected(
                            PreparedResidentDeliveryTarget::OwnerLocal(target),
                            message,
                        )));
                    }
                },
            };
            let batch = PreparedResidentDeliveryBatch::Message(message).into_owner_local();
            let result = match accepted_mode {
                Some(accepted) => owner.commit_selected_owner_local_message_with(
                    prepared,
                    batch,
                    &mut storage,
                    force_fragment,
                    publish,
                    accepted,
                ),
                None => {
                    let mut guard = None;
                    owner.commit_prepared_owner_local_arrival_with(
                        prepared,
                        batch,
                        &mut storage,
                        || {
                            guard = publish();
                            guard.is_some()
                        },
                    )
                }
            };
            return match result {
                Ok(crate::OwnerLocalArrivalCommit::Accepted) => Ok(Ok(true)),
                Ok(crate::OwnerLocalArrivalCommit::Rejected(batch)) => {
                    let mut message = batch.into_single_message();
                    message.restore_owner_local_storage(storage.take());
                    Ok(Err(rejected(
                        PreparedResidentDeliveryTarget::OwnerLocal(target),
                        message,
                    )))
                }
                Err(incident) => Err(incident),
            };
        }
        PreparedResidentDeliveryTarget::Routed(route) => route,
    };
    let SelectedOwnerExitPublicationRoute { producer, wake } = route;
    match wake {
        SelectedOwnerExitWake::Local {
            route,
            action,
            storage,
        } => {
            let commit = match producer.begin_prepared_resident_message_commit_recover(message) {
                Ok(commit) => commit,
                Err(message) => {
                    return Ok(Err(rejected(
                        PreparedResidentDeliveryTarget::Routed(SelectedOwnerExitPublicationRoute {
                            producer: Arc::clone(&producer),
                            wake: SelectedOwnerExitWake::Local {
                                route,
                                action,
                                storage,
                            },
                        }),
                        message,
                    )));
                }
            };
            let Some(_publication_guard) = publish() else {
                let message = commit.into_uncommitted_message();
                return Ok(Err(rejected(
                    PreparedResidentDeliveryTarget::Routed(SelectedOwnerExitPublicationRoute {
                        producer,
                        wake: SelectedOwnerExitWake::Local {
                            route,
                            action,
                            storage,
                        },
                    }),
                    message,
                )));
            };
            let claim = match accepted_mode {
                Some(accepted) => {
                    commit
                        .commit_selected_message(&route, force_fragment, accepted)
                        .0
                }
                None => commit.commit(),
            };
            qualify_selected_local_arrival(owner, route, action, storage, claim)?;
            Ok(Ok(true))
        }
        SelectedOwnerExitWake::Routed {
            home,
            route,
            action,
            storage,
            batch,
        } => {
            let Some(sender) = owner
                .state()
                .cross_sched
                .as_ref()
                .and_then(|outbox| outbox.arrival_sender(home))
            else {
                return Ok(Err(rejected(
                    PreparedResidentDeliveryTarget::Routed(SelectedOwnerExitPublicationRoute {
                        producer,
                        wake: SelectedOwnerExitWake::Routed {
                            home,
                            route,
                            action,
                            storage,
                            batch,
                        },
                    }),
                    message,
                )));
            };
            let mut notice = match sender.begin_prepared_commit(batch) {
                Ok(notice) => notice,
                Err(batch) => {
                    return Ok(Err(rejected(
                        PreparedResidentDeliveryTarget::Routed(SelectedOwnerExitPublicationRoute {
                            producer,
                            wake: SelectedOwnerExitWake::Routed {
                                home,
                                route,
                                action,
                                storage,
                                batch,
                            },
                        }),
                        message,
                    )));
                }
            };
            let commit = match producer.begin_prepared_resident_message_commit_recover(message) {
                Ok(commit) => commit,
                Err(message) => {
                    let batch = notice.into_uncommitted_batch();
                    return Ok(Err(rejected(
                        PreparedResidentDeliveryTarget::Routed(SelectedOwnerExitPublicationRoute {
                            producer: Arc::clone(&producer),
                            wake: SelectedOwnerExitWake::Routed {
                                home,
                                route,
                                action,
                                storage,
                                batch,
                            },
                        }),
                        message,
                    )));
                }
            };
            let Some(_publication_guard) = publish() else {
                let message = commit.into_uncommitted_message();
                let batch = notice.into_uncommitted_batch();
                return Ok(Err(rejected(
                    PreparedResidentDeliveryTarget::Routed(SelectedOwnerExitPublicationRoute {
                        producer,
                        wake: SelectedOwnerExitWake::Routed {
                            home,
                            route,
                            action,
                            storage,
                            batch,
                        },
                    }),
                    message,
                )));
            };
            let claim = match accepted_mode {
                Some(accepted) => {
                    commit
                        .commit_selected_message(&route, force_fragment, accepted)
                        .0
                }
                None => commit.commit(),
            };
            if let Some(notice_entry) =
                claim.and_then(|claim| claim.into_notice(route, action, storage))
            {
                notice
                    .try_push_prepared(notice_entry)
                    .unwrap_or_else(|_| panic!("one prepared notice retains its seat"));
                notice.commit();
            } else {
                drop(notice);
            }
            if let Some(outbox) = owner.state().cross_sched.as_ref() {
                outbox.record_activity();
            }
            let incident = owner
                .state()
                .cross_sched
                .as_ref()
                .and_then(|outbox| outbox.finish_prepared_arrival_notice(home));
            contain_selected_routed_wake_incident(owner, incident);
            Ok(Ok(true))
        }
    }
}

/// Result of the sender's admitted link enqueue. Revocation returns the
/// original prepared delivery before its entry or source commit is withdrawn.
#[doc(hidden)]
pub enum PreparedResidentLinkDeliveryCommit {
    /// The ordinary destination qualification accepted or rejected the entry.
    Settled,
    /// Exact destination refusal retains the unpublished delivery for postlease retirement.
    Rejected(PreparedResidentSignalDelivery),
    /// Capacity refusal conserves the original entry without target-loss effects.
    Retry(PreparedResidentSignalDelivery),
    /// Terminal takeover refused the unchanged sender publication.
    Revoked(PreparedResidentSignalDelivery),
}

/// Commit only a prepared link signal and its allocation-complete sender state
/// under the original lifecycle permit. Arrival wake handling and rejected
/// source retirement occur after the lexical loan. The borrowed sender commit
/// must neither allocate nor destroy immutable owners or invoke host callbacks.
/// Already queued target inheritance does not extend this sender admission.
#[doc(hidden)]
pub fn commit_prepared_resident_link_delivery_with<O: ResidentOwner>(
    owner: &mut O,
    delivery: PreparedResidentSignalDelivery,
    permit: Option<&dreamvm_resources::trace_lifecycle::TraceLifecyclePermit>,
    sender_commit: impl FnOnce(&mut O),
) -> std::thread::Result<PreparedResidentLinkDeliveryCommit> {
    commit_prepared_rootless_signal_delivery_with(owner, delivery, permit, sender_commit)
}

/// Publish one original literal release and commit its table fanout position.
/// The cursor commit runs in the original allocation-complete ingress tail;
/// reconciliation and wake incidents occur after that once-only acceptance.
///
/// # Errors
///
/// Returns the original delivery on ingress refusal, or a contained incident
/// after any accepted cursor commit has already taken effect.
#[doc(hidden)]
pub fn commit_prepared_resident_literal_release_with<O: ResidentOwner>(
    owner: &mut O,
    delivery: PreparedResidentSignalDelivery,
    accepted: impl FnOnce(&mut O),
) -> std::thread::Result<Result<(), PreparedResidentSignalDelivery>> {
    match commit_prepared_rootless_signal_delivery_with(owner, delivery, None, accepted)? {
        PreparedResidentLinkDeliveryCommit::Settled => Ok(Ok(())),
        PreparedResidentLinkDeliveryCommit::Rejected(delivery)
        | PreparedResidentLinkDeliveryCommit::Retry(delivery)
        | PreparedResidentLinkDeliveryCommit::Revoked(delivery) => Ok(Err(delivery)),
    }
}

#[doc(hidden)]
pub fn commit_prepared_rootless_signal_delivery_with<O: ResidentOwner>(
    owner: &mut O,
    delivery: PreparedResidentSignalDelivery,
    permit: Option<&dreamvm_resources::trace_lifecycle::TraceLifecyclePermit>,
    sender_commit: impl FnOnce(&mut O),
) -> std::thread::Result<PreparedResidentLinkDeliveryCommit> {
    commit_prepared_signal_delivery_inner::<O, ()>(
        owner,
        delivery,
        permit,
        sender_commit,
        None,
        None,
    )
}

/// Publish a selected alias and retain its exact accepted mode before wake.
#[doc(hidden)]
pub fn commit_selected_resident_alias_delivery<G>(
    owner: &mut impl ResidentOwner,
    delivery: PreparedResidentSignalDelivery,
    publish: impl FnOnce() -> Option<G>,
    accepted_mode: &mut Option<crate::InboxMessageDataMode>,
) -> std::thread::Result<Result<bool, PreparedResidentSignalDelivery>> {
    use PreparedResidentLinkDeliveryCommit as Outcome;
    let mut publish = Some(publish);
    let mut final_admission = || publish.take().expect("the alias final admission runs once")();
    let outcome = commit_prepared_signal_delivery_inner(
        owner,
        delivery,
        None,
        |_| {},
        Some(accepted_mode),
        Some(&mut final_admission),
    )?;
    Ok(match outcome {
        Outcome::Settled => Ok(true),
        Outcome::Rejected(delivery) | Outcome::Retry(delivery) | Outcome::Revoked(delivery) => {
            Err(delivery)
        }
    })
}

fn commit_prepared_signal_delivery_inner<O: ResidentOwner, G>(
    owner: &mut O,
    delivery: PreparedResidentSignalDelivery,
    permit: Option<&dreamvm_resources::trace_lifecycle::TraceLifecyclePermit>,
    sender_commit: impl FnOnce(&mut O),
    mut accepted_mode: Option<&mut Option<crate::InboxMessageDataMode>>,
    mut final_admission: Option<&mut dyn FnMut() -> Option<G>>,
) -> std::thread::Result<PreparedResidentLinkDeliveryCommit> {
    use PreparedResidentLinkDeliveryCommit as Outcome;
    let PreparedResidentSignalDelivery { route, batch } = delivery;
    assert!(
        matches!(&batch, PreparedResidentDeliveryBatch::Signal(_)),
        "the link publication boundary accepts only its prepared signal"
    );
    let mut sender_commit = Some(sender_commit);
    let mut publish = |owner: &mut O| {
        sender_commit
            .take()
            .expect("one accepted link commits its sender once")(owner);
    };
    let route = match route {
        PreparedResidentDeliveryTarget::Routed(route) => route,
        PreparedResidentDeliveryTarget::OwnerLocal(target) => {
            let mut storage = match crate::PreparedOwnerLocalArrivalStorage::try_new() {
                Ok(storage) => Some(storage),
                Err(_) => {
                    return Ok(Outcome::Retry(PreparedResidentSignalDelivery {
                        route: PreparedResidentDeliveryTarget::OwnerLocal(target),
                        batch,
                    }));
                }
            };
            let prepared = match owner.prepare_owner_local_arrival(&target) {
                Ok(Some(prepared)) => prepared,
                Ok(None) => {
                    return Ok(Outcome::Rejected(PreparedResidentSignalDelivery {
                        route: PreparedResidentDeliveryTarget::OwnerLocal(target),
                        batch,
                    }));
                }
                Err(()) => {
                    return Ok(Outcome::Retry(PreparedResidentSignalDelivery {
                        route: PreparedResidentDeliveryTarget::OwnerLocal(target),
                        batch,
                    }));
                }
            };
            let mut prepared = Some(prepared);
            let mut batch = Some(batch);
            let mut enqueue = || {
                let prepared = prepared
                    .take()
                    .expect("the original target Action was admitted");
                let batch = batch
                    .take()
                    .expect("one original local signal")
                    .into_owner_local();
                let result = match accepted_mode.as_deref_mut() {
                    Some(accepted) => owner.commit_selected_owner_local_message_with(
                        prepared,
                        batch,
                        &mut storage,
                        true,
                        || match final_admission.as_mut() {
                            Some(admit) => admit(),
                            None => unreachable!("selected alias retains final admission"),
                        },
                        accepted,
                    ),
                    None => {
                        owner.commit_prepared_owner_local_arrival(prepared, batch, &mut storage)
                    }
                };
                if matches!(&result, Ok(crate::OwnerLocalArrivalCommit::Accepted)) {
                    publish(owner);
                }
                result
            };
            let committed = match permit {
                Some(permit) => permit.with_publication(&mut enqueue),
                None => Some(enqueue()),
            };
            return match committed {
                None => Ok(Outcome::Revoked(PreparedResidentSignalDelivery {
                    route: PreparedResidentDeliveryTarget::OwnerLocal(target),
                    batch: batch.expect("revocation retains the original local link"),
                })),
                Some(Ok(crate::OwnerLocalArrivalCommit::Accepted)) => Ok(Outcome::Settled),
                Some(Ok(crate::OwnerLocalArrivalCommit::Rejected(batch))) => {
                    Ok(Outcome::Rejected(PreparedResidentSignalDelivery {
                        route: PreparedResidentDeliveryTarget::OwnerLocal(target),
                        batch: PreparedResidentDeliveryBatch::Signal(batch.into_single_signal()),
                    }))
                }
                Some(Err(incident)) => Err(incident),
            };
        }
    };
    let SelectedOwnerExitPublicationRoute { producer, wake } = route;
    let PreparedResidentDeliveryBatch::Signal(signal) = batch else {
        unreachable!()
    };
    match wake {
        SelectedOwnerExitWake::Local {
            route,
            action,
            storage,
        } => {
            let mut commit = match producer.begin_prepared_resident_signal_commit(signal) {
                Ok(commit) => Some(commit),
                Err(signal) => {
                    return Ok(Outcome::Rejected(PreparedResidentSignalDelivery {
                        route: PreparedResidentDeliveryTarget::Routed(
                            SelectedOwnerExitPublicationRoute {
                                producer: producer.clone(),
                                wake: SelectedOwnerExitWake::Local {
                                    route,
                                    action,
                                    storage,
                                },
                            },
                        ),
                        batch: PreparedResidentDeliveryBatch::Signal(signal),
                    }));
                }
            };
            let mut enqueue = || {
                let _publication_guard = match final_admission.as_mut() {
                    Some(admit) => Some(admit()?),
                    None => None,
                };
                let commit = commit.take().expect("one prepared signal enqueue");
                let claim = match accepted_mode.as_deref_mut() {
                    Some(accepted) => commit.commit_selected_alias(&route, accepted),
                    None => commit.commit(),
                };
                publish(owner);
                Some(claim)
            };
            let committed = match permit {
                Some(permit) => permit.with_publication(&mut enqueue),
                None => Some(enqueue()),
            }
            .flatten();
            let Some(claim) = committed else {
                let signal = commit
                    .take()
                    .expect("revocation retains its enqueue")
                    .into_uncommitted_signal();
                drop(commit);
                return Ok(Outcome::Revoked(PreparedResidentSignalDelivery {
                    route: PreparedResidentDeliveryTarget::Routed(
                        SelectedOwnerExitPublicationRoute {
                            producer,
                            wake: SelectedOwnerExitWake::Local {
                                route,
                                action,
                                storage,
                            },
                        },
                    ),
                    batch: PreparedResidentDeliveryBatch::Signal(signal),
                }));
            };
            qualify_selected_local_arrival(owner, route, action, storage, claim)?;
            Ok(Outcome::Settled)
        }
        SelectedOwnerExitWake::Routed {
            home,
            route,
            action,
            storage,
            batch,
        } => {
            let Some(sender) = owner
                .state()
                .cross_sched
                .as_ref()
                .and_then(|outbox| outbox.arrival_sender(home))
            else {
                return Ok(Outcome::Rejected(PreparedResidentSignalDelivery {
                    route: PreparedResidentDeliveryTarget::Routed(
                        SelectedOwnerExitPublicationRoute {
                            producer,
                            wake: SelectedOwnerExitWake::Routed {
                                home,
                                route,
                                action,
                                storage,
                                batch,
                            },
                        },
                    ),
                    batch: PreparedResidentDeliveryBatch::Signal(signal),
                }));
            };
            let mut notice_commit = match sender.begin_prepared_commit(batch) {
                Ok(commit) => Some(commit),
                Err(batch) => {
                    return Ok(Outcome::Rejected(PreparedResidentSignalDelivery {
                        route: PreparedResidentDeliveryTarget::Routed(
                            SelectedOwnerExitPublicationRoute {
                                producer,
                                wake: SelectedOwnerExitWake::Routed {
                                    home,
                                    route,
                                    action,
                                    storage,
                                    batch,
                                },
                            },
                        ),
                        batch: PreparedResidentDeliveryBatch::Signal(signal),
                    }));
                }
            };
            let mut commit = match producer.begin_prepared_resident_signal_commit(signal) {
                Ok(commit) => Some(commit),
                Err(signal) => {
                    let batch = notice_commit
                        .take()
                        .expect("the original notice remains reserved")
                        .into_uncommitted_batch();
                    return Ok(Outcome::Rejected(PreparedResidentSignalDelivery {
                        route: PreparedResidentDeliveryTarget::Routed(
                            SelectedOwnerExitPublicationRoute {
                                producer: producer.clone(),
                                wake: SelectedOwnerExitWake::Routed {
                                    home,
                                    route,
                                    action,
                                    storage,
                                    batch,
                                },
                            },
                        ),
                        batch: PreparedResidentDeliveryBatch::Signal(signal),
                    }));
                }
            };
            let mut enqueue = || {
                let _publication_guard = match final_admission.as_mut() {
                    Some(admit) => Some(admit()?),
                    None => None,
                };
                let commit = commit.take().expect("one prepared signal enqueue");
                let claim = match accepted_mode.as_deref_mut() {
                    Some(accepted) => commit.commit_selected_alias(&route, accepted),
                    None => commit.commit(),
                };
                publish(owner);
                Some(claim)
            };
            let committed = match permit {
                Some(permit) => permit.with_publication(&mut enqueue),
                None => Some(enqueue()),
            }
            .flatten();
            let Some(claim) = committed else {
                let signal = commit
                    .take()
                    .expect("revocation retains its enqueue")
                    .into_uncommitted_signal();
                drop(commit);
                let batch = notice_commit
                    .take()
                    .expect("the original notice remains reserved")
                    .into_uncommitted_batch();
                return Ok(Outcome::Revoked(PreparedResidentSignalDelivery {
                    route: PreparedResidentDeliveryTarget::Routed(
                        SelectedOwnerExitPublicationRoute {
                            producer,
                            wake: SelectedOwnerExitWake::Routed {
                                home,
                                route,
                                action,
                                storage,
                                batch,
                            },
                        },
                    ),
                    batch: PreparedResidentDeliveryBatch::Signal(signal),
                }));
            };
            if let Some(notice) = claim.and_then(|claim| claim.into_notice(route, action, storage))
            {
                let mut notice_commit = notice_commit
                    .take()
                    .expect("the paired notice retains its slot");
                notice_commit.try_push_prepared(notice).unwrap_or_else(|_| {
                    panic!("one prepared arrival notice retains one exact slot")
                });
                notice_commit.commit();
            } else {
                drop(notice_commit.take());
            }
            if let Some(outbox) = owner.state().cross_sched.as_ref() {
                outbox.record_activity();
            }
            let incident = owner
                .state()
                .cross_sched
                .as_ref()
                .and_then(|outbox| outbox.finish_prepared_arrival_notice(home));
            contain_selected_routed_wake_incident(owner, incident);
            Ok(Outcome::Settled)
        }
    }
}

fn contain_selected_routed_wake_incident(
    owner: &mut impl ResidentOwner,
    incident: Option<Box<dyn std::any::Any + Send>>,
) {
    if let Some(incident) = incident {
        owner.contain_postcommit_routed_wake_incident(incident);
    }
}

fn commit_selected_resident_message(
    owner: &mut impl ResidentOwner,
    route: SelectedOwnerExitPublicationRoute,
    message: crate::inbox::PreparedResidentMessageBatch,
) -> std::thread::Result<bool> {
    let SelectedOwnerExitPublicationRoute { producer, wake } = route;
    match wake {
        SelectedOwnerExitWake::Local {
            route,
            action,
            storage,
        } => {
            let Some(message_commit) = producer.begin_prepared_resident_message_commit(message)
            else {
                return Ok(false);
            };
            qualify_selected_local_arrival(owner, route, action, storage, message_commit.commit())?;
            Ok(true)
        }
        SelectedOwnerExitWake::Routed {
            home,
            route,
            action,
            storage,
            batch,
        } => commit_selected_routed_publication(
            owner,
            home,
            route,
            (action, storage),
            batch,
            || producer.begin_prepared_resident_message_commit(message),
            |commit| commit.commit(),
        ),
    }
}

// An accepted local batch can outlive its observed PendingSpawn route.
// Use the same posted-notice qualification as transported arrival before
// granting the exact resident Action; an accepted batch is never replayed.
fn qualify_selected_local_arrival(
    owner: &mut impl ResidentOwner,
    route: ResolvedPidRoute,
    action: crate::PreparedArrivalOwnerAction,
    storage: crate::inbox::PreparedArrivalOwnerClaimStorage,
    wake: Option<crate::ArrivalWakeClaim>,
) -> std::thread::Result<()> {
    let Some(notice) = wake.and_then(|claim| claim.into_notice(route, action, storage)) else {
        return Ok(());
    };
    let notice = match owner.state().re_resolve_pid_route(notice.route()) {
        crate::PidRouteRelation::Current => Ok(notice),
        crate::PidRouteRelation::Superseded { current } => notice.restamp(current),
        crate::PidRouteRelation::NotLive
        | crate::PidRouteRelation::StaleGeneration
        | crate::PidRouteRelation::StaleProducer
        | crate::PidRouteRelation::FutureEpoch
        | crate::PidRouteRelation::CorruptTransition
        | crate::PidRouteRelation::UnexpectedMoving => Err(notice),
    };
    match notice {
        Ok(notice) => {
            if let Some(claim) = notice.into_owner_claim() {
                owner.commit_arrival_owner_claim(claim);
            }
            Ok(())
        }
        Err(notice) => {
            let mut first = None;
            for entry in notice.retire_for_shutdown() {
                retire_unpublished_selected_signal_entry(owner, entry, &mut first);
            }
            first.map_or(Ok(()), Err)
        }
    }
}

/// Complete the already accepted mode-control wake after releasing the cell
/// and ingress guards. No accepted control is replayed on an incident.
#[doc(hidden)]
pub fn complete_mailbox_mode_wake(
    owner: &mut impl ResidentOwner,
    wake: PreparedMailboxModeWake,
    claim: Option<crate::ArrivalWakeClaim>,
) -> std::thread::Result<()> {
    match wake.0 {
        Some(SelectedOwnerExitWake::Local {
            route,
            action,
            storage,
        }) => qualify_selected_local_arrival(owner, route, action, storage, claim),
        Some(SelectedOwnerExitWake::Routed { .. }) | None => {
            assert!(
                claim.is_none(),
                "a mode control publishes only through its local wake"
            );
            Ok(())
        }
    }
}

fn commit_selected_local_publication<O, C>(
    owner: &mut O,
    route: ResolvedPidRoute,
    action: crate::PreparedArrivalOwnerAction,
    storage: crate::inbox::PreparedArrivalOwnerClaimStorage,
    begin: impl FnOnce() -> Option<C>,
    publish: impl FnOnce(C) -> Option<crate::ArrivalWakeClaim>,
) -> std::thread::Result<bool>
where
    O: ResidentOwner,
{
    let Some(commit) = begin() else {
        return Ok(false);
    };
    qualify_selected_local_arrival(owner, route, action, storage, publish(commit))?;
    Ok(true)
}

fn commit_selected_routed_publication<O, C>(
    owner: &mut O,
    home: usize,
    route: ResolvedPidRoute,
    owner_admission: (
        crate::PreparedArrivalOwnerAction,
        crate::inbox::PreparedArrivalOwnerClaimStorage,
    ),
    batch: PreparedOwnedBatch<crate::ArrivalWakeNotice>,
    begin: impl FnOnce() -> Option<C>,
    publish: impl FnOnce(C) -> Option<crate::ArrivalWakeClaim>,
) -> std::thread::Result<bool>
where
    O: ResidentOwner,
{
    let (action, storage) = owner_admission;
    let Some(sender) = owner
        .state()
        .cross_sched
        .as_ref()
        .and_then(|outbox| outbox.arrival_sender(home))
    else {
        drop(batch);
        return Ok(false);
    };
    let mut notice_commit = match sender.begin_prepared_commit(batch) {
        Ok(commit) => commit,
        Err(batch) => {
            drop(batch);
            return Ok(false);
        }
    };
    let Some(commit) = begin() else {
        drop(notice_commit);
        return Ok(false);
    };
    let claim = publish(commit);
    let Some(claim) = claim else {
        drop(notice_commit);
        if let Some(outbox) = owner.state().cross_sched.as_ref() {
            outbox.record_activity();
        }
        return Ok(true);
    };
    let Some(notice) = claim.into_notice(route, action, storage) else {
        drop(notice_commit);
        if let Some(outbox) = owner.state().cross_sched.as_ref() {
            outbox.record_activity();
        }
        return Ok(true);
    };
    notice_commit
        .try_push_prepared(notice)
        .unwrap_or_else(|_| panic!("one prepared arrival notice retains one exact slot"));
    notice_commit.commit();
    if let Some(outbox) = owner.state().cross_sched.as_ref() {
        outbox.record_activity();
    }
    let incident = owner
        .state()
        .cross_sched
        .as_ref()
        .and_then(|outbox| outbox.finish_prepared_arrival_notice(home));
    contain_selected_routed_wake_incident(owner, incident);
    Ok(true)
}

/// Publish one allocation-complete selected port exit.
///
/// The caller must arm the current resident's self-signal drain when the
/// returned commit says so. Keeping that owner-local action outside this
/// stable-route terminal avoids giving the process table scheduler authority.
#[doc(hidden)]
pub fn commit_prepared_resident_port_exit(
    owner: &mut impl ResidentOwner,
    prepared: PreparedResidentPortExitDelivery,
) -> std::thread::Result<PreparedResidentPortExitCommit> {
    let PreparedResidentPortExitDelivery {
        delivery,
        drain_self_after_publication,
    } = prepared;
    commit_prepared_resident_signal_delivery(owner, delivery).map(|published| {
        PreparedResidentPortExitCommit {
            published,
            drain_self: drain_self_after_publication,
        }
    })
}

fn commit_selected_owner_exit_publication(
    owner: &mut impl ResidentOwner,
    route: Option<SelectedOwnerExitPublicationRoute>,
    signal: crate::inbox::PreparedResidentSignalBatch,
) -> std::thread::Result<bool> {
    let Some(SelectedOwnerExitPublicationRoute { producer, wake }) = route else {
        let mut first = None;
        if let Some(entry) = signal.into_uncommitted_entry() {
            retire_unpublished_selected_signal_entry(owner, entry, &mut first);
        }
        return first.map_or(Ok(false), Err);
    };
    match wake {
        SelectedOwnerExitWake::Local {
            route,
            action,
            storage,
        } => {
            let signal_commit = match producer.begin_prepared_resident_signal_commit(signal) {
                Ok(commit) => commit,
                Err(signal) => {
                    let mut first = None;
                    if let Some(entry) = signal.into_uncommitted_entry() {
                        retire_unpublished_selected_signal_entry(owner, entry, &mut first);
                    }
                    return first.map_or(Ok(false), Err);
                }
            };
            qualify_selected_local_arrival(owner, route, action, storage, signal_commit.commit())?;
            Ok(true)
        }
        SelectedOwnerExitWake::Routed {
            home,
            route,
            action,
            storage,
            batch,
        } => {
            let sender = owner
                .state()
                .cross_sched
                .as_ref()
                .and_then(|outbox| outbox.arrival_sender(home));
            let incident = match sender {
                Some(sender) => match sender.begin_prepared_commit(batch) {
                    Ok(mut notice_commit) => {
                        let signal_commit =
                            match producer.begin_prepared_resident_signal_commit(signal) {
                                Ok(commit) => commit,
                                Err(signal) => {
                                    drop(notice_commit);
                                    let mut first = None;
                                    if let Some(entry) = signal.into_uncommitted_entry() {
                                        retire_unpublished_selected_signal_entry(
                                            owner, entry, &mut first,
                                        );
                                    }
                                    return first.map_or(Ok(false), Err);
                                }
                            };
                        let claim = signal_commit.commit();
                        match claim {
                            None => {
                                drop(notice_commit);
                                if let Some(outbox) = owner.state().cross_sched.as_ref() {
                                    outbox.record_activity();
                                }
                                None
                            }
                            Some(claim) => match claim.into_notice(route, action, storage) {
                                None => {
                                    drop(notice_commit);
                                    if let Some(outbox) = owner.state().cross_sched.as_ref() {
                                        outbox.record_activity();
                                    }
                                    None
                                }
                                Some(notice) => {
                                    notice_commit.try_push_prepared(notice).unwrap_or_else(|_| {
                                        panic!("one prepared arrival notice retains one exact slot")
                                    });
                                    notice_commit.commit();
                                    if let Some(outbox) = owner.state().cross_sched.as_ref() {
                                        outbox.record_activity();
                                    }
                                    owner.state().cross_sched.as_ref().and_then(|outbox| {
                                        outbox.finish_prepared_arrival_notice(home)
                                    })
                                }
                            },
                        }
                    }
                    Err(batch) => {
                        drop(batch);
                        let mut first = None;
                        if let Some(entry) = signal.into_uncommitted_entry() {
                            retire_unpublished_selected_signal_entry(owner, entry, &mut first);
                        }
                        return first.map_or(Ok(false), Err);
                    }
                },
                None => {
                    drop(batch);
                    let mut first = None;
                    if let Some(entry) = signal.into_uncommitted_entry() {
                        retire_unpublished_selected_signal_entry(owner, entry, &mut first);
                    }
                    return first.map_or(Ok(false), Err);
                }
            };
            contain_selected_routed_wake_incident(owner, incident);
            Ok(true)
        }
    }
}

/// Answer the relationship signals among `entries` that arrived for `target`
/// after it could no longer act on them, and return the rest untouched.
///
/// OTP handles a late signal on an exiting or terminated process the same way
/// as one queued at exit (`erl_proc_sig_queue.c`, signal-queue cleanup in
/// `erts_proc_sig_handle_exit`): a monitor gets a `noproc` DOWN, a link gets a
/// `noproc` exit signal, an unlink gets its acknowledgement, and a demonitor
/// or unlink acknowledgement needs no reply. Dropping them leaves the sender
/// waiting for a DOWN or EXIT that never comes.
#[doc(hidden)]
pub fn settle_retired_staged_relationships(
    owner: &mut impl ResidentOwner,
    target: &Pid,
    entries: Vec<crate::StagedEntry>,
) -> (Vec<crate::StagedEntry>, std::thread::Result<()>) {
    let mut rest = Vec::new();
    let mut first = None;
    for entry in entries {
        match entry.retire_selected_relationship() {
            Ok(relationship) => {
                answer_retired_relationship(owner, target, relationship, &mut first);
            }
            Err(entry) => rest.push(entry),
        }
    }
    (rest, first.map_or(Ok(()), Err))
}

fn answer_retired_relationship(
    owner: &mut impl ResidentOwner,
    target: &Pid,
    relationship: crate::inbox::SelectedQueuedExitRelationship,
    first: &mut Option<Box<dyn std::any::Any + Send>>,
) {
    use crate::inbox::SelectedQueuedExitRelationship as Relationship;
    let identity_domain = owner.state().identity_domain().clone();
    let noproc = || {
        let mut roles = OwnedTermCohort::reserve_exact_storage(1).ok()?;
        roles.push(OwnedTerm::portable_atom(Atom::known("noproc")));
        OwnedTermCohort::from_preallocated(roles).ok()
    };
    let (observer, recipe) = match relationship {
        Relationship::Monitor {
            ref_id,
            by,
            registered_name,
        } => {
            if by.local_parts(&identity_domain).is_none() {
                let pending = PendingDistRelationshipNoproc::Monitor {
                    local: target.clone(),
                    watcher: by,
                    ref_: ref_id,
                };
                if let Ok(prepared) = owner.state().prepare_dist_relationship_noproc(pending) {
                    owner.state_mut().commit_dist_relationship_noproc(prepared);
                }
                return;
            }
            let object = registered_name.map_or_else(
                || crate::MonitorObject::Pid(target.clone()),
                |name| crate::MonitorObject::Name {
                    name,
                    node: AtomIndex::pack(owner.state().local_node().clone(), 0, 0),
                },
            );
            let Some(roles) = noproc() else { return };
            let Ok(recipe) = crate::ResidentSignalPublicationRecipe::down(ref_id, object, roles)
            else {
                return;
            };
            (by, recipe)
        }
        Relationship::Link { from } => {
            if from.local_parts(&identity_domain).is_none() {
                let pending = PendingDistRelationshipNoproc::Link {
                    local: target.clone(),
                    remote: from,
                };
                if let Ok(prepared) = owner.state().prepare_dist_relationship_noproc(pending) {
                    owner.state_mut().commit_dist_relationship_noproc(prepared);
                }
                return;
            }
            let Some(roles) = noproc() else { return };
            let Ok(recipe) = crate::ResidentSignalPublicationRecipe::abnormal_exit(
                target.clone(),
                roles,
                None,
                true,
                false,
                false,
            ) else {
                return;
            };
            (from, recipe)
        }
        Relationship::Unlink { from, id } => {
            if from.local_parts(&identity_domain).is_none() {
                return;
            }
            let Ok(route) = owner.state().prepare_resident_delivery_route(&from) else {
                return;
            };
            let Some(route) = route else { return };
            let Ok(batch) =
                crate::inbox::PreparedResidentSignalBatch::try_identity(Signal::UnlinkAck {
                    from: target.clone(),
                    id,
                })
            else {
                return;
            };
            let delivery = PreparedResidentSignalDelivery {
                route: route.0,
                batch: PreparedResidentDeliveryBatch::Signal(batch),
            };
            retain_first_selected_incident(
                commit_prepared_resident_signal_delivery(owner, delivery).map(|_| ()),
                first,
            );
            return;
        }
        Relationship::UnlinkAck | Relationship::Demonitor => return,
    };
    let Ok(Some(route)) = owner.state().prepare_resident_delivery_route(&observer) else {
        return;
    };
    if let Ok(delivery) = route.prepare_signal_recipe_recover(recipe) {
        retain_first_selected_incident(
            commit_prepared_resident_signal_delivery(owner, delivery).map(|_| ()),
            first,
        );
    }
}

fn retire_unpublished_selected_signal_entry(
    owner: &mut impl ResidentOwner,
    entry: crate::StagedEntry,
    first: &mut Option<Box<dyn std::any::Any + Send>>,
) {
    let entry = match entry.retire_selected_process_suspension_request() {
        Ok((tag, reply)) => {
            if let Some(mut tag) = tag {
                tag.select_suspension_tag_status(Atom::known("badarg"));
                retain_first_selected_incident(
                    commit_prepared_resident_signal_delivery(owner, tag).map(|_| ()),
                    first,
                );
            }
            retain_first_selected_incident(
                commit_prepared_resident_signal_delivery(owner, reply).map(|_| ()),
                first,
            );
            return;
        }
        Err(entry) => entry,
    };
    let entry = match entry.retire_selected_process_liveness_request() {
        Ok(retired) => {
            let (reply, source_drop) = retired.into_parts();
            retain_first_selected_incident(source_drop, first);
            let publication = commit_prepared_resident_signal_delivery(owner, reply).map(|_| ());
            retain_first_selected_incident(publication, first);
            return;
        }
        Err(entry) => entry,
    };
    let entry = match entry.retire_selected_introspect_request() {
        Ok(retired) => {
            let (reply, source_drop) = retired.into_parts();
            retain_first_selected_incident(source_drop, first);
            let publication = commit_prepared_resident_signal_delivery(owner, reply).map(|_| ());
            retain_first_selected_incident(publication, first);
            return;
        }
        Err(entry) => entry,
    };
    match entry.retire_selected_system_task_request() {
        Ok(retired) => {
            let (failure, source_drop) = retired.into_parts();
            retain_first_selected_incident(source_drop, first);
            if let Some(failure) = failure {
                let publication =
                    commit_prepared_resident_signal_delivery(owner, failure).map(|_| ());
                retain_first_selected_incident(publication, first);
            }
        }
        Err(entry) => {
            let dropped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(entry)));
            retain_first_selected_incident(dropped, first);
        }
    }
}

/// Commit one prepared entry batch (system-task reply or trace event) through
/// its resolved local or routed wake. `Ok(false)` means the ingress refused it.
fn commit_selected_entry<P>(
    owner: &mut impl ResidentOwner,
    route: SelectedOwnerExitPublicationRoute,
    prepared: Result<PreparedOwnedBatch<crate::inbox::StagedEntry>, P>,
) -> std::thread::Result<bool> {
    let SelectedOwnerExitPublicationRoute { producer, wake } = route;
    match wake {
        SelectedOwnerExitWake::Local {
            route: request,
            action,
            storage,
        } => commit_selected_local_publication(
            owner,
            request,
            action,
            storage,
            || producer.begin_prepared_entry_commit(prepared),
            |commit| commit.commit(),
        ),
        SelectedOwnerExitWake::Routed {
            home,
            route,
            action,
            storage,
            batch,
        } => commit_selected_routed_publication(
            owner,
            home,
            route,
            (action, storage),
            batch,
            || producer.begin_prepared_entry_commit(prepared),
            |commit| commit.commit(),
        ),
    }
}

fn commit_selected_owner_exit_suspend_release(
    owner: &mut impl ResidentOwner,
    suspender: &Pid,
    release: SelectedOwnerExitSuspendRelease,
) -> std::thread::Result<bool> {
    match release {
        SelectedOwnerExitSuspendRelease::OwnerLocal { target, generation } => {
            if owner.state().pid_directory.directory_generation(&target) != Some(generation) {
                return Ok(false);
            }
            if !owner.prepare_suspension_timer_release(&target, suspender) {
                return Ok(false);
            }
            // The routes-disabled runtime has one canonical resident owner.
            // Its status visitor commits membership with the hold withdrawal.
            let pending_trap = owner
                .with_resident(&target, |process| process.pending_trap.is_some())
                .unwrap_or(false);
            // Reserve and publish the existing candidate before hold mutation.
            // The trap drain revalidates remaining holds; no callback intervenes.
            if pending_trap && !owner.publish_pending_trap(&target) {
                return Ok(false);
            }
            owner.with_resident_mut(&target, |process| {
                if process
                    .rare_opt_mut()
                    .is_some_and(|rare| rare.suspenders.remove(suspender).is_some())
                    && !process.has_suspend_hold()
                    && process.status == ProcessStatus::Suspended
                    && !process.has_suspension_timer_custody()
                {
                    process.status = if process.pending_trap.is_some() {
                        ProcessStatus::TrapWaiting
                    } else {
                        ProcessStatus::Runnable
                    };
                }
            });
            Ok(true)
        }
        SelectedOwnerExitSuspendRelease::OriginGone(delivery) => {
            commit_prepared_resident_signal_delivery(owner, delivery)
        }
        SelectedOwnerExitSuspendRelease::Local { target, wake } => {
            let Ok(prepared) = owner.prepare_postlease_reconcile(wake) else {
                return Ok(false);
            };
            let _ = (target, suspender);
            owner.commit_postlease_reconcile(prepared);
            Ok(true)
        }
        SelectedOwnerExitSuspendRelease::Routed { home, batch } => {
            let Some(outbox) = owner.state().cross_sched.as_ref() else {
                drop(batch);
                return Ok(false);
            };
            let commit = match outbox.begin_prepared_routed_wake_commit(home, batch) {
                Ok(commit) => commit,
                Err(batch) => {
                    drop(batch);
                    return Ok(false);
                }
            };
            commit.commit();
            contain_selected_routed_wake_incident(owner, outbox.finish_prepared_routed_wake(home));
            Ok(true)
        }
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
        for ((peer, _), homes) in &mut registry.quarantined_peers {
            if peer == node {
                homes.insert(scheduler_home);
            }
        }
        release_completed_dist_spawn_quarantines(&mut registry);
    }

    /// Claim every selected late-spawn cleanup owned by one dead connection.
    ///
    /// All cursor storage and quarantine bookkeeping are admitted before the
    /// first owned reason leaves the shared registry. The returned slots can
    /// therefore retire one source per scheduler pass without replaying the
    /// node-down front.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "the caller maps opaque preparation refusal to its selected operation terminal"
    )]
    pub fn take_selected_dist_spawn_cleanups_for_node(
        &self,
        node: &NodeName,
    ) -> Result<Vec<Option<DistSpawnCleanupState>>, ()> {
        self.take_selected_dist_spawn_cleanups_matching(node, |_| true, |_| true)
    }

    /// Claim only cleanup attributed to the original disconnected connection.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "source storage refusal retains the original cleanup registry"
    )]
    pub fn take_selected_dist_spawn_cleanups_for_connection(
        &self,
        node: &NodeName,
        epoch: Option<&dreamvm_term::VmNodeConnectionEpoch>,
    ) -> Result<Vec<Option<DistSpawnCleanupState>>, ()> {
        self.take_selected_dist_spawn_cleanups_matching(
            node,
            |state| epoch.is_some() && state.connection_epoch.as_ref() == epoch,
            |key| epoch.is_some() && key.1.as_ref() == epoch,
        )
    }

    fn take_selected_dist_spawn_cleanups_matching(
        &self,
        node: &NodeName,
        matches: impl Fn(&DistSpawnCleanupState) -> bool,
        acknowledges: impl Fn(&(NodeName, Option<dreamvm_term::VmNodeConnectionEpoch>)) -> bool,
    ) -> Result<Vec<Option<DistSpawnCleanupState>>, ()> {
        let scheduler_home = self.scheduler_home().unwrap_or(0);
        let mut registry = self
            .dist_spawn_cleanup
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for (key, homes) in &mut registry.quarantined_peers {
            if &key.0 == node && acknowledges(key) {
                homes.try_reserve(1).map_err(|_| ())?;
            }
        }
        let count = registry
            .entries
            .values()
            .filter(|state| &state.peer_node == node && matches(state))
            .count();
        let mut keys = Vec::new();
        keys.try_reserve_exact(count).map_err(|_| ())?;
        keys.extend(
            registry
                .entries
                .iter()
                .filter(|(_, state)| &state.peer_node == node && matches(state))
                .map(|(key, _)| key.clone()),
        );
        let mut cleanups = Vec::new();
        cleanups.try_reserve_exact(count).map_err(|_| ())?;
        for key in keys {
            cleanups.push(Some(
                registry
                    .entries
                    .remove(&key)
                    .expect("one selected cleanup key remains installed until claim"),
            ));
        }
        for (key, homes) in &mut registry.quarantined_peers {
            if &key.0 == node && acknowledges(key) {
                homes.insert(scheduler_home);
            }
        }
        release_completed_dist_spawn_quarantines(&mut registry);
        Ok(cleanups)
    }

    /// Preflight selected reason ownership before claiming resident close.
    ///
    /// The alias write lock freezes the exact off-VM caller census while the
    /// supplied closure detaches one owner per caller. A typed preparation
    /// rejection returns before directory, alias, or name mutation. Once the
    /// closure succeeds, the scheduler's previously validated exact directory
    /// generation makes the close claim an invariant, not a recoverable miss.
    #[doc(hidden)]
    pub fn prepare_selected_resident_close<Prepared, PrepareError>(
        &mut self,
        pid: &Pid,
        vm_halt: bool,
        trace_lifecycle: &mut Option<dreamvm_resources::trace_lifecycle::TraceLifecyclePermit>,
        prepare: impl FnOnce(
            &SchedulerTermLease,
            usize,
        ) -> Result<(Prepared, Vec<SelectedClosedCaller>), PrepareError>,
        take_claim: impl FnOnce() -> crate::ResidentGenerationClaim,
    ) -> Result<(ResidentStateClose, Prepared), PrepareError> {
        let mut aliases = self
            .alias_table
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let off_vm_count = aliases.channel_monitor_count(pid);
        let (prepared, mut off_vm_callers) = prepare(&self.term_domain_lease, off_vm_count)?;
        assert!(
            off_vm_callers.is_empty()
                && off_vm_callers
                    .capacity()
                    .saturating_sub(off_vm_callers.len())
                    >= off_vm_count,
            "selected close pre-reserves every monitored channel sender"
        );
        let generation_claim = take_claim();
        let claim = if vm_halt {
            self.pid_directory
                .claim_resident_close_for_vm_halt(generation_claim, pid)
        } else {
            self.pid_directory.claim_resident_close_with_lifecycle(
                generation_claim,
                pid,
                trace_lifecycle,
            )
        };
        aliases.take_selected_channel_monitors_into(pid, &mut off_vm_callers);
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
    }

    /// Construct scheduler state inside one already-owned VM and term domain.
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
    /// Construct sibling scheduler state under one exact term-domain lease.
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

    #[allow(
        clippy::too_many_arguments,
        reason = "shared registries, identity and term leases and standalone runtime owners have separate lifetime contracts"
    )]
    fn with_pid_directory_and_term_domain(
        pid_directory: Arc<PidDirectory>,
        atom_table: Arc<AtomTable>,
        spawn_defaults: Arc<SpawnDefaultsStore>,
        pending_work_defaults: Arc<PendingWorkDefaultsStore>,
        identity_domain: VmIdentityDomain,
        term_domain_lease: SchedulerTermLease,
        standalone_term_domain_owner: Option<TermDomainOwner>,
        standalone_identity_runtime_owner: Option<VmIdentityRuntimeOwner>,
    ) -> Self {
        assert!(
            pid_directory.belongs_to_vm(&identity_domain),
            "process state and its PID directory must share one VM identity"
        );
        assert!(
            term_domain_lease.belongs_to_vm(&identity_domain),
            "process state and its scheduler term lease must share one VM identity"
        );
        let timers = TimerWheel::new_in_domain(identity_domain.clone());
        let dist_port_suspends = PortRegistryMap::new(identity_domain.clone());
        Self {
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

            pending_owned_dist_sends: Vec::new(),
            pending_dist_monitors: Vec::new(),
            pending_off_vm_remote_channel_monitors: Vec::new(),
            established_off_vm_remote_channel_monitors: HashMap::new(),
            pending_off_vm_remote_channel_demonitors: Vec::new(),
            pending_dist_name_monitor_binds: Vec::new(),
            inbound_dist_name_monitors: Arc::new(RwLock::new(InboundDistNameMonitors::new())),

            pending_dist_demonitors: OwnedBatchQueue::new(),
            pending_dist_links: Vec::new(),
            pending_dist_exits: Vec::new(),

            pending_dist_group_leaders: Vec::new(),

            pending_dist_link_exits: OwnedBatchQueue::new(),

            pending_dist_relationship_noprocs: OwnedBatchQueue::new(),
            pending_dist_unlinks: Vec::new(),
            pending_dist_spawn_requests: Vec::new(),
            pending_dist_spawn_links: Vec::new(),
            pending_dist_spawn_monitors: Vec::new(),
            dist_spawn_cleanup: Arc::new(DistSpawnCleanupRegistry::default()),

            pending_dist_spawn_req_replies: OwnedBatchQueue::new(),
            next_dist_signal_seq: DistSignalSeq::FIRST,
            clock_monitors: Arc::new(crate::clock_monitor::ClockMonitorRegistry::default()),
            alias_table: crate::alias_registry::new_shared(identity_domain),
            name_registry: crate::name_registry::new_shared(),
            timers,
            export_lookup: Some(Arc::new(EmptyExportLookup)),
            trace_code_barrier: None,

            resident_home: None,
            cross_sched: None,
            inbox_directory: None,
            #[cfg(feature = "test-observability")]
            message_observation: MessageCounters::default(),

            term_domain_lease,

            _standalone_term_domain_owner: standalone_term_domain_owner,

            _standalone_identity_runtime_owner: standalone_identity_runtime_owner,
        }
    }

    /// Borrow the exact scheduler term-domain lease for process construction
    /// and stopped heap operations.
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

    /// Install the shared cross-scheduler inbox directory. The `Environment`
    /// creates one `Arc<InboxDirectory>` and installs a clone into every sibling
    /// state at N>1. A selected sender resolves the stable arrival cell and its
    /// lazy ingress without borrowing the owner; the default profile resolves
    /// its legacy producer. The directory is absent at N=1, where selected
    /// delivery retains an owner-local claim and the default resident path is
    /// authoritative. The directory must use this state's exact live-set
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

    /// Read the current defaults through this scheduler's generation cache.
    #[doc(hidden)]
    pub fn cached_pending_work_defaults(&self) -> crate::PendingWorkLimits {
        self.pending_work_defaults
            .get_cached(&self.pending_work_defaults_cache)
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
        if state.connection_epoch.is_none()
            || requester.local_parts(&self.identity_domain).is_none()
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
            let previous = std::mem::replace(existing, state);
            drop(registry);
            drop(previous);
            return true;
        }

        let selected_reserved_entries = registry.selected_reserved_entries;
        if state.connection_epoch.is_none() {
            drop(registry);
            return false;
        }
        let cohort = (state.peer_node.clone(), state.connection_epoch.clone());

        if registry.quarantined_peers.contains_key(&cohort)
            || registry
                .entries
                .len()
                .checked_add(selected_reserved_entries)
                .is_none_or(|needed| needed >= self.dist_spawn_cleanup.limit().get() as usize)
        {
            registry
                .quarantined_peers
                .entry(cohort.clone())
                .or_default();
            registry.pending_quarantines.insert(cohort);
            drop(registry);
            return false;
        }
        if registry
            .entries
            .try_reserve(selected_reserved_entries.saturating_add(1))
            .is_err()
        {
            drop(registry);
            return false;
        }
        registry.entries.insert(key, state);
        true
    }

    /// Retain one selected cleanup record without erasing its owned reason.
    #[doc(hidden)]
    fn commit_selected_dist_spawn_cleanup(
        &self,
        reservation: &mut PreparedSelectedDistSpawnCleanupReservation,
        requester: Pid,
        request_ref: DreamRef,
        state: DistSpawnCleanupState,
    ) -> Result<(), DistSpawnCleanupState> {
        if requester.local_parts(&self.identity_domain).is_none()
            || request_ref.local_parts(&self.identity_domain).is_none()
        {
            return Err(state);
        }
        let Some(requester_key) = requester.exact_local_identity_key() else {
            return Err(state);
        };
        let Some(request_ref_key) = request_ref.exact_local_identity_key() else {
            return Err(state);
        };
        let mut registry = self
            .dist_spawn_cleanup
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(
            Arc::ptr_eq(&reservation.registry, &self.dist_spawn_cleanup),
            "one selected cleanup consumes its originating registry reservation"
        );
        assert!(
            reservation.remaining > 0,
            "one cleanup consumes one reserved slot"
        );
        reservation.remaining -= 1;
        registry.selected_reserved_entries = registry
            .selected_reserved_entries
            .checked_sub(1)
            .expect("one selected cleanup consumes one global reservation");
        let key = (requester_key, request_ref_key);
        if registry.entries.contains_key(&key)
            || state.connection_epoch.is_none()
            || registry
                .quarantined_peers
                .contains_key(&(state.peer_node.clone(), state.connection_epoch.clone()))
            || registry.entries.len() >= self.dist_spawn_cleanup.limit().get() as usize
        {
            return Err(state);
        }
        registry.entries.insert(key, state);
        Ok(())
    }

    /// Reserve late-reply cleanup storage before selected owner-exit mutation.
    #[doc(hidden)]
    fn try_reserve_selected_dist_spawn_cleanup(
        &self,
        additional: usize,
    ) -> Result<PreparedSelectedDistSpawnCleanupReservation, ()> {
        let mut registry = self
            .dist_spawn_cleanup
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let needed = registry
            .entries
            .len()
            .checked_add(registry.selected_reserved_entries)
            .and_then(|needed| needed.checked_add(additional))
            .ok_or(())?;
        if needed > self.dist_spawn_cleanup.limit().get() as usize {
            return Err(());
        }
        let reserve = registry
            .selected_reserved_entries
            .saturating_add(additional);
        registry.entries.try_reserve(reserve).map_err(|_| ())?;
        registry.selected_reserved_entries += additional;
        Ok(PreparedSelectedDistSpawnCleanupReservation {
            registry: Arc::clone(&self.dist_spawn_cleanup),
            remaining: additional,
        })
    }

    #[doc(hidden)]
    pub fn set_export_lookup(&mut self, lookup: Arc<dyn ExportLookup>) {
        self.export_lookup = Some(lookup);
    }

    #[doc(hidden)]
    pub fn export_lookup(&self) -> Option<&Arc<dyn ExportLookup>> {
        self.export_lookup.as_ref()
    }

    /// Install the post-publication trace code barrier (the VM's
    /// code-generation bump). Installed by the layer-7 scheduler; see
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

    /// Borrow the shared node-local name registry without retaining another owner.
    #[doc(hidden)]
    pub fn name_registry(&self) -> &SharedNameRegistry {
        &self.name_registry
    }

    #[doc(hidden)]
    pub fn set_name_registry(&mut self, registry: SharedNameRegistry) {
        self.name_registry = registry;
    }

    #[doc(hidden)]
    pub fn share_inbound_dist_name_monitors_with(&mut self, other: &Self) {
        self.inbound_dist_name_monitors = Arc::clone(&other.inbound_dist_name_monitors);
        self.clock_monitors = Arc::clone(&other.clock_monitors);
    }

    /// Borrow the sole VM clock-monitor locator cohort.
    #[doc(hidden)]
    pub fn clock_monitor_registry(&self) -> Arc<crate::clock_monitor::ClockMonitorRegistry> {
        Arc::clone(&self.clock_monitors)
    }

    #[doc(hidden)]
    pub fn alias_registry_handle(&self) -> SharedAliasRegistry {
        Arc::clone(&self.alias_table)
    }

    /// Return the total number of aliases in the VM registry.
    #[doc(hidden)]
    pub fn alias_registry_len(&self) -> usize {
        self.alias_table
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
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
    /// Bind one migration admission seat to a fresh runtime reservation.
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
        mut process: StoredProcess,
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

        stored_process_mut(&mut process)
            .inbox
            .bind_seq_trace_generation(self.seq_trace_generation());

        let route = self.inbox_directory.as_ref().map(|_| resident_home);

        let routed_home = route;

        let route_epoch = route.as_ref().map(|_| RouteEpoch::INITIAL);
        let generation = reservation
            .prepare_publication(route, PublicationPhase::Active)
            .map_err(|_| SpawnLimitError)?;
        stored_process_mut(&mut process).bind_private_mailbox_mode(&reservation);
        let directory = reservation.directory_handle();
        Ok(ReservedProcess {
            process,
            literal_area_admissions: dreamvm_gc::ProcessLiteralAreaAdmissionCustody::default(),
            reservation,
            directory,
            generation,
            resident_home,
            routed_home,
            route_epoch,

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
        let reservation = self
            .pid_directory
            .reserve_fresh()
            .map_err(|_| SpawnLimitError)?;
        self.reserve_private_process_from_reservation(
            opts,
            publication_phase,
            resident_home,
            reservation,
        )
        .map_err(|(_, reservation)| {
            drop(reservation);
            SpawnLimitError
        })
    }

    /// Continue one already admitted cross-home birth without reacquiring
    /// lifecycle admission while the canonical coordinator is Gathering.
    /// Every refusal returns the original permit after private rollback.
    #[doc(hidden)]
    pub fn reserve_child_process_with_lifecycle(
        &mut self,
        opts: SpawnOpts,
        resident_home: usize,
        permit: dreamvm_resources::trace_lifecycle::TraceLifecyclePermit,
    ) -> Result<ReservedProcess, crate::PidLifecycleReserveFailure> {
        match self.resident_home {
            Some(configured) => assert_eq!(configured, resident_home),
            None => self.configure_resident_home(resident_home),
        }
        let reservation = self.pid_directory.reserve_fresh_with_lifecycle(permit)?;
        self.reserve_private_process_from_reservation(
            opts,
            PublicationPhase::PendingSpawn,
            resident_home,
            reservation,
        )
        .map_err(|(_, reservation)| crate::PidLifecycleReserveFailure {
            error: crate::PidReserveError::Publication,
            permit: reservation
                .rollback_with_lifecycle()
                .expect("an admitted private birth retains the original permit"),
        })
    }

    fn reserve_private_process_from_reservation(
        &mut self,
        opts: SpawnOpts,
        publication_phase: PublicationPhase,
        resident_home: usize,
        mut reservation: FreshPidReservation,
    ) -> Result<ReservedProcess, (SpawnLimitError, FreshPidReservation)> {
        let pid = reservation.pid().clone();
        let defaults = self.spawn_defaults.get();

        let process = Process::new_with_defaults_in_term_domain(
            self.identity_domain.clone(),
            pid,
            opts,
            &defaults,
            &self.term_domain_lease,
        );
        let mut process = match process {
            Ok(process) => process,
            Err(_) => return Err((SpawnLimitError, reservation)),
        };
        stored_process_mut(&mut process)
            .inbox
            .bind_seq_trace_generation(self.seq_trace_generation());
        debug_assert_eq!(stored_process(&process).status, ProcessStatus::Created);
        debug_assert!(stored_process(&process).spawn_intent.is_none());

        let route = self.inbox_directory.as_ref().map(|_| resident_home);

        let routed_home = route;

        let route_epoch = route.as_ref().map(|_| RouteEpoch::INITIAL);
        let generation = match reservation.prepare_publication(route, publication_phase) {
            Ok(generation) => generation,
            Err(_) => return Err((SpawnLimitError, reservation)),
        };
        stored_process_mut(&mut process).bind_private_mailbox_mode(&reservation);
        let directory = reservation.directory_handle();

        Ok(ReservedProcess {
            process,
            literal_area_admissions: dreamvm_gc::ProcessLiteralAreaAdmissionCustody::default(),
            reservation,
            directory,
            generation,
            resident_home,
            routed_home,
            route_epoch,

            publication_phase,
            table_seat_authority: None,
        })
    }

    #[doc(hidden)]
    /// Reserve one selected distribution queue slot before trace publication.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "the caller maps opaque preparation refusal to its selected operation terminal"
    )]
    pub fn prepare_owned_dist_send(
        &mut self,
        target: DistSendTarget,
        from: Pid,
    ) -> Result<PreparedOwnedDistSendAdmission, ()> {
        self.pending_owned_dist_sends
            .try_reserve(1)
            .map_err(|_| ())?;
        let node = match &target {
            DistSendTarget::Pid { pid, .. } => pid.node_atom(),
            DistSendTarget::AliasRef { alias, .. } => alias.node_atom(),
            DistSendTarget::RegName { node, .. } => node.atom().clone(),
        };
        let original_connection_id = self
            .identity_domain
            .connected_node_entry(&node)
            .map(|entry| u64::from(entry.connection_id));
        Ok(PreparedOwnedDistSendAdmission {
            target,
            original_connection_id,
            from,
            purpose: None,
        })
    }

    /// Reserve one selected remote gen-call send with exact cancellation
    /// identity before its monitor or payload becomes visible.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "the caller maps opaque preparation refusal to its selected operation terminal"
    )]
    pub fn prepare_owned_dist_gen_call_send(
        &mut self,
        target: DistSendTarget,
        from: Pid,
        reply_ref: DreamRef,
    ) -> Result<PreparedOwnedDistSendAdmission, ()> {
        self.pending_owned_dist_sends
            .try_reserve(1)
            .map_err(|_| ())?;
        let node = match &target {
            DistSendTarget::Pid { pid, .. } => pid.node_atom(),
            DistSendTarget::AliasRef { alias, .. } => alias.node_atom(),
            DistSendTarget::RegName { node, .. } => node.atom().clone(),
        };
        let original_connection_id = self
            .identity_domain
            .connected_node_entry(&node)
            .map(|entry| u64::from(entry.connection_id));
        Ok(PreparedOwnedDistSendAdmission {
            target,
            original_connection_id,
            from,
            purpose: Some(PendingOwnedDistSendPurpose::FiberGenCall { reply_ref }),
        })
    }

    /// Reserve one selected off-VM remote call send before its channel alias
    /// or distribution monitor becomes visible.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "the caller maps opaque preparation refusal to its selected operation terminal"
    )]
    pub fn prepare_owned_dist_off_vm_call_send(
        &mut self,
        target: DistSendTarget,
        from: Pid,
        reply_ref: DreamRef,
    ) -> Result<PreparedOwnedDistSendAdmission, ()> {
        self.pending_owned_dist_sends
            .try_reserve(1)
            .map_err(|_| ())?;
        let node = match &target {
            DistSendTarget::Pid { pid, .. } => pid.node_atom(),
            DistSendTarget::AliasRef { alias, .. } => alias.node_atom(),
            DistSendTarget::RegName { node, .. } => node.atom().clone(),
        };
        let original_connection_id = self
            .identity_domain
            .connected_node_entry(&node)
            .map(|entry| u64::from(entry.connection_id));
        Ok(PreparedOwnedDistSendAdmission {
            target,
            original_connection_id,
            from,
            purpose: Some(PendingOwnedDistSendPurpose::OffVmCall { reply_ref }),
        })
    }

    /// Position the next committed outbound distribution signal.
    fn stamp_dist_signal(&mut self) -> DistSignalSeq {
        let seq = DistSignalSeq::from_counter(self.next_dist_signal_seq);
        self.next_dist_signal_seq += 1;
        seq
    }

    fn stamped<T>(&mut self, entry: T) -> Stamped<T> {
        Stamped::new(self.stamp_dist_signal(), entry)
    }

    /// Stamp a prepared batch at its commit, entry by entry in batch order.
    fn stamp_batch<T>(&mut self, batch: &mut PreparedOwnedBatch<Stamped<T>>) {
        for entry in batch.iter_mut() {
            let seq = self.stamp_dist_signal();
            entry.restamp(seq);
        }
    }

    /// Publish one allocation-complete selected distribution send.
    #[doc(hidden)]
    pub fn commit_owned_dist_send(
        &mut self,
        admission: PreparedOwnedDistSendAdmission,
        payload: crate::ResidentOwnedSendPayload,
    ) {
        let PreparedOwnedDistSendAdmission {
            target,
            original_connection_id,
            from,
            purpose,
        } = admission;
        let send = self.stamped(PendingOwnedDistSend {
            target,
            original_connection_id,
            from,
            payload,
            purpose,
        });
        self.pending_owned_dist_sends.push(send);
    }

    /// Reserve a rootless group-leader control before its scalar terminal.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "the caller maps opaque preparation refusal to its selected operation terminal"
    )]
    pub fn prepare_dist_group_leader(
        &mut self,
        target_node: NodeName,
        leader: Pid,
        target: Pid,
        requester: Pid,
        completion: dreamvm_resources::group_leader::GroupLeaderAdmissionAck,
    ) -> Result<PendingDistGroupLeader, ()> {
        self.pending_dist_group_leaders
            .try_reserve(1)
            .map_err(|_| ())?;
        Ok(PendingDistGroupLeader {
            target_node,
            leader,
            target,
            requester,
            completion,
        })
    }

    /// Publish one admitted identity-only control without allocation.
    #[doc(hidden)]
    pub fn commit_dist_group_leader(&mut self, operation: PendingDistGroupLeader) {
        let operation = self.stamped(operation);
        self.pending_dist_group_leaders.push(operation);
    }

    /// Reserve one exact selected remote-exit queue slot before source build.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "the caller maps opaque preparation refusal to its selected operation terminal"
    )]
    pub fn prepare_owned_dist_exit(
        &mut self,
        target_node: NodeName,
        from: Pid,
        to: DistExitTarget,
        priority: bool,
    ) -> Result<PreparedOwnedDistExitAdmission, ()> {
        self.pending_dist_exits.try_reserve(1).map_err(|_| ())?;
        Ok(PreparedOwnedDistExitAdmission {
            target_node,
            from,
            to,
            priority,
        })
    }

    /// Publish one allocation-complete selected remote exit.
    #[doc(hidden)]
    pub fn commit_owned_dist_exit(
        &mut self,
        admission: PreparedOwnedDistExitAdmission,
        payload: crate::ResidentOwnedSendPayload,
    ) {
        let PreparedOwnedDistExitAdmission {
            target_node,
            from,
            to,
            priority,
        } = admission;
        let (reason, trace_token) = payload.into_owned_parts();
        let exit = self.stamped(PendingDistExit {
            target_node,
            from,
            to,
            reason,
            trace_token,
            priority,
        });
        self.pending_dist_exits.push(exit);
    }

    /// Reserve one selected remote-monitor queue slot before publishing the
    /// observer-side monitor origin.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "reservation refusal returns the original monitor source without another fallible allocation"
    )]
    pub fn prepare_selected_dist_monitor(
        &mut self,
        mut pending: PendingDistMonitor,
    ) -> Result<PreparedSelectedDistMonitorAdmission, PendingDistMonitor> {
        if pending.connection_epoch.is_none() {
            pending.connection_epoch = self
                .identity_domain
                .connected_node_epoch(&pending.target.node_atom());
        }
        if self.pending_dist_monitors.try_reserve(1).is_err() {
            return Err(pending);
        }
        Ok(PreparedSelectedDistMonitorAdmission(pending))
    }

    /// Publish one allocation-complete selected remote monitor.
    #[doc(hidden)]
    pub fn commit_selected_dist_monitor(
        &mut self,
        admission: PreparedSelectedDistMonitorAdmission,
    ) {
        let monitor = self.stamped(admission.0);
        self.pending_dist_monitors.push(monitor);
    }

    /// Prepare one selected remote demonitor before removing the observer's
    /// exact outgoing-monitor record.
    #[doc(hidden)]
    pub fn prepare_selected_dist_demonitor(
        &mut self,
        pending: PendingDistDemonitor,
    ) -> Result<PreparedSelectedDistDemonitorAdmission, PendingDistDemonitor> {
        let mut batch = match PreparedOwnedBatch::try_with_capacity(1) {
            Ok(batch) => batch,
            Err(_) => return Err(pending),
        };
        batch
            .try_push_prepared(Stamped::unstamped(pending))
            .map_err(Stamped::into_entry)?;
        Ok(PreparedSelectedDistDemonitorAdmission(batch))
    }

    /// Publish one allocation-complete selected remote demonitor.
    #[doc(hidden)]
    pub fn commit_selected_dist_demonitor(
        &mut self,
        admission: PreparedSelectedDistDemonitorAdmission,
    ) {
        let mut batch = admission.0;
        self.stamp_batch(&mut batch);
        self.pending_dist_demonitors.commit_prepared(batch);
    }

    /// Reserve one selected remote-link queue slot before publishing the
    /// process-owned link half.
    #[doc(hidden)]
    pub fn prepare_selected_dist_link(
        &mut self,
        pending: PendingDistLink,
    ) -> Result<PreparedSelectedDistLinkAdmission, PendingDistLink> {
        if self.pending_dist_links.try_reserve(1).is_err() {
            return Err(pending);
        }
        Ok(PreparedSelectedDistLinkAdmission(pending))
    }

    /// Publish one allocation-complete selected remote link.
    #[doc(hidden)]
    pub fn commit_selected_dist_link(&mut self, admission: PreparedSelectedDistLinkAdmission) {
        let link = self.stamped(admission.0);
        self.pending_dist_links.push(link);
    }

    /// Reserve one selected remote-unlink queue slot before publishing its
    /// process-owned correlation identifier.
    #[doc(hidden)]
    pub fn prepare_selected_dist_unlink(
        &mut self,
        pending: PendingDistUnlink,
    ) -> Result<PreparedSelectedDistUnlinkAdmission, PendingDistUnlink> {
        if self.pending_dist_unlinks.try_reserve(1).is_err() {
            return Err(pending);
        }
        Ok(PreparedSelectedDistUnlinkAdmission(pending))
    }

    /// Publish one allocation-complete selected remote unlink.
    #[doc(hidden)]
    pub fn commit_selected_dist_unlink(&mut self, admission: PreparedSelectedDistUnlinkAdmission) {
        let unlink = self.stamped(admission.0);
        self.pending_dist_unlinks.push(unlink);
    }

    /// Reserve one queue seat so a later spawn-request publication cannot
    /// allocate.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "the caller maps opaque preparation refusal to its selected operation retry"
    )]
    pub fn reserve_dist_spawn_request(&mut self) -> Result<(), ()> {
        self.pending_dist_spawn_requests
            .try_reserve(1)
            .map_err(|_| ())
    }

    /// Reserve one queue seat for a distributed-spawn link outcome.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "the caller maps opaque preparation refusal to its selected operation retry"
    )]
    pub fn reserve_dist_spawn_link(&mut self) -> Result<(), ()> {
        self.pending_dist_spawn_links.try_reserve(1).map_err(|_| ())
    }

    /// Reserve one queue seat for a distributed-spawn monitor outcome.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "the caller maps opaque preparation refusal to its selected operation retry"
    )]
    pub fn reserve_dist_spawn_monitor(&mut self) -> Result<(), ()> {
        self.pending_dist_spawn_monitors
            .try_reserve(1)
            .map_err(|_| ())
    }

    /// Whether an unsent spawn request already chose a different connection
    /// than `epoch`.
    #[doc(hidden)]
    #[must_use]
    pub fn dist_spawn_request_bound_elsewhere(
        &self,
        requester: &Pid,
        request_ref: &DreamRef,
        epoch: &dreamvm_term::VmNodeConnectionEpoch,
    ) -> bool {
        self.pending_dist_spawn_requests.iter().any(|request| {
            &request.from == requester
                && &request.request_ref == request_ref
                && request
                    .connection_epoch
                    .as_ref()
                    .is_some_and(|original| original != epoch)
        })
    }

    /// Bind every still-cold unsent spawn request of `requester` for
    /// `request_ref` to the connection that carried its first frame.
    #[doc(hidden)]
    pub fn bind_dist_spawn_request_epoch(
        &mut self,
        requester: &Pid,
        request_ref: &DreamRef,
        epoch: &dreamvm_term::VmNodeConnectionEpoch,
    ) {
        for request in &mut self.pending_dist_spawn_requests {
            if &request.from == requester
                && &request.request_ref == request_ref
                && request.connection_epoch.is_none()
            {
                request.connection_epoch = Some(epoch.clone());
            }
        }
    }

    #[doc(hidden)]
    pub fn queue_dist_spawn_request(&mut self, request: PendingDistSpawnRequest) {
        let request = self.stamped(request);
        self.pending_dist_spawn_requests.push(request);
    }

    /// Reject the next abandonment source admission on this thread.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn reject_next_dist_spawn_abandon_admission() {
        REJECT_NEXT_DIST_SPAWN_ABANDON.with(|reject| reject.set(true));
    }

    /// Preadmit custody for every queued request matching an abandonment.
    #[doc(hidden)]
    pub fn prepare_dist_spawn_abandon_retirement(
        &self,
        requester: &Pid,
        request_ref: &DreamRef,
    ) -> Result<DistSpawnAbandonRetirement, std::collections::TryReserveError> {
        let count = self
            .pending_dist_spawn_requests
            .iter()
            .filter(|request| request.from == *requester && request.request_ref == *request_ref)
            .count();
        let mut requests = Vec::new();
        #[cfg(any(test, feature = "test-observability"))]
        if REJECT_NEXT_DIST_SPAWN_ABANDON.with(|reject| reject.replace(false)) {
            requests.try_reserve_exact(usize::MAX)?;
        }
        requests.try_reserve_exact(count)?;
        let mut sources = Vec::new();
        sources.try_reserve_exact(1)?;
        sources.push(DistSpawnAbandonSources {
            reply: None,
            requests,
            previous_cleanup: None,
        });
        Ok(DistSpawnAbandonRetirement(sources))
    }

    /// Withdraw all matching queued requests into their preadmitted owner.
    #[doc(hidden)]
    pub fn withdraw_dist_spawn_abandon_requests(
        &mut self,
        requester: &Pid,
        request_ref: &DreamRef,
        retirement: &mut DistSpawnAbandonRetirement,
    ) -> bool {
        let sources = retirement.0.first_mut().expect("one admitted abandonment");
        for request in self.pending_dist_spawn_requests.extract_if(.., |request| {
            request.from == *requester && request.request_ref == *request_ref
        }) {
            assert!(sources.requests.len() < sources.requests.capacity());
            sources.requests.push(request.into_entry());
        }
        !sources.requests.is_empty()
    }

    /// Commit one selected abandonment after admitting all source custody.
    ///
    /// The caller admits the scalar terminal and original source custody
    /// before entering this transaction.
    #[doc(hidden)]
    pub fn commit_selected_dist_spawn_abandon(
        &mut self,
        process: &mut Process,
        request_ref: &DreamRef,
        retirement: &mut DistSpawnAbandonRetirement,
    ) -> Result<bool, std::collections::TryReserveError> {
        let requester = process.pid.clone();
        let reply = if request_ref.local_parts(&self.identity_domain).is_some() {
            process
                .rare_opt()
                .and_then(|rare| rare.dist_spawn_reply_state.get(request_ref))
        } else {
            None
        };
        let Some(reply) = reply else {
            return Ok(false);
        };
        let unsent = self
            .pending_dist_spawn_requests
            .iter()
            .any(|request| request.from == requester && request.request_ref == *request_ref);
        let cleanup = (!unsent && (reply.link || reply.monitor)).then(|| DistSpawnCleanupState {
            peer_node: reply.peer_node.clone(),
            connection_epoch: reply.connection_epoch.clone(),
            link: reply.link,
            monitor: reply.monitor,
            abandoned: true,
            exit_reason: None,
        });
        let registry_owner = Arc::clone(&self.dist_spawn_cleanup);
        let mut registry = registry_owner
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let keys = requester
            .exact_local_identity_key()
            .zip(request_ref.exact_local_identity_key());
        // A missing physical connection retains the existing no-cleanup path.
        let cleanup = cleanup.filter(|value| {
            value.connection_epoch.is_some()
                && requester.local_parts(&self.identity_domain).is_some()
                && keys.is_some()
        });
        let quarantine = cleanup.as_ref().is_some_and(|value| {
            let key = keys.as_ref().expect("qualified cleanup keys");
            let cohort = (value.peer_node.clone(), value.connection_epoch.clone());
            !registry.entries.contains_key(key)
                && (registry.quarantined_peers.contains_key(&cohort)
                    || registry
                        .entries
                        .len()
                        .checked_add(registry.selected_reserved_entries)
                        .is_none_or(|needed| needed >= registry_owner.limit().get() as usize))
        });
        if let Some(value) = &cleanup {
            let key = keys.as_ref().expect("qualified cleanup keys");
            if quarantine {
                let cohort = (value.peer_node.clone(), value.connection_epoch.clone());
                if !registry.quarantined_peers.contains_key(&cohort) {
                    registry.quarantined_peers.try_reserve(1)?;
                }
                if !registry.pending_quarantines.contains(&cohort) {
                    registry.pending_quarantines.try_reserve(1)?;
                }
            } else if !registry.entries.contains_key(key) {
                let reserved = registry.selected_reserved_entries.saturating_add(1);
                registry.entries.try_reserve(reserved)?;
            }
        }
        let reply = process
            .rare_opt_mut()
            .expect("the admitted reply remains present")
            .dist_spawn_reply_state
            .remove(request_ref)
            .expect("the admitted reply remains present");
        retirement.retain_reply(reply);
        self.withdraw_dist_spawn_abandon_requests(&requester, request_ref, retirement);
        if let Some(cleanup) = cleanup {
            if quarantine {
                let cohort = (cleanup.peer_node.clone(), cleanup.connection_epoch.clone());
                registry
                    .quarantined_peers
                    .entry(cohort.clone())
                    .or_default();
                registry.pending_quarantines.insert(cohort);
            } else {
                let previous = registry
                    .entries
                    .insert(keys.expect("qualified cleanup keys"), cleanup);
                retirement
                    .0
                    .first_mut()
                    .expect("one admitted abandonment")
                    .previous_cleanup = previous;
            }
        }
        Ok(true)
    }

    /// Withdraw one exact selected spawn request after its peer disconnects.
    #[doc(hidden)]
    pub fn take_selected_pending_dist_spawn_request(
        &mut self,
        requester: &Pid,
        request_ref: &DreamRef,
    ) -> Option<PendingDistSpawnRequest> {
        let position = self
            .pending_dist_spawn_requests
            .iter()
            .position(|request| {
                request.from == *requester && request.request_ref == *request_ref
            })?;
        Some(
            self.pending_dist_spawn_requests
                .remove(position)
                .into_entry(),
        )
    }

    #[doc(hidden)]
    pub fn queue_dist_monitor(&mut self, mut pending: PendingDistMonitor) {
        if pending.connection_epoch.is_none() {
            pending.connection_epoch = self
                .identity_domain
                .connected_node_epoch(&pending.target.node_atom());
        }
        let pending = self.stamped(pending);
        self.pending_dist_monitors.push(pending);
    }

    #[doc(hidden)]
    pub fn queue_dist_demonitor(&mut self, pending: PendingDistDemonitor) {
        let pending = self.stamped(pending);
        self.pending_dist_demonitors.push(pending);
    }

    #[doc(hidden)]
    pub fn queue_dist_link(&mut self, pending: PendingDistLink) {
        let pending = self.stamped(pending);
        self.pending_dist_links.push(pending);
    }

    #[doc(hidden)]
    pub fn queue_dist_unlink(&mut self, pending: PendingDistUnlink) {
        let pending = self.stamped(pending);
        self.pending_dist_unlinks.push(pending);
    }

    #[doc(hidden)]
    pub fn queue_dist_exit(&mut self, pending: PendingDistExit) {
        let pending = self.stamped(pending);
        self.pending_dist_exits.push(pending);
    }

    #[doc(hidden)]
    pub fn queue_dist_relationship_noproc(&mut self, pending: PendingDistRelationshipNoproc) {
        let pending = self.stamped(pending);
        self.pending_dist_relationship_noprocs.push(pending);
    }

    /// Commit one allocation-complete owner-exit demonitor batch.
    fn commit_selected_owner_exit_dist_demonitors(
        &mut self,
        mut pending: PreparedOwnedBatch<Stamped<PendingDistDemonitor>>,
    ) {
        self.stamp_batch(&mut pending);
        self.pending_dist_demonitors.commit_prepared(pending);
    }

    /// Commit one allocation-complete owner-exit link-retirement batch.
    fn commit_selected_owner_exit_dist_link_exits(
        &mut self,
        mut pending: PreparedOwnedBatch<Stamped<PendingDistLinkExit>>,
    ) {
        self.stamp_batch(&mut pending);
        self.pending_dist_link_exits.commit_prepared(pending);
    }

    /// Commit one allocation-complete queued relationship response batch.
    fn commit_selected_owner_exit_dist_relationship_noprocs(
        &mut self,
        mut pending: PreparedOwnedBatch<Stamped<PendingDistRelationshipNoproc>>,
    ) {
        self.stamp_batch(&mut pending);
        self.pending_dist_relationship_noprocs
            .commit_prepared(pending);
    }

    #[doc(hidden)]
    pub fn queue_dist_spawn_link(&mut self, pending: PendingDistSpawnLink) {
        let pending = self.stamped(pending);
        self.pending_dist_spawn_links.push(pending);
    }

    #[doc(hidden)]
    pub fn queue_dist_spawn_monitor(&mut self, pending: PendingDistSpawnMonitor) {
        let pending = self.stamped(pending);
        self.pending_dist_spawn_monitors.push(pending);
    }

    #[doc(hidden)]
    pub fn queue_dist_spawn_reply(&mut self, pending: PendingDistSpawnReply) {
        let pending = self.stamped(pending);
        self.pending_dist_spawn_req_replies.push(pending);
    }

    /// Reserve the complete private storage for one selected spawn reply.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "the caller maps opaque preparation refusal to its selected operation terminal"
    )]
    pub fn prepare_selected_dist_spawn_reply(&self) -> Result<SelectedDistSpawnReplyAdmission, ()> {
        PreparedOwnedBatch::try_with_capacity(1)
            .map(SelectedDistSpawnReplyAdmission)
            .map_err(|_| ())
    }

    /// Commit one filled selected reply to the durable node-facing FIFO.
    #[doc(hidden)]
    pub fn commit_selected_dist_spawn_reply(&mut self, prepared: PreparedSelectedDistSpawnReply) {
        let mut batch = prepared.0;
        self.stamp_batch(&mut batch);
        self.pending_dist_spawn_req_replies.commit_prepared(batch);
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
    /// Observe selected distribution routes without borrowing their roots.
    #[doc(hidden)]
    pub fn pending_owned_dist_sends(&self) -> &[Stamped<PendingOwnedDistSend>] {
        &self.pending_owned_dist_sends
    }

    /// Observe monitor requests awaiting distribution transport.
    #[doc(hidden)]
    pub fn pending_dist_monitors(&self) -> &[Stamped<PendingDistMonitor>] {
        &self.pending_dist_monitors
    }

    /// Observe demonitor requests awaiting distribution transport.
    #[doc(hidden)]
    /// Observe link requests awaiting distribution transport.
    #[doc(hidden)]
    pub fn pending_dist_links(&self) -> &[Stamped<PendingDistLink>] {
        &self.pending_dist_links
    }

    /// Observe unlink requests awaiting distribution transport.
    #[doc(hidden)]
    pub fn pending_dist_unlinks(&self) -> &[Stamped<PendingDistUnlink>] {
        &self.pending_dist_unlinks
    }

    /// Observe distributed-spawn monitor outcomes awaiting transport.
    #[doc(hidden)]
    pub fn pending_dist_spawn_monitors(&self) -> &[Stamped<PendingDistSpawnMonitor>] {
        &self.pending_dist_spawn_monitors
    }

    /// Observe distributed-spawn link outcomes awaiting transport.
    #[doc(hidden)]
    pub fn pending_dist_spawn_links(&self) -> &[Stamped<PendingDistSpawnLink>] {
        &self.pending_dist_spawn_links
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

    /// Claim every parked outbound distribution signal, merged into the order
    /// this scheduler's processes committed them.
    ///
    /// The claim owns the records: one that is never routed is a batch of
    /// dropped signals. Registered-name monitor binds carry no wire frame and
    /// are claimed separately by [`Self::take_pending_dist_name_monitor_binds`].
    #[doc(hidden)]
    pub fn take_dist_outbox(
        &mut self,
    ) -> DistOutboxClaim<PendingOwnedDistSend, PendingDistSpawnLink> {
        DistOutboxClaim::new(
            std::mem::take(&mut self.pending_owned_dist_sends).into_iter(),
            std::mem::take(&mut self.pending_dist_monitors).into_iter(),
            self.pending_dist_demonitors.drain(),
            std::mem::take(&mut self.pending_dist_links).into_iter(),
            std::mem::take(&mut self.pending_dist_unlinks).into_iter(),
            std::mem::take(&mut self.pending_dist_group_leaders).into_iter(),
            std::mem::take(&mut self.pending_dist_exits).into_iter(),
            self.pending_dist_link_exits.drain(),
            self.pending_dist_relationship_noprocs.drain(),
            std::mem::take(&mut self.pending_dist_spawn_requests).into_iter(),
            self.pending_dist_spawn_req_replies.drain(),
            std::mem::take(&mut self.pending_dist_spawn_links).into_iter(),
            std::mem::take(&mut self.pending_dist_spawn_monitors).into_iter(),
            std::mem::take(&mut self.pending_off_vm_remote_channel_monitors).into_iter(),
            std::mem::take(&mut self.pending_off_vm_remote_channel_demonitors).into_iter(),
        )
    }

    /// Returns `true` if any outbound distribution signals are pending in this
    /// process state's outbox queues.
    #[doc(hidden)]
    pub fn has_pending_dist_outbox(&self) -> bool {
        !self.pending_owned_dist_sends.is_empty()
            || !self.pending_dist_monitors.is_empty()
            || !self.pending_dist_demonitors.is_empty()
            || !self.pending_dist_links.is_empty()
            || !self.pending_dist_unlinks.is_empty()
            || !self.pending_dist_group_leaders.is_empty()
            || !self.pending_dist_exits.is_empty()
            || !self.pending_dist_link_exits.is_empty()
            || !self.pending_dist_relationship_noprocs.is_empty()
            || !self.pending_dist_spawn_requests.is_empty()
            || !self.pending_dist_spawn_req_replies.is_empty()
            || !self.pending_dist_spawn_links.is_empty()
            || !self.pending_dist_spawn_monitors.is_empty()
            || !self.pending_off_vm_remote_channel_monitors.is_empty()
            || !self.pending_off_vm_remote_channel_demonitors.is_empty()
    }

    /// Withdraw only the unclaimed distributed-spawn requests.
    ///
    /// Every other parked signal keeps its queue position and stamp.
    #[doc(hidden)]
    pub fn take_pending_dist_spawn_requests(&mut self) -> Vec<PendingDistSpawnRequest> {
        std::mem::take(&mut self.pending_dist_spawn_requests)
            .into_iter()
            .map(Stamped::into_entry)
            .collect()
    }

    /// Park the unrouted remainder of a claim back on its queues, stamps intact.
    ///
    /// Only the test-support category takers call this. They claim and restore
    /// inside one exclusive turn, so no producer commits in between and every
    /// restored record still precedes anything stamped later.
    #[doc(hidden)]
    pub fn restore_dist_outbox(
        &mut self,
        claim: DistOutboxClaim<PendingOwnedDistSend, PendingDistSpawnLink>,
    ) {
        let DistOutboxClaim {
            mask: _,
            sends,
            monitors,
            demonitors,
            links,
            unlinks,
            group_leaders,
            exits,
            link_exits,
            relationship_noprocs,
            spawn_requests,
            spawn_replies,
            spawn_links,
            spawn_monitors,
            off_vm_monitors,
            off_vm_demonitors,
        } = claim;
        self.pending_owned_dist_sends.extend(sends);
        self.pending_dist_monitors.extend(monitors);
        demonitors.for_each(|entry| self.pending_dist_demonitors.push(entry));
        self.pending_dist_links.extend(links);
        self.pending_dist_unlinks.extend(unlinks);
        self.pending_dist_group_leaders.extend(group_leaders);
        self.pending_dist_exits.extend(exits);
        link_exits.for_each(|entry| self.pending_dist_link_exits.push(entry));
        relationship_noprocs.for_each(|entry| self.pending_dist_relationship_noprocs.push(entry));
        self.pending_dist_spawn_requests.extend(spawn_requests);
        spawn_replies.for_each(|entry| self.pending_dist_spawn_req_replies.push(entry));
        self.pending_dist_spawn_links.extend(spawn_links);
        self.pending_dist_spawn_monitors.extend(spawn_monitors);
        self.pending_off_vm_remote_channel_monitors
            .extend(off_vm_monitors);
        self.pending_off_vm_remote_channel_demonitors
            .extend(off_vm_demonitors);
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

    /// Drain peers whose next unretained cleanup requires connection teardown.
    ///
    /// The quarantine itself remains armed until node-down cleanup calls
    /// [`Self::drop_dist_spawn_cleanup_for_node`]. This prevents work produced
    /// before the disconnect event is applied from reopening the leak window.
    pub fn take_dist_spawn_cleanup_quarantines(
        &self,
    ) -> Vec<(NodeName, dreamvm_term::VmNodeConnectionEpoch)> {
        let mut registry = self
            .dist_spawn_cleanup
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        registry
            .pending_quarantines
            .drain()
            .filter_map(|(node, epoch)| epoch.map(|epoch| (node, epoch)))
            .collect()
    }

    /// Whether `node` must remain disconnected until node-down cleanup lands.
    #[must_use]
    pub fn dist_spawn_cleanup_peer_quarantined(&self, node: &NodeName) -> bool {
        self.dist_spawn_cleanup
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .quarantined_peers
            .keys()
            .any(|(peer, _)| peer == node)
    }

    /// Snapshot peers held disconnected until every scheduler applies node-down.
    #[doc(hidden)]
    #[must_use]
    pub fn dist_spawn_cleanup_quarantined_peers(
        &self,
    ) -> Vec<(NodeName, dreamvm_term::VmNodeConnectionEpoch)> {
        self.dist_spawn_cleanup
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .quarantined_peers
            .keys()
            .filter_map(|(node, epoch)| epoch.clone().map(|epoch| (node.clone(), epoch)))
            .collect()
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

    /// Return whether `node` is this VM's current wire-visible identity.
    #[doc(hidden)]
    pub fn is_local_node(&self, node: &erly_symbols::Atom) -> bool {
        process_services::is_local_node(&self.identity_domain, node)
    }

    /// Snapshot only unclaimed monitors belonging to the original connection.
    /// Cold unbound requests are not teardown work for a retired controller.
    ///
    /// # Errors
    /// Returns a reservation failure before publishing a cleanup cohort.
    #[doc(hidden)]
    pub fn prepare_selected_nodedown_pending_monitors(
        &self,
        epoch: Option<&dreamvm_term::VmNodeConnectionEpoch>,
    ) -> Result<Vec<PendingDistMonitor>, std::collections::TryReserveError> {
        let matches = |entry: &&Stamped<PendingDistMonitor>| {
            epoch.is_some() && entry.connection_epoch.as_ref() == epoch
        };
        let count = self.pending_dist_monitors.iter().filter(matches).count();
        let mut selected = Vec::new();
        selected.try_reserve_exact(count)?;
        selected.extend(
            self.pending_dist_monitors
                .iter()
                .filter(matches)
                .map(|entry| PendingDistMonitor::clone(entry)),
        );
        Ok(selected)
    }

    /// Withdraw the exact unclaimed source after its original DOWN publishes.
    #[doc(hidden)]
    pub fn commit_selected_nodedown_pending_monitor(&mut self, original: &PendingDistMonitor) {
        self.pending_dist_monitors.retain(|entry| {
            !(entry.watcher == original.watcher
                && entry.target == original.target
                && entry.ref_ == original.ref_
                && entry.connection_epoch == original.connection_epoch)
        });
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

    /// Cancel one selected distributed gen-call while both its monitor and
    /// owned request remain unpublished in this scheduler's outbox.
    ///
    /// The reply reference is retained as rootless purpose metadata beside
    /// the owned send, so cancellation never traverses or reconstructs the
    /// request envelope. Both exact queue positions are found before either
    /// is removed. Once the monitor has left this scheduler, the caller must
    /// retain the request and publish the pre-reserved demonitor instead.
    #[doc(hidden)]
    pub fn cancel_pending_owned_dist_gen_call(
        &mut self,
        caller: &Pid,
        server: &FiberCallTarget,
        reply_ref: &DreamRef,
    ) -> Option<PendingOwnedDistSend> {
        let monitor_index = self.pending_dist_monitors.iter().position(|monitor| {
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
            monitor.watcher == *caller && target_matches && monitor.ref_ == *reply_ref
        });
        let send_index = self.pending_owned_dist_sends.iter().position(|send| {
            let target_matches = match (&send.target, server) {
                (DistSendTarget::Pid { pid: target, .. }, FiberCallTarget::Pid(pid)) => {
                    target == pid
                }
                (
                    DistSendTarget::RegName {
                        name: target_name,
                        node: target_node,
                        ..
                    },
                    FiberCallTarget::RemoteName { name, node },
                ) => target_name == name && target_node == node,
                _ => false,
            };
            let purpose_matches = matches!(
                &send.purpose,
                Some(PendingOwnedDistSendPurpose::FiberGenCall {
                    reply_ref: send_ref,
                }) if send_ref == reply_ref
            );
            send.from == *caller && target_matches && purpose_matches
        });
        let (Some(monitor_index), Some(send_index)) = (monitor_index, send_index) else {
            return None;
        };
        self.pending_dist_monitors.remove(monitor_index);
        let send = self.pending_owned_dist_sends.remove(send_index);
        Some(send.into_entry())
    }

    /// Cancel one selected mailbox-await request while its distinct monitor
    /// and reply-alias identities are both still unpublished.
    ///
    /// `dreamvm_native:get_state` deliberately uses separate references for
    /// the process monitor and the reply alias. Both queue positions are found
    /// before either is removed, so refusal leaves the exact pair intact.
    #[doc(hidden)]
    pub fn cancel_pending_owned_mailbox_await(
        &mut self,
        caller: &Pid,
        target: &Pid,
        monitor_ref: &DreamRef,
        reply_alias: &DreamRef,
    ) -> Option<PendingOwnedDistSend> {
        let monitor_index = self.pending_dist_monitors.iter().position(|monitor| {
            monitor.watcher == *caller
                && matches!(&monitor.target, DistMonitorTarget::Pid(pid) if pid == target)
                && monitor.ref_ == *monitor_ref
        });
        let send_index = self.pending_owned_dist_sends.iter().position(|send| {
            send.from == *caller
                && matches!(&send.target, DistSendTarget::Pid { pid, .. } if pid == target)
                && matches!(
                    &send.purpose,
                    Some(PendingOwnedDistSendPurpose::FiberGenCall { reply_ref })
                        if reply_ref == reply_alias
                )
        });
        let (Some(monitor_index), Some(send_index)) = (monitor_index, send_index) else {
            return None;
        };
        self.pending_dist_monitors.remove(monitor_index);
        let send = self.pending_owned_dist_sends.remove(send_index);
        Some(send.into_entry())
    }

    /// Cancel one selected off-VM request while it remains unpublished in
    /// this scheduler's owned distribution queue.
    ///
    /// The channel reference is the request's rootless cancellation identity.
    /// Removing the alias therefore retires the exact request owner before the
    /// node driver can detach it into a connection FIFO.
    #[doc(hidden)]
    pub fn cancel_pending_owned_dist_off_vm_call(
        &mut self,
        reply_ref: &DreamRef,
    ) -> Option<PendingOwnedDistSend> {
        let send_index = self.pending_owned_dist_sends.iter().position(|send| {
            matches!(
                &send.purpose,
                Some(PendingOwnedDistSendPurpose::OffVmCall {
                    reply_ref: send_ref,
                }) if send_ref == reply_ref
            )
        })?;
        let send = self.pending_owned_dist_sends.remove(send_index);
        Some(send.into_entry())
    }

    /// Retain a PID only when its provenance belongs to this VM.
    #[doc(hidden)]
    pub fn canonical_local_pid(&self, pid: &Pid) -> Option<Pid> {
        process_services::canonical_local_pid(&self.identity_domain, pid)
    }

    /// Return whether this VM currently has a distribution identity.
    #[doc(hidden)]
    #[inline]
    pub fn has_distribution_identity(&self) -> bool {
        self.identity_domain.has_distribution_identity()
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

    /// Count live node pids through the canonical liveness set.
    #[doc(hidden)]
    pub fn live_set_len(&self) -> usize {
        self.pid_directory.live_set_len()
    }

    /// Snapshot node-wide live PID addresses without granting resident access.
    #[doc(hidden)]
    pub fn live_pids(&self) -> Vec<Pid> {
        self.pid_directory.live_set().snapshot()
    }

    /// Borrow the exact VM scalar token-generation service.
    #[doc(hidden)]
    pub fn seq_trace_generation(&self) -> crate::SeqTraceResetGeneration {
        self.pid_directory.seq_trace_generation()
    }

    /// Fallibly snapshot exact VM live addresses for complete owner fanout.
    #[doc(hidden)]
    pub fn try_live_pids(&self) -> Result<Vec<Pid>, std::collections::TryReserveError> {
        self.pid_directory.live_set().try_snapshot()
    }

    /// Capture exact published targets for literal-area retirement.
    #[doc(hidden)]
    pub fn try_snapshot_literal_release_targets(
        &self,
    ) -> Result<Vec<crate::LiteralReleaseTarget>, std::collections::TryReserveError> {
        self.pid_directory.try_snapshot_published_targets()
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

    /// Fallibly install one selected channel alias without allocating after
    /// mutation.
    #[doc(hidden)]
    pub fn try_insert_channel_alias(
        &mut self,
        alias: DreamRef,
        sender: CompletionSender,
    ) -> Result<(), CompletionSender> {
        if alias.local_parts(&self.identity_domain).is_none() {
            return Err(sender);
        }
        self.alias_table
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .try_insert_channel(alias, sender)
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

    /// Fallibly install one selected monitored channel alias while target
    /// liveness remains serialized by the node-global alias lock.
    #[doc(hidden)]
    pub fn try_insert_monitored_channel_alias(
        &mut self,
        alias: DreamRef,
        target: Pid,
        sender: CompletionSender,
    ) -> Result<(), SelectedMonitoredChannelAliasAdmissionFailure> {
        if alias.local_parts(&self.identity_domain).is_none()
            || target.local_parts(&self.identity_domain).is_none()
        {
            return Err(SelectedMonitoredChannelAliasAdmissionFailure::NoProc(
                sender,
            ));
        }
        let mut aliases = self
            .alias_table
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !self.pid_directory.live_set().contains(&target) {
            return Err(SelectedMonitoredChannelAliasAdmissionFailure::NoProc(
                sender,
            ));
        }
        aliases
            .try_insert_monitored_channel(alias, target, sender)
            .map_err(SelectedMonitoredChannelAliasAdmissionFailure::Retry)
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

    /// Whether this local owner has a published priority process alias.
    /// The scalar observation releases the registry guard before returning.
    #[doc(hidden)]
    pub fn has_priority_aliases(&self, owner: &Pid) -> bool {
        owner.local_parts(&self.identity_domain).is_some()
            && self
                .alias_table
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .has_priority_aliases(owner)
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

    /// Resolve one selected inbound alias exit under one registry snapshot.
    ///
    /// The returned owner is only a destination candidate. The scheduler must
    /// still reserve its exact resident route before building the exit reason.
    #[doc(hidden)]
    pub fn resolve_selected_inbound_alias_exit(
        &self,
        alias: &DreamRef,
        wire_priority: bool,
    ) -> Option<SelectedInboundAliasExitTarget> {
        alias.local_parts(&self.identity_domain)?;
        let (owner, priority) = self
            .alias_table
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .selected_inbound_exit_target(alias, wire_priority)?;
        Some(SelectedInboundAliasExitTarget { owner, priority })
    }

    /// Reserve one exact local off-VM channel alias without consuming it.
    ///
    /// `Ok(None)` distinguishes an absent alias or a process alias. A
    /// temporary `Err(())` means another selected send currently owns the
    /// channel reservation, so later replies cannot overtake it.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "the caller maps route or reservation refusal to its selected lifecycle terminal"
    )]
    pub fn reserve_selected_channel_alias(
        &self,
        alias: &DreamRef,
    ) -> Result<Option<crate::SelectedChannelAliasReservation>, ()> {
        crate::reserve_selected_channel_alias(&self.alias_table, alias)
    }

    /// Reserve a channel reply and its possible remote demonitor seat.
    ///
    /// # Errors
    /// Returns refusal before consuming the alias if cleanup capacity or the
    /// original channel reservation is unavailable.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "selected reply refusal preserves the original inbound recipe"
    )]
    pub fn prepare_selected_channel_reply(
        &mut self,
        alias: &DreamRef,
    ) -> Result<Option<crate::SelectedChannelAliasReservation>, ()> {
        self.prepare_selected_channel_reply_cleanup(alias)?;
        self.reserve_selected_channel_alias(alias)
    }

    /// Admit cleanup capacity for the reply's current established monitor.
    ///
    /// A retained reply calls this again immediately before its synchronous
    /// commit because other replies may consume earlier spare capacity.
    ///
    /// # Errors
    /// Returns refusal without consuming the reply or changing monitor state.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "cleanup admission refusal retains the original selected reply"
    )]
    pub fn prepare_selected_channel_reply_cleanup(&mut self, alias: &DreamRef) -> Result<(), ()> {
        if alias.exact_local_identity_key().is_some_and(|key| {
            self.established_off_vm_remote_channel_monitors
                .contains_key(&key)
        }) {
            self.pending_off_vm_remote_channel_demonitors
                .try_reserve(1)
                .map_err(|_| ())?;
        }
        Ok(())
    }

    /// Commit a reserved reply and withdraw its original remote request.
    ///
    /// # Panics
    /// Panics if the original preadmitted demonitor seat was consumed before
    /// the same synchronous reply transaction commits.
    ///
    /// Cleanup storage is admitted by `prepare_selected_channel_reply_cleanup`
    /// immediately before this synchronous transaction. A retained reply must
    /// renew its admission after yielding. The returned request retires outside
    /// resident loans.
    #[doc(hidden)]
    pub fn commit_selected_channel_reply(
        &mut self,
        reservation: crate::SelectedChannelAliasReservation,
    ) -> (Option<CompletionSender>, Option<PendingOwnedDistSend>) {
        let alias = reservation.alias().clone();
        let sender = reservation.commit();
        if sender.is_none() {
            return (None, None);
        }
        self.cancel_pending_off_vm_remote_channel_monitor(&alias);
        let request = self.cancel_pending_owned_dist_off_vm_call(&alias);
        if let Some(established) = alias
            .exact_local_identity_key()
            .and_then(|key| self.established_off_vm_remote_channel_monitors.remove(&key))
        {
            assert!(
                self.pending_off_vm_remote_channel_demonitors.len()
                    < self.pending_off_vm_remote_channel_demonitors.capacity(),
                "selected reply preadmits its demonitor seat"
            );
            let demonitor = self.stamped(established.into_demonitor());
            self.pending_off_vm_remote_channel_demonitors
                .push(demonitor);
        }
        (sender, request)
    }

    /// Reserve one fresh process alias without making it visible to sends.
    #[doc(hidden)]
    pub fn reserve_selected_process_alias(
        &self,
        alias: DreamRef,
        owner: Pid,
    ) -> Result<
        crate::SelectedProcessAliasReservation,
        crate::SelectedProcessAliasReservationRejection,
    > {
        crate::reserve_selected_process_alias(&self.alias_table, alias, owner)
    }

    /// Retire a reply alias only after the first ordered alias message installs.
    #[doc(hidden)]
    pub fn consume_selected_reply_alias(&self, alias: &DreamRef, owner: &Pid) {
        self.alias_table
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .consume_reply(alias, owner);
    }

    /// Reserve one exact off-VM monitor completion before building its reason.
    ///
    /// `Ok(None)` means cancellation, a previous completion, or a process
    /// alias already owns the reference. `Err(())` preserves FIFO ordering when
    /// another selected publication owns the channel reservation.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "the caller maps route or reservation refusal to its selected lifecycle terminal"
    )]
    pub fn prepare_selected_channel_monitor_down(
        &self,
        alias: &DreamRef,
    ) -> Result<Option<PreparedSelectedChannelMonitorDown>, ()> {
        self.reserve_selected_channel_alias(alias)
            .map(|reservation| {
                reservation.map(|reservation| PreparedSelectedChannelMonitorDown {
                    alias: alias.clone(),
                    reservation,
                })
            })
    }

    /// Commit one reservation-held remote monitor completion.
    ///
    /// The peer already retired the monitor, so this terminal removes pending
    /// and established local bookkeeping without emitting `DOP_DEMONITOR_P`.
    /// It performs no allocation and returns the one-shot callback for
    /// post-state invocation by the scheduler.
    #[doc(hidden)]
    pub fn commit_selected_channel_monitor_down(
        &mut self,
        prepared: PreparedSelectedChannelMonitorDown,
    ) -> Option<CompletionSender> {
        let PreparedSelectedChannelMonitorDown { alias, reservation } = prepared;
        self.cancel_pending_off_vm_remote_channel_monitor(&alias);
        if let Some(key) = alias.exact_local_identity_key() {
            self.established_off_vm_remote_channel_monitors.remove(&key);
        }
        reservation.commit()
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

            drop(self.cancel_pending_owned_dist_off_vm_call(alias));
            if let Some(established) = alias
                .exact_local_identity_key()
                .and_then(|key| self.established_off_vm_remote_channel_monitors.remove(&key))
            {
                let demonitor = self.stamped(established.into_demonitor());
                self.pending_off_vm_remote_channel_demonitors
                    .push(demonitor);
            }
        }
        sender
    }

    /// Complete one selected monitored channel with an owned server-down
    /// reason, consuming any unpublished request with the same reference.
    #[doc(hidden)]
    pub fn complete_channel_alias_server_down_owned(
        &mut self,
        alias: &DreamRef,
        reason: OwnedTerm,
    ) -> bool {
        if alias.local_parts(&self.identity_domain).is_none() {
            return false;
        }
        self.cancel_pending_off_vm_remote_channel_monitor(alias);
        drop(self.cancel_pending_owned_dist_off_vm_call(alias));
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

    /// Remove one dead signal subscriber.
    #[doc(hidden)]
    pub fn prune_signal_subscriber(&mut self, sig_name: &str, pid: &Pid) {
        self.os_signal_inbox.prune_subscriber(sig_name, pid);
    }

    /// Drop every native signal subscription held by an exited process.
    #[doc(hidden)]
    pub fn remove_signal_subscriber(&mut self, pid: &Pid) {
        self.os_signal_inbox.remove_pid(pid);
    }

    /// Queue one off-VM remote channel monitor for distribution transport.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "the caller maps route or reservation refusal to its selected lifecycle terminal"
    )]
    pub fn prepare_off_vm_remote_channel_monitor(&mut self) -> Result<(), ()> {
        self.pending_off_vm_remote_channel_monitors
            .try_reserve(1)
            .map_err(|_| ())
    }

    /// Queue one off-VM remote channel monitor for distribution transport.
    #[doc(hidden)]
    pub fn queue_off_vm_remote_channel_monitor(
        &mut self,
        monitor: PendingOffVmRemoteChannelMonitor,
    ) {
        let monitor = self.stamped(monitor);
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
        self.pending_dist_monitors.clear();
        self.pending_off_vm_remote_channel_monitors.clear();
        self.established_off_vm_remote_channel_monitors.clear();
        self.pending_off_vm_remote_channel_demonitors.clear();
        self.pending_dist_name_monitor_binds.clear();
        self.inbound_dist_name_monitors
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();

        drop(self.pending_dist_demonitors.drain());
        self.pending_dist_links.clear();
        self.pending_dist_exits.clear();

        self.pending_dist_group_leaders.clear();

        drop(self.pending_dist_link_exits.drain());

        drop(self.pending_dist_relationship_noprocs.drain());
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

            arrival_senders: None,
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

    /// Install the exact-route PID-control transport.
    ///
    /// Selected delivery uses the separately installed arrival-notice
    /// transport; this route carries selected suspend-release and autoload-ready
    /// controls. The default profile also uses it for payload-free delivery
    /// wakes. Without a matching multi-scheduler vector, a routed operation is
    /// not admitted.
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

    #[doc(hidden)]
    pub fn install_arrival_cross_sched_outbox(&mut self, senders: Vec<ArrivalCrossSchedSender>) {
        let outbox = self
            .cross_sched
            .as_mut()
            .expect("the scheduler-control outbox must be installed first");
        assert_eq!(senders.len(), outbox.senders.len());
        outbox.arrival_senders = Some(senders);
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
    /// Repost a notice through its original shared ingress lane.
    ///
    /// # Errors
    /// Returns the untouched notice on admission refusal or receiver closure.
    #[doc(hidden)]
    #[allow(clippy::result_large_err)]
    pub fn repost_arrival_notice_recovering(
        &self,
        home: usize,
        notice: crate::ArrivalWakeNotice,
    ) -> Result<(), crate::ArrivalWakeNotice> {
        let Some(outbox) = &self.cross_sched else {
            return Err(notice);
        };
        let Some(sender) = outbox.arrival_sender(home) else {
            return Err(notice);
        };
        sender.try_send_recovering(notice)?;
        outbox.record_activity();
        if let Some(wake) = &outbox.wake_home {
            wake(home);
        }
        Ok(())
    }

    /// Repost the original exact PID control without losing refused custody.
    ///
    /// # Errors
    /// Returns the untouched record on admission refusal or receiver closure.
    #[doc(hidden)]
    #[allow(clippy::result_large_err)]
    pub fn repost_routed_pid_signal_recovering(
        &self,
        home: usize,
        routed: crate::RoutedPidSignal,
    ) -> Result<(), crate::RoutedPidSignal> {
        let Some(outbox) = &self.cross_sched else {
            return Err(routed);
        };
        let Some(sender) = outbox
            .routed_senders
            .as_ref()
            .and_then(|senders| senders.get(home))
        else {
            return Err(routed);
        };
        sender.try_send_recovering(routed)?;
        outbox.record_activity();
        if let Some(wake) = &outbox.wake_home {
            wake(home);
        }
        Ok(())
    }

    /// Route one original rootless control, retaining it on admission refusal.
    ///
    /// # Errors
    /// Returns the untouched control on admission refusal or receiver closure.
    #[doc(hidden)]
    #[allow(clippy::result_large_err)]
    pub fn route_control_to_home_recovering(
        &self,
        home: usize,
        signal: CrossSchedSignal,
    ) -> Result<(), CrossSchedSignal> {
        let Some(outbox) = &self.cross_sched else {
            return Err(signal);
        };
        let Some(sender) = outbox.senders.get(home) else {
            return Err(signal);
        };
        sender.try_send_recovering(signal)?;
        outbox.record_activity();
        if let Some(wake) = &outbox.wake_home {
            wake(home);
        }
        Ok(())
    }

    /// Repost one already-classified exact PID control through its installed queue.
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

    /// Commit an already admitted original control batch to its installed home.
    /// The existing FIFO orders this fence after earlier accepted deliveries.
    ///
    /// # Errors
    /// Returns the untouched batch if the installed home or receiver is gone.
    #[doc(hidden)]
    pub fn route_prepared_control_to_home(
        &self,
        home: usize,
        batch: dreamvm_resources::cross_sched::PreparedOwnedBatch<CrossSchedSignal>,
    ) -> Result<(), dreamvm_resources::cross_sched::PreparedOwnedBatch<CrossSchedSignal>> {
        let Some(outbox) = &self.cross_sched else {
            return Err(batch);
        };
        let Some(sender) = outbox.senders.get(home) else {
            return Err(batch);
        };
        sender.commit_prepared(batch)?;
        outbox.record_activity();
        if let Some(wake) = &outbox.wake_home {
            wake(home);
        }
        Ok(())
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

    /// Mint one selected timer reference before its payload build begins.
    #[doc(hidden)]
    pub fn reserve_selected_timer_ref(&self) -> DreamRef {
        self.timers.reserve_selected_ref()
    }

    /// Reserve the exact host storage for one selected timer insertion.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "the caller maps opaque preparation refusal to its selected operation terminal"
    )]
    pub fn reserve_selected_timer_insertion(&mut self) -> Result<(), ()> {
        self.timers.reserve_selected_insertion()
    }

    /// Commit one fully built selected timer without further allocation.
    #[doc(hidden)]
    pub fn commit_selected_timer(
        &mut self,
        timer_ref: DreamRef,
        deadline: u64,
        destination: dreamvm_timer::SelectedTimerDestination,
        payload: OwnedTerm,
        kind: dreamvm_timer::DeliveryKind,
    ) -> Result<(), (DreamRef, dreamvm_timer::SelectedTimerDestination, OwnedTerm)> {
        self.timers
            .commit_selected(timer_ref, deadline, destination, payload, kind)
    }

    /// Commit a detached message or deferred scalar timeout envelope.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal preserves the exact timer source without allocating a replacement owner"
    )]
    pub fn commit_selected_timer_message(
        &mut self,
        timer_ref: DreamRef,
        deadline: u64,
        destination: dreamvm_timer::SelectedTimerDestination,
        payload: dreamvm_timer::SelectedTimerMessage,
        kind: dreamvm_timer::DeliveryKind,
    ) -> Result<
        (),
        (
            DreamRef,
            dreamvm_timer::SelectedTimerDestination,
            dreamvm_timer::SelectedTimerMessage,
        ),
    > {
        self.timers
            .commit_selected_message(timer_ref, deadline, destination, payload, kind)
    }

    /// Commit a selected message with its original weak recipient capability.
    #[doc(hidden)]
    #[allow(clippy::result_large_err)]
    pub fn commit_selected_timer_message_with_recipient(
        &mut self,
        timer_ref: DreamRef,
        deadline: u64,
        destination: dreamvm_timer::SelectedTimerDestination,
        payload: dreamvm_timer::SelectedTimerMessage,
        kind: dreamvm_timer::DeliveryKind,
        recipient: Option<std::sync::Weak<dyn dreamvm_timer::RecipientTimerRetirement>>,
    ) -> Result<
        (),
        (
            DreamRef,
            dreamvm_timer::SelectedTimerDestination,
            dreamvm_timer::SelectedTimerMessage,
        ),
    > {
        self.timers.commit_selected_message_with_recipient(
            timer_ref,
            deadline,
            destination,
            payload,
            kind,
            recipient,
        )
    }

    /// Remove and return every scheduler-local timer due at `now`.
    ///
    /// This operation owns only detached timer-wheel state. The concrete
    /// scheduler applies each fired record through its exact resident store.
    #[doc(hidden)]
    /// Remove the exact next due selected timer without overtaking a later
    /// deadline or equal-deadline insertion.
    #[doc(hidden)]
    pub fn take_next_expired_timer(&mut self, now: u64) -> Option<dreamvm_timer::FiredTimer> {
        self.timers.take_next_expired(now)
    }

    /// Arm one payload-free scheduler-owned deadline against a resident.
    ///
    /// The three scheduler deadlines -- a `receive ... after`, a native
    /// mailbox await, and a fiber wake -- deliver no term at all: expiry acts
    /// on the resident directly. The wheel still needs a destination and a
    /// payload, so the pid goes in the destination slot and the payload is the
    /// placeholder every one of those expiry branches ignores. Both terms are
    /// immediates, so the owned snapshot the wheel requires is a word copy.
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

        {
            self.timers
                .start_selected_resident_deadline(deadline, resident.clone(), kind)
        }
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

    /// Read or cancel one native timer.
    #[doc(hidden)]
    pub fn access_native_timer(&mut self, timer_ref: &DreamRef, cancel: bool) -> Option<u64> {
        timer_ref.local_parts(&self.identity_domain)?;
        let now = dreamvm_timer::now_ms();
        if cancel {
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

    /// Preadmit the issuing online call's original rootless completion control.
    ///
    /// The original home remains an ingress receiver while its residents move.
    /// Its normal PID router forwards this control to the current owner.
    ///
    /// # Errors
    /// Returns refusal before the issuing call is parked or published.
    #[doc(hidden)]
    #[allow(clippy::result_unit_err, clippy::type_complexity)]
    pub fn prepare_scheduler_online_completion(
        &self,
        target: &Pid,
        operation: dreamvm_resources::cross_sched::SchedulerOnlineOperationIdentity,
    ) -> Result<
        (
            usize,
            dreamvm_resources::cross_sched::Sender<CrossSchedSignal>,
            PreparedOwnedBatch<CrossSchedSignal>,
        ),
        (),
    > {
        let outbox = self.cross_sched.as_ref().ok_or(())?;
        let route = self.pid_directory.resolve_route(target).map_err(|_| ())?;
        if !matches!(route.state(), crate::ResolvedPidRouteState::Active { home } if home == outbox.home)
        {
            return Err(());
        }
        let sender = outbox.senders.get(outbox.home).ok_or(())?.clone();
        let mut batch = PreparedOwnedBatch::try_with_capacity(1).map_err(|_| ())?;
        batch.push_prepared(CrossSchedSignal::SelectedSchedulerOnlineComplete {
            target: target.clone(),
            operation,
        });
        Ok((outbox.home, sender, batch))
    }

    /// Reserve original-wheel cancellation storage before resident movement.
    ///
    /// # Errors
    /// Returns refusal before changing armed timer references or wheel entries.
    #[doc(hidden)]
    #[allow(clippy::result_unit_err)]
    pub fn prepare_owner_transfer_timer_cancellations(
        &mut self,
        process: &mut Process,
    ) -> Result<(), ()> {
        if !process.belongs_to_timer_cancellation_domain(&self.identity_domain) {
            return Err(());
        }
        let refs = process.armed_owner_transfer_timer_refs();
        if refs.iter().all(Option::is_none) {
            return Ok(());
        }
        let Some(outbox) = self.cross_sched.as_ref() else {
            return Err(());
        };
        let home = outbox.home;
        let sender = outbox.senders.get(home).ok_or(())?.clone();
        let mut additions: [Option<PreparedResidentTimerCancellation>; 3] =
            core::array::from_fn(|_| None);
        for (index, timer_ref) in refs.iter().enumerate() {
            let Some(timer_ref) = timer_ref else {
                continue;
            };
            if process.has_prepared_timer_cancellation(timer_ref)
                || additions
                    .iter()
                    .flatten()
                    .any(|entry| entry.timer_ref == *timer_ref)
            {
                continue;
            }
            if dreamvm_timer::arming_home_of_ref(timer_ref).unwrap_or(0) != home {
                return Err(());
            }
            let mut batch = PreparedOwnedBatch::try_with_capacity(1).map_err(|_| ())?;
            batch.push_prepared(CrossSchedSignal::SelectedTimerAccess {
                requester: process.pid.clone(),
                arming_home: home,
                timer_ref: timer_ref.clone(),
                cancel: true,
                completion: dreamvm_resources::SelectedTimerAccessCompletion::Async { info: false },
            });
            additions[index] = Some(PreparedResidentTimerCancellation {
                timer_ref: timer_ref.clone(),
                home,
                sender: sender.clone(),
                batch: Some(batch),
                retirement: self.timers.retirement_receipt(),
            });
        }
        process.install_prepared_timer_cancellations(refs, additions)
    }

    /// Admit terminal cancellation of one original moved recipient timer.
    #[doc(hidden)]
    #[allow(clippy::result_unit_err)]
    pub fn prepare_recipient_timer_cancellation(
        &self,
        recipient: &Pid,
        reference: DreamRef,
        retirement: dreamvm_timer::TimerWheelRetirementReceipt,
    ) -> Result<PreparedResidentTimerCancellation, ()> {
        let home = dreamvm_timer::arming_home_of_ref(&reference).unwrap_or(0);
        let sender = self
            .cross_sched
            .as_ref()
            .ok_or(())?
            .senders
            .get(home)
            .ok_or(())?
            .clone();
        let mut batch = PreparedOwnedBatch::try_with_capacity(1).map_err(|_| ())?;
        batch.push_prepared(CrossSchedSignal::SelectedTimerAccess {
            requester: recipient.clone(),
            arming_home: home,
            timer_ref: reference.clone(),
            cancel: true,
            completion: dreamvm_resources::SelectedTimerAccessCompletion::Async { info: false },
        });
        Ok(PreparedResidentTimerCancellation {
            timer_ref: reference,
            home,
            sender,
            batch: Some(batch),
            retirement,
        })
    }

    /// Admit one original old-home timer pause before a suspension hold changes.
    #[doc(hidden)]
    #[allow(clippy::result_unit_err)]
    pub fn prepare_recipient_timer_pause(
        &self,
        recipient: &Pid,
        reference: DreamRef,
        retirement: dreamvm_timer::TimerWheelRetirementReceipt,
    ) -> Result<PreparedResidentTimerPause, ()> {
        let home = dreamvm_timer::arming_home_of_ref(&reference).unwrap_or(0);
        let outbox = self.cross_sched.as_ref().ok_or(())?;
        let sender = outbox.senders.get(home).ok_or(())?.clone();
        let (ack, wait) = dreamvm_resources::SelectedTimerPauseAck::channel();
        let mut batch = PreparedOwnedBatch::try_with_capacity(1).map_err(|_| ())?;
        batch.push_prepared(CrossSchedSignal::SelectedTimerPause {
            recipient: recipient.clone(),
            arming_home: home,
            timer_ref: reference.clone(),
            ack,
        });
        Ok(PreparedResidentTimerPause {
            reference,
            home,
            sender,
            batch: Some(batch),
            retirement,
            wait,
        })
    }

    /// Notify the original wheel after successful cancellation admission.
    #[doc(hidden)]
    pub fn wake_timer_cancellation_home(&self, home: usize) {
        if let Some(outbox) = &self.cross_sched {
            outbox.record_activity();
            if let Some(wake) = &outbox.wake_home {
                wake(home);
            }
        }
    }

    /// Cancel one exact receive timer reference in this wheel.
    #[doc(hidden)]
    pub fn cancel_receive_timer_ref(&mut self, timer_ref: &DreamRef) {
        self.timers.cancel(timer_ref, 0);
        #[cfg(feature = "test-observability")]
        self.message_observation.record_receive_timer_cancellation();
    }

    /// Cancel an original local receive deadline only after its exact candidate
    /// and recipient have been qualified by the selected owner.
    ///
    /// Refusal preserves the wheel and its cancellation observation. Success
    /// uses one checked wheel lookup and records the ordinary cancellation.
    #[doc(hidden)]
    pub fn cancel_selected_receive_timer_ref(
        &mut self,
        timer_ref: &DreamRef,
        recipient: &Pid,
    ) -> bool {
        let cancelled = self.timers.cancel_receive_timeout(timer_ref, recipient);
        #[cfg(feature = "test-observability")]
        if cancelled {
            self.message_observation.record_receive_timer_cancellation();
        }
        cancelled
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

    /// Claim one late selected spawn reply after reserving every action queue.
    ///
    /// `Ok(None)` means another terminal already consumed the cleanup. `Err`
    /// leaves the registry entry unchanged so the exact distribution FIFO
    /// event can retry without losing a confirmed relationship teardown.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "the caller maps opaque preparation refusal to its selected operation terminal"
    )]
    pub fn prepare_selected_dist_spawn_late_reply(
        &mut self,
        requester: &Pid,
        request_ref: &DreamRef,
        child: Option<&Pid>,
        link_confirmed: bool,
        monitor_confirmed: bool,
    ) -> Result<Option<PreparedSelectedDistSpawnLateReply>, ()> {
        requester.local_parts(&self.identity_domain).ok_or(())?;
        request_ref.local_parts(&self.identity_domain).ok_or(())?;
        let key = (
            requester.exact_local_identity_key().ok_or(())?,
            request_ref.exact_local_identity_key().ok_or(())?,
        );
        let (need_link, need_demonitor) = {
            let registry = self
                .dist_spawn_cleanup
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(cleanup) = registry.entries.get(&key) else {
                return Ok(None);
            };
            (
                child.is_some() && link_confirmed && cleanup.link,
                child.is_some() && monitor_confirmed && cleanup.monitor,
            )
        };
        if need_link && self.pending_dist_spawn_links.try_reserve(1).is_err() {
            return Err(());
        }
        let demonitor = if need_demonitor {
            let child = child.expect("one late monitor cleanup retains its accepted child");
            Some(
                self.prepare_selected_dist_demonitor(PendingDistDemonitor {
                    watcher: requester.clone(),
                    target: DistMonitorTarget::Pid(child.clone()),
                    ref_: request_ref.clone(),
                })
                .map_err(|_| ())?,
            )
        } else {
            None
        };
        let cleanup = self
            .dist_spawn_cleanup
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entries
            .remove(&key);
        let Some(cleanup) = cleanup else {
            return Ok(None);
        };
        debug_assert_eq!(
            need_link,
            child.is_some() && link_confirmed && cleanup.link,
            "one spawn ref retains immutable late-link cleanup"
        );
        debug_assert_eq!(
            need_demonitor,
            child.is_some() && monitor_confirmed && cleanup.monitor,
            "one spawn ref retains immutable late-monitor cleanup"
        );
        Ok(Some(PreparedSelectedDistSpawnLateReply {
            cleanup,
            demonitor,
        }))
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

    /// Reserve the reverse-index seat for one selected busy-dist park.
    ///
    /// Installing an empty set for a previously unseen port is storage-only
    /// preparation: no sender is observably parked until
    /// [`Self::commit_selected_dist_port_park`] inserts its exact pid. The
    /// event therefore remains retryable if either reservation fails.
    pub(crate) fn try_reserve_selected_dist_port_park(
        &mut self,
        dist_port: &DreamPort,
    ) -> Result<(), ()> {
        if let Some(parked) = self.dist_port_suspends.get_mut(dist_port) {
            return parked.try_reserve(1).map_err(|_| ());
        }
        self.dist_port_suspends.try_reserve(1).map_err(|_| ())?;
        let mut parked = PidRegistrySet::new(self.identity_domain.clone());
        parked.try_reserve(1).map_err(|_| ())?;
        self.dist_port_suspends.insert(dist_port.clone(), parked);
        Ok(())
    }

    /// Commit one sender to a pre-reserved busy-dist reverse index.
    pub(crate) fn commit_selected_dist_port_park(&mut self, sender: Pid, dist_port: &DreamPort) {
        self.dist_port_suspends
            .get_mut(dist_port)
            .expect("a selected busy-dist park retains its prepared port seat")
            .insert(sender);
    }

    /// Snapshot one scheduler shard's parked senders before resume effects.
    pub(crate) fn try_snapshot_selected_dist_port_parked(
        &self,
        dist_port: &DreamPort,
    ) -> Result<Vec<Pid>, ()> {
        let Some(parked) = self.dist_port_suspends.get(dist_port) else {
            return Ok(Vec::new());
        };
        let mut snapshot = Vec::new();
        snapshot.try_reserve_exact(parked.len()).map_err(|_| ())?;
        snapshot.extend(parked.iter().cloned());
        Ok(snapshot)
    }

    /// Retire one sender from a busy-dist reverse index after its forward hold
    /// has been removed.
    #[doc(hidden)]
    pub fn commit_selected_dist_port_resume(&mut self, sender: &Pid, dist_port: &DreamPort) {
        let empty = self
            .dist_port_suspends
            .get_mut(dist_port)
            .is_some_and(|parked| {
                parked.remove(sender);
                parked.is_empty()
            });
        if empty {
            self.dist_port_suspends.remove(dist_port);
        }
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

    pending_fiber_apply_cancels: OwnedBatchQueue<Pid>,

    /// PIDs that may have scheduler-side pending work.
    ///
    /// OTP wakes schedulers by publishing process signals at the mutation site;
    /// it does not rediscover rare work by scanning every process each slice.
    /// This index gives DREAM the same shape for spawn intents, async traps,
    /// and parked introspection requests.
    pending_work: PendingWorkIndex,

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
    type PreparedPostleaseReconcile = PreparedResidentPostleaseReconcile;
    type PreparedOwnerLocalArrival = Pid;

    fn prepare_suspension_timer_release(&mut self, target: &Pid, suspender: &Pid) -> bool {
        if !self
            .get(target)
            .is_some_and(|process| process.suspender_exit_releases_timers(suspender))
        {
            return true;
        }
        if self
            .get(target)
            .is_some_and(Process::has_pending_suspension_timer_pause)
        {
            return false;
        }
        rearm_recipient_timers(self, target).is_ok()
    }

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

    fn with_resident_and_state_mut<R>(
        &mut self,
        pid: &Pid,
        visit: impl FnOnce(&mut ProcessState, &mut Process) -> R,
    ) -> Option<R> {
        let key = self.packed_local_pid_key(pid)?;
        let process = self.processes.get_mut_by_key(key)?;
        Some(visit(&mut self.state, process))
    }

    fn contains(&self, pid: &Pid) -> bool {
        self.get(pid).is_some()
    }

    fn resident_pid(&self, pid: &Pid) -> Option<Pid> {
        self.get(pid).map(|process| process.pid.clone())
    }

    fn queue_fiber_apply_cancel(&mut self, runner: Pid) {
        self.pending_fiber_apply_cancels.push(runner);
    }

    fn commit_prepared_fiber_apply_cancels(&mut self, runners: PreparedOwnedBatch<Pid>) {
        self.pending_fiber_apply_cancels.commit_prepared(runners);
    }

    fn prepare_postlease_reconcile(
        &mut self,
        request: PreparedResidentPostleaseReconcile,
    ) -> Result<Self::PreparedPostleaseReconcile, PreparedResidentPostleaseReconcile> {
        if matches!(
            self.re_resolve_pid_route(request.route()),
            crate::PidRouteRelation::Current
        ) {
            if let ResidentPostleaseReconcileCause::ReleaseSuspend { suspender } = request.cause() {
                let target = request.route().key().pid().clone();
                if !self.prepare_suspension_timer_release(&target, suspender) {
                    return Err(request);
                }
            }
            Ok(request)
        } else {
            Err(request)
        }
    }

    fn commit_postlease_reconcile(&mut self, prepared: Self::PreparedPostleaseReconcile) {
        let (route, cause) = prepared.into_parts();
        let target = route.key().pid().clone();
        match cause {
            ResidentPostleaseReconcileCause::ReleaseSuspend { suspender } => {
                let _ = release_suspend_of_without_wake(self, &suspender, &target);
            }
            ResidentPostleaseReconcileCause::ReleaseDistBusyHold { port } => {
                let _ = self.get_mut(&target).is_some_and(|process| {
                    let removed = process
                        .rare_opt_mut()
                        .is_some_and(|rare| rare.dist_busy_ports.remove(&port));
                    if removed
                        && !process.has_suspend_hold()
                        && process.status == ProcessStatus::Suspended
                    {
                        process.status = ProcessStatus::Runnable;
                    }
                    removed
                });
                self.state.commit_selected_dist_port_resume(&target, &port);
            }
            ResidentPostleaseReconcileCause::AutoloadReady => {
                if let Some(process) = self.get_mut(&target)
                    && process.wake_eligible()
                {
                    process.status = ProcessStatus::Runnable;
                }
            }
        }
    }

    fn commit_arrival_owner_claim(&mut self, claim: crate::RoutedArrivalOwnerClaim) {
        let target = claim.route().key().pid().clone();
        assert_eq!(claim.action().route(), claim.route());
        assert!(matches!(
            self.re_resolve_pid_route(claim.route()),
            crate::PidRouteRelation::Current
        ));
        let process = self
            .get_mut(&target)
            .expect("an arrival owner claim retains its exact resident");
        assert!(process.install_arrival_owner_claim(claim));
    }

    fn prepare_owner_local_arrival(&mut self, target: &Pid) -> Result<Option<Pid>, ()> {
        Ok(self.get(target).map(|process| process.pid.clone()))
    }

    fn commit_prepared_owner_local_arrival(
        &mut self,
        target: Pid,
        batch: crate::PreparedOwnerLocalArrivalBatch,
        storage: &mut Option<crate::PreparedOwnerLocalArrivalStorage>,
    ) -> std::thread::Result<crate::OwnerLocalArrivalCommit> {
        let Some(process) = self.get_mut(&target) else {
            return Ok(crate::OwnerLocalArrivalCommit::Rejected(batch));
        };
        match process.commit_owner_local_arrival_prepared(batch, storage) {
            Ok(_) => {
                if process.wake_eligible() {
                    process.status = ProcessStatus::Runnable;
                }
                Ok(crate::OwnerLocalArrivalCommit::Accepted)
            }
            Err(batch) => Ok(crate::OwnerLocalArrivalCommit::Rejected(batch)),
        }
    }

    fn commit_prepared_owner_local_arrival_with(
        &mut self,
        target: Pid,
        batch: crate::PreparedOwnerLocalArrivalBatch,
        storage: &mut Option<crate::PreparedOwnerLocalArrivalStorage>,
        publish: impl FnOnce() -> bool,
    ) -> std::thread::Result<crate::OwnerLocalArrivalCommit> {
        let Some(process) = self.get_mut(&target) else {
            return Ok(crate::OwnerLocalArrivalCommit::Rejected(batch));
        };
        match process.commit_owner_local_arrival_prepared_with(batch, storage, publish) {
            Ok(_) => {
                if process.wake_eligible() {
                    process.status = ProcessStatus::Runnable;
                }
                Ok(crate::OwnerLocalArrivalCommit::Accepted)
            }
            Err(batch) => Ok(crate::OwnerLocalArrivalCommit::Rejected(batch)),
        }
    }

    fn commit_selected_owner_local_message_with<G>(
        &mut self,
        target: Pid,
        batch: crate::PreparedOwnerLocalArrivalBatch,
        storage: &mut Option<crate::PreparedOwnerLocalArrivalStorage>,
        force_fragment: bool,
        publish: impl FnOnce() -> Option<G>,
        accepted: &mut Option<crate::InboxMessageDataMode>,
    ) -> std::thread::Result<crate::OwnerLocalArrivalCommit> {
        let Some(process) = self.get_mut(&target) else {
            return Ok(crate::OwnerLocalArrivalCommit::Rejected(batch));
        };
        match process.commit_selected_owner_local_message_with(
            batch,
            storage,
            force_fragment,
            publish,
            accepted,
        ) {
            Ok(_) => {
                if process.wake_eligible() {
                    process.status = ProcessStatus::Runnable;
                }
                Ok(crate::OwnerLocalArrivalCommit::Accepted)
            }
            Err(batch) => Ok(crate::OwnerLocalArrivalCommit::Rejected(batch)),
        }
    }

    fn commit_owner_local_arrival(
        &mut self,
        target: &Pid,
        batch: crate::PreparedOwnerLocalArrivalBatch,
    ) -> std::thread::Result<crate::OwnerLocalArrivalCommit> {
        let Some(process) = self.get_mut(target) else {
            return Ok(crate::OwnerLocalArrivalCommit::Rejected(batch));
        };
        match process.commit_owner_local_arrival(batch) {
            Ok(_) => {
                if process.wake_eligible() {
                    process.status = ProcessStatus::Runnable;
                }
                Ok(crate::OwnerLocalArrivalCommit::Accepted)
            }
            Err(batch) => Ok(crate::OwnerLocalArrivalCommit::Rejected(batch)),
        }
    }

    fn home_is_local(&self, target: &Pid) -> bool {
        Self::home_is_local(self, target)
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

    fn publish_pending_trap(&mut self, pid: &Pid) -> bool {
        if Self::get(self, pid).is_none() {
            return false;
        }
        Self::publish_pending_trap(self, pid);
        true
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
        let resident: Vec<_> = self.processes.pids().collect();
        let mut first_panic = None;
        for pid in resident {
            let key = self
                .packed_local_pid_key(&pid)
                .expect("a table resident retains its local identity");
            let process = self
                .processes
                .get_mut_by_key(key)
                .expect("a listed resident remains seated until removal");
            process.transition_to_exiting(ExitStatusReason { is_normal: true });
            let generation = process
                .take_generation_claim()
                .expect("a table resident owns its published generation");
            let closing = self
                .pid_directory
                .claim_resident_close_for_vm_halt(generation, &pid);
            self.pending_work_limited_processes.remove(&key);
            let process = self
                .processes
                .remove_by_key(key)
                .expect("a closing resident remains seated until removal");
            let dropped = drop_resident_then_finish_close(
                process,
                closing,
                "VM teardown completes its exact PID close",
            );
            if first_panic.is_none() {
                first_panic = dropped.err();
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

    /// Configure one inbound distributed-spawn child while its PID remains
    /// private to the admission transaction.
    #[doc(hidden)]
    pub fn prepare_selected_dist_spawn_child(
        &mut self,
        group_leader: Pid,
        remote_parent: Pid,
        request_ref: DreamRef,
        link: bool,
        monitor: bool,
    ) -> Result<(), SpawnLimitError> {
        assert_eq!(
            self.phase,
            RuntimeResidentPhase::PendingSpawn,
            "a distributed BEAM child uses pending-spawn publication"
        );
        let process = stored_process_mut(&mut self.process);
        process
            .try_reserve_selected_dist_spawn_relationships(link, monitor)
            .map_err(|_| SpawnLimitError)?;
        process.group_leader = Some(group_leader);
        process.commit_selected_dist_spawn_relationships(remote_parent, request_ref, link, monitor);
        Ok(())
    }

    /// Configure a still-private local BEAM child under its caller's identity.
    ///
    /// Only child-owned storage changes here. The caller backlink and return
    /// terminal remain unpublished until the scheduler has a prepared resident
    /// seat and an exact caller destination.
    #[doc(hidden)]
    #[allow(
        clippy::too_many_arguments,
        reason = "the private child transaction admits all caller-owned relationships together"
    )]
    pub fn prepare_selected_local_spawn_child(
        &mut self,
        parent: Pid,
        group_leader: Pid,
        system_process: bool,
        trace_flags: Option<u32>,
        link: bool,
        priority_link: bool,
        monitor_ref: Option<DreamRef>,
    ) -> Result<(), SpawnLimitError> {
        assert_eq!(
            self.phase,
            RuntimeResidentPhase::PendingSpawn,
            "a local BEAM child uses pending-spawn publication"
        );
        let process = stored_process_mut(&mut self.process);
        process
            .try_reserve_selected_local_spawn_relationships(
                link,
                priority_link,
                monitor_ref.is_some(),
            )
            .map_err(|_| SpawnLimitError)?;
        process.flags.system_process = system_process;
        if let Some(flags) = trace_flags {
            process.flags.trace_flags = flags;
        }
        process.parent = Some(parent.clone());
        process.group_leader = Some(group_leader);
        if link {
            process.commit_selected_process_link(parent.clone());
            if priority_link {
                process.rare_mut().priority_links.insert(parent.clone());
            }
        }
        if let Some(reference) = monitor_ref {
            process.record_incoming_monitor(reference, parent, None);
        }
        Ok(())
    }

    /// Preflight and configure one concrete BEAM child admission.
    ///
    /// The child half stays private in this candidate. The returned parent
    /// mutation has retained link capacity but changes no parent semantics
    /// until the scheduler has installed the concrete resident seat.
    #[doc(hidden)]
    /// Consume the physical process seat only when paired with its publication.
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
    literal_area_admissions: dreamvm_gc::ProcessLiteralAreaAdmissionCustody,
}

impl RuntimePidPublication {
    fn matches_candidate(&self, candidate: &RuntimeResidentCandidate) -> bool {
        Arc::ptr_eq(&self.directory, &candidate.directory)
            && self.pid == stored_process(&candidate.process).pid
            && self.generation == candidate.generation
            && self.phase == candidate.phase
            && self.resident_home == candidate.resident_home
            && self.routed_home == candidate.routed_home
            && self.route_epoch == candidate.route_epoch
    }

    #[doc(hidden)]
    pub fn matches(
        &self,
        candidate: &RuntimeResidentCandidate,
        directory: &Arc<PidDirectory>,
        home: usize,
    ) -> bool {
        let route_shape_matches = match (self.routed_home, self.route_epoch) {
            (None, None) => true,
            (Some(routed), Some(_)) => routed == self.resident_home,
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

    /// Whether this still-private birth holds permission to publish borrowed
    /// persistent literals after their source has started retirement.
    #[doc(hidden)]
    pub fn has_literal_area_admissions(&self) -> bool {
        !self.literal_area_admissions.is_empty()
    }

    /// Publish only while the source predicate remains true and install the
    /// minted generation into its resident in the same admission closure.
    /// Declining leaves publication and its rollback owners private.
    #[doc(hidden)]
    pub fn try_publish_if_with_claim(
        &mut self,
        ready: &mut impl FnMut() -> bool,
        commit: &mut impl FnMut(crate::ResidentGenerationClaim),
    ) -> bool {
        let published = self.reservation.try_publish_if_with_claim(ready, commit);
        if published {
            self.literal_area_admissions =
                dreamvm_gc::ProcessLiteralAreaAdmissionCustody::default();
        }
        published
    }

    /// Publish and transfer the sole generation claim to the installed seat
    /// within the original birth admission closure. The callback must install
    /// the claim before publishing any other prepared effects. It must not
    /// allocate, acquire lifecycle admission, retire sources or invoke user code.
    /// `None` denotes lifecycle takeover; `Some(false)` denotes stale private
    /// publication. Either refusal retains the original rollback owners.
    #[doc(hidden)]
    pub fn try_publish_with_claim(
        &mut self,
        commit: &mut impl FnMut(crate::ResidentGenerationClaim),
    ) -> Option<bool> {
        let published = self.reservation.try_publish_with_claim(commit);
        if published == Some(true) {
            self.literal_area_admissions =
                dreamvm_gc::ProcessLiteralAreaAdmissionCustody::default();
        }
        published
    }

    /// Move the exact published birth admission into its original completion.
    /// Target acknowledgement, rather than first PID visibility, ends an
    /// accepted cross-home birth's frozen-inheritance publication.
    #[doc(hidden)]
    pub fn take_published_lifecycle_permit(
        &mut self,
    ) -> Option<dreamvm_resources::trace_lifecycle::TraceLifecyclePermit> {
        self.reservation.take_published_lifecycle_permit()
    }

    /// Restore a private PID reservation before returning its original permit.
    #[doc(hidden)]
    pub fn rollback_with_lifecycle(
        self,
    ) -> Option<dreamvm_resources::trace_lifecycle::TraceLifecyclePermit> {
        self.reservation.rollback_with_lifecycle()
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

/// Proof that one still-private Fiber Eval child has no process-owned roots.
///
/// The token is minted only while the reserved process remains `Created` and
/// its complete process root census is empty. It admits that exact empty
/// inventory during the one argument-import transaction and exposes no word
/// or heap authority of its own.
#[doc(hidden)]
pub struct SelectedFiberEvalFreshRootAuthority {
    _private: (),
}

impl SelectedFiberEvalFreshRootAuthority {
    /// Admit the proven-empty process inventory for one guarded import.
    #[doc(hidden)]
    pub fn admit<'scan>(
        &self,
        _admission: &mut dreamvm_gc::ProcessRegionRootAdmission<'scan>,
    ) -> dreamvm_gc::Rootset<'scan> {
        dreamvm_gc::Rootset::with_capacity(0)
    }
}

/// Proof that one still-private direct BEAM child has no process-owned roots.
///
/// The token is minted only while the reserved process remains `Created` and
/// its complete process root census is empty. It admits that exact empty
/// inventory during the one entry-argument import transaction and exposes no
/// word or heap authority of its own.
#[doc(hidden)]
pub struct SelectedDirectEntryFreshRootAuthority {
    _private: (),
}

impl SelectedDirectEntryFreshRootAuthority {
    /// Admit the proven-empty process inventory for one guarded import.
    #[doc(hidden)]
    pub fn admit<'scan>(
        &self,
        _admission: &mut dreamvm_gc::ProcessRegionRootAdmission<'scan>,
    ) -> dreamvm_gc::Rootset<'scan> {
        dreamvm_gc::Rootset::with_capacity(0)
    }
}

/// Proof that one still-private Fiber resolver child has no resident roots.
///
/// The token exists only inside the exact process-table HRTB scope while the
/// candidate remains `Created`. It admits the empty inventory for the sole
/// `whereis_name/1` argument import and exposes no heap authority itself.
#[doc(hidden)]
pub struct SelectedFiberResolverFreshRootAuthority {
    _private: (),
}

impl SelectedFiberResolverFreshRootAuthority {
    /// Admit the proven-empty process inventory for one guarded import.
    #[doc(hidden)]
    pub fn admit<'scan>(
        &self,
        _admission: &mut dreamvm_gc::ProcessRegionRootAdmission<'scan>,
    ) -> dreamvm_gc::Rootset<'scan> {
        dreamvm_gc::Rootset::with_capacity(0)
    }
}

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
    // Private birth custody stays beside the unpublished heap and is moved
    // into RuntimePidPublication before the final visibility tail.
    literal_area_admissions: dreamvm_gc::ProcessLiteralAreaAdmissionCustody,
    reservation: FreshPidReservation,
    directory: Arc<PidDirectory>,
    generation: DirectoryGeneration,
    resident_home: usize,
    routed_home: Option<usize>,
    route_epoch: Option<RouteEpoch>,

    publication_phase: PublicationPhase,
    table_seat_authority: Option<Arc<ProcessTableSeatAuthority>>,
}

impl ReservedProcess {
    /// The exact VM-domain pid owned by this still-private candidate.
    pub fn pid(&self) -> &Pid {
        &stored_process(&self.process).pid
    }

    /// Record the authored BEAM entry while its process is still private.
    ///
    /// The scheduler supplies identities from the exact activated module and
    /// its validated entry. Publication exposes this metadata with the task.
    #[doc(hidden)]
    pub fn prepare_beam_entry_initial_call(
        &mut self,
        module: AtomIndex,
        function: AtomIndex,
        arity: u32,
    ) {
        stored_process_mut(&mut self.process).initial_call = Some((module, function, arity));
    }

    /// Run one prepublication operation under this process's exact term scope.
    ///
    /// The higher-ranked callback prevents the scope or any owner borrow from
    /// escaping the still-private admission. This is the construction seam
    /// used to initialize resident execution holders before the process and
    /// task publish together.
    #[doc(hidden)]
    pub fn with_initial_term_scope<R>(
        &mut self,
        run: impl for<'scope> FnOnce(dreamvm_gc::ProcessTermScope<'scope>) -> R,
    ) -> R {
        self.process.heap.with_term_scope(run)
    }

    /// Build one synthetic fiber-bootstrap task under this private process.
    ///
    /// The process must still be unpublished, `Created`, and rootless. The
    /// higher-ranked callback may install the immediate one-shot token into
    /// the task it returns, but no heap scope or raw resident word can escape
    /// independently of that execution owner.
    #[doc(hidden)]
    pub fn with_selected_fiber_bootstrap_term_scope<R>(
        &mut self,
        run: impl for<'scope> FnOnce(dreamvm_gc::ProcessTermScope<'scope>) -> R,
    ) -> Result<R, RuntimeAdmissionMismatch> {
        let process = stored_process(&self.process);
        if process.status != ProcessStatus::Created || process.execution_root_counts().total() != 0
        {
            return Err(RuntimeAdmissionMismatch);
        }
        Ok(self.process.heap.with_term_scope(run))
    }

    /// Run the selected Fiber Eval child import under an exact empty inventory.
    ///
    /// This purpose terminal refuses any process whose resident status or root
    /// census changed before argument installation. The higher-ranked callback
    /// keeps the heap scope and empty-root proof inside private admission. A
    /// successful commit's literal claims move into this reservation before the
    /// commit and its retirement status return to the scheduler.
    #[doc(hidden)]
    pub fn with_selected_fiber_eval_term_scope<E>(
        &mut self,
        run: impl for<'scope> FnOnce(
            dreamvm_gc::ProcessTermScope<'scope>,
            SelectedFiberEvalFreshRootAuthority,
        )
            -> Result<dreamvm_gc::ProcessRegionOwnedTermCohortInstallCommit, E>,
    ) -> Result<
        Result<dreamvm_gc::ProcessRegionOwnedTermCohortInstallCommit, E>,
        RuntimeAdmissionMismatch,
    > {
        let process = stored_process(&self.process);
        if process.status != ProcessStatus::Created
            || process.execution_root_counts().total() != 0
            || !self.literal_area_admissions.is_empty()
        {
            return Err(RuntimeAdmissionMismatch);
        }
        let (heap, admissions) = (&mut self.process.heap, &mut self.literal_area_admissions);
        Ok(heap.with_term_scope(|scope| {
            let mut result = run(scope, SelectedFiberEvalFreshRootAuthority { _private: () });
            if let Ok(commit) = &mut result {
                *admissions = dreamvm_gc::ProcessLiteralAreaAdmissionCustody::from_owned(
                    std::mem::take(&mut commit.literal_area_admissions),
                );
            }
            result
        }))
    }

    /// Run one selected direct-entry import under an exact empty inventory.
    ///
    /// This purpose terminal refuses any process whose resident status or root
    /// census changed before argument installation. The higher-ranked callback
    /// keeps the heap scope and empty-root proof inside private admission. A
    /// successful commit's literal claims move into this reservation before the
    /// commit and its retirement status return to the scheduler.
    #[doc(hidden)]
    pub fn with_selected_direct_entry_term_scope<E>(
        &mut self,
        run: impl for<'scope> FnOnce(
            dreamvm_gc::ProcessTermScope<'scope>,
            SelectedDirectEntryFreshRootAuthority,
        )
            -> Result<dreamvm_gc::ProcessRegionOwnedTermCohortInstallCommit, E>,
    ) -> Result<
        Result<dreamvm_gc::ProcessRegionOwnedTermCohortInstallCommit, E>,
        RuntimeAdmissionMismatch,
    > {
        let process = stored_process(&self.process);
        if process.status != ProcessStatus::Created
            || process.execution_root_counts().total() != 0
            || !self.literal_area_admissions.is_empty()
        {
            return Err(RuntimeAdmissionMismatch);
        }
        let (heap, admissions) = (&mut self.process.heap, &mut self.literal_area_admissions);
        Ok(heap.with_term_scope(|scope| {
            let mut result = run(
                scope,
                SelectedDirectEntryFreshRootAuthority { _private: () },
            );
            if let Ok(commit) = &mut result {
                *admissions = dreamvm_gc::ProcessLiteralAreaAdmissionCustody::from_owned(
                    std::mem::take(&mut commit.literal_area_admissions),
                );
            }
            result
        }))
    }

    /// Run one selected Fiber resolver import under an exact empty inventory.
    #[doc(hidden)]
    pub fn with_selected_fiber_resolver_term_scope<R>(
        &mut self,
        run: impl for<'scope> FnOnce(
            dreamvm_gc::ProcessTermScope<'scope>,
            SelectedFiberResolverFreshRootAuthority,
        ) -> R,
    ) -> Result<R, RuntimeAdmissionMismatch> {
        let process = stored_process(&self.process);
        if process.status != ProcessStatus::Created || process.execution_root_counts().total() != 0
        {
            return Err(RuntimeAdmissionMismatch);
        }
        Ok(self.process.heap.with_term_scope(|scope| {
            run(
                scope,
                SelectedFiberResolverFreshRootAuthority { _private: () },
            )
        }))
    }

    /// Inherit the actual parent's group leader before child publication.
    #[doc(hidden)]
    pub fn prepare_native_parent_group_leader(&mut self, leader: Pid) {
        stored_process_mut(&mut self.process).group_leader = Some(leader);
    }

    /// Install proc_lib-style startup metadata in the private native heap.
    ///
    /// The native initial-call tuple is diagnostic metadata, not a BEAM export.
    /// Claims acquired by the fused inherited-dictionary build stay with this
    /// reservation through PID visibility or private rollback.
    #[doc(hidden)]
    #[allow(clippy::result_unit_err)]
    pub fn prepare_native_startup_dictionary(
        &mut self,
        term_lease: &dreamvm_term::SchedulerTermLease,
        atom_table: &AtomTable,
        parent: Option<(Pid, Option<erly_symbols::Atom>, OwnedTerm)>,
        native_type: &'static str,
    ) -> Result<(), ()> {
        let native_parent = parent.as_ref().map(|(pid, _, _)| pid.clone());
        let (process, heap) = (&mut self.process.process, &mut self.process.heap);
        process.prepare_native_process_dictionary()?;
        let mut owned = Vec::new();
        let parent_identity = if let Some((pid, name, ancestors)) = parent {
            owned.try_reserve_exact(1).map_err(|_| ())?;
            owned.push(ancestors);
            Some((pid, name))
        } else {
            None
        };
        let proof = dreamvm_term::execution_word_proof();
        let ancestors_atom = atom_table.intern("$ancestors").map_err(|_| ())?;
        let initial_call_atom = atom_table.intern("$initial_call").map_err(|_| ())?;
        let ancestors_key = proof.atom(ancestors_atom.index()).map_err(|_| ())?;
        let initial_call_key = proof.atom(initial_call_atom.index()).map_err(|_| ())?;
        let (ancestors_hash, initial_call_hash) = heap.with_term_scope(|mut scope| {
            Ok::<_, ()>((
                scope
                    .process_dictionary_key_hash(ancestors_key)
                    .map_err(|_| ())?,
                scope
                    .process_dictionary_key_hash(initial_call_key)
                    .map_err(|_| ())?,
            ))
        })?;
        const INITIAL_SLOTS: usize = 8;
        let ancestors_bucket =
            dreamvm_term::ResidentProcessDictionary::index_for_slots(INITIAL_SLOTS, ancestors_hash)
                .ok_or(())?;
        let initial_call_bucket = dreamvm_term::ResidentProcessDictionary::index_for_slots(
            INITIAL_SLOTS,
            initial_call_hash,
        )
        .ok_or(())?;
        let mut changed_buckets = Vec::new();
        changed_buckets.try_reserve_exact(2).map_err(|_| ())?;
        if ancestors_bucket == initial_call_bucket {
            changed_buckets.push(ancestors_bucket);
        } else if ancestors_bucket < initial_call_bucket {
            changed_buckets.extend([ancestors_bucket, initial_call_bucket]);
        } else {
            changed_buckets.extend([initial_call_bucket, ancestors_bucket]);
        }
        let mut candidate = {
            let dictionary = process.native_process_dictionary_mut().ok_or(())?;
            if dictionary.used_slots() != 0 || !dictionary.is_empty() {
                return Err(());
            }
            dictionary
                .prepare_candidate(proof.nil(), INITIAL_SLOTS, 2, &changed_buckets)
                .map_err(|_| ())?
        };
        let plan =
            dreamvm_term::PreparedTermBuildCohortPlan::build(owned.len(), |builder, roots| {
                let ancestors = if let Some((pid, name)) = parent_identity {
                    let parent = if let Some(name) = name {
                        builder.atom(name)?
                    } else {
                        builder.pid(pid)?
                    };
                    let inherited =
                        builder.existing(roots.first().ok_or(
                            dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm,
                        )?)?;
                    builder.cons(parent, inherited)?
                } else {
                    builder.nil()?
                };
                let key_ancestors = builder.atom(erly_symbols::Atom::known("$ancestors"))?;
                let key_initial = builder.atom(erly_symbols::Atom::known("$initial_call"))?;
                let module = builder.atom(erly_symbols::Atom::known("dreamvm_native"))?;
                let function = builder.atom(erly_symbols::Atom::known(native_type))?;
                let arity = builder.small(0)?;
                let initial = builder.tuple(&[module, function, arity])?;
                let ancestors_entry = builder.tuple(&[key_ancestors, ancestors])?;
                let initial_call_entry = builder.tuple(&[key_initial, initial])?;
                let mut bucket_roots = Vec::new();
                bucket_roots
                    .try_reserve_exact(changed_buckets.len())
                    .map_err(|_| dreamvm_term::RegionSetTermBuildRejection::Allocation)?;
                if ancestors_bucket == initial_call_bucket {
                    let nil = builder.nil()?;
                    let tail = builder.cons(initial_call_entry, nil)?;
                    let collision = builder.cons(ancestors_entry, tail)?;
                    bucket_roots.push(collision);
                } else if ancestors_bucket < initial_call_bucket {
                    bucket_roots.extend([ancestors_entry, initial_call_entry]);
                } else {
                    bucket_roots.extend([initial_call_entry, ancestors_entry]);
                }
                builder.select_cohort_results(&bucket_roots)
            })
            .map_err(|_| ())?
            .into_transaction_plan();
        let mut startup_admissions = dreamvm_gc::ProcessLiteralAreaAdmissionCustody::default();
        let startup = heap.with_term_scope(|mut scope| {
            let commit = scope
                .prepare_same_vm_owned_term_term_build(
                    term_lease,
                    owned,
                    plan,
                    |atom: erly_symbols::Atom| atom_table.intern(atom.as_str()),
                    |_admission| {
                        Ok::<_, core::convert::Infallible>(dreamvm_gc::Rootset::with_capacity(0))
                    },
                )
                .map_err(|_| ())?
                .install()
                .map_err(|_| ())?;
            let (mut built, _objects, _words, incident) = commit.into_parts();
            startup_admissions = built.take_literal_area_admission_custody();
            if incident {
                return Err(());
            }
            if built.cohort_len() != Some(changed_buckets.len()) {
                return Err(());
            }
            let mut outputs = built.into_cohort().map_err(|_| ())?.into_values();
            for ordinal in 0..candidate.changed_bucket_count() {
                let mut root = scope.nil();
                outputs.next().ok_or(())?.publish_into(&mut root);
                candidate
                    .publish_changed_root(ordinal, root)
                    .map_err(|_| ())?;
            }
            if outputs.next().is_some() {
                return Err(());
            }
            let dictionary = process
                .native_process_dictionary_mut()
                .expect("native dictionary storage remains preadmitted");
            candidate.ready_for(dictionary).map_err(|_| ())?;
            candidate.commit(dictionary).map_err(|_| ())
        });
        assert!(
            self.literal_area_admissions.is_empty(),
            "native startup dictionary installs one inherited ancestry cohort"
        );
        self.literal_area_admissions = startup_admissions;
        startup?;
        process.parent = native_parent;
        Ok(())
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
        process.set_message_queue_data_requested(true);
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
        process.set_message_queue_data_requested(true);
        process.flags.is_fiber = true;
    }

    /// Mark one still-private interpreter admission as a BEAM fiber.
    #[doc(hidden)]
    pub fn prepare_beam_fiber(&mut self) {
        let process = stored_process_mut(&mut self.process);
        process.set_message_queue_data_requested(true);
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
            literal_area_admissions,
            reservation,
            directory,
            generation,
            resident_home,
            routed_home,
            route_epoch,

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
            literal_area_admissions,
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
            literal_area_admissions,
            mut reservation,
            directory: _,
            generation: _,
            resident_home: _,
            routed_home: _,
            route_epoch: _,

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
        if reservation.try_publish_with_claim(&mut |claim| {
            let stored = table
                .processes
                .inner
                .get_mut(&key.0)
                .expect("the published table process remains seated");
            stored.process.install_generation_claim(claim);
        }) != Some(true)
        {
            let _ = table.processes.remove_by_key(key);
            table.pending_work_limited_processes.remove(&key);
        }
        // `literal_area_admissions` is dropped after the table publication or
        // after the private process has been removed on refusal.
        drop(literal_area_admissions);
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
    /// Exact-route PID-control lane, installed with the shared PID directory.
    ///
    /// Selected delivery uses `arrival_senders`; this lane retains typed
    /// controls. The default profile also uses it for delivery wakes.
    routed_senders: Option<Vec<RoutedCrossSchedSender>>,
    /// Selected delivery notices. Payload-bearing delivery never enters the
    /// generic routed-signal lane.
    arrival_senders: Option<Vec<ArrivalCrossSchedSender>>,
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
    #[allow(
        dead_code,
        reason = "This exhaustive ownership contract is checked by compilation, not execution."
    )]
    fn assert_detached_root_contract(&self) {
        let Self {
            home,
            senders,
            routed_senders,

            arrival_senders,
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

        let _: &Option<Vec<ArrivalCrossSchedSender>> = arrival_senders;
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

    fn arrival_sender(&self, home: usize) -> Option<ArrivalCrossSchedSender> {
        self.arrival_senders
            .as_ref()
            .and_then(|senders| senders.get(home))
            .cloned()
    }

    #[inline]
    fn record_delivery_stage(&self) {
        #[cfg(feature = "test-observability")]
        self.authority_observation.record_delivery_stage();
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

    fn begin_prepared_routed_wake_commit(
        &self,
        home: usize,
        batch: PreparedOwnedBatch<crate::RoutedPidSignal>,
    ) -> Result<
        dreamvm_resources::PreparedSendCommit<'_, crate::RoutedPidSignal>,
        PreparedOwnedBatch<crate::RoutedPidSignal>,
    > {
        let Some(sender) = self
            .routed_senders
            .as_ref()
            .and_then(|senders| senders.get(home))
        else {
            return Err(batch);
        };
        sender.begin_prepared_commit(batch)
    }

    fn finish_prepared_routed_wake(&self, home: usize) -> Option<Box<dyn std::any::Any + Send>> {
        self.record_activity();
        self.record_delivery_stage();
        #[cfg(feature = "test-observability")]
        self.authority_observation.record_exact_wake_post();
        if let Some(wake) = &self.wake_home {
            return std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| wake(home))).err();
        }
        None
    }

    fn begin_prepared_arrival_notice_commit(
        &self,
        home: usize,
        batch: PreparedOwnedBatch<crate::ArrivalWakeNotice>,
    ) -> Result<
        dreamvm_resources::PreparedSendCommit<'_, crate::ArrivalWakeNotice>,
        PreparedOwnedBatch<crate::ArrivalWakeNotice>,
    > {
        let Some(sender) = self
            .arrival_senders
            .as_ref()
            .and_then(|senders| senders.get(home))
        else {
            return Err(batch);
        };
        sender.begin_prepared_commit(batch)
    }

    fn finish_prepared_arrival_notice(&self, home: usize) -> Option<Box<dyn std::any::Any + Send>> {
        if let Some(wake) = &self.wake_home {
            return std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| wake(home))).err();
        }
        None
    }

    fn staged_wake_home(&self, route: &ResolvedPidRoute) -> Option<usize> {
        match route.state() {
            ResolvedPidRouteState::PendingSpawn { home }
            | ResolvedPidRouteState::Active { home } => Some(home),
            ResolvedPidRouteState::Moving { .. } => None,
        }
    }

    fn prepared_signal_home(&self, route: &ResolvedPidRoute) -> Option<usize> {
        match route.state() {
            ResolvedPidRouteState::PendingSpawn { home }
            | ResolvedPidRouteState::Active { home } => Some(home),
            ResolvedPidRouteState::Moving { .. } => None,
        }
    }
}

impl ProcessState {
    /// Stage one process-alias signal after the resident store proved that the
    /// exact owner is not local to this scheduler.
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

            Err(PidMigrationError::ArrivalIngressInstalled) => None,
        }
    }

    /// Stage one legacy ready-link to the exact parent generation observed when
    /// a native child request was issued.
    #[doc(hidden)]
    /// Stage one ready-link to the exact parent generation observed when a
    /// native child request was issued.
    ///
    /// The scheduler-local resident owner reserves the child's link-set seat
    /// before calling this state-only half. This method revalidates the pinned
    /// route, admits the reverse link through that generation's ingress, and
    /// posts the matching arrival notice. It returns the exact parent PID only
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
        outbox.arrival_senders.as_ref()?;
        let wake_home = outbox
            .staged_wake_home(&current_parent)
            .expect("an exact Active ready-link route has a wake home");
        let signal =
            crate::inbox::PreparedResidentSignalBatch::try_identity(Signal::link(child.clone()))
                .ok()?;
        let batch = PreparedOwnedBatch::try_with_capacity(1).ok()?;
        let storage = crate::inbox::PreparedArrivalOwnerClaimStorage::try_new().ok()?;
        let action = crate::PreparedArrivalOwnerAction::new(current_parent.clone());
        let mut notice_commit = outbox
            .begin_prepared_arrival_notice_commit(wake_home, batch)
            .ok()?;
        let ingress = current_parent.open_arrival_ingress().ok()?;
        let signal_commit = ingress.begin_prepared_resident_signal_commit(signal).ok()?;
        let claim = signal_commit.commit();
        if let Some(claim) = claim {
            let Some(notice) = claim.into_notice(current_parent, action, storage) else {
                drop(notice_commit);
                return None;
            };
            notice_commit
                .try_push_prepared(notice)
                .unwrap_or_else(|_| panic!("one prepared arrival notice retains one exact slot"));
            notice_commit.commit();
            outbox.record_activity();
            let _ = outbox.finish_prepared_arrival_notice(wake_home);
        } else {
            outbox.record_activity();
        }
        Some(parent)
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
            pid_directory,
            identity_domain,
            atom_table,
            spawn_defaults,
            pending_work_defaults,
            pending_work_defaults_cache,
            os_signal_inbox,
            dist_port_suspends,

            pending_owned_dist_sends,
            pending_dist_monitors,
            pending_off_vm_remote_channel_monitors,
            established_off_vm_remote_channel_monitors,
            pending_off_vm_remote_channel_demonitors,
            pending_dist_name_monitor_binds,
            inbound_dist_name_monitors,
            pending_dist_demonitors,
            pending_dist_links,
            pending_dist_exits,

            pending_dist_group_leaders,
            pending_dist_link_exits,
            pending_dist_relationship_noprocs,
            pending_dist_unlinks,
            pending_dist_spawn_requests,
            pending_dist_spawn_links,
            pending_dist_spawn_monitors,
            dist_spawn_cleanup,
            pending_dist_spawn_req_replies,
            next_dist_signal_seq,
            clock_monitors,
            alias_table,
            name_registry,
            timers,
            export_lookup,
            trace_code_barrier,

            resident_home,
            cross_sched,
            inbox_directory,
            #[cfg(feature = "test-observability")]
            message_observation,

            term_domain_lease,

            _standalone_term_domain_owner,

            _standalone_identity_runtime_owner,
        } = self;

        let _: &Arc<PidDirectory> = pid_directory;
        let _: &VmIdentityDomain = identity_domain;
        let _: &Arc<AtomTable> = atom_table;
        let _: &Arc<SpawnDefaultsStore> = spawn_defaults;
        let _: &Arc<PendingWorkDefaultsStore> = pending_work_defaults;
        let _: &Cell<PendingWorkDefaultsCache> = pending_work_defaults_cache;
        let _: &Arc<dreamvm_resources::os_signal_inbox::OsSignalInbox> = os_signal_inbox;
        let _: &PortRegistryMap<PidRegistrySet> = dist_port_suspends;

        let _: &Vec<Stamped<PendingOwnedDistSend>> = pending_owned_dist_sends;
        let _: &Vec<Stamped<PendingDistMonitor>> = pending_dist_monitors;
        let _: &Vec<Stamped<PendingOffVmRemoteChannelMonitor>> =
            pending_off_vm_remote_channel_monitors;
        let _: &HashMap<LocalRefIdentityKey, EstablishedOffVmRemoteChannelMonitor> =
            established_off_vm_remote_channel_monitors;
        let _: &Vec<Stamped<PendingOffVmRemoteChannelDemonitor>> =
            pending_off_vm_remote_channel_demonitors;
        let _: &Vec<PendingDistNameMonitorBind> = pending_dist_name_monitor_binds;
        let _: &SharedInboundDistNameMonitors = inbound_dist_name_monitors;

        let _: &OwnedBatchQueue<Stamped<PendingDistDemonitor>> = pending_dist_demonitors;
        let _: &Vec<Stamped<PendingDistLink>> = pending_dist_links;
        let _: &Vec<Stamped<PendingDistExit>> = pending_dist_exits;

        let _: &Vec<Stamped<PendingDistGroupLeader>> = pending_dist_group_leaders;

        let _: fn(&PendingDistGroupLeader) = PendingDistGroupLeader::assert_gc_field_contract;

        let _: &OwnedBatchQueue<Stamped<PendingDistLinkExit>> = pending_dist_link_exits;

        let _: &OwnedBatchQueue<Stamped<PendingDistRelationshipNoproc>> =
            pending_dist_relationship_noprocs;
        let _: &Vec<Stamped<PendingDistUnlink>> = pending_dist_unlinks;
        let _: &Vec<Stamped<PendingDistSpawnRequest>> = pending_dist_spawn_requests;
        let _: &Vec<Stamped<PendingDistSpawnLink>> = pending_dist_spawn_links;
        let _: &Vec<Stamped<PendingDistSpawnMonitor>> = pending_dist_spawn_monitors;
        let _: &Arc<DistSpawnCleanupRegistry> = dist_spawn_cleanup;
        let _: &u64 = next_dist_signal_seq;

        let _: &OwnedBatchQueue<Stamped<PendingDistSpawnReply>> = pending_dist_spawn_req_replies;
        let _: &Arc<crate::clock_monitor::ClockMonitorRegistry> = clock_monitors;
        let _: &SharedAliasRegistry = alias_table;
        let _: &SharedNameRegistry = name_registry;
        let _: &TimerWheel = timers;
        let _: &Option<Arc<dyn ExportLookup>> = export_lookup;
        let _: &Option<TraceCodeBarrier> = trace_code_barrier;

        let _: &Option<usize> = resident_home;
        let _: &Option<CrossSchedOutbox> = cross_sched;
        let _: &Option<Arc<InboxDirectory>> = inbox_directory;
        #[cfg(feature = "test-observability")]
        let _: &MessageCounters = message_observation;

        let _: &SchedulerTermLease = term_domain_lease;

        let _: &Option<TermDomainOwner> = _standalone_term_domain_owner;

        let _: &Option<VmIdentityRuntimeOwner> = _standalone_identity_runtime_owner;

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
    /// The OTP default for `+P` (`ERTS_DEFAULT_MAX_PROCESSES`).
    pub const DEFAULT_MAX_PROCESSES: u32 = crate::ProcessLimit::DEFAULT.get();

    /// Create an empty process table with one coherent local identity domain.
    ///
    /// `atom_table` is shared with the `Scheduler`, so atom indices interned by
    /// either party refer to the same table.
    pub fn new(atom_table: Arc<AtomTable>) -> Self {
        Self::new_with_runtime_limits(
            atom_table,
            Arc::new(SpawnDefaultsStore::new()),
            Arc::new(PendingWorkDefaultsStore::new()),
            crate::ProcessLimit::default(),
        )
    }

    /// Create an empty table inside an established VM identity domain.
    #[doc(hidden)]
    pub fn new_in_domain(atom_table: Arc<AtomTable>, domain: VmIdentityDomain) -> Self {
        let pid_directory = PidDirectory::new(
            domain.clone(),
            Arc::new(PidGenerator::new()),
            Self::DEFAULT_MAX_PROCESSES,
        );
        Self::with_pid_directory_and_defaults_in_domain(
            pid_directory,
            atom_table,
            Arc::new(SpawnDefaultsStore::new()),
            Arc::new(PendingWorkDefaultsStore::new()),
            domain,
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

            pending_fiber_apply_cancels: OwnedBatchQueue::new(),
            pending_work: PendingWorkIndex::default(),
            state,
        }
    }

    /// Create an empty table under an established VM's scheduler term lease.
    ///
    /// The caller retains the original runtime and term-domain owners. The
    /// provided lease must belong to `identity_domain`; this constructor does
    /// not claim another term domain or create replacement runtime ownership.
    #[doc(hidden)]
    pub fn new_with_runtime_limits_in_term_domain(
        atom_table: Arc<AtomTable>,
        spawn_defaults: Arc<SpawnDefaultsStore>,
        pending_work_defaults: Arc<PendingWorkDefaultsStore>,
        process_limit: crate::ProcessLimit,
        identity_domain: VmIdentityDomain,
        term_domain_lease: SchedulerTermLease,
    ) -> Self {
        let state = ProcessState::new_with_runtime_limits_in_term_domain(
            atom_table,
            spawn_defaults,
            pending_work_defaults,
            process_limit,
            identity_domain,
            term_domain_lease,
        );
        Self {
            processes: LocalPidMap::new(),
            pending_work_limited_processes: HashSet::new(),
            table_seat_authority: Arc::new(ProcessTableSeatAuthority),
            pending_fiber_apply_cancels: OwnedBatchQueue::new(),
            pending_work: PendingWorkIndex::default(),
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

    /// Drain transient apply runners abandoned by fibers that exited.
    pub fn take_pending_fiber_apply_cancels(&mut self) -> Vec<Pid> {
        self.pending_fiber_apply_cancels.drain().collect()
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

            pending_fiber_apply_cancels,
            pending_work,
            state,
        } = self;
        let _: &LocalPidMap = processes;
        let _: &HashSet<PackedLocalPidKey> = pending_work_limited_processes;
        let _: &Arc<ProcessTableSeatAuthority> = table_seat_authority;

        let _: &OwnedBatchQueue<Pid> = pending_fiber_apply_cancels;
        let _: &PendingWorkIndex = pending_work;
        let _: &ProcessState = state;

        let _: fn(&LocalPidMap) = LocalPidMap::assert_gc_field_contract;
        let _: fn(&PackedLocalPidKey) = PackedLocalPidKey::assert_gc_field_contract;
        let _: fn(&PendingWorkIndex) = PendingWorkIndex::assert_gc_field_contract;

        ProcessTableRootAuthorities {
            detached: ProcessTableDetachedRootAuthority { _private: () },
            state: state.gc_root_authorities(),
        }
    }

    /// Remember which process an inbound registered-name monitor selected.
    ///
    /// Compatibility routing uses this form because its caller owns the peer
    /// connection and can bind the connection table directly. Scheduler-side
    /// routing uses [`ProcessState::bind_inbound_dist_name_monitor`] to queue that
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
        let defaults = self.cached_pending_work_defaults();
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
    /// local-node pid is local. A sibling-owned target requires exact routed
    /// publication through the selected resident delivery boundary.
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

    /// Install the shared cross-scheduler inbox directory. The `Environment`
    /// creates one `Arc<InboxDirectory>` and installs a clone into every sibling
    /// table at N>1. A selected sender resolves the stable arrival cell and its
    /// lazy ingress without borrowing the owner; the default profile resolves
    /// its legacy producer. The directory is absent at N=1. The directory must
    /// use this table's exact live-set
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

    /// Install a newly minted runtime-helper process at an existing pid.
    ///
    /// This acquires a fresh VM-wide admission slot and publishes the process
    /// only after admission succeeds.
    #[doc(hidden)]
    /// Install one migration process seat at an existing pid.
    #[doc(hidden)]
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
    /// Install one migration process seat under an existing reservation.
    #[doc(hidden)]
    pub fn install_reserved_process(
        &mut self,
        process: ProcessAdmission,
        reservation: FreshPidReservation,
    ) {
        self.install_reserved_process_inner(process, reservation);
    }

    fn install_reserved_process_inner(
        &mut self,
        mut process: StoredProcess,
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
            self.cross_sched_home()
                .expect("an installed inbox directory requires a scheduler home")
        });
        reservation
            .prepare_publication(route, PublicationPhase::Active)
            .unwrap_or_else(|error| {
                panic!("a reserved process requires a fresh publication slot: {error:?}")
            });
        stored_process_mut(&mut process).bind_private_mailbox_mode(&reservation);
        if !stored_process(&process).pending_work_limits().is_empty() {
            self.pending_work_limited_processes.insert(key);
        }
        self.processes.insert(key, process);
        assert_eq!(
            reservation.try_publish_with_claim(&mut |claim| {
                let stored = self
                    .processes
                    .inner
                    .get_mut(&key.0)
                    .expect("the installed process remains seated");
                stored.process.install_generation_claim(claim);
            }),
            Some(true),
            "an installed process publishes once"
        );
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
        let activation = self.state.pid_directory.prepare_pending_spawn_activation(
            process
                .generation_claim_mut()
                .expect("a published direct child owns its generation"),
            pid,
            generation,
        )?;
        process.status = active_status;
        activation.publish();
        Ok(())
    }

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

    /// Release every suspend held by `suspender` (called when it exits).
    ///
    /// For each `target` the dying `suspender` was suspending, drops the
    /// suspender's entry on the target; targets whose total thereby reaches `0`
    /// are resumed through the resident owner's scheduling wake. This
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
    /// and it was `Suspended`, it transitions back to `Runnable`. This table
    /// operation does not publish a scheduling wake. It is a no-op if
    /// the target is gone or `suspender` held no suspend on it (idempotent).
    ///
    /// Shared by the local exit path ([`Self::release_suspends_by`]), the
    /// co-resident arm of [`Self::release_remote_suspends_by`], and the
    /// [`CrossSchedSignal::ReleaseSuspend`] drain arm on the target's owner.
    ///
    /// OTP: `erts_proc_exit_handle_monitor` (origin `ERTS_MON_TYPE_SUSPEND` arm).
    pub fn release_suspend_of(&mut self, suspender: &Pid, target: &Pid) {
        let _ = release_suspend_of_without_wake(self, suspender, target);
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
    /// The port-keyed suspend hold is idempotent per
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
            // absent here. Consult the node-global live set for a LOCAL-node pid: it holds every created-not-yet-exited local pid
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
        !proc.has_pending_fatal_exit()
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

    /// Re-publish a still-pending spawn intent that could not be consumed yet.
    pub fn publish_spawn_intent(&mut self, pid: &Pid) {
        if let Some(exact_pid) = self.get(pid).map(|process| process.pid.clone()) {
            self.pending_work.spawn_intents.publish(&exact_pid);
        }
    }

    /// Published candidates whose processes may carry a pending spawn intent.
    ///
    /// This drains the publication index. Callers must still validate the
    /// process state because stale candidates are possible when work is served
    /// by another path before the scheduler consumes the index.
    pub fn pids_with_spawn_intents(&mut self) -> Vec<Pid> {
        self.pending_work.spawn_intents.drain()
    }

    /// Prepare and consume the exact next selected introspection signal.
    #[doc(hidden)]
    pub fn admit_next_selected_introspect(&mut self, pid: &Pid) -> crate::SelectedSignalAdmission {
        use crate::SelectedSignalAdmission as Admission;

        let Some(process) = self.get(pid) else {
            return Admission::Exiting;
        };
        if !process.next_signal_is_selected_introspect_request(false) {
            return Admission::NotFront;
        }
        if matches!(
            process.status,
            ProcessStatus::Exiting(_) | ProcessStatus::Exited
        ) {
            return Admission::Exiting;
        }
        let exact_pid = process.pid.clone();
        self.get_mut(&exact_pid)
            .expect("exclusive table ownership preserves the preclassified resident")
            .prepare_selected_introspect_admission_status();
        let insert = match self.pending_work.introspect.prepare_publish(&exact_pid) {
            Ok(insert) => insert,
            Err(_) => return Admission::Retry,
        };
        let Some(process) = self.get_mut(&exact_pid) else {
            unreachable!("exclusive table ownership preserves the preclassified resident")
        };
        if process.try_reserve_selected_pending_introspect().is_err() {
            return Admission::Retry;
        }
        assert!(
            process.commit_next_selected_introspect_request(false),
            "the preclassified request remains installed through preparation"
        );
        self.pending_work
            .introspect
            .commit_prepared(&exact_pid, insert);
        Admission::Accepted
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
    ///   through its selected monitor reply boundary. OTP fires the noproc DOWN
    ///   at monitor creation for a dead or absent name target. No table state is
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

    // -----------------------------------------------------------------------
    // Exit
    // -----------------------------------------------------------------------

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
    /// Called by the scheduler's selected halt terminal path.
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
    ///
    /// # Panics
    ///
    /// Panics if a retained process has lost its physical heap seat.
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

            // The table reads the selected heap's scalar observation from
            // its owning process seat; no legacy Vec-backed term is inspected.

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

    /// A typed [`ProcessSummary`](dreamvm_bif_traits::ProcessSummary) of `pid`,
    /// or `None` if it is not live -- the `process_info`-shaped read the
    /// introspection twin projects in both the on-scheduler `Env` context and
    /// the off-VM `SubstrateQuery` round-trip. Every field is real VM-tracked
    /// state; Rust-side heap is NOT included (`dreamvm:native_info` owns that).
    pub(crate) fn process_summary(&self, pid: &Pid) -> Option<dreamvm_bif_traits::ProcessSummary> {
        let proc = self.get(pid)?;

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

        Some(stored.heap_observation())
    }

    pub(crate) fn set_process_fullsweep_after(&mut self, pid: &Pid, value: u32) -> Option<u32> {
        let key = self.packed_local_pid_key(pid)?;
        let stored = self.processes.inner.get_mut(&key.0)?;
        let process = stored_process_mut(stored);
        let prior = process.flags.fullsweep_after.unwrap_or(u16::MAX as u32);
        process.flags.fullsweep_after = Some(value);

        stored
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

        let prior = stored.heap.set_min_bin_vheap_size(rounded);

        Some(prior)
    }

    /// Node-wide, process-tier memory aggregates
    /// ([`MemoryStats`](dreamvm_bif_traits::MemoryStats)) -- the
    /// `erlang:memory()`-shaped read of the introspection twin. An
    /// O(n_processes) scan of the honestly-tracked per-process heap + mailbox;
    /// broader allocator carriers are deliberately out (DREAM has no
    /// `alloc_util` framework to attribute them).
    ///
    /// # Panics
    ///
    /// Panics if a retained process has lost its physical heap seat, or if
    /// aggregate heap or message counts overflow with overflow checks enabled.
    pub fn memory_stats(&self) -> dreamvm_bif_traits::MemoryStats {
        let mut total_heap_words = 0usize;
        let mut total_message_queue_len = 0usize;
        for (_pid, proc) in self.processes.iter() {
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

    /// Arm a `receive ... after T` timer for a parked process (A4).
    ///
    /// Registers a [`dreamvm_timer::DeliveryKind::ReceiveTimeout`] timer at
    /// `deadline` (absolute monotonic ms) targeting `pid`, and records the
    /// timer ref plus the post-receive resume IP on the process so a later
    /// scheduler consumption of the due timeout resumes execution at the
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
    /// scheduler consults when consuming an `AwaitTimeout` delivery to reject
    /// a stale timer ref.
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
/// It retires the relationships tracked by the selected owner-exit walk so
/// no survivor keeps a dangling reference, but it delivers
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
/// Panics if a same-VM invariant is violated while unwinding `pid`'s retained
/// state. The checked values must belong to this exact resident owner.
pub fn remove_process_halted(
    owner: &mut impl ResidentOwner,
    pid: &Pid,
) -> Option<ResidentRetirement> {
    let exact_pid = owner.resident_pid(pid)?;
    queue_fiber_apply_cancel(owner, pid);

    owner.with_resident_mut(pid, |process| {
        drop(process.drain_pending_introspect());
        if let Some(rare) = process.rare_opt_mut() {
            drop(rare.introspect_reply_waiters.drain());
        }
    });
    let (monitors_out, suspended_by) = owner.with_resident_mut(pid, |proc| {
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
        let suspended_by: Vec<Pid> = proc
            .rare_opt()
            .map_or(Vec::new(), |r| r.suspenders.keys().cloned().collect());
        (monitors_out, suspended_by)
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

    // Drain alias_table entries owned by the halting process (same reason
    // as in exit_process: prevents stale dead-pid entries accumulating).
    let (abandoned_callers, closing_pid) = owner
        .with_resident_and_state_mut(&exact_pid, |state, process| {
            let mut aliases = state
                .alias_table
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            // Keep the alias census frozen while admitting every caller seat.
            // An allocation failure or unwind still leaves the unique claim
            // in the physical process and leaves all channel aliases installed.
            let mut callers = Vec::with_capacity(aliases.channel_monitor_count(&exact_pid));
            #[cfg(test)]
            PANIC_BEFORE_HALTED_CLOSE_CLAIM.with(|fault| {
                if fault.replace(false) {
                    panic!("injected halted-close preparation unwind");
                }
            });
            let generation_claim = process
                .take_generation_claim()
                .expect("a halted resident owns its published generation");
            aliases.take_channel_monitors_into(&exact_pid, &mut callers);
            aliases.remove_owned_by(&exact_pid);
            // The lock pairing closes registration versus halt. Every caller
            // seat exists before claim consumption; this tail cannot allocate.
            let closing = state
                .pid_directory
                .claim_resident_close_for_vm_halt(generation_claim, &exact_pid);
            (callers, closing)
        })
        .expect("a halted resident closes under its exact physical owner");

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
        directory: closing_pid,
    })
}

/// Release one suspend `suspender` holds over `target`, resuming the target
/// when that was its last hold.
///
/// OTP: `erts_proc_exit_handle_monitor` (origin `ERTS_MON_TYPE_SUSPEND` arm).
pub(crate) fn release_suspend_of(owner: &mut impl ResidentOwner, suspender: &Pid, target: &Pid) {
    if release_suspend_of_without_wake(owner, suspender, target) {}
}

fn release_suspend_of_without_wake(
    owner: &mut impl ResidentOwner,
    suspender: &Pid,
    target: &Pid,
) -> bool {
    if !owner.prepare_suspension_timer_release(target, suspender) {
        return false;
    }
    owner
        .with_resident_mut(target, |tproc| {
            if tproc
                .rare_opt_mut()
                .is_some_and(|r| r.suspenders.remove(suspender).is_some())
                && !tproc.has_suspend_hold()
                && tproc.status == ProcessStatus::Suspended
                && !tproc.has_suspension_timer_custody()
            {
                tproc.status = ProcessStatus::Runnable;
                return true;
            }
            false
        })
        .unwrap_or(false)
}

/// Drop every suspend `suspender` holds over a co-resident target.
pub(crate) fn release_suspends_by(owner: &mut impl ResidentOwner, suspender: &Pid) {
    let Some(targets) = owner.with_resident_mut(suspender, |proc| {
        proc.rare_opt_mut().map_or_else(Vec::new, |rare| {
            rare.suspending
                .drain()
                .map(|(pid, _)| pid)
                .collect::<Vec<Pid>>()
        })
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
        proc.rare_opt_mut().map_or_else(Vec::new, |rare| {
            rare.suspending_remote.drain().collect::<Vec<Pid>>()
        })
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
            FiberPark::EvalPending { runner, .. } => runner.clone(),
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

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod selected_tests {
    use super::*;
    use crate::{ArrivalIngress, ResidentRootlessStagedFrontPreparation};
    use dreamvm_atom_table::AtomTable;
    use erly_symbols::{Atom, NodeName, Pid as ErlPid, Ref as ErlRef};
    use std::sync::Mutex;

    fn process_state() -> ProcessState {
        ProcessState::new_with_runtime_limits(
            Arc::new(AtomTable::default()),
            Arc::new(SpawnDefaultsStore::new()),
            Arc::new(PendingWorkDefaultsStore::new()),
            crate::ProcessLimit::new(64).expect("the fixture process limit is valid"),
        )
    }

    /// Take one category of the claim, unwrapped from its stamps.
    fn claimed<T>(category: impl Iterator<Item = Stamped<T>>) -> Vec<T> {
        category.map(Stamped::into_entry).collect()
    }

    #[test]
    fn halted_close_preparation_unwind_preserves_claim_and_monitored_callers() {
        let mut table = ProcessTable::new(Arc::new(AtomTable::default()));
        let target = table
            .reserve_direct_process(SpawnOpts::default())
            .expect("reserve halted target")
            .publish(&mut table);
        let alias = table
            .identity_domain()
            .mint_ref([617, 0, 0])
            .expect("one monitored caller alias");
        table
            .insert_monitored_channel_alias(
                alias.clone(),
                target.clone(),
                CompletionSender::new_owned(drop),
            )
            .expect("the live target accepts its monitored caller");
        let directory = table.pid_directory_handle();
        let generation = directory
            .directory_generation(&target)
            .expect("live generation");
        PANIC_BEFORE_HALTED_CLOSE_CLAIM.with(|fault| fault.set(true));
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            table.remove_process_halted(&target);
        }));
        assert!(outcome.is_err());
        let process = table
            .get(&target)
            .expect("preparation leaves the body seated");
        assert_eq!(
            process
                .generation_claim()
                .expect("preparation retains the claim")
                .generation(),
            generation
        );
        assert_eq!(directory.directory_generation(&target), Some(generation));
        assert_eq!(
            table
                .state
                .alias_table
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .channel_monitor_count(&target),
            1
        );
        table.remove_process_halted(&target);
        assert!(table.get(&target).is_none());
        assert!(directory.directory_generation(&target).is_none());
        assert_eq!(
            table
                .state
                .alias_table
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .channel_monitor_count(&target),
            0
        );
    }

    #[test]
    fn resolved_publication_route_closed_before_ingress_is_missing() {
        use dreamvm_resources::cross_sched::Channel;

        let mut table = ProcessTable::new(Arc::new(AtomTable::default()));
        let (sender, _receiver) = Channel::<CrossSchedSignal>::new();
        table.install_cross_sched_outbox(0, vec![sender], Box::new(|_| 0));
        let directory = table.pid_directory_handle().enable_inbox_routes();
        table.install_inbox_directory(directory);
        let (sender, _receiver) = Channel::<crate::ArrivalWakeNotice>::new();
        table.install_arrival_cross_sched_outbox(vec![sender]);
        let reserved = table
            .reserve_direct_process(SpawnOpts::default())
            .expect("the target reserves one resident seat");
        let target = reserved.pid().clone();
        assert_eq!(reserved.publish(&mut table), target);
        let route = table
            .pid_directory
            .resolve_route(&target)
            .expect("the live target retains its exact route");
        table.remove_process_halted(&target);
        assert!(matches!(
            route.open_arrival_ingress(),
            Err(crate::PidMigrationError::NotLive)
        ));
        assert!(matches!(
            table
                .state
                .prepare_selected_resolved_publication_route(route, false),
            Ok(None)
        ));
    }

    #[test]
    fn resolved_publication_route_closing_before_ingress_is_missing() {
        use dreamvm_resources::cross_sched::Channel;

        for opened in [false, true] {
            let mut table = ProcessTable::new(Arc::new(AtomTable::default()));
            let (sender, _receiver) = Channel::<CrossSchedSignal>::new();
            table.install_cross_sched_outbox(0, vec![sender], Box::new(|_| 0));
            let directory = table.pid_directory_handle();
            table.install_inbox_directory(directory.enable_inbox_routes());
            let (sender, _receiver) = Channel::<crate::ArrivalWakeNotice>::new();
            table.install_arrival_cross_sched_outbox(vec![sender]);
            let reserved = table.reserve_direct_process(SpawnOpts::default()).unwrap();
            let target = reserved.pid().clone();
            reserved.publish(&mut table);
            let route = directory.resolve_route(&target).unwrap();
            if opened {
                route.open_arrival_ingress().unwrap();
            }
            let claim = table
                .get_mut(&target)
                .unwrap()
                .take_generation_claim()
                .unwrap();
            let closing = directory
                .claim_resident_close(claim, &target)
                .unwrap_or_else(|_| panic!("the original resident claims close"));
            assert!(
                matches!(
                    table
                        .state
                        .prepare_selected_resolved_publication_route(route, false),
                    Ok(None)
                ),
                "closing target is absent even before physical retirement"
            );
            let key = table.packed_local_pid_key(&target).unwrap();
            let process = table.processes.remove_by_key(key).unwrap();
            drop_resident_then_finish_close(process, closing, "test closes original resident")
                .unwrap();
        }
    }

    #[test]
    fn local_prepared_message_restamps_pending_spawn_activation_once() {
        use dreamvm_resources::cross_sched::Channel;

        let atoms = Arc::new(AtomTable::default());
        let mut table = ProcessTable::new(atoms);
        let raw_pairs: Vec<_> = (0..2).map(|_| Channel::<CrossSchedSignal>::new()).collect();
        table.install_cross_sched_outbox(
            0,
            raw_pairs.iter().map(|(sender, _)| sender.clone()).collect(),
            Box::new(|_| 0),
        );
        let directory = table.pid_directory_handle().enable_inbox_routes();
        table.install_inbox_directory(directory);
        let arrival_pairs: Vec<_> = (0..2)
            .map(|_| Channel::<crate::ArrivalWakeNotice>::new())
            .collect();
        table.install_arrival_cross_sched_outbox(
            arrival_pairs
                .iter()
                .map(|(sender, _)| sender.clone())
                .collect(),
        );
        let target = {
            let reserved = table
                .reserve_child_process(SpawnOpts::default())
                .expect("one real pending child seat");
            let pid = reserved.pid().clone();
            assert_eq!(reserved.publish(&mut table), pid);
            pid
        };
        let observed = table
            .pid_directory
            .resolve_route(&target)
            .expect("the pending child has a real route");
        assert!(matches!(
            observed.state(),
            ResolvedPidRouteState::PendingSpawn { home: 0 }
        ));
        let route = table
            .state
            .prepare_resident_delivery_route(&target)
            .expect("the exact route prepares")
            .expect("the child remains live");
        let message = crate::ResidentStagedMessage::try_from_selected_system_payload(
            OwnedTerm::portable_atom(Atom::known("request")),
            dreamvm_resources::SelectedMessageFrom::Atom(Atom::known("system")),
        )
        .expect("the message reserves its source role");
        let delivery = route
            .prepare_user_message(message)
            .expect("the retained local message prepares before activation");
        let generation = table
            .pid_directory
            .directory_generation(&target)
            .expect("the child retains its directory generation");
        table
            .activate_child_process(&target, generation, ProcessStatus::Runnable)
            .expect("the same pending child activates");
        assert!(matches!(table.re_resolve_pid_route(&observed),
            crate::PidRouteRelation::Superseded { current }
                if matches!(current.state(), ResolvedPidRouteState::Active { home: 0 })));
        assert!(
            commit_prepared_resident_signal_delivery(&mut table, delivery)
                .expect("the accepted local message restamps without replay")
        );
        let process = table
            .get_mut(&target)
            .expect("the active child remains resident");
        let claim = process
            .take_arrival_owner_claim()
            .expect("one current route installs one owner claim");
        assert!(process.take_arrival_owner_claim().is_none());
        assert_eq!(claim.pending_message_len(), 1);
        assert_eq!(claim.pending_signal_len(), 0);
        assert!(claim.has_staged());
        process.restore_arrival_owner_claim(claim);
        assert_eq!(process.pending_message_len(), 1);
        for (_, receiver) in &arrival_pairs {
            assert!(
                receiver.drain_owned().next().is_none(),
                "local delivery posts no duplicate transport wake"
            );
        }
    }

    #[test]
    fn selected_route_preparation_retries_pending_spawn_activation_once() {
        use dreamvm_resources::cross_sched::Channel;

        let mut table = ProcessTable::new(Arc::new(AtomTable::default()));
        let raw_pairs: Vec<_> = (0..2).map(|_| Channel::<CrossSchedSignal>::new()).collect();
        table.install_cross_sched_outbox(
            0,
            raw_pairs.iter().map(|(sender, _)| sender.clone()).collect(),
            Box::new(|_| 0),
        );
        let directory = table.pid_directory_handle().enable_inbox_routes();
        table.install_inbox_directory(directory);
        let arrival_pairs: Vec<_> = (0..2)
            .map(|_| Channel::<crate::ArrivalWakeNotice>::new())
            .collect();
        table.install_arrival_cross_sched_outbox(
            arrival_pairs
                .iter()
                .map(|(sender, _)| sender.clone())
                .collect(),
        );

        let target = {
            let reserved = table
                .reserve_child_process(SpawnOpts::default())
                .expect("one real pending child seat");
            let pid = reserved.pid().clone();
            assert_eq!(reserved.publish(&mut table), pid);
            pid
        };
        let observed = table
            .pid_directory
            .resolve_route(&target)
            .expect("the published child has a route");
        assert_eq!(
            observed.state(),
            ResolvedPidRouteState::PendingSpawn { home: 0 }
        );
        let generation = table
            .pid_directory
            .directory_generation(&target)
            .expect("the pending child retains its generation");
        table
            .activate_child_process(&target, generation, ProcessStatus::Runnable)
            .expect("the same pending child activates");

        let relation = table.re_resolve_pid_route(&observed);
        let crate::PidRouteRelation::Superseded { current } = relation else {
            panic!("activation must supersede the exact pending-spawn route");
        };
        assert_eq!(current.key(), observed.key());
        assert!(current.same_arrival_cell(&observed));
        assert_eq!(current.state(), ResolvedPidRouteState::Active { home: 0 });
        assert!(matches!(
            observed.open_arrival_ingress(),
            Err(crate::PidMigrationError::NotActive)
        ));

        let prepared = table
            .state
            .prepare_selected_resolved_publication_route(observed, false)
            .unwrap_or_else(|_| panic!("the activated route prepares after one bounded refresh"))
            .expect("the exact active child remains live");
        let SelectedOwnerExitWake::Local { route, .. } = &prepared.wake else {
            panic!("the same-home active route stays local to this outbox");
        };
        assert_eq!(route.key(), current.key());
        assert!(route.same_arrival_cell(&current));
        assert_eq!(route.state(), ResolvedPidRouteState::Active { home: 0 });
    }

    #[test]
    fn transferable_response_routes_reserve_a_notice_even_to_the_preparation_home() {
        use dreamvm_resources::cross_sched::Channel;

        let atoms = Arc::new(AtomTable::default());
        let mut table = ProcessTable::new(atoms);
        let raw_pairs: Vec<_> = (0..2).map(|_| Channel::<CrossSchedSignal>::new()).collect();
        table.install_cross_sched_outbox(
            0,
            raw_pairs.iter().map(|(sender, _)| sender.clone()).collect(),
            Box::new(|_| 0),
        );
        let directory = table.pid_directory_handle().enable_inbox_routes();
        table.install_inbox_directory(directory);
        let arrival_pairs: Vec<_> = (0..2)
            .map(|_| Channel::<crate::ArrivalWakeNotice>::new())
            .collect();
        table.install_arrival_cross_sched_outbox(
            arrival_pairs
                .iter()
                .map(|(sender, _)| sender.clone())
                .collect(),
        );
        let target = {
            let reserved = table
                .reserve_direct_process(SpawnOpts::default())
                .expect("the routed target reserves one resident seat");
            let pid = reserved.pid().clone();
            assert_eq!(reserved.publish(&mut table), pid);
            pid
        };

        let immediate = table
            .state
            .prepare_resident_delivery_route(&target)
            .expect("the immediate route prepares")
            .expect("the target remains live");
        assert!(matches!(
            immediate.0,
            PreparedResidentDeliveryTarget::Routed(SelectedOwnerExitPublicationRoute {
                wake: SelectedOwnerExitWake::Local { .. },
                ..
            })
        ));

        let transferable = table
            .state
            .prepare_transferable_resident_delivery_route(&target)
            .expect("the transferable route prepares")
            .expect("the target remains live");
        assert!(matches!(
            transferable.0,
            PreparedResidentDeliveryTarget::Routed(SelectedOwnerExitPublicationRoute {
                wake: SelectedOwnerExitWake::Routed { home: 0, .. },
                ..
            })
        ));

        let mut single = ProcessTable::new(Arc::new(AtomTable::default()));
        let target = {
            let reserved = single
                .reserve_direct_process(SpawnOpts::default())
                .expect("the owner-local target reserves one resident seat");
            let pid = reserved.pid().clone();
            assert_eq!(reserved.publish(&mut single), pid);
            pid
        };
        let transferable = single
            .state
            .prepare_transferable_resident_delivery_route(&target)
            .expect("the routes-disabled transferable route prepares")
            .expect("the target remains live");
        assert!(matches!(
            transferable.0,
            PreparedResidentDeliveryTarget::OwnerLocal(pid) if pid == target
        ));
    }

    /// Two live residents on a routes-disabled table, as `(table, observer, target)`.
    fn table_with_observer_and_target() -> (ProcessTable, Pid, Pid) {
        let mut table = ProcessTable::new(Arc::new(AtomTable::default()));
        let spawn = |table: &mut ProcessTable| {
            let reserved = table
                .reserve_direct_process(SpawnOpts::default())
                .expect("one resident seat");
            let pid = reserved.pid().clone();
            assert_eq!(reserved.publish(table), pid);
            pid
        };
        let observer = spawn(&mut table);
        let target = spawn(&mut table);
        (table, observer, target)
    }

    #[test]
    fn refused_message_publication_keeps_pending_monitor_and_message_private() {
        let (mut table, observer, target) = table_with_observer_and_target();
        let reference = table.state.mint_ref();
        let process = table.get_mut(&observer).unwrap();
        process
            .try_reserve_selected_process_monitor_origin()
            .unwrap();
        process.commit_selected_process_monitor_origin(reference.clone(), target.clone());
        process.rare_mut().pending_local_monitor = Some(reference.clone());
        let message = crate::ResidentStagedMessage::try_from_selected_system_payload(
            OwnedTerm::portable_atom(Atom::known("request")),
            dreamvm_resources::SelectedMessageFrom::Process(observer.clone()),
        )
        .unwrap();
        let route = table
            .state
            .prepare_resident_delivery_route(&target)
            .unwrap()
            .unwrap();
        let mut delivery = route.prepare_user_message(message).ok().unwrap();
        delivery
            .prepend_process_monitor(reference.clone(), observer.clone(), None)
            .unwrap();
        delivery
            .prepend_process_monitor(reference.clone(), observer.clone(), None)
            .expect("reusing the exact pending monitor keeps its original prefix");
        let mut delivery =
            commit_prepared_resident_message_delivery_with(&mut table, delivery, || false)
                .unwrap()
                .expect_err("the original sender admission refuses");
        assert!(!table.get(&target).unwrap().has_staged_arrival());
        assert!(
            table
                .get(&target)
                .unwrap()
                .rare_opt()
                .is_none_or(|rare| rare.monitors_in.is_empty())
        );
        assert_eq!(
            table
                .get(&observer)
                .unwrap()
                .rare_opt()
                .unwrap()
                .pending_local_monitor
                .as_ref(),
            Some(&reference)
        );
        // A real schedule-out may publish this monitor before the message is
        // retried. Return the exact refused message without a stale prefix.
        delivery.remove_process_monitor_prefix();
        delivery
            .prepend_process_monitor(reference.clone(), observer.clone(), None)
            .unwrap();
        assert!(matches!(
            commit_prepared_resident_message_delivery_with(&mut table, delivery, || true),
            Ok(Ok(true))
        ));
        let owner = table
            .get_mut(&target)
            .unwrap()
            .take_arrival_owner_claim()
            .unwrap();
        let mut drain = crate::ArrivalIngress::begin_guarded_resident_drain(owner);
        let entries = drain
            .claim_front()
            .expect("the accepted cohort has a front")
            .seal_admission_and_retire();
        let mut entries = entries.into_iter();
        let Some(crate::StagedEntry::Signal(monitor)) = entries.next() else {
            panic!("MONITOR precedes the message");
        };
        assert!(
            matches!(monitor.into_resident_signal(), crate::inbox::ResidentStagedSignal::Identity(Signal::Monitor { ref_id, by, .. }) if ref_id == reference && by == observer)
        );
        assert!(matches!(
            entries.next(),
            Some(crate::StagedEntry::ResidentMessage(_))
        ));
        assert!(entries.next().is_none());
    }

    #[test]
    fn refused_alias_final_admission_preserves_original_delivery() {
        let (mut table, observer, target) = table_with_observer_and_target();
        let alias = table.state.mint_ref();
        let recipe = crate::ResidentSignalPublicationRecipe::alias_message(
            alias,
            dreamvm_resources::SelectedMessageFrom::Process(observer),
            dreamvm_term::OwnedTermCohort::new(vec![OwnedTerm::portable_small(7).unwrap()])
                .unwrap(),
            crate::inbox::ResidentStagedSeqTrace::Reset,
            false,
        )
        .unwrap();
        let route = table
            .state
            .prepare_resident_delivery_route(&target)
            .unwrap()
            .unwrap();
        let delivery = route.prepare_signal_recipe(recipe).unwrap();
        let mut accepted = None;
        let delivery = commit_selected_resident_alias_delivery(
            &mut table,
            delivery,
            || None::<()>,
            &mut accepted,
        )
        .unwrap()
        .expect_err("the final source admission refuses before publication");
        assert!(accepted.is_none());
        assert!(!table.get(&target).unwrap().has_staged_arrival());
        assert!(matches!(
            commit_selected_resident_alias_delivery(
                &mut table,
                delivery,
                || Some(()),
                &mut accepted
            ),
            Ok(Ok(true))
        ));
        assert_eq!(accepted, Some(crate::InboxMessageDataMode::OnHeap));
        assert!(table.get(&target).unwrap().has_staged_arrival());
    }

    #[test]
    fn selected_alias_claim_lives_through_routed_append() {
        use dreamvm_resources::cross_sched::Channel;
        use std::sync::atomic::{AtomicU64, Ordering};

        struct Claim {
            ingress: Arc<crate::ArrivalIngress>,
            seen: Arc<AtomicU64>,
        }
        impl Drop for Claim {
            fn drop(&mut self) {
                self.seen.store(
                    self.ingress.test_accepted_frontier().unwrap_or(0),
                    Ordering::SeqCst,
                );
            }
        }

        let mut table = ProcessTable::new(Arc::new(AtomTable::default()));
        let (sender, _receiver) = Channel::<CrossSchedSignal>::new();
        table.install_cross_sched_outbox(0, vec![sender], Box::new(|_| 0));
        let directory = table.pid_directory_handle().enable_inbox_routes();
        table.install_inbox_directory(directory);
        let (sender, _receiver) = Channel::<crate::ArrivalWakeNotice>::new();
        table.install_arrival_cross_sched_outbox(vec![sender]);
        let spawn = |table: &mut ProcessTable| {
            let reserved = table.reserve_direct_process(SpawnOpts::default()).unwrap();
            let pid = reserved.pid().clone();
            reserved.publish(table);
            pid
        };
        let observer = spawn(&mut table);
        let target = spawn(&mut table);
        let route = table
            .state
            .prepare_resident_delivery_route(&target)
            .unwrap()
            .unwrap();
        let PreparedResidentDeliveryTarget::Routed(route) = &route.0 else {
            panic!("the test uses a routed ingress");
        };
        let ingress = Arc::clone(&route.producer);
        let seen = Arc::new(AtomicU64::new(0));
        let recipe = crate::ResidentSignalPublicationRecipe::alias_message(
            table.state.mint_ref(),
            dreamvm_resources::SelectedMessageFrom::Process(observer),
            dreamvm_term::OwnedTermCohort::new(vec![OwnedTerm::portable_small(7).unwrap()])
                .unwrap(),
            crate::inbox::ResidentStagedSeqTrace::Reset,
            false,
        )
        .unwrap();
        let delivery = table
            .state
            .prepare_resident_delivery_route(&target)
            .unwrap()
            .unwrap()
            .prepare_signal_recipe(recipe)
            .unwrap();
        let mut accepted = None;
        let claim = Claim {
            ingress,
            seen: Arc::clone(&seen),
        };
        assert!(matches!(
            commit_selected_resident_alias_delivery(
                &mut table,
                delivery,
                || Some(claim),
                &mut accepted
            ),
            Ok(Ok(true))
        ));
        assert_eq!(accepted, Some(crate::InboxMessageDataMode::OnHeap));
        assert_eq!(
            seen.load(Ordering::SeqCst),
            1,
            "the claim drops after the accepted append"
        );
    }

    fn retired_entry(signal: Signal) -> crate::StagedEntry {
        crate::inbox::PreparedResidentSignalBatch::try_identity(signal)
            .expect("the identity signal prepares")
            .into_uncommitted_entry()
            .expect("the prepared batch yields its entry")
    }

    #[test]
    fn retired_monitor_signal_is_answered_with_a_noproc_down() {
        let (mut table, observer, target) = table_with_observer_and_target();
        let entry = retired_entry(Signal::Monitor {
            ref_id: table.state.mint_ref(),
            by: observer.clone(),
            registered_name: None,
        });
        let (rest, result) = settle_retired_staged_relationships(&mut table, &target, vec![entry]);
        result.expect("the answer publishes without an incident");
        assert!(rest.is_empty(), "a monitor is fully settled");
        assert!(
            table.get(&observer).expect("observer").has_staged_arrival(),
            "the observer is owed a DOWN"
        );
    }

    #[test]
    fn retired_link_signal_is_answered_with_a_noproc_exit() {
        let (mut table, observer, target) = table_with_observer_and_target();
        let entry = retired_entry(Signal::Link {
            from: observer.clone(),
            trace_inheritance: None,
        });
        let (rest, result) = settle_retired_staged_relationships(&mut table, &target, vec![entry]);
        result.expect("the answer publishes without an incident");
        assert!(rest.is_empty(), "a link is fully settled");
        assert!(
            table.get(&observer).expect("observer").has_staged_arrival(),
            "the linker is owed an exit signal"
        );
    }

    #[test]
    fn retired_unlink_is_acknowledged_and_demonitor_needs_no_reply() {
        let (mut table, observer, target) = table_with_observer_and_target();
        let demonitor = retired_entry(Signal::Demonitor {
            ref_id: table.state.mint_ref(),
        });
        let (rest, result) =
            settle_retired_staged_relationships(&mut table, &target, vec![demonitor]);
        result.expect("a demonitor settles quietly");
        assert!(rest.is_empty());
        assert!(
            !table.get(&observer).expect("observer").has_staged_arrival(),
            "a demonitor owes nobody a reply"
        );

        let unlink = retired_entry(Signal::Unlink {
            from: observer.clone(),
            id: 7,
        });
        let (rest, result) = settle_retired_staged_relationships(&mut table, &target, vec![unlink]);
        result.expect("the acknowledgement publishes without an incident");
        assert!(rest.is_empty());
        assert!(
            table.get(&observer).expect("observer").has_staged_arrival(),
            "the unlinker is owed its acknowledgement"
        );
    }

    #[test]
    fn owner_local_liveness_rejection_publishes_the_nested_failure_reply() {
        let mut table = ProcessTable::new(Arc::new(AtomTable::default()));
        let requester = {
            let reserved = table
                .reserve_direct_process(SpawnOpts::default())
                .expect("the requester reserves one resident seat");
            let pid = reserved.pid().clone();
            assert_eq!(reserved.publish(&mut table), pid);
            pid
        };
        let target = {
            let reserved = table
                .reserve_direct_process(SpawnOpts::default())
                .expect("the target reserves one resident seat");
            let pid = reserved.pid().clone();
            assert_eq!(reserved.publish(&mut table), pid);
            pid
        };
        let routes = InboxDirectory::new(table.live_set_handle());
        assert!(routes.is_empty(), "the N=1 table publishes no shared route");
        assert_eq!(
            table.pid_directory.resolve_route(&target),
            Err(crate::PidMigrationError::RoutesDisabled),
            "the request is prepared through the routes-disabled owner-local lane"
        );

        let (ack, wait) = dreamvm_resources::ProcessLivenessAck::channel();
        let reply = table
            .state
            .prepare_resident_delivery_route(&requester)
            .expect("the owner-local requester route resolves")
            .expect("the requester remains live")
            .prepare_process_liveness_reply(ack)
            .expect("the failure reply prepares");
        let request = table
            .state
            .prepare_resident_delivery_route(&target)
            .expect("the owner-local target route resolves")
            .expect("the target remains live during preparation")
            .prepare_process_liveness_request(reply)
            .expect("the nested liveness request prepares");

        table
            .get_mut(&target)
            .expect("the target remains resident")
            .transition_to_exiting(ExitStatusReason { is_normal: true });
        assert!(
            !commit_prepared_resident_signal_delivery(&mut table, request)
                .expect("rejection retires the source without an incident"),
            "an exiting target refuses the owner-local request"
        );
        assert_eq!(
            wait.result(),
            None,
            "purpose-specific retirement stages the reply instead of dropping its fence"
        );
        assert!(
            !table
                .get(&target)
                .expect("the exiting target remains seated for the assertion")
                .has_staged_arrival(),
            "the rejected target retains no arrival holder"
        );
        assert!(
            table
                .get(&requester)
                .expect("the requester remains resident")
                .has_staged_arrival(),
            "the nested false reply reaches the requester's owner-local holder"
        );

        let owner = table
            .get_mut(&requester)
            .expect("the requester remains resident")
            .take_arrival_owner_claim()
            .expect("the requester owns the staged reply");
        let mut drain = ArrivalIngress::begin_guarded_resident_drain(owner);
        while let Some(front) = drain.claim_front() {
            let prepared = table
                .get_mut(&requester)
                .expect("the requester remains resident")
                .prepare_running_rootless_resident_inbox(front);
            let ResidentRootlessStagedFrontPreparation::Prepared(publication) = prepared else {
                panic!("the liveness failure reply is a rootless publication")
            };
            assert!(
                table
                    .get_mut(&requester)
                    .expect("the requester remains resident")
                    .publish_running_rootless_resident_inbox(publication)
                    .is_ok(),
                "the reserved failure reply publishes"
            );
        }
        let Some(Signal::ProcessLivenessReply { fence }) = table
            .get_mut(&requester)
            .expect("the requester remains resident")
            .inbox
            .next_signal(false)
        else {
            panic!("the requester observes the exact nested failure reply")
        };
        fence.complete();
        assert_eq!(wait.result(), Some(false));
        assert!(
            routes.is_empty(),
            "owner-local retirement installs no route"
        );
        assert_eq!(
            table.pid_directory.resolve_route(&requester),
            Err(crate::PidMigrationError::RoutesDisabled),
            "owner-local retirement installs no shared ingress route"
        );
    }

    #[test]
    fn routes_disabled_owner_exit_publishes_one_monitor_down_without_retry() {
        let mut table = ProcessTable::new(Arc::new(AtomTable::default()));
        let observer = {
            let reserved = table
                .reserve_direct_process(SpawnOpts::default())
                .expect("the observer reserves one resident seat");
            let pid = reserved.pid().clone();
            assert_eq!(reserved.publish(&mut table), pid);
            pid
        };
        let target = {
            let reserved = table
                .reserve_direct_process(SpawnOpts::default())
                .expect("the target reserves one resident seat");
            let pid = reserved.pid().clone();
            assert_eq!(reserved.publish(&mut table), pid);
            pid
        };
        let monitor = table
            .identity_domain()
            .mint_ref([73, 0, 0])
            .expect("the monitor reference is local");
        table
            .monitor(&observer, &target, monitor)
            .expect("the observer records one monitor");
        assert_eq!(
            table.pid_directory.resolve_route(&observer),
            Err(crate::PidMigrationError::RoutesDisabled),
            "the monitor DOWN has no routed ingress at one scheduler"
        );

        let generation = table
            .pid_directory
            .directory_generation(&target)
            .expect("the target retains one live directory generation");
        let mut exit_traces = Vec::new();
        let mut replacement = None;
        let mut prepared = None;
        assert!(
            prepare_selected_owner_exit(
                &mut table,
                &target,
                &ExitReason::Normal,
                generation,
                SelectedOwnerExitSupplementalRoles::default(),
                &mut None,
                &mut exit_traces,
                &mut replacement,
                None,
                |_, _| -> Result<SelectedOwnerExitDetachedTerms, core::convert::Infallible> {
                    unreachable!("a scalar untraced owner exit has no detach roles")
                },
                |exit| prepared = Some(exit),
            )
            .expect("the routes-disabled owner exit prepares once"),
            "the exact resident remains present"
        );
        let mut prepared = prepared.expect("preparation hands off one terminal");
        commit_prepared_selected_owner_exit_lifecycle(&mut table, &mut prepared)
            .expect("the lifecycle commit completes");
        let (retirement, publication) = commit_selected_owner_exit(&mut table, prepared);
        publication.expect("the owner-local DOWN publishes without retry");
        table.complete_resident_retirement(retirement);

        assert!(
            !table.contains(&target),
            "one committed owner exit retires the target exactly once"
        );
        let observer = table
            .get_mut(&observer)
            .expect("the observer remains resident");
        let claim = observer
            .take_arrival_owner_claim()
            .expect("the monitor DOWN owns one local arrival claim");
        assert_eq!(claim.pending_signal_len(), 1);
        assert_eq!(claim.pending_message_len(), 0);
        let staged = ArrivalIngress::begin_guarded_resident_drain(claim).seal_and_take_staged();
        assert_eq!(staged.len(), 1, "the prepared owner exit cannot replay");
        let Some(crate::StagedEntry::Signal(signal)) = staged.into_iter().next() else {
            panic!("the sole owner-local carrier remains one monitor signal")
        };
        assert!(matches!(
            signal.into_resident_signal(),
            crate::inbox::ResidentStagedSignal::Recipe(_)
        ));
    }

    #[test]
    fn selected_owner_exit_retires_only_its_process_aliases() {
        for abnormal in [false, true] {
            let mut table = ProcessTable::new(Arc::new(AtomTable::default()));
            let spawn = |table: &mut ProcessTable| {
                let reserved = table
                    .reserve_direct_process(SpawnOpts::default())
                    .expect("the process reserves one resident seat");
                let pid = reserved.pid().clone();
                assert_eq!(reserved.publish(table), pid);
                pid
            };
            let owner = spawn(&mut table);
            let unrelated_owner = spawn(&mut table);
            let domain = table.identity_domain().clone();
            let owned_alias = domain.mint_ref([601, 0, 0]).unwrap();
            let pending_alias = domain.mint_ref([602, 0, 0]).unwrap();
            let unrelated_alias = domain.mint_ref([603, 0, 0]).unwrap();
            let channel_alias = domain.mint_ref([604, 0, 0]).unwrap();

            assert!(table.state.insert_alias(owned_alias.clone(), owner.clone()));
            let stale = crate::reserve_selected_process_alias(
                &table.state.alias_table,
                pending_alias.clone(),
                owner.clone(),
            )
            .expect("one unpublished process alias reserves");
            assert!(
                table
                    .state
                    .insert_alias(unrelated_alias.clone(), unrelated_owner.clone())
            );
            assert!(table.state.insert_channel_alias(
                channel_alias.clone(),
                crate::alias_registry::CompletionSender::new_owned(drop),
            ));

            let generation = table
                .pid_directory
                .directory_generation(&owner)
                .expect("the exiting owner retains its live generation");
            let reason = if abnormal {
                ExitReason::Abnormal(crate::signal_queue::ResidentSignalRoot::unpublished(
                    dreamvm_term::execution_word_proof()
                        .small(73)
                        .expect("one portable abnormal reason"),
                ))
            } else {
                ExitReason::Normal
            };
            let mut trace_lifecycle = None;
            let mut exit_traces = Vec::new();
            let mut replacement = None;
            let mut prepared = None;
            assert!(
                prepare_selected_owner_exit(
                    &mut table,
                    &owner,
                    &reason,
                    generation,
                    SelectedOwnerExitSupplementalRoles::default(),
                    &mut trace_lifecycle,
                    &mut exit_traces,
                    &mut replacement,
                    None,
                    |_, request| {
                        let (_, destination_arities, system_task_roots) = request.into_parts();
                        assert!(system_task_roots.is_empty());
                        let fanout = if destination_arities.is_empty() {
                            None
                        } else {
                            Some(
                                dreamvm_gc::fanout_replacement_owner_exit_reason(
                                    OwnedTerm::portable_small(73)
                                        .expect("portable abnormal reason"),
                                    &destination_arities,
                                )
                                .expect("one portable owner-exit reason fans out"),
                            )
                        };
                        Ok::<_, std::convert::Infallible>(SelectedOwnerExitDetachedTerms::new(
                            fanout, None,
                        ))
                    },
                    |owner_exit| prepared = Some(owner_exit),
                )
                .expect("the selected owner exit prepares")
            );
            let mut prepared = prepared.expect("preparation retains the selected close");
            commit_prepared_selected_owner_exit_lifecycle(&mut table, &mut prepared)
                .expect("the selected lifecycle commits");
            let (retirement, publication) = commit_selected_owner_exit(&mut table, prepared);
            publication.expect("the selected exit publication completes");
            table.complete_resident_retirement(retirement);

            assert!(!table.contains(&owner));
            assert_eq!(table.state.resolve_alias(&owned_alias), None);
            assert_eq!(table.state.resolve_alias(&pending_alias), None);
            assert!(!stale.commit(), "owner exit invalidates the reserved alias");
            assert_eq!(
                table.state.resolve_alias(&unrelated_alias),
                Some(unrelated_owner.clone()),
                "one owner's exit preserves another process's alias",
            );
            assert!(table.state.has_channel_alias(&channel_alias));
            assert!(table.contains(&unrelated_owner));
            assert!(table.state.take_channel_alias(&channel_alias).is_some());
        }
    }

    #[test]
    fn owner_exit_publishes_a_demonitor_to_each_local_monitor_target() {
        let mut table = ProcessTable::new(Arc::new(AtomTable::default()));
        let spawn = |table: &mut ProcessTable| {
            let reserved = table
                .reserve_direct_process(SpawnOpts::default())
                .expect("the process reserves one resident seat");
            let pid = reserved.pid().clone();
            assert_eq!(reserved.publish(table), pid);
            pid
        };
        let watcher = spawn(&mut table);
        let target = spawn(&mut table);
        let monitor = table
            .identity_domain()
            .mint_ref([75, 0, 0])
            .expect("the monitor reference is local");
        table
            .monitor(&watcher, &target, monitor.clone())
            .expect("the watcher records one monitor");

        let generation = table
            .pid_directory
            .directory_generation(&watcher)
            .expect("the watcher retains one live directory generation");
        let mut exit_traces = Vec::new();
        let mut replacement = None;
        let mut prepared = None;
        assert!(
            prepare_selected_owner_exit(
                &mut table,
                &watcher,
                &ExitReason::Normal,
                generation,
                SelectedOwnerExitSupplementalRoles::default(),
                &mut None,
                &mut exit_traces,
                &mut replacement,
                None,
                |_, _| -> Result<SelectedOwnerExitDetachedTerms, core::convert::Infallible> {
                    unreachable!("a scalar untraced owner exit has no detach roles")
                },
                |exit| prepared = Some(exit),
            )
            .expect("the watcher exit prepares"),
            "the exact resident remains present"
        );
        let mut prepared = prepared.expect("preparation hands off one terminal");
        commit_prepared_selected_owner_exit_lifecycle(&mut table, &mut prepared)
            .expect("the lifecycle commit completes");
        let (retirement, publication) = commit_selected_owner_exit(&mut table, prepared);
        publication.expect("the demonitor publishes");
        table.complete_resident_retirement(retirement);

        // A target homed on another scheduler is unreachable by a direct write,
        // so the retirement must travel as a signal the target folds itself.
        let claim = table
            .get_mut(&target)
            .expect("the target remains resident")
            .take_arrival_owner_claim()
            .expect("the target receives the demonitor as an arrival");
        let staged = ArrivalIngress::begin_guarded_resident_drain(claim).seal_and_take_staged();
        let Some(crate::StagedEntry::Signal(signal)) = staged.into_iter().next() else {
            panic!("the sole arrival is the demonitor signal")
        };
        assert!(matches!(
            signal.into_resident_signal(),
            crate::inbox::ResidentStagedSignal::Identity(Signal::Demonitor { ref_id })
                if ref_id == monitor
        ));
    }

    #[test]
    fn owner_exit_answers_a_queued_group_leader_request() {
        let mut table = ProcessTable::new(Arc::new(AtomTable::default()));
        let spawn = |table: &mut ProcessTable| {
            let reserved = table
                .reserve_direct_process(SpawnOpts::default())
                .expect("the process reserves one resident seat");
            let pid = reserved.pid().clone();
            assert_eq!(reserved.publish(table), pid);
            pid
        };
        let caller = spawn(&mut table);
        let target = spawn(&mut table);
        let reference = table
            .identity_domain()
            .mint_ref([74, 0, 0])
            .expect("the request reference is local");
        let reply = table
            .state
            .prepare_resident_delivery_route(&caller)
            .expect("the caller route resolves")
            .expect("the caller remains live")
            .prepare_process_flag_reply(reference)
            .expect("the caller reply prepares");
        table
            .get_mut(&target)
            .expect("the target is resident")
            .inbox
            .push_signal(Signal::GroupLeaderRequest {
                new_leader: caller.clone(),
                reply,
            });

        let generation = table
            .pid_directory
            .directory_generation(&target)
            .expect("the target retains one live directory generation");
        let mut exit_traces = Vec::new();
        let mut replacement = None;
        let mut prepared = None;
        assert!(
            prepare_selected_owner_exit(
                &mut table,
                &target,
                &ExitReason::Normal,
                generation,
                SelectedOwnerExitSupplementalRoles::default(),
                &mut None,
                &mut exit_traces,
                &mut replacement,
                None,
                |_, _| -> Result<SelectedOwnerExitDetachedTerms, core::convert::Infallible> {
                    unreachable!("a scalar untraced owner exit has no detach roles")
                },
                |exit| prepared = Some(exit),
            )
            .expect("the owner exit prepares with a queued group-leader request"),
            "the exact resident remains present"
        );
        let mut prepared = prepared.expect("preparation hands off one terminal");
        commit_prepared_selected_owner_exit_lifecycle(&mut table, &mut prepared)
            .expect("the lifecycle commit completes");
        let (retirement, publication) = commit_selected_owner_exit(&mut table, prepared);
        publication.expect("the retired request's reply publishes");
        table.complete_resident_retirement(retirement);

        assert!(
            table
                .get(&caller)
                .expect("the caller remains resident")
                .has_staged_arrival(),
            "the exiting target answers the group_leader/2 caller instead of dropping its reply"
        );
    }

    #[test]
    fn selected_resident_close_retries_before_directory_retirement() {
        let mut state = process_state();
        let directory = state.pid_directory_handle();
        let mut reservation = directory
            .reserve_fresh()
            .expect("the fixture reserves one private process identity");
        let pid = reservation.pid().clone();
        let generation = reservation
            .prepare_publication(None, PublicationPhase::Active)
            .expect("the fixture prepares one active directory generation");
        assert!(reservation.try_publish());
        let mut generation_claim = Some(
            reservation
                .take_published_generation_claim()
                .expect("fixture publication mints one resident claim"),
        );

        for refusal in ["first refusal", "second refusal"] {
            let result = state.prepare_selected_resident_close(
                &pid,
                false,
                &mut None,
                |_, _| -> Result<((), Vec<SelectedClosedCaller>), &'static str> { Err(refusal) },
                || {
                    generation_claim
                        .take()
                        .expect("a refusal cannot consume the claim")
                },
            );
            let Err(observed) = result else {
                panic!("the injected preparation must refuse");
            };
            assert_eq!(observed, refusal);
            assert_eq!(
                directory.directory_generation(&pid),
                Some(generation),
                "a preparation refusal conserves the same live generation"
            );
        }

        let (mut close, marker) = state
            .prepare_selected_resident_close(
                &pid,
                false,
                &mut None,
                |_, _| -> Result<_, ()> { Ok((37_u8, Vec::<SelectedClosedCaller>::new())) },
                || {
                    generation_claim
                        .take()
                        .expect("the successful close takes the claim")
                },
            )
            .expect("the admitted retry prepares the exact close");
        assert_eq!(marker, 37);
        let claim = close.take_directory_claim();
        assert!(claim.matches(&directory, &pid, generation));
        assert!(claim.finish(), "the exact generation retires once");
        assert_eq!(directory.directory_generation(&pid), None);
    }

    #[test]
    fn selected_busy_dist_suspend_holds_a_ready_fiber_trap() {
        let mut table = ProcessTable::new(Arc::new(AtomTable::default()));
        let (controls, _control_rx) =
            dreamvm_resources::cross_sched::Channel::<CrossSchedSignal>::new();
        table.install_cross_sched_outbox(0, vec![controls], Box::new(|_| 0));
        let directory = table.pid_directory_handle().enable_inbox_routes();
        table.install_inbox_directory(directory);
        let sender = {
            let reserved = table
                .reserve_direct_process(SpawnOpts::default())
                .expect("the fiber sender reserves a real resident seat");
            let pid = reserved.pid().clone();
            assert_eq!(reserved.publish(&mut table), pid);
            pid
        };
        let port = table
            .identity_domain()
            .mint_port(77)
            .expect("the busy distribution port is local");
        {
            let process = table.get_mut(&sender).expect("the sender is resident");
            process.flags.is_fiber = true;
            process.status = ProcessStatus::TrapWaiting;
            process.pending_trap = Some(Box::pin(std::future::pending()));
            process.set_fiber_park(crate::FiberPark::Deliver(crate::FiberDeliver::EffectDone));
        }
        table.publish_pending_trap(&sender);

        crate::ResidentOwner::settle_selected_dist_port_suspend(&mut table, &sender, &port)
            .expect("the selected busy-port hold reserves before publication");

        let process = table
            .get(&sender)
            .expect("the parked sender remains resident");
        assert!(process.has_suspend_hold());
        assert!(
            process
                .rare_opt()
                .expect("the parked sender retains its hold set")
                .dist_busy_ports
                .contains(&port)
        );
        assert!(
            process.pending_trap.is_some(),
            "parking retains the exact future"
        );
        assert!(matches!(
            process.fiber_park(),
            Some(crate::FiberPark::Deliver(crate::FiberDeliver::EffectDone))
        ));
        assert_eq!(
            process.status,
            ProcessStatus::Suspended,
            "a ready fiber send continuation must be suspended until its peer resumes it"
        );
        assert_eq!(
            table.pids_with_pending_traps(),
            vec![sender.clone()],
            "the busy hold must preserve the retained trap notification"
        );

        let second_port = table
            .identity_domain()
            .mint_port(78)
            .expect("another busy distribution port is local");
        crate::ResidentOwner::settle_selected_dist_port_suspend(&mut table, &sender, &second_port)
            .expect("the sender retains another independent busy-port hold");
        crate::ResidentOwner::settle_selected_dist_port_resume_sender(&mut table, &sender, &port)
            .expect("the first port releases its exact hold");
        let process = table.get(&sender).expect("the sender remains resident");
        assert!(process.has_suspend_hold());
        assert_eq!(process.status, ProcessStatus::Suspended);

        crate::ResidentOwner::settle_selected_dist_port_resume_sender(
            &mut table,
            &sender,
            &second_port,
        )
        .expect("the final port releases its exact hold");
        let process = table
            .get(&sender)
            .expect("the resumed sender remains resident");
        assert!(!process.has_suspend_hold());
        assert_eq!(
            process.status,
            ProcessStatus::TrapWaiting,
            "the retained fiber resumes through its trap, never the synthetic bytecode tail"
        );
        assert!(process.pending_trap.is_some());
        assert!(matches!(
            process.fiber_park(),
            Some(crate::FiberPark::Deliver(crate::FiberDeliver::EffectDone))
        ));
        assert_eq!(
            table.pids_with_pending_traps(),
            vec![sender.clone()],
            "the final release republishes the exact retained continuation once"
        );
        crate::ResidentOwner::settle_selected_dist_port_resume_sender(
            &mut table,
            &sender,
            &second_port,
        )
        .expect("an already-consumed resume is harmless");
        assert!(
            table.pids_with_pending_traps().is_empty(),
            "a duplicate release must not republish the ready acknowledgement"
        );
    }

    #[test]
    fn selected_busy_dist_reverse_index_prepares_then_retires_exact_senders() {
        let mut state = process_state();
        let domain = state.identity_domain().clone();
        let port = domain
            .mint_port(77)
            .expect("the selected busy-dist port is local");
        let first = domain
            .mint_pid(7, 0)
            .expect("the first selected sender is local");
        let second = domain
            .mint_pid(8, 0)
            .expect("the second selected sender is local");

        state
            .try_reserve_selected_dist_port_park(&port)
            .expect("the first reverse-index seat is prepared");
        assert!(
            state
                .try_snapshot_selected_dist_port_parked(&port)
                .expect("an empty prepared set is observable without allocation")
                .is_empty(),
            "storage preparation alone cannot publish a parked sender"
        );
        state.commit_selected_dist_port_park(first.clone(), &port);
        state
            .try_reserve_selected_dist_port_park(&port)
            .expect("the existing port set reserves another sender");
        state.commit_selected_dist_port_park(second.clone(), &port);

        let parked = state
            .try_snapshot_selected_dist_port_parked(&port)
            .expect("the exact sender cohort is retained before resume");
        assert_eq!(parked.len(), 2);
        assert!(parked.contains(&first));
        assert!(parked.contains(&second));

        state.commit_selected_dist_port_resume(&first, &port);
        assert_eq!(
            state
                .try_snapshot_selected_dist_port_parked(&port)
                .expect("one sender remains")
                .as_slice(),
            std::slice::from_ref(&second)
        );
        state.commit_selected_dist_port_resume(&second, &port);
        assert!(
            state
                .try_snapshot_selected_dist_port_parked(&port)
                .expect("the retired port is an empty cohort")
                .is_empty()
        );
    }

    fn selected_spawn_request(
        target_node: NodeName,
        from: Pid,
        request_ref: DreamRef,
        marker: &'static str,
    ) -> PendingDistSpawnRequest {
        PendingDistSpawnRequest {
            target_node,
            connection_epoch: None,
            from: from.clone(),
            group_leader: from,
            module: Atom::known("erlang"),
            function: Atom::known("apply"),
            arity: 0,
            args: dreamvm_term::OwnedTerm::portable_atom(Atom::known(marker)),
            request_ref,
            options: dreamvm_term::OwnedTerm::portable_atom(Atom::known("options")),
            trace_token: None,
        }
    }

    /// Which category a claimed signal belongs to, for order assertions.
    fn kind(
        signal: &crate::DistSignal<PendingOwnedDistSend, PendingDistSpawnLink>,
    ) -> &'static str {
        use crate::DistSignal as Signal;
        match signal {
            Signal::Link(_) => "link",
            Signal::Unlink(_) => "unlink",
            Signal::Monitor(_) => "monitor",
            Signal::Demonitor(_) => "demonitor",
            Signal::SpawnRequest(_) => "spawn_request",
            Signal::LinkExit(_) => "link_exit",
            Signal::RelationshipNoproc(_) => "noproc",
            _ => "other",
        }
    }

    fn drained_kinds(state: &mut ProcessState) -> Vec<&'static str> {
        let mut claim = state.take_dist_outbox();
        let mut kinds = Vec::new();
        while let Some(signal) = claim.next_signal() {
            kinds.push(kind(&signal));
        }
        kinds
    }

    struct OutboxFixture {
        state: ProcessState,
        local: Pid,
        remote: Pid,
        peer: NodeName,
    }

    impl OutboxFixture {
        fn new() -> Self {
            let state = process_state();
            let local = state.identity_domain().mint_pid(5, 0).unwrap();
            Self {
                state,
                local,
                remote: Pid::external(ErlPid::new(Atom::known("peer@host"), 41, 0, 1)),
                peer: NodeName::parse("peer@host").unwrap(),
            }
        }

        fn link(&mut self) {
            self.state.queue_dist_link(PendingDistLink {
                target_node: self.peer.clone(),
                local: self.local.clone(),
                remote: self.remote.clone(),
            });
        }

        fn unlink(&mut self) {
            self.state.queue_dist_unlink(PendingDistUnlink {
                target_node: self.peer.clone(),
                id: 7,
                local: self.local.clone(),
                remote: self.remote.clone(),
            });
        }

        fn monitor(&mut self) {
            let ref_ = self.state.mint_ref();
            self.state.queue_dist_monitor(PendingDistMonitor {
                connection_epoch: None,
                watcher: self.local.clone(),
                target: DistMonitorTarget::Pid(self.remote.clone()),
                ref_,
            });
        }

        fn demonitor(&mut self, watcher: &Pid) {
            let ref_ = self.state.mint_ref();
            self.state.queue_dist_demonitor(PendingDistDemonitor {
                watcher: watcher.clone(),
                target: DistMonitorTarget::Pid(self.remote.clone()),
                ref_,
            });
        }

        fn spawn_request(&mut self, marker: &'static str) -> DreamRef {
            let request_ref = self.state.mint_ref();
            self.state.queue_dist_spawn_request(selected_spawn_request(
                self.peer.clone(),
                self.local.clone(),
                request_ref.clone(),
                marker,
            ));
            request_ref
        }
    }

    #[test]
    fn outbox_claim_merges_categories_in_commit_order() {
        let mut outbox = OutboxFixture::new();
        outbox.unlink();
        outbox.link();
        outbox.spawn_request("first");
        outbox.monitor();
        let local = outbox.local.clone();
        outbox.demonitor(&local);
        outbox.link();
        outbox.unlink();

        assert_eq!(
            drained_kinds(&mut outbox.state),
            [
                "unlink",
                "link",
                "spawn_request",
                "monitor",
                "demonitor",
                "link",
                "unlink"
            ],
            "the claim replays the order the processes committed, not category order"
        );
    }

    #[test]
    fn outbox_claim_stamps_strictly_increase_across_one_merge() {
        let mut outbox = OutboxFixture::new();
        outbox.monitor();
        outbox.link();
        outbox.monitor();
        outbox.unlink();

        let mut claim = outbox.state.take_dist_outbox();
        let mut previous = None;
        while !claim.is_empty() {
            let bit = claim.earliest().expect("a non-empty claim has a head");
            let seq = claim.peek_seq(bit).expect("the earliest head is peekable");
            assert!(previous.is_none_or(|before| before < seq));
            previous = Some(seq);
            claim.next_signal().expect("the earliest head pops");
        }
    }

    #[test]
    fn single_category_claim_pops_without_comparing_stamps() {
        let mut outbox = OutboxFixture::new();
        outbox.link();
        outbox.link();

        let claim = outbox.state.take_dist_outbox();
        assert_eq!(claim.mask.count_ones(), 1);
        assert_eq!(
            drained_kinds_of(claim),
            ["link", "link"],
            "a lone category drains in its own FIFO order"
        );
    }

    fn drained_kinds_of(
        mut claim: DistOutboxClaim<PendingOwnedDistSend, PendingDistSpawnLink>,
    ) -> Vec<&'static str> {
        let mut kinds = Vec::new();
        while let Some(signal) = claim.next_signal() {
            kinds.push(kind(&signal));
        }
        kinds
    }

    #[test]
    fn owner_exit_batches_stamp_at_commit_in_noproc_link_exit_demonitor_order() {
        let mut outbox = OutboxFixture::new();
        let dying = outbox.local.clone();
        let prepared_noproc = outbox
            .state
            .prepare_dist_relationship_noproc(PendingDistRelationshipNoproc::Link {
                local: dying.clone(),
                remote: outbox.remote.clone(),
            })
            .expect("one noproc response reserves its batch");
        let mut link_exit_batch = PreparedOwnedBatch::try_with_capacity(1).unwrap();
        link_exit_batch.push_prepared(Stamped::unstamped(PendingDistLinkExit {
            pid: dying.clone(),
            reason: dreamvm_term::OwnedTerm::portable_atom(Atom::known("boom")),
            trace_token: None,
        }));
        let mut demonitor_batch = PreparedOwnedBatch::try_with_capacity(1).unwrap();
        demonitor_batch.push_prepared(Stamped::unstamped(PendingDistDemonitor {
            watcher: dying.clone(),
            target: DistMonitorTarget::Pid(outbox.remote.clone()),
            ref_: outbox.state.mint_ref(),
        }));

        // A single-entry commit between prepare and batch commit must stamp
        // earlier than the batches, because stamps belong to the commit.
        outbox.link();
        outbox
            .state
            .commit_selected_owner_exit_dist_relationship_noprocs(prepared_noproc.0);
        outbox
            .state
            .commit_selected_owner_exit_dist_link_exits(link_exit_batch);
        outbox
            .state
            .commit_selected_owner_exit_dist_demonitors(demonitor_batch);

        assert_eq!(
            drained_kinds(&mut outbox.state),
            ["link", "noproc", "link_exit", "demonitor"]
        );
    }

    #[test]
    fn spawn_abandon_refusal_preserves_all_sources_and_fifo() {
        let mut table = ProcessTable::new(Arc::new(AtomTable::default()));
        let reserved = table
            .reserve_direct_process(crate::SpawnOpts::default())
            .unwrap();
        let requester = reserved.pid().clone();
        reserved.publish(&mut table);
        let wanted = table.state.mint_ref();
        let survivor = table.state.mint_ref();
        let peer = NodeName::parse("peer@host").unwrap();
        assert!(table.record_dist_spawn_reply_state(
            &requester,
            wanted.clone(),
            DistSpawnReplyState {
                peer_node: peer.clone(),
                connection_epoch: None,
                reply_tag: OwnedTerm::portable_atom(Atom::known("spawn_reply")),
                no_smsg: false,
                no_emsg: false,
                link: false,
                monitor: false,
                monitor_tag: None,
            },
        ));
        for (reference, marker) in [
            (&wanted, "first"),
            (&survivor, "survivor"),
            (&wanted, "second"),
        ] {
            table.state.queue_dist_spawn_request(selected_spawn_request(
                peer.clone(),
                requester.clone(),
                reference.clone(),
                marker,
            ));
        }
        let key = table.packed_local_pid_key(&requester).unwrap();
        REJECT_NEXT_DIST_SPAWN_ABANDON.with(|reject| reject.set(true));
        assert!(
            table
                .state
                .prepare_dist_spawn_abandon_retirement(&requester, &wanted)
                .is_err()
        );
        assert!(table.has_dist_spawn_reply_state(&requester, &wanted));
        assert_eq!(
            table
                .state
                .pending_dist_spawn_requests
                .iter()
                .map(|entry| &entry.request_ref)
                .collect::<Vec<_>>(),
            vec![&wanted, &survivor, &wanted]
        );
        let mut retirement = table
            .state
            .prepare_dist_spawn_abandon_retirement(&requester, &wanted)
            .unwrap();
        let process = table.processes.get_mut_by_key(key).unwrap();
        let accepted = table
            .state
            .commit_selected_dist_spawn_abandon(process, &wanted, &mut retirement)
            .unwrap();
        assert!(accepted);
        assert!(!table.has_dist_spawn_reply_state(&requester, &wanted));
        assert_eq!(
            table
                .state
                .pending_dist_spawn_requests
                .iter()
                .map(|entry| &entry.request_ref)
                .collect::<Vec<_>>(),
            vec![&survivor]
        );
        let sources = retirement.0.first().unwrap();
        assert_eq!(sources.requests.len(), 2);
        assert_eq!(
            sources.requests[0].args.as_portable_atom(),
            Some(&Atom::known("first"))
        );
        assert_eq!(
            sources.requests[1].args.as_portable_atom(),
            Some(&Atom::known("second"))
        );
        assert_eq!(
            table.state.pending_dist_spawn_requests[0]
                .args
                .as_portable_atom(),
            Some(&Atom::known("survivor"))
        );
        assert!(
            sources
                .requests
                .iter()
                .all(|entry| entry.request_ref == wanted)
        );
        retirement.retire().unwrap();
    }

    #[test]
    fn sent_link_request_moves_from_reply_owner_to_late_cleanup() {
        let mut table =
            crate::ProcessTable::new(Arc::new(dreamvm_atom_table::AtomTable::default()));
        let reserved = table
            .reserve_direct_process(crate::SpawnOpts::default())
            .expect("requester reserves a resident seat");
        let requester = reserved.pid().clone();
        reserved.publish(&mut table);
        let request_ref = table
            .identity_domain()
            .mint_ref([19, 0, 0])
            .expect("request reference is local");
        let unknown_ref = table
            .identity_domain()
            .mint_ref([20, 0, 0])
            .expect("unknown reference is local");
        let peer_node = erly_symbols::NodeName::parse("peer@host").expect("peer name");
        // A sent request retains the exact original physical connection epoch.
        let connection = table
            .identity_domain()
            .prepare_node_entry(peer_node.as_atom().clone())
            .expect("peer node entry")
            .commit_pending()
            .publish_connection(1, dreamvm_term::VmNodeVisibility::Visible)
            .expect("peer connection");
        assert!(table.record_dist_spawn_reply_state(
            &requester,
            request_ref.clone(),
            crate::DistSpawnReplyState {
                peer_node,
                connection_epoch: Some(connection.epoch()),
                reply_tag: dreamvm_term::OwnedTerm::portable_atom(erly_symbols::Atom::known(
                    "spawn_reply",
                )),
                no_smsg: false,
                no_emsg: false,
                link: true,
                monitor: false,
                monitor_tag: None,
            },
        ));

        let key = table.packed_local_pid_key(&requester).unwrap();
        for (reference, expected) in [
            (&unknown_ref, false),
            (&request_ref, true),
            (&request_ref, false),
        ] {
            let mut retirement = table
                .state
                .prepare_dist_spawn_abandon_retirement(&requester, reference)
                .unwrap();
            let process = table.processes.get_mut_by_key(key).unwrap();
            let result = table
                .state
                .commit_selected_dist_spawn_abandon(process, reference, &mut retirement)
                .unwrap();
            assert_eq!(result, expected);
            retirement.retire().unwrap();
        }
        assert!(!table.has_dist_spawn_reply_state(&requester, &request_ref));
        assert!(table.has_dist_spawn_cleanup(&requester, &request_ref));
    }

    #[test]
    fn withdrawals_keep_the_remaining_stamps_and_their_order() {
        let mut outbox = OutboxFixture::new();
        let watcher = outbox.local.clone();
        let other = outbox.state.identity_domain().mint_pid(6, 0).unwrap();
        outbox.spawn_request("first");
        outbox.demonitor(&watcher);
        let doomed = outbox.spawn_request("second");
        outbox.link();
        outbox.demonitor(&other);
        outbox.spawn_request("third");

        let mut retirement = outbox
            .state
            .prepare_dist_spawn_abandon_retirement(&watcher, &doomed)
            .unwrap();
        assert!(outbox.state.withdraw_dist_spawn_abandon_requests(
            &watcher,
            &doomed,
            &mut retirement,
        ));
        retirement.retire().unwrap();
        outbox
            .state
            .discard_pending_dist_demonitors_for(Some(&watcher));

        assert_eq!(
            drained_kinds(&mut outbox.state),
            ["spawn_request", "link", "demonitor", "spawn_request"],
            "withdrawing one record leaves the others where they were committed"
        );
    }

    #[test]
    fn selected_spawn_reply_admission_publishes_one_fifo_entry() {
        let mut state = process_state();
        let domain = state.identity_domain().clone();
        let child = domain
            .mint_pid(17, 0)
            .expect("the spawned child identity is valid");
        let request_ref = domain
            .mint_ref([17, 0, 0])
            .expect("the spawn request reference is valid");
        let requester = Pid::external(ErlPid::new(Atom::known("peer@host"), 19, 0, 1));
        let peer = NodeName::parse("peer@host").expect("the peer node is valid");
        let reply = PendingDistSpawnReply {
            peer_node: peer.clone(),
            to: requester.clone(),
            request_id: request_ref.clone(),
            result: Some(child.clone()),
            error_reason: Atom::known("undefined"),
            link_setup: true,
            monitor_setup: true,
            trace_token: None,
        };

        let prepared = state
            .prepare_selected_dist_spawn_reply()
            .expect("one private reply seat is admitted")
            .fill(reply);
        assert!(
            claimed(state.take_dist_outbox().spawn_replies).is_empty(),
            "preparation alone cannot publish the reply"
        );

        state.commit_selected_dist_spawn_reply(prepared);
        let mut claimed = claimed(state.take_dist_outbox().spawn_replies).into_iter();
        let published = claimed.next().expect("the committed reply is visible");
        assert_eq!(published.peer_node, peer);
        assert_eq!(published.to, requester);
        assert_eq!(published.request_id, request_ref);
        assert_eq!(published.result, Some(child));
        assert!(published.link_setup);
        assert!(published.monitor_setup);
        assert!(claimed.next().is_none(), "one seat publishes one reply");
    }

    #[test]
    fn selected_nodedown_claims_exact_spawn_sources_once() {
        let mut state = process_state();
        let domain = state.identity_domain().clone();
        let requester = domain
            .mint_pid(17, 0)
            .expect("the local spawn requester is valid");
        let first_ref = domain
            .mint_ref([17, 0, 0])
            .expect("the first local spawn reference is valid");
        let second_ref = domain
            .mint_ref([18, 0, 0])
            .expect("the second local spawn reference is valid");
        let peer = NodeName::parse("peer@host").expect("the disconnected peer is valid");
        let survivor = NodeName::parse("survivor@host").expect("the connected peer is valid");

        state.queue_dist_spawn_request(selected_spawn_request(
            peer.clone(),
            requester.clone(),
            first_ref.clone(),
            "first_args",
        ));
        state.queue_dist_spawn_request(selected_spawn_request(
            peer.clone(),
            requester.clone(),
            second_ref.clone(),
            "second_args",
        ));
        let claimed = state
            .take_selected_pending_dist_spawn_request(&requester, &first_ref)
            .expect("the exact queued request remains withdrawable");
        assert_eq!(
            claimed.args.as_portable_atom(),
            Some(&Atom::known("first_args"))
        );
        assert!(
            state
                .take_selected_pending_dist_spawn_request(&requester, &first_ref)
                .is_none(),
            "one request source can only leave the queue once"
        );
        assert_eq!(state.pending_dist_spawn_requests.len(), 1);
        assert_eq!(state.pending_dist_spawn_requests[0].request_ref, second_ref);

        let mut connections = Vec::new();
        for (id, node, reason) in [
            (19, peer.clone(), "first_reason"),
            (20, peer.clone(), "second_reason"),
            (21, survivor.clone(), "survivor_reason"),
        ] {
            let cleanup_ref = domain
                .mint_ref([id, 0, 0])
                .expect("the cleanup reference is valid");
            let connection = domain
                .prepare_node_entry(node.as_atom().clone())
                .expect("node entry")
                .commit_pending()
                .publish_connection(1, dreamvm_term::VmNodeVisibility::Visible)
                .expect("connection");
            let epoch = connection.epoch();
            connections.push(connection);
            assert!(state.record_dist_spawn_cleanup(
                requester.clone(),
                cleanup_ref,
                DistSpawnCleanupState {
                    peer_node: node,
                    connection_epoch: Some(epoch),
                    link: true,
                    monitor: true,
                    abandoned: false,
                    exit_reason: Some(dreamvm_term::OwnedTerm::portable_atom(Atom::known(reason))),
                },
            ));
        }
        let claimed = state
            .take_selected_dist_spawn_cleanups_for_node(&peer)
            .expect("the complete dead-peer cleanup cursor is admitted");
        assert_eq!(claimed.len(), 2);
        let mut reasons = claimed
            .iter()
            .map(|cleanup| {
                cleanup
                    .as_ref()
                    .and_then(|cleanup| cleanup.exit_reason.as_ref())
                    .and_then(dreamvm_term::OwnedTerm::as_portable_atom)
                    .expect("each claimed cleanup retains its exact owned reason")
                    .as_str()
            })
            .collect::<Vec<_>>();
        reasons.sort_unstable();
        assert_eq!(reasons, ["first_reason", "second_reason"]);
        assert_eq!(state.dist_spawn_cleanup_len(), 1);
        assert!(
            state
                .take_selected_dist_spawn_cleanups_for_node(&peer)
                .expect("a repeated dead-peer claim needs no new allocation")
                .is_empty(),
            "claimed cleanup sources cannot replay"
        );
        let survivor_cleanup = state
            .take_selected_dist_spawn_cleanups_for_node(&survivor)
            .expect("the unrelated peer cleanup remains independently claimable");
        assert_eq!(survivor_cleanup.len(), 1);
    }

    #[test]
    fn relationship_noproc_reservation_commits_exact_front() {
        let mut state = process_state();
        let local = state
            .identity_domain()
            .mint_pid(7, 0)
            .expect("the local relationship target is valid");
        let remote = Pid::external(ErlPid::new(Atom::known("peer@host"), 41, 0, 1));
        let pending = PendingDistRelationshipNoproc::Link { local, remote };
        let expected = pending.clone();

        let prepared = state
            .prepare_dist_relationship_noproc(pending)
            .expect("one relationship response reserves one exact queue slot");
        assert!(claimed(state.take_dist_outbox().relationship_noprocs).is_empty());

        state.commit_dist_relationship_noproc(prepared);
        assert_eq!(
            claimed(state.take_dist_outbox().relationship_noprocs),
            vec![expected]
        );
    }

    #[test]
    fn fiber_remote_relationship_admissions_publish_only_after_commit() {
        let mut state = process_state();
        let watcher = state
            .identity_domain()
            .mint_pid(9, 0)
            .expect("the local watcher is valid");
        let reference = state
            .identity_domain()
            .mint_ref([9, 0, 0])
            .expect("the local monitor reference is valid");
        let remote = Pid::external(ErlPid::new(Atom::known("peer@host"), 9, 0, 1));

        let monitor = state
            .prepare_selected_dist_monitor(PendingDistMonitor {
                connection_epoch: None,
                watcher: watcher.clone(),
                target: DistMonitorTarget::Pid(remote.clone()),
                ref_: reference.clone(),
            })
            .expect("one monitor reserves one exact queue seat");
        assert!(claimed(state.take_dist_outbox().monitors).is_empty());
        state.commit_selected_dist_monitor(monitor);
        let monitors = claimed(state.take_dist_outbox().monitors);
        assert_eq!(monitors.len(), 1);
        assert_eq!(monitors[0].watcher, watcher);
        assert_eq!(monitors[0].target, DistMonitorTarget::Pid(remote.clone()));
        assert_eq!(monitors[0].ref_, reference);

        let demonitor = state
            .prepare_selected_dist_demonitor(PendingDistDemonitor {
                watcher: monitors[0].watcher.clone(),
                target: DistMonitorTarget::Pid(remote.clone()),
                ref_: monitors[0].ref_.clone(),
            })
            .expect("one demonitor reserves one exact queue seat");
        assert!(claimed(state.take_dist_outbox().demonitors).is_empty());
        state.commit_selected_dist_demonitor(demonitor);
        let demonitors = claimed(state.take_dist_outbox().demonitors);
        assert_eq!(demonitors.len(), 1);
        assert_eq!(demonitors[0].watcher, monitors[0].watcher);
        assert_eq!(demonitors[0].target, monitors[0].target);
        assert_eq!(demonitors[0].ref_, monitors[0].ref_);

        let peer = NodeName::parse("peer@host").expect("the peer node is valid");
        let link = state
            .prepare_selected_dist_link(PendingDistLink {
                target_node: peer.clone(),
                local: watcher.clone(),
                remote: remote.clone(),
            })
            .expect("one link reserves one exact queue seat");
        assert!(claimed(state.take_dist_outbox().links).is_empty());
        state.commit_selected_dist_link(link);
        let links = claimed(state.take_dist_outbox().links);
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].target_node, peer.clone());
        assert_eq!(links[0].local, watcher);
        assert_eq!(links[0].remote, remote);

        let unlink = state
            .prepare_selected_dist_unlink(PendingDistUnlink {
                target_node: peer,
                id: 73,
                local: links[0].local.clone(),
                remote: links[0].remote.clone(),
            })
            .expect("one unlink reserves one exact queue seat");
        assert!(claimed(state.take_dist_outbox().unlinks).is_empty());
        state.commit_selected_dist_unlink(unlink);
        let unlinks = claimed(state.take_dist_outbox().unlinks);
        assert_eq!(unlinks.len(), 1);
        assert_eq!(unlinks[0].id, 73);
        assert_eq!(unlinks[0].local, links[0].local);
        assert_eq!(unlinks[0].remote, links[0].remote);
    }

    #[test]
    fn selected_remote_gen_call_cancellation_removes_exact_unsent_pair() {
        let mut state = process_state();
        let watcher = state
            .identity_domain()
            .mint_pid(9, 0)
            .expect("the local watcher is valid");
        let first_ref = state
            .identity_domain()
            .mint_ref([9, 0, 0])
            .expect("the first local monitor reference is valid");
        let second_ref = state
            .identity_domain()
            .mint_ref([10, 0, 0])
            .expect("the second local monitor reference is valid");
        let name = AtomIndex::pack(Atom::known("worker"), 0, 0);
        let node = AtomIndex::pack(Atom::known("peer@host"), 0, 0);
        let server = FiberCallTarget::RemoteName {
            name: name.clone(),
            node: node.clone(),
        };

        for reference in [&first_ref, &second_ref] {
            let monitor = state
                .prepare_selected_dist_monitor(PendingDistMonitor {
                    connection_epoch: None,
                    watcher: watcher.clone(),
                    target: DistMonitorTarget::Name {
                        node: node.atom().clone(),
                        name: name.atom().clone(),
                    },
                    ref_: reference.clone(),
                })
                .expect("one monitor reserves one exact queue seat");
            state.commit_selected_dist_monitor(monitor);
            let send = state
                .prepare_owned_dist_gen_call_send(
                    DistSendTarget::RegName {
                        name: name.clone(),
                        node: node.clone(),
                        priority: false,
                    },
                    watcher.clone(),
                    reference.clone(),
                )
                .expect("one request reserves one exact queue seat");
            state.commit_owned_dist_send(
                send,
                crate::ResidentOwnedSendPayload::new(
                    OwnedTerm::portable_atom(Atom::known("request")),
                    None,
                ),
            );
        }

        let cancelled = state
            .cancel_pending_owned_dist_gen_call(&watcher, &server, &first_ref)
            .expect("the exact unflushed monitor and request cancel together");
        drop(cancelled);
        assert_eq!(state.pending_dist_monitors.len(), 1);
        assert_eq!(&state.pending_dist_monitors[0].ref_, &second_ref);
        assert_eq!(state.pending_owned_dist_sends.len(), 1);
        assert!(matches!(
            &state.pending_owned_dist_sends[0].purpose,
            Some(PendingOwnedDistSendPurpose::FiberGenCall { reply_ref })
                if reply_ref == &second_ref
        ));
    }

    #[test]
    fn selected_mailbox_await_cancellation_uses_distinct_monitor_and_alias_refs() {
        let mut state = process_state();
        let caller = state
            .identity_domain()
            .mint_pid(19, 0)
            .expect("the local caller is valid");
        let monitor_ref = state
            .identity_domain()
            .mint_ref([19, 0, 0])
            .expect("the monitor reference is local");
        let reply_alias = state
            .identity_domain()
            .mint_ref([20, 0, 0])
            .expect("the reply alias is local");
        let survivor_ref = state
            .identity_domain()
            .mint_ref([21, 0, 0])
            .expect("the survivor reference is local");
        let target = Pid::external(ErlPid::new(Atom::known("peer@host"), 91, 0, 0));

        for (monitor, reply) in [(&monitor_ref, &reply_alias), (&survivor_ref, &survivor_ref)] {
            let admission = state
                .prepare_selected_dist_monitor(PendingDistMonitor {
                    connection_epoch: None,
                    watcher: caller.clone(),
                    target: DistMonitorTarget::Pid(target.clone()),
                    ref_: monitor.clone(),
                })
                .expect("one monitor reserves one exact queue seat");
            state.commit_selected_dist_monitor(admission);
            let admission = state
                .prepare_owned_dist_gen_call_send(
                    DistSendTarget::Pid {
                        pid: target.clone(),
                        priority: false,
                    },
                    caller.clone(),
                    reply.clone(),
                )
                .expect("one request reserves one exact queue seat");
            state.commit_owned_dist_send(
                admission,
                crate::ResidentOwnedSendPayload::new(
                    OwnedTerm::portable_atom(Atom::known("request")),
                    None,
                ),
            );
        }

        assert!(
            state
                .cancel_pending_owned_dist_gen_call(
                    &caller,
                    &FiberCallTarget::Pid(target.clone()),
                    &reply_alias,
                )
                .is_none(),
            "the single-reference gen-call helper cannot conflate monitor and alias identity"
        );
        drop(
            state
                .cancel_pending_owned_mailbox_await(&caller, &target, &monitor_ref, &reply_alias)
                .expect("the exact mailbox-await monitor and request cancel together"),
        );
        assert_eq!(state.pending_dist_monitors.len(), 1);
        assert_eq!(state.pending_dist_monitors[0].ref_, survivor_ref);
        assert_eq!(state.pending_owned_dist_sends.len(), 1);
        assert!(matches!(
            &state.pending_owned_dist_sends[0].purpose,
            Some(PendingOwnedDistSendPurpose::FiberGenCall { reply_ref })
                if reply_ref == &survivor_ref
        ));
    }

    #[test]
    fn selected_owner_exit_publishes_original_moved_timer_cancellation_once() {
        let mut owner = ProcessTable::new(Arc::new(AtomTable::default()));
        let caller = owner.identity_domain().mint_pid(29, 0).unwrap();
        let mut original =
            dreamvm_timer::TimerWheel::new_in_domain(owner.identity_domain().clone());
        original.set_arming_home(0);
        let timer_ref = original.reserve_selected_ref();
        original.reserve_selected_insertion().unwrap();
        original
            .commit_selected_resident_deadline(
                timer_ref.clone(),
                60_000,
                caller.clone(),
                dreamvm_timer::DeliveryKind::AwaitTimeout,
            )
            .unwrap();
        let (sender, receiver) = dreamvm_resources::cross_sched::Channel::new();
        let mut batch = PreparedOwnedBatch::try_with_capacity(1).unwrap();
        batch.push_prepared(CrossSchedSignal::SelectedTimerAccess {
            requester: caller.clone(),
            arming_home: 0,
            timer_ref: timer_ref.clone(),
            cancel: true,
            completion: dreamvm_resources::SelectedTimerAccessCompletion::Async { info: false },
        });
        let custody = PreparedResidentTimerCancellation {
            timer_ref: timer_ref.clone(),
            home: 0,
            sender,
            batch: Some(batch),
            retirement: original.retirement_receipt(),
        };
        let mut demonitors = PreparedOwnedBatch::try_with_capacity(0).unwrap();
        cleanup_prepared_selected_owner_exit_metadata(
            &mut owner,
            &caller,
            &[],
            None,
            Some(Box::new([Some(custody), None, None])),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            PreparedOwnedBatch::try_with_capacity(0).unwrap(),
            &mut demonitors,
        )
        .unwrap();
        let CrossSchedSignal::SelectedTimerAccess {
            requester,
            arming_home,
            timer_ref: received,
            cancel,
            completion,
        } = receiver.take_front().unwrap()
        else {
            panic!("owner exit retains the original wheel cancellation control");
        };
        assert_eq!(requester, caller);
        assert_eq!(arming_home, 0);
        assert_eq!(received, timer_ref);
        assert!(cancel);
        assert!(matches!(
            completion,
            dreamvm_resources::SelectedTimerAccessCompletion::Async { info: false }
        ));
        assert_eq!(original.cancel(&received, 0), Some(60_000));
        assert!(original.read(&received, 0).is_none());
        assert!(receiver.take_front().is_none());
    }

    #[test]
    fn selected_owner_exit_cancels_mailbox_await_timer_and_unpublished_remote_pair() {
        let mut owner = ProcessTable::new(Arc::new(AtomTable::default()));
        let caller = owner
            .identity_domain()
            .mint_pid(29, 0)
            .expect("the local caller is valid");
        let target = Pid::external(ErlPid::new(Atom::known("peer@host"), 92, 0, 0));
        let monitor_ref = owner
            .identity_domain()
            .mint_ref([29, 0, 0])
            .expect("the monitor reference is local");
        let reply_alias = owner
            .identity_domain()
            .mint_ref([30, 0, 0])
            .expect("the reply alias is local");
        let timeout_ref = owner.state.reserve_selected_timer_ref();

        let monitor = owner
            .state
            .prepare_selected_dist_monitor(PendingDistMonitor {
                connection_epoch: None,
                watcher: caller.clone(),
                target: DistMonitorTarget::Pid(target.clone()),
                ref_: monitor_ref.clone(),
            })
            .expect("one monitor reserves one exact queue seat");
        owner.state.commit_selected_dist_monitor(monitor);
        let send = owner
            .state
            .prepare_owned_dist_gen_call_send(
                DistSendTarget::Pid {
                    pid: target.clone(),
                    priority: false,
                },
                caller.clone(),
                reply_alias.clone(),
            )
            .expect("one request reserves one exact queue seat");
        owner.state.commit_owned_dist_send(
            send,
            crate::ResidentOwnedSendPayload::new(
                OwnedTerm::portable_atom(Atom::known("request")),
                None,
            ),
        );
        owner
            .state
            .reserve_selected_timer_insertion()
            .expect("the timer wheel reserves one exact entry");
        owner
            .state
            .timers_mut()
            .commit_selected_resident_deadline(
                timeout_ref.clone(),
                dreamvm_timer::now_ms().saturating_add(60_000),
                caller.clone(),
                dreamvm_timer::DeliveryKind::AwaitTimeout,
            )
            .expect("the timeout publishes after reservation");

        let cleanup = crate::SelectedMailboxAwaitCleanupSnapshot {
            reply_alias,
            monitor: monitor_ref.clone(),
            target: target.clone(),
            timeout_ref: Some(timeout_ref.clone()),
        };
        let mut demonitors = PreparedOwnedBatch::try_with_capacity(1)
            .expect("the demonitor batch reserves one exact seat");
        cleanup_prepared_selected_owner_exit_metadata(
            &mut owner,
            &caller,
            &[(monitor_ref, OutgoingMonitorTarget::Pid(target))],
            Some(cleanup),
            None,
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            PreparedOwnedBatch::try_with_capacity(0)
                .expect("the empty fiber-cancel batch is allocation complete"),
            &mut demonitors,
        )
        .expect("mailbox-await owner-exit cleanup is contained");

        assert!(owner.state.pending_dist_monitors.is_empty());
        assert!(owner.state.pending_owned_dist_sends.is_empty());
        assert!(demonitors.is_empty());
        assert_eq!(
            owner.state.access_native_timer(&timeout_ref, false),
            None,
            "owner exit cancels the exact mailbox-await deadline"
        );
    }

    #[test]
    fn selected_off_vm_call_cancellation_retires_exact_uninstalled_request() {
        let mut state = process_state();
        let alias = state
            .identity_domain()
            .mint_ref([81, 0, 0])
            .expect("the channel reference is local");
        let from = state
            .identity_domain()
            .mint_pid(0, 81)
            .expect("the synthetic caller is local");
        let remote = Pid::external(ErlPid::new(Atom::known("peer@host"), 81, 0, 0));
        let admission = state
            .prepare_owned_dist_off_vm_call_send(
                DistSendTarget::Pid {
                    pid: remote,
                    priority: false,
                },
                from,
                alias.clone(),
            )
            .expect("one request reserves one exact queue seat");
        state.commit_owned_dist_send(
            admission,
            crate::ResidentOwnedSendPayload::from_owned_message(OwnedTerm::portable_atom(
                Atom::known("request"),
            )),
        );
        state
            .try_insert_channel_alias(alias.clone(), CompletionSender::new_owned(drop))
            .expect("one reply route reserves before visibility");

        drop(
            state
                .take_channel_alias(&alias)
                .expect("cancellation consumes the exact reply route"),
        );

        assert!(state.pending_owned_dist_sends.is_empty());
        assert!(!state.has_channel_alias(&alias));
    }

    #[test]
    fn name_monitor_binding_rolls_back_or_commits_exact_ref() {
        let mut state = process_state();
        let target = state
            .identity_domain()
            .mint_pid(8, 0)
            .expect("the local name target is valid");
        let peer = NodeName::parse("peer@host").expect("the peer node is valid");
        let wire_ref =
            ErlRef::new(Atom::known("peer@host"), 1, &[73]).expect("the wire monitor ref is valid");
        let ref_ = DreamRef::external(wire_ref);

        let prepared = state
            .prepare_inbound_dist_name_monitor_bind(peer.clone(), ref_.clone(), target.clone())
            .expect("the first exact binding reserves both stores");
        assert_eq!(
            state.inbound_dist_name_monitor_target(&peer, &ref_),
            Some(target.clone())
        );
        drop(prepared);
        assert_eq!(state.inbound_dist_name_monitor_target(&peer, &ref_), None);
        assert!(state.take_pending_dist_name_monitor_binds().is_empty());

        let prepared = state
            .prepare_inbound_dist_name_monitor_bind(peer.clone(), ref_.clone(), target.clone())
            .expect("a rolled-back ref can reserve again");
        state.commit_inbound_dist_name_monitor_bind(prepared);
        let pending = state.take_pending_dist_name_monitor_binds();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].peer_node, peer);
        assert_eq!(pending[0].ref_, ref_);
        assert_eq!(pending[0].target, target);
        assert!(state.commit_inbound_dist_name_demonitor(
            &pending[0].peer_node,
            &pending[0].ref_,
            &pending[0].target,
        ));
        assert!(!state.commit_inbound_dist_name_demonitor(
            &pending[0].peer_node,
            &pending[0].ref_,
            &pending[0].target,
        ));
    }

    #[test]
    fn name_monitor_binding_retains_original_transport_peer_and_registered_target() {
        let mut table = ProcessTable::new(Arc::new(AtomTable::default()));
        let first = table
            .reserve_direct_process(SpawnOpts::default())
            .unwrap()
            .publish(&mut table);
        let second = table
            .reserve_direct_process(SpawnOpts::default())
            .unwrap()
            .publish(&mut table);
        let name = AtomIndex::pack(Atom::known("inbound_original_target"), 0, 0);
        table.register_name(name.clone(), first.clone()).unwrap();
        let peer_a = NodeName::parse("peer_a@host").unwrap();
        let peer_b = NodeName::parse("peer_b@host").unwrap();
        let reference =
            DreamRef::external(ErlRef::new(Atom::known("wire@other"), 1, &[74]).unwrap());
        let other_ref =
            DreamRef::external(ErlRef::new(Atom::known("wire@other"), 1, &[75]).unwrap());
        let prepared = table
            .prepare_inbound_dist_name_monitor_bind(
                peer_a.clone(),
                reference.clone(),
                first.clone(),
            )
            .unwrap();
        assert!(Arc::ptr_eq(
            &prepared.registry,
            &table.inbound_dist_name_monitors
        ));
        table.commit_inbound_dist_name_monitor_bind(prepared);
        table.bind_inbound_dist_name_monitor(peer_b.clone(), reference.clone(), second.clone());
        assert!(table.unregister_name(&name));
        table.register_name(name, second.clone()).unwrap();
        assert_eq!(
            table.inbound_dist_name_monitor_target(&peer_a, &reference),
            Some(first.clone())
        );
        assert!(!table.commit_inbound_dist_name_demonitor(&peer_a, &reference, &second));
        assert!(table.commit_inbound_dist_name_demonitor(&peer_a, &reference, &first));
        let pending = table.take_pending_dist_name_monitor_binds();
        assert_eq!(
            pending.len(),
            1,
            "stale pending bind is filtered by its exact original key and target"
        );
        assert_eq!(pending[0].peer_node, peer_b);
        assert_eq!(pending[0].ref_, reference);
        assert_eq!(pending[0].target, second);

        table.bind_inbound_dist_name_monitor(peer_a.clone(), reference.clone(), first.clone());
        table.remember_inbound_dist_name_monitor(peer_a.clone(), other_ref.clone(), second.clone());
        let expected: Vec<_> = {
            let index = table.inbound_dist_name_monitors.read().unwrap();
            index
                .keys()
                .filter(|(peer, _)| peer == &peer_a)
                .map(|key| (key.1.clone(), index.get(key).unwrap().clone()))
                .collect()
        };
        assert_eq!(
            table.cancel_inbound_dist_name_monitors_for_peer(&peer_a),
            expected,
            "peer cleanup preserves the original forward-key snapshot order"
        );
        assert_eq!(
            table.inbound_dist_name_monitor_target(&peer_a, &reference),
            None
        );
        assert_eq!(
            table.inbound_dist_name_monitor_target(&peer_a, &other_ref),
            None
        );
        assert_eq!(
            table.inbound_dist_name_monitor_target(&peer_b, &reference),
            Some(second)
        );
        assert!(table.take_pending_dist_name_monitor_binds().is_empty());
        table
            .inbound_dist_name_monitors
            .read()
            .unwrap()
            .assert_consistent();
        table.clear_pending_distribution_incarnation();
        assert_eq!(
            table.inbound_dist_name_monitor_target(&peer_b, &reference),
            None
        );
        table
            .inbound_dist_name_monitors
            .read()
            .unwrap()
            .assert_consistent();
    }

    #[test]
    fn name_monitor_rollback_preserves_original_same_target_predicate_after_clear() {
        for same_target in [false, true] {
            let mut state = process_state();
            let first = state.identity_domain().mint_pid(81, 0).unwrap();
            let replacement = if same_target {
                first.clone()
            } else {
                state.identity_domain().mint_pid(82, 0).unwrap()
            };
            let peer = NodeName::parse("transport@host").unwrap();
            let reference =
                DreamRef::external(ErlRef::new(Atom::known("wire@other"), 1, &[76]).unwrap());
            let prepared = state
                .prepare_inbound_dist_name_monitor_bind(peer.clone(), reference.clone(), first)
                .unwrap();
            state.clear_pending_distribution_incarnation();
            state.bind_inbound_dist_name_monitor(
                peer.clone(),
                reference.clone(),
                replacement.clone(),
            );
            drop(prepared);
            let expected = (!same_target).then_some(replacement);
            assert_eq!(
                state.inbound_dist_name_monitor_target(&peer, &reference),
                expected,
                "rollback is key plus target equality, not a new generation contract"
            );
            let pending = state.take_pending_dist_name_monitor_binds();
            assert_eq!(pending.len(), usize::from(!same_target));
            state
                .inbound_dist_name_monitors
                .read()
                .unwrap()
                .assert_consistent();
        }
    }

    #[test]
    fn remote_server_down_reserves_then_commits_exact_channel() {
        let mut state = process_state();
        let alias = state
            .identity_domain()
            .mint_ref([44, 0, 0])
            .expect("valid local channel-monitor ref");
        let wire_watcher = state
            .identity_domain()
            .mint_pid(0, 44)
            .expect("valid local channel watcher");
        let monitor = PendingOffVmRemoteChannelMonitor {
            ref_: alias.clone(),
            wire_watcher,
            target: OffVmRemoteChannelTarget::Pid(Pid::external(ErlPid::new(
                Atom::known("peer@host"),
                44,
                0,
                0,
            ))),
            action: OffVmRemoteAction::MonitorOnly,
        };
        let outcomes = Arc::new(Mutex::new(Vec::new()));
        let outcomes_w = Arc::clone(&outcomes);
        assert!(state.insert_channel_alias(
            alias.clone(),
            CompletionSender::new_monitored_owned(move |outcome| {
                outcomes_w.lock().expect("outcome lock").push(outcome)
            }),
        ));
        state.establish_off_vm_remote_channel_monitor(&monitor);
        state.queue_off_vm_remote_channel_monitor(monitor);

        let prepared = state
            .prepare_selected_channel_monitor_down(&alias)
            .expect("the exact channel has reservation capacity")
            .expect("the exact channel remains live");
        assert!(
            state.prepare_selected_channel_monitor_down(&alias).is_err(),
            "a later completion cannot overtake the reserved DOWN"
        );
        let sender = state
            .commit_selected_channel_monitor_down(prepared)
            .expect("the exact reservation commits once");
        sender.server_down_owned(dreamvm_term::OwnedTerm::portable_atom(Atom::known(
            "noproc",
        )));

        assert!(state.pending_off_vm_remote_channel_monitors.is_empty());
        assert!(state.established_off_vm_remote_channel_monitors.is_empty());
        assert!(
            claimed(state.take_dist_outbox().off_vm_demonitors).is_empty(),
            "a peer-originated terminal does not emit a redundant demonitor"
        );
        assert!(!state.has_channel_alias(&alias));
        let outcomes = outcomes.lock().expect("outcome lock");
        assert_eq!(outcomes.len(), 1);
        assert_eq!(
            outcomes[0]
                .as_ref()
                .expect_err("monitor exit completes with an error reason")
                .as_portable_atom(),
            Some(&Atom::known("noproc"))
        );
        drop(outcomes);

        // Another alias can consume all earlier spare cleanup capacity while
        // this exact reply reservation remains retained between scheduler turns.
        let retained_alias = state.identity_domain().mint_ref([45, 0, 0]).unwrap();
        let retained_outcomes = Arc::new(Mutex::new(Vec::new()));
        let retained_outcomes_w = Arc::clone(&retained_outcomes);
        assert!(state.insert_channel_alias(
            retained_alias.clone(),
            CompletionSender::new_owned(move |message| {
                retained_outcomes_w.lock().unwrap().push(message);
            }),
        ));
        let install_monitor = |state: &mut ProcessState, alias: &DreamRef| {
            let monitor = PendingOffVmRemoteChannelMonitor {
                ref_: alias.clone(),
                wire_watcher: state.identity_domain().mint_pid(0, 44).unwrap(),
                target: OffVmRemoteChannelTarget::Pid(Pid::external(ErlPid::new(
                    Atom::known("peer@host"),
                    44,
                    0,
                    0,
                ))),
                action: OffVmRemoteAction::MonitorOnly,
            };
            state.establish_off_vm_remote_channel_monitor(&monitor);
        };
        install_monitor(&mut state, &retained_alias);
        let retained = state
            .prepare_selected_channel_reply(&retained_alias)
            .unwrap()
            .unwrap();
        let earlier_capacity = state.pending_off_vm_remote_channel_demonitors.capacity();
        assert!(earlier_capacity > 0);
        for index in 0..earlier_capacity {
            let alias = state
                .identity_domain()
                .mint_ref([100 + index as u32, 0, 0])
                .unwrap();
            assert!(state.insert_channel_alias(alias.clone(), CompletionSender::new_owned(drop)));
            install_monitor(&mut state, &alias);
            let reply = state
                .prepare_selected_channel_reply(&alias)
                .unwrap()
                .unwrap();
            let (sender, request) = state.commit_selected_channel_reply(reply);
            assert!(request.is_none());
            sender
                .unwrap()
                .send_owned(OwnedTerm::portable_atom(Atom::known("other_reply")));
        }
        assert_eq!(
            state.pending_off_vm_remote_channel_demonitors.len(),
            earlier_capacity
        );
        assert_eq!(
            state.pending_off_vm_remote_channel_demonitors.capacity(),
            earlier_capacity
        );
        assert!(retained_outcomes.lock().unwrap().is_empty());
        state
            .prepare_selected_channel_reply_cleanup(retained.alias())
            .unwrap();
        let (sender, request) = state.commit_selected_channel_reply(retained);
        assert!(request.is_none());
        sender
            .unwrap()
            .send_owned(OwnedTerm::portable_atom(Atom::known("reply")));
        let replies = retained_outcomes.lock().unwrap();
        assert_eq!(replies.len(), 1);
        assert_eq!(replies[0].as_portable_atom(), Some(&Atom::known("reply")));
        assert!(!state.has_channel_alias(&retained_alias));
        let cleanup = claimed(state.take_dist_outbox().off_vm_demonitors);
        assert_eq!(cleanup.len(), earlier_capacity + 1);
        assert_eq!(
            cleanup
                .iter()
                .filter(|entry| entry.ref_ == retained_alias)
                .count(),
            1
        );
    }

    #[test]
    fn deferred_replacement_excludes_fixed_and_consumed_roles() {
        let mut table = ProcessTable::new(Arc::new(AtomTable::default()));
        let spawn = |table: &mut ProcessTable| {
            let reserved = table
                .reserve_direct_process(SpawnOpts::default())
                .expect("the process reserves one resident seat");
            let pid = reserved.pid().clone();
            assert_eq!(reserved.publish(table), pid);
            pid
        };
        let observer = spawn(&mut table);
        let target = spawn(&mut table);
        let queued_peer = spawn(&mut table);

        table.link(&observer, &target);
        {
            let target_proc = table.get_mut(&target).expect("target resident");
            target_proc.inbox.push_signal(Signal::Link {
                from: queued_peer.clone(),
                trace_inheritance: None,
            });
        }

        let generation = table
            .pid_directory
            .directory_generation(&target)
            .expect("target retains directory generation");
        let reason = ExitReason::Abnormal(crate::signal_queue::ResidentSignalRoot::unpublished(
            dreamvm_term::execution_word_proof()
                .small(11)
                .expect("portable abnormal reason"),
        ));
        let supplemental = SelectedOwnerExitSupplementalRoles {
            startup_close: true,
            rust_host_callback: true,
            rust_host_attachment: true,
        };
        let mut exit_traces = Vec::new();
        let mut replacement = None;
        let mut prepared = None;

        assert!(
            prepare_selected_owner_exit(
                &mut table,
                &target,
                &reason,
                generation,
                supplemental,
                &mut None,
                &mut exit_traces,
                &mut replacement,
                None,
                |_, request| {
                    let (_, destination_arities, system_task_roots) = request.into_parts();
                    assert!(system_task_roots.is_empty());
                    let fanout = Some(
                        dreamvm_gc::fanout_replacement_owner_exit_reason(
                            OwnedTerm::portable_atom(Atom::known("initial_reason")),
                            &destination_arities,
                        )
                        .expect("one portable owner-exit reason fans out"),
                    );
                    Ok::<_, std::convert::Infallible>(SelectedOwnerExitDetachedTerms::new(
                        fanout, None,
                    ))
                },
                |exit| prepared = Some(exit),
            )
            .expect("prepare_selected_owner_exit succeeds")
        );

        let mut prepared = prepared.expect("preparation hands off terminal");

        let startup = prepared.take_startup_close_reason().expect("startup role");
        let callback = prepared
            .take_rust_host_callback_reason()
            .expect("callback role");
        let attachment = prepared
            .take_rust_host_attachment_reason()
            .expect("attachment role");
        assert_eq!(
            startup.0.as_portable_atom(),
            Some(&Atom::known("initial_reason"))
        );
        drop(startup);
        drop(callback);
        drop(attachment);

        assert!(
            prepared
                .replace_deferred_reason(OwnedTerm::portable_atom(Atom::known("replaced_reason")))
                .is_ok(),
            "replacement succeeds after supplemental roles are consumed"
        );
        assert_eq!(
            prepared.external_reason().as_portable_atom(),
            Some(&Atom::known("replaced_reason"))
        );

        commit_prepared_selected_owner_exit_lifecycle(&mut table, &mut prepared)
            .expect("lifecycle completes");
        let (retirement, publication) = commit_selected_owner_exit(&mut table, prepared);
        publication.expect("publication succeeds");
        table.complete_resident_retirement(retirement);

        let observer_proc = table.get_mut(&observer).expect("observer resident");
        let claim = observer_proc
            .take_arrival_owner_claim()
            .expect("observer arrival claim");
        let staged = ArrivalIngress::begin_guarded_resident_drain(claim).seal_and_take_staged();
        assert_eq!(staged.len(), 1);
        let Some(crate::StagedEntry::Signal(signal)) = staged.into_iter().next() else {
            panic!("expected signal entry for observer")
        };
        let crate::inbox::ResidentStagedSignal::Recipe(recipe) = signal.into_resident_signal()
        else {
            panic!("expected recipe for observer")
        };
        let observer_reason = recipe
            .into_abnormal_exit_reason()
            .expect("abnormal exit reason");
        assert_eq!(
            observer_reason.as_portable_atom(),
            Some(&Atom::known("replaced_reason"))
        );

        let queued_proc = table.get_mut(&queued_peer).expect("queued peer resident");
        let claim = queued_proc
            .take_arrival_owner_claim()
            .expect("queued peer arrival claim");
        let staged = ArrivalIngress::begin_guarded_resident_drain(claim).seal_and_take_staged();
        assert_eq!(staged.len(), 1);
        let Some(crate::StagedEntry::Signal(signal)) = staged.into_iter().next() else {
            panic!("expected signal entry for queued peer")
        };
        let crate::inbox::ResidentStagedSignal::Recipe(recipe) = signal.into_resident_signal()
        else {
            panic!("expected recipe for queued peer")
        };
        let noproc_reason = recipe
            .into_abnormal_exit_reason()
            .expect("noproc exit reason");
        assert_eq!(
            noproc_reason.as_portable_atom(),
            Some(&Atom::known("noproc"))
        );
    }
}

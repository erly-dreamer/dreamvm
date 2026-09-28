//! Scheduler drains for wakeups, distribution, async I/O, traps, host ingress,
//! and process spawning.

use std::sync::Arc;

#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_error::MailboxAwait;
use dreamvm_error::{Class as ExceptionClass, Exception};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_error::{
    ResumeContext, ResumeContextTerminal, ResumeDestination, ResumeDisposition, ResumeFailure,
    ResumeRecipe, TrapCompletion,
};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_etf::{SelectedOwnedEtfEncodeProgress, SelectedOwnedEtfEncodeSession};
use dreamvm_fiber::{Desire, Resume, TimerDeadline};
use dreamvm_interp::{
    InterpError, LatencyPolicy, ProcessImpl, SchedulingPolicy, process_code_lookup_reductions,
    scan_process_code,
};
#[cfg(test)]
use dreamvm_node_substrate::ResidentHostOp;
use dreamvm_node_substrate::{
    BreakInfoKind, HostMonitorTarget, HostOp, ProcessEffectAck, ProcessEffectError,
    ProcessEffectOutcome, SendDest, SpawnReplyResponse, SubstrateQuery,
};
use dreamvm_port::PortMessage;
use dreamvm_process::signal_queue::{MonitorObject, Signal, SystemTaskKind};
use dreamvm_process::{
    DistExitTarget, DistMonitorTarget, DistSendTarget, DistSpawnReplyAction, DistSpawnReplyInput,
    DistSpawnReplyResult, ExitReason, FiberCallTarget, FiberDeliver, FiberPark, MonitorRef,
    OffVmRemoteAction, OffVmRemoteChannelTarget, OutgoingMonitorTarget, PendingDistDemonitor,
    PendingDistExit, PendingDistLink, PendingDistMonitor, PendingDistRelationshipNoproc,
    PendingDistSpawnReply, PendingDistUnlink, PendingOffVmRemoteChannelMonitor, PidRouteRelation,
    ProcessStatus, RegName, ResolvedPidRoute, ResolvedPidRouteState, RoutedPidSignal, SpawnOpts,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_process::{
    MailboxAwaitResolution, MailboxAwaitState, MsgToken, PendingDistSend, SeqTraceToken,
};
use dreamvm_resources::cross_sched::CrossSchedSignal;
use dreamvm_resources::{DistEvent, DistMonitorObject, DistMonitorRecipient, socket_delivery};
#[cfg(test)]
use dreamvm_term::VmIdentityDomain;
use dreamvm_term::{
    AtomIndex, OffHeapTerm, Pid as DreamPid, Port as DreamPort, Ref as DreamRef, ReprView, Term,
};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{OwnedTerm, PreparedTermBuildPlan, RegionSetTermBuildRejection};
#[cfg(test)]
use erly_symbols::Pid as ErlPid;
use erly_symbols::{Atom, NodeName};

#[cfg(not(feature = "term-heap-kernel-migration"))]
use super::helpers::term_to_exit_reason_sched;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use super::helpers::{
    apply_nodedown_to_kernel, apply_nodeup_to_subscribers, forward_node_event_to_net_kernel,
};
use super::helpers::{build_busy_port_monitor_msg, collect_list_terms};
use crate::{NoprocReply, Scheduler, Task};

#[cfg(feature = "term-heap-kernel-migration")]
fn restore_routed_port_monitor_down(down: dreamvm_port::PortMonitorDown) -> CrossSchedSignal {
    CrossSchedSignal::PortMonitorDown(dreamvm_resources::CrossSchedPortMonitorDown::new(
        down.observer,
        down.mref,
        match down.object {
            dreamvm_port::PortDownObject::Handle(port) => {
                dreamvm_resources::CrossSchedPortMonitorObject::Handle(port)
            }
            dreamvm_port::PortDownObject::Name(name) => {
                dreamvm_resources::CrossSchedPortMonitorObject::Name(name)
            }
        },
        down.reason,
    ))
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PendingSpawnActivationFailpoint {
    AfterPrivateSeat,
    AfterDirectoryActivation,
}

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedNodeUpPlanPreparation {
    Ready(PreparedTermBuildPlan),
    Retry,
    Fatal,
}

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedDeviceApplySettlement {
    Settled,
    Retry,
}

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedNativeApplySettlement {
    Settled,
    Pending,
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SelectedTrapCompletionSettlement {
    Terminal,
    RetryParked,
}

#[cfg(feature = "term-heap-kernel-migration")]
const SELECTED_NATIVE_APPLY_ETF_WORK_BUDGET: usize = 64;

#[cfg(feature = "term-heap-kernel-migration")]
fn retire_selected_device_apply_value<T>(value: T) -> bool {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(value))) {
        Ok(()) => false,
        Err(incident) => {
            crate::host_attachment::retire_panic_contained(incident);
            true
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedDeviceApplyMessage<'a> {
    token: u64,
    outcome: &'a crate::io::SelectedDeviceApplyOutcome,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl dreamvm_nif::Encode for SelectedDeviceApplyMessage<'_> {
    fn selected_owned_role_count(&self) -> usize {
        1
    }

    fn encode_selected<'build>(
        &self,
        context: &mut dreamvm_nif::SelectedEncodeContext<'build, '_>,
    ) -> Result<dreamvm_term::BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let tag = context.atom(Atom::known("$file_io_apply_result"))?;
        let token = context.signed(self.token as i64)?;
        let source = context.owned_role(self.outcome.result().clone())?;
        let result = if self.outcome.is_raised() {
            let exit = context.atom(Atom::known("EXIT"))?;
            context.tuple(&[exit, source])?
        } else {
            source
        };
        context.tuple(&[tag, token, result])
    }
}

/// Canonical `undef` stacktrace for one selected off-VM eval target.
///
/// The argument owners stay in the eval request. Encoding borrows them into
/// shared roles so a recoverable build can retain its own exact source while
/// admission retry still restores the original request unchanged.
#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedOffVmEvalUndefStack<'a> {
    module: &'a Atom,
    function: &'a Atom,
    arguments: &'a [OwnedTerm],
}

#[cfg(feature = "term-heap-kernel-migration")]
impl dreamvm_nif::Encode for SelectedOffVmEvalUndefStack<'_> {
    fn selected_owned_role_count(&self) -> usize {
        self.arguments.len()
    }

    fn encode_selected<'build>(
        &self,
        context: &mut dreamvm_nif::SelectedEncodeContext<'build, '_>,
    ) -> Result<dreamvm_term::BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let mut args = context.nil()?;
        for argument in self.arguments.iter().rev() {
            let argument = context.owned_role(argument.clone())?;
            args = context.cons(argument, args)?;
        }
        let module = context.atom(self.module.clone())?;
        let function = context.atom(self.function.clone())?;
        let info = context.nil()?;
        let frame = context.tuple(&[module, function, args, info])?;
        let nil = context.nil()?;
        context.cons(frame, nil)
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn settle_selected_nodedown_monitor_exit(
    outcome: crate::process_kernel::SelectedInboundMonitorExitPublication,
) -> bool {
    match outcome {
        crate::process_kernel::SelectedInboundMonitorExitPublication::Retry => false,
        crate::process_kernel::SelectedInboundMonitorExitPublication::Settled {
            retirement_incident,
            incident,
        }
        | crate::process_kernel::SelectedInboundMonitorExitPublication::Fatal {
            retirement_incident,
            incident,
        } => {
            if let Some(incident) = incident {
                crate::host_attachment::retire_panic_contained(incident);
            }
            if retirement_incident {
                tracing::error!(
                    target: "dreamvm_sched::distribution",
                    "selected node-down monitor retirement contained a panic"
                );
            }
            true
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn prepare_selected_nodeup_message_plan(
    node: &NodeName,
    connection_id: Option<u64>,
    is_hidden: bool,
    opts: dreamvm_process::MonitorNodesOpts,
) -> SelectedNodeUpPlanPreparation {
    let node = node.as_atom().clone();
    let plan = PreparedTermBuildPlan::build(0, move |builder, _roots| {
        let nodeup = builder.atom(Atom::known("nodeup"))?;
        let node = builder.atom(node)?;
        let message = if opts.is_bare() {
            builder.tuple(&[nodeup, node])?
        } else {
            let node_type = opts
                .node_type
                .include_key()
                .then(|| builder.atom(Atom::known(if is_hidden { "hidden" } else { "visible" })));
            let connection_id = opts.conn_id.then(|| match connection_id {
                Some(connection_id) => builder.unsigned_integer(connection_id),
                None => builder.atom(Atom::known("undefined")),
            });
            let info = if opts.info_map {
                match (connection_id, node_type) {
                    (None, None) => builder.ordered_atom_map(&[])?,
                    (Some(connection_id), None) => builder
                        .ordered_atom_map(&[(Atom::known("connection_id"), connection_id?)])?,
                    (None, Some(node_type)) => {
                        builder.ordered_atom_map(&[(Atom::known("node_type"), node_type?)])?
                    }
                    (Some(connection_id), Some(node_type)) => builder.ordered_atom_map(&[
                        (Atom::known("connection_id"), connection_id?),
                        (Atom::known("node_type"), node_type?),
                    ])?,
                }
            } else {
                let mut info = builder.nil()?;
                if let Some(node_type) = node_type {
                    let key = builder.atom(Atom::known("node_type"))?;
                    let pair = builder.tuple(&[key, node_type?])?;
                    info = builder.cons(pair, info)?;
                }
                if let Some(connection_id) = connection_id {
                    let key = builder.atom(Atom::known("connection_id"))?;
                    let pair = builder.tuple(&[key, connection_id?])?;
                    info = builder.cons(pair, info)?;
                }
                info
            };
            builder.tuple(&[nodeup, node, info])?
        };
        builder.select_result(message)
    });
    match plan {
        Ok(plan) => SelectedNodeUpPlanPreparation::Ready(plan),
        Err(RegionSetTermBuildRejection::Allocation) => SelectedNodeUpPlanPreparation::Retry,
        Err(_) => SelectedNodeUpPlanPreparation::Fatal,
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn prepare_selected_nodeup_host_plan(node: &NodeName) -> SelectedNodeUpPlanPreparation {
    let node = node.as_atom().clone();
    let plan = PreparedTermBuildPlan::build(0, move |builder, _roots| {
        let tag = builder.atom(Atom::known(dreamvm_node_substrate::NODEUP_FORWARD_SENTINEL))?;
        let node = builder.atom(node)?;
        let message = builder.tuple(&[tag, node])?;
        builder.select_result(message)
    });
    match plan {
        Ok(plan) => SelectedNodeUpPlanPreparation::Ready(plan),
        Err(RegionSetTermBuildRejection::Allocation) => SelectedNodeUpPlanPreparation::Retry,
        Err(_) => SelectedNodeUpPlanPreparation::Fatal,
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn prepare_selected_nodedown_message_plan(
    node: &NodeName,
    cause: dreamvm_resources::DistInboxNodeDownCause,
    is_hidden: bool,
    opts: dreamvm_process::MonitorNodesOpts,
) -> SelectedNodeUpPlanPreparation {
    let node = node.as_atom().clone();
    let plan = PreparedTermBuildPlan::build(0, move |builder, _roots| {
        let nodedown = builder.atom(Atom::known("nodedown"))?;
        let node = builder.atom(node)?;
        let message = if opts.is_bare() {
            builder.tuple(&[nodedown, node])?
        } else {
            let connection_id = opts.conn_id.then(|| builder.atom(Atom::known("undefined")));
            let node_type = opts
                .node_type
                .include_key()
                .then(|| builder.atom(Atom::known(if is_hidden { "hidden" } else { "visible" })));
            let reason = opts
                .reason
                .then(|| builder.atom(Atom::known(cause.nodedown_reason_atom())));
            let info = if opts.info_map {
                match (connection_id, node_type, reason) {
                    (None, None, None) => builder.ordered_atom_map(&[])?,
                    (connection_id, node_type, reason) => {
                        let mut pairs = Vec::new();
                        pairs
                            .try_reserve_exact(
                                usize::from(connection_id.is_some())
                                    + usize::from(node_type.is_some())
                                    + usize::from(reason.is_some()),
                            )
                            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                        if let Some(connection_id) = connection_id {
                            pairs.push((Atom::known("connection_id"), connection_id?));
                        }
                        if let Some(node_type) = node_type {
                            pairs.push((Atom::known("node_type"), node_type?));
                        }
                        if let Some(reason) = reason {
                            pairs.push((Atom::known("nodedown_reason"), reason?));
                        }
                        builder.ordered_atom_map(&pairs)?
                    }
                }
            } else {
                let mut info = builder.nil()?;
                if let Some(node_type) = node_type {
                    let key = builder.atom(Atom::known("node_type"))?;
                    let pair = builder.tuple(&[key, node_type?])?;
                    info = builder.cons(pair, info)?;
                }
                if let Some(reason) = reason {
                    let key = builder.atom(Atom::known("nodedown_reason"))?;
                    let pair = builder.tuple(&[key, reason?])?;
                    info = builder.cons(pair, info)?;
                }
                if let Some(connection_id) = connection_id {
                    let key = builder.atom(Atom::known("connection_id"))?;
                    let pair = builder.tuple(&[key, connection_id?])?;
                    info = builder.cons(pair, info)?;
                }
                info
            };
            builder.tuple(&[nodedown, node, info])?
        };
        builder.select_result(message)
    });
    match plan {
        Ok(plan) => SelectedNodeUpPlanPreparation::Ready(plan),
        Err(RegionSetTermBuildRejection::Allocation) => SelectedNodeUpPlanPreparation::Retry,
        Err(_) => SelectedNodeUpPlanPreparation::Fatal,
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn prepare_selected_nodedown_host_plan(
    node: &NodeName,
    cause: dreamvm_resources::DistInboxNodeDownCause,
) -> SelectedNodeUpPlanPreparation {
    let node = node.as_atom().clone();
    let plan = PreparedTermBuildPlan::build(0, move |builder, _roots| {
        let tag = builder.atom(Atom::known(
            dreamvm_node_substrate::NODEDOWN_FORWARD_SENTINEL,
        ))?;
        let node = builder.atom(node)?;
        let reason = builder.atom(Atom::known(cause.nodedown_reason_atom()))?;
        let message = builder.tuple(&[tag, node, reason])?;
        builder.select_result(message)
    });
    match plan {
        Ok(plan) => SelectedNodeUpPlanPreparation::Ready(plan),
        Err(RegionSetTermBuildRejection::Allocation) => SelectedNodeUpPlanPreparation::Retry,
        Err(_) => SelectedNodeUpPlanPreparation::Fatal,
    }
}

#[cfg(test)]
type PendingSpawnActivationProbe =
    Box<dyn FnMut(PendingSpawnActivationFailpoint, &DreamPid, ProcessStatus)>;

#[cfg(test)]
thread_local! {
    static PENDING_SPAWN_ACTIVATION_PROBE:
        std::cell::RefCell<Option<PendingSpawnActivationProbe>> =
        const { std::cell::RefCell::new(None) };
    static FORCE_PENDING_PLACEMENT_CAPACITY_FAILURE: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

#[cfg(test)]
pub(crate) struct PendingSpawnActivationProbeGuard;

#[cfg(test)]
impl Drop for PendingSpawnActivationProbeGuard {
    fn drop(&mut self) {
        PENDING_SPAWN_ACTIVATION_PROBE.with(|slot| {
            slot.borrow_mut().take();
        });
    }
}

#[cfg(test)]
pub(crate) fn arm_pending_spawn_activation_probe(
    probe: impl FnMut(PendingSpawnActivationFailpoint, &DreamPid, ProcessStatus) + 'static,
) -> PendingSpawnActivationProbeGuard {
    PENDING_SPAWN_ACTIVATION_PROBE.with(|slot| {
        assert!(
            slot.borrow_mut().replace(Box::new(probe)).is_none(),
            "pending-spawn activation probe already armed"
        );
    });
    PendingSpawnActivationProbeGuard
}

#[cfg(test)]
struct PendingPlacementCapacityFailureGuard;

#[cfg(test)]
impl Drop for PendingPlacementCapacityFailureGuard {
    fn drop(&mut self) {
        FORCE_PENDING_PLACEMENT_CAPACITY_FAILURE.set(false);
    }
}

#[cfg(test)]
fn force_pending_placement_capacity_failure() -> PendingPlacementCapacityFailureGuard {
    FORCE_PENDING_PLACEMENT_CAPACITY_FAILURE.set(true);
    PendingPlacementCapacityFailureGuard
}

#[cfg(test)]
fn pending_placement_capacity_failure_is_forced() -> bool {
    FORCE_PENDING_PLACEMENT_CAPACITY_FAILURE.get()
}

#[cfg(test)]
fn pending_spawn_activation_failpoint(
    point: PendingSpawnActivationFailpoint,
    pid: &DreamPid,
    status: ProcessStatus,
) {
    PENDING_SPAWN_ACTIVATION_PROBE.with(|slot| {
        if let Some(probe) = slot.borrow_mut().as_mut() {
            probe(point, pid, status);
        }
    });
}

/// Build the BEAM atom used for a validated node identity at the scheduler
/// term/transport boundary.
fn node_name_atom(node: &NodeName) -> Atom {
    node.as_str()
        .parse()
        .expect("a validated node name always fits in a BEAM atom")
}

/// How an off-slot signal fold for a parked resident ended.
///
/// See [`Scheduler::fold_parked_signals`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ParkedFoldOutcome {
    /// Every queued signal was folded and the resident is still parked. The
    /// caller owns whatever it was going to do next.
    Drained,
    /// A bounded deferred-message build slice ran and published its own
    /// continuation turn. Signals remain queued behind the placeholder.
    Yielded,
    /// A fatal signal terminated the resident through the auxiliary teardown
    /// path. It is no longer resident in the Store.
    Terminated,
}

#[cfg(feature = "term-heap-kernel-migration")]
fn module_activation_wake_requires_cancel(
    pending_module_activation_retry: bool,
    terminal: ResumeContextTerminal,
) -> bool {
    pending_module_activation_retry && !matches!(terminal, ResumeContextTerminal::Returned)
}

/// Exact parked-resident destination for one consumed native resume recipe.
///
/// The capability owns no process, heap, root, atom, or register handle. Each
/// terminal delegates immediately to the ProcessKernel transaction that joins
/// the exact resident and its complete mutable RootInventory.
#[cfg(feature = "term-heap-kernel-migration")]
struct ParkedTrapResumeDestination<'kernel> {
    kernel: &'kernel mut crate::process_kernel::ProcessKernel,
    pid: &'kernel DreamPid,
    port_table: &'kernel dreamvm_port::PortTable,
}

/// Typed direct-exit cancellation result for one still-pending native trap.
#[cfg(feature = "term-heap-kernel-migration")]
struct InterruptedTrapClosed;

#[cfg(feature = "term-heap-kernel-migration")]
impl ResumeRecipe for InterruptedTrapClosed {
    fn resume(
        self: Box<Self>,
        context: &mut ResumeContext<'_>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        context.return_term(|builder, roots| {
            debug_assert!(roots.is_empty());
            let error = builder.atom(erly_symbols::Atom::known("error"))?;
            let closed = builder.atom(erly_symbols::Atom::known("closed"))?;
            let result = builder.tuple(&[error, closed])?;
            builder.select_result(result)
        })
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl ResumeDestination for ParkedTrapResumeDestination<'_> {
    fn install_return_detached_term(
        &mut self,
        value: dreamvm_term::DetachedTerm,
    ) -> Result<(), ResumeFailure> {
        self.kernel
            .install_parked_trap_detached_return(self.pid, value)
    }

    fn install_return_term(
        &mut self,
        plan: dreamvm_term::PreparedTermBuildPlan,
    ) -> Result<(), ResumeFailure> {
        self.kernel.install_parked_trap_return(self.pid, plan)
    }

    fn install_prim_file_list_dir_return(
        &mut self,
        request: dreamvm_error::PrimFileListDirResumeRequest,
    ) -> Result<(), dreamvm_error::PrimFileListDirResumeRejection> {
        self.kernel
            .install_parked_prim_file_list_dir_return(self.pid, request)
    }

    fn install_loader_file_return(
        &mut self,
        request: dreamvm_error::LoaderFileResumeRequest,
    ) -> Result<(), dreamvm_error::LoaderFileResumeRejection> {
        self.kernel
            .install_parked_loader_file_return(self.pid, self.port_table, request)
    }

    fn install_pg_demonitor_return(
        &mut self,
        reference: dreamvm_term::Ref,
        plan: dreamvm_term::PreparedTermBuildPlan,
    ) -> Result<(), ResumeFailure> {
        self.kernel
            .install_parked_pg_demonitor_return(self.pid, reference, plan)
    }

    fn install_return_owned_term(&mut self, value: OwnedTerm) -> Result<(), ResumeFailure> {
        self.kernel
            .install_parked_trap_owned_return(self.pid, value)
    }

    fn install_return_owned_term_build(
        &mut self,
        value: OwnedTerm,
        plan: dreamvm_term::PreparedTermBuildPlan,
    ) -> Result<(), ResumeFailure> {
        self.kernel
            .install_parked_trap_owned_return_build(self.pid, value, plan)
    }

    fn install_raise_term(
        &mut self,
        class: ExceptionClass,
        plan: dreamvm_term::PreparedTermBuildPlan,
    ) -> Result<(), ResumeFailure> {
        self.kernel
            .install_parked_trap_fresh_exception(self.pid, class, plan)
    }

    fn install_raise_owned_terms_build(
        &mut self,
        class: ExceptionClass,
        values: Vec<OwnedTerm>,
        plan: dreamvm_term::PreparedTermBuildPlan,
    ) -> Result<(), ResumeFailure> {
        self.kernel
            .install_parked_trap_owned_fresh_exception(self.pid, class, values, plan)
    }

    fn install_raise_owned_exception(
        &mut self,
        exception: dreamvm_error::OwnedException,
    ) -> Result<(), ResumeFailure> {
        self.kernel
            .install_parked_trap_exception(self.pid, exception)
    }
}

/// Retire one consumed native-resume owner without letting its destructor
/// unwind the scheduler thread.
///
/// A panic payload may itself have a hostile destructor. Catch that second
/// unwind and forget its replacement payload so the terminal remains final.
#[cfg(feature = "term-heap-kernel-migration")]
fn retire_native_resume_owner<T>(owner: T) -> bool {
    let Err(panic_payload) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(owner)))
    else {
        return false;
    };
    if let Err(second_payload) =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(panic_payload)))
    {
        core::mem::forget(second_payload);
    }
    true
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_inbound_dist_spawn_options(
    options: &dreamvm_resources::SelectedInboundDistSpawnOptions,
    defaults: &dreamvm_process::SpawnDefaults,
    scheduler_count: usize,
) -> Result<dreamvm_process::DistSpawnOptions, Atom> {
    use dreamvm_process::ProcessPriority;
    use dreamvm_resources::SelectedInboundDistSpawnPriority as Priority;

    if options
        .scheduler
        .is_some_and(|scheduler| scheduler > scheduler_count)
    {
        return Err(Atom::known("badopt"));
    }
    let effective_min = options
        .min_heap_size
        .unwrap_or(0)
        .max(defaults.min_heap_size);
    if options.max_heap_size.is_some_and(|max| max < effective_min) {
        return Err(Atom::known("badopt"));
    }
    Ok(dreamvm_process::DistSpawnOptions {
        link: options.link,
        monitor: options.monitor,
        spawn_opts: SpawnOpts {
            min_heap_size: options.min_heap_size,
            priority: options.priority.map(|priority| match priority {
                Priority::Max => ProcessPriority::Max,
                Priority::High => ProcessPriority::High,
                Priority::Normal => ProcessPriority::Normal,
                Priority::Low => ProcessPriority::Low,
            }),
            max_heap_size: options.max_heap_size,
            max_heap_size_kill: options.max_heap_size_kill,
            max_heap_size_error_logger: options.max_heap_size_error_logger,
            max_heap_size_include_shared_binaries: None,
            fullsweep_after: options.fullsweep_after,
            min_bin_vheap_size: options.min_bin_vheap_size,
            message_queue_data_off_heap: options.message_queue_data_off_heap,
            async_dist: options.async_dist,
            pending_work_limits: dreamvm_process::PendingWorkLimits::default(),
        },
    })
}

#[cfg(feature = "term-heap-kernel-migration")]
fn commit_selected_inbound_dist_spawn_rejection(
    state: &mut dreamvm_process::ProcessState,
    admission: dreamvm_process::SelectedDistSpawnReplyAdmission,
    peer_node: NodeName,
    remote_parent: DreamPid,
    request_ref: DreamRef,
    reason: Atom,
) {
    let reply = admission.fill(PendingDistSpawnReply {
        peer_node,
        to: remote_parent,
        request_id: request_ref,
        result: None,
        error_reason: reason,
        link_setup: false,
        monitor_setup: false,
    });
    state.commit_selected_dist_spawn_reply(reply);
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_spawn_argument_plan(arity: usize) -> Result<PreparedTermBuildPlan, ()> {
    PreparedTermBuildPlan::build(arity, move |builder, roots| {
        let mut arguments = Vec::new();
        arguments
            .try_reserve_exact(arity)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        for ordinal in 0..arity {
            let root = roots
                .get(ordinal)
                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
            arguments.push(builder.existing(root)?);
        }
        let arguments = builder.tuple(&arguments)?;
        builder.select_result(arguments)
    })
    .map_err(|_| ())
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_spawn_terminal_plan(
    header: &crate::resident_store::PendingBeamIntentHeader,
) -> Result<PreparedTermBuildPlan, ()> {
    use crate::resident_store::PendingBeamIntentHeader;

    match header {
        PendingBeamIntentHeader::Mfa {
            module,
            function,
            arity,
        } => {
            let module = module.atom().clone();
            let function = function.atom().clone();
            let arity = *arity;
            PreparedTermBuildPlan::build(arity, move |builder, roots| {
                let mut arguments = builder.nil()?;
                for ordinal in (0..arity).rev() {
                    let root = roots
                        .get(ordinal)
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                    let argument = builder.existing(root)?;
                    arguments = builder.cons(argument, arguments)?;
                }
                let module = builder.atom(module)?;
                let function = builder.atom(function)?;
                let info = builder.nil()?;
                let frame = builder.tuple(&[module, function, arguments, info])?;
                let nil = builder.nil()?;
                let stacktrace = builder.cons(frame, nil)?;
                let undef = builder.atom(Atom::known("undef"))?;
                let reason = builder.tuple(&[undef, stacktrace])?;
                builder.select_result(reason)
            })
            .map_err(|_| ())
        }
        PendingBeamIntentHeader::BadArityFun => {
            PreparedTermBuildPlan::build(1, |builder, roots| {
                let closure = builder.existing(
                    roots
                        .first()
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?;
                let nil = builder.nil()?;
                let application = builder.tuple(&[closure, nil])?;
                let badarity = builder.atom(Atom::known("badarity"))?;
                let reason = builder.tuple(&[badarity, application])?;
                builder.select_result(reason)
            })
            .map_err(|_| ())
        }
        PendingBeamIntentHeader::BadFunTuple => {
            PreparedTermBuildPlan::build(1, |builder, roots| {
                let tuple = builder.existing(
                    roots
                        .first()
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?;
                let badfun = builder.atom(Atom::known("badfun"))?;
                let cause = builder.tuple(&[badfun, tuple])?;
                let erlang = builder.atom(Atom::known("erlang"))?;
                let apply = builder.atom(Atom::known("apply"))?;
                let arity = builder.small(2)?;
                let nil = builder.nil()?;
                let frame = builder.tuple(&[erlang, apply, arity, nil])?;
                let nil = builder.nil()?;
                let stacktrace = builder.cons(frame, nil)?;
                let reason = builder.tuple(&[cause, stacktrace])?;
                builder.select_result(reason)
            })
            .map_err(|_| ())
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedMailboxAwaitServiceOutcome {
    Complete,
    Progress,
    Retry,
}

impl Scheduler {
    /// Enforce queue backstops for fiber process homes before their poller can
    /// consume a delivery. Fibers do not pass through the ordinary bytecode
    /// slot epilogue or the Rust-host registry, so this is their corresponding
    /// scheduler boundary.
    pub(super) fn enforce_fiber_pending_work_limits(&mut self) {
        let defaults = self.kernel.state().pending_work_defaults().get();
        if defaults.is_empty() && !self.kernel.has_pending_work_limited_residents() {
            return;
        }
        let candidates: Vec<_> = if defaults.is_empty() {
            self.kernel.pending_work_limited_pids()
        } else {
            self.kernel.resident_pids()
        };
        let fibers: Vec<_> = candidates
            .into_iter()
            .filter(|pid| {
                self.kernel
                    .with_resident(pid, |process| process.flags.is_fiber)
                    .unwrap_or(false)
            })
            .collect();
        for pid in fibers {
            let overflow = self
                .kernel
                .with_resident(&pid, |process| {
                    let limits = defaults.tightened_with(process.pending_work_limits());
                    let signal_limit = limits.pending_signals();
                    let message_limit = limits.pending_messages();
                    signal_limit
                        .filter(|limit| process.pending_signal_len() as u64 >= limit.get())
                        .map(|limit| (dreamvm_process::PendingWorkKind::PendingSignals, limit))
                        .or_else(|| {
                            message_limit
                                .filter(|limit| process.pending_message_len() as u64 >= limit.get())
                                .map(|limit| {
                                    (dreamvm_process::PendingWorkKind::PendingMessages, limit)
                                })
                        })
                })
                .flatten();
            let Some((kind, cap)) = overflow else {
                continue;
            };
            // Re-read residency here rather than trusting the candidate list:
            // an earlier iteration's termination can have retired this pid.
            let Some(pid) = self.kernel.resident_pid(&pid) else {
                continue;
            };
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            {
                let reason_name = match kind {
                    dreamvm_process::PendingWorkKind::PendingSignals => "signal_queue_overflow",
                    dreamvm_process::PendingWorkKind::PendingMessages => "message_queue_overflow",
                };
                let atom = self
                    .env
                    .atom_table
                    .intern(reason_name)
                    .expect("atom table cap");
                let reason = Term::tuple(vec![Term::atom_indexed(atom), Term::int(i64::from(cap))]);
                self.terminate_process_immediately(&pid, ExitReason::Abnormal(reason));
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            self.terminate_pending_work_overflow_immediately(&pid, kind, cap);
        }
    }

    /// Total wedge-sentinel detections on this scheduler in debug builds.
    ///
    /// A nonzero value means some producer flipped a process `Runnable` without
    /// enqueueing it and the sentinel had to recover it. A correct slot leaves
    /// this unchanged. Used by the wakeup-loss-wedge regression test; the
    /// sentinel and this counter are both `#[cfg(debug_assertions)]`.
    #[cfg(debug_assertions)]
    pub fn wedge_detection_count(&self) -> u64 {
        self.wedge_detections
    }

    /// Route a generic event wake for a fiber without scheduling its synthetic
    /// bytecode tail. Returns `true` when `pid` is a live fiber trap and the
    /// ordinary process-wakeup path must stop.
    pub(crate) fn route_fiber_trap_wake(&mut self, pid: &DreamPid) -> bool {
        let (fiber_trap, wake_eligible, runnable, observable_exit) = self
            .kernel
            .with_resident(pid, |process| {
                (
                    process.flags.is_fiber && process.pending_trap.is_some(),
                    process.wake_eligible(),
                    process.status == ProcessStatus::Runnable,
                    process.has_pending_observable_exit(),
                )
            })
            .unwrap_or((false, false, false, false));
        if !fiber_trap {
            return false;
        }

        // A fiber's synthetic bytecode tail must never be scheduled while its
        // body trap is live. Events make the trap pollable; they do not make the
        // process bytecode-runnable. Some delivery paths pre-flip a mailbox wait,
        // so restore the authoritative state before publishing the trap.
        if observable_exit {
            self.interrupt_trap_with_exit_signal(pid);
        } else if wake_eligible || runnable {
            // Monitor DOWN and trapping-link EXIT arrive as signals. A fiber
            // has no interpreter receive loop to fold them before its parked
            // operation scans the mailbox, so do that owner-thread work at
            // the wake boundary. Without this step a gen_call or multi_call
            // awakened by its server's real exit polls once against an empty
            // mailbox and becomes event-idle forever with the DOWN still
            // queued as a signal.
            self.drain_native_process_signals(pid);
            self.kernel.with_rescheduled_resident_mut(pid, |process| {
                process.status = ProcessStatus::TrapWaiting;
            });
            if self
                .kernel
                .with_resident(pid, dreamvm_process::Process::has_deferred_message_builders)
                .unwrap_or(false)
            {
                // Do not let the fiber inspect messages that arrived after the
                // placeholder. The wrapper queued the next bounded build turn.
                return true;
            }
            if self.kernel.with_resident(pid, |_| ()).is_some() {
                self.kernel
                    .with_resident_ops(|residents| residents.publish_pending_trap(pid));
            }
        }
        true
    }

    /// Drain ProcessState wake nominations into Store run lanes.
    ///
    /// Drains pending wake nominations and queues any BEAM resident that
    /// needs scheduler attention. Called at slot entry from `run_one`, after
    /// `expire_timers` and before the next Store lease selection.
    ///
    /// # Producer contract
    ///
    /// `pending_wakeups` is pushed by two categories of producer:
    ///
    /// **Category A -- pre-flipped (status already changed before push)**
    /// - `expire_timers` (`ReceiveTimeout`): flips `Waiting -> Runnable`,
    ///   records the resume IP, then pushes.
    ///   (`dreamvm-process/src/table.rs::expire_timers`)
    /// - `expire_timers` (message delivery): flips `Waiting -> Runnable`
    ///   then pushes if the target was `Waiting`.
    ///   (`dreamvm-process/src/table.rs::expire_timers`)
    /// - `deliver_external`: flips `Waiting -> Runnable` then pushes.
    ///   (`dreamvm-process/src/table.rs::deliver_external`)
    /// - `exit_process` cascade: sets `Exiting` then pushes linked / monitor
    ///   observers. (`dreamvm-sched/src/lib.rs::exit_process`)
    ///
    /// **Category B -- status not pre-flipped (still `Waiting` at push time)**
    /// - `apply_dist_events` (Exit, Link, MonitorP, Unlink, MonitorPExit,
    ///   SetGroupLeader, MonitorPName): pushes signal into process queue then
    ///   pushes pid into `pending_wakeups` without flipping.
    ///   (`dreamvm-sched/src/lib.rs::apply_dist_events`)
    ///
    /// The per-slot `wakeups` and `signal_wakeups` drains in `run_one` are a
    /// DIFFERENT path: producers there leave status `Waiting` and push directly
    /// onto `ctx.wakeups` or `ctx.signal_wakeups` (BIF-slot-local vecs), and
    /// the scheduler drains them immediately after the slot completes, flipping
    /// `Waiting -> Runnable` at that point. Those vectors do not go through
    /// `pending_wakeups`.
    ///
    /// The two paths are complementary:
    /// - `pending_wakeups` / `drain_resident_signal_wakeups`: for events that fire
    ///   outside a slot (timer expiry, dist events at slot entry, exit cascades
    ///   after a slot completes). The scheduler is the authority on the status
    ///   flip for Category B producers; Category A producers pre-flip because
    ///   they need the flip to be atomic with other state changes (e.g. timer
    ///   fires recording the resume IP on the process before pushing).
    /// - `ctx.wakeups` / `ctx.signal_wakeups`: for events fired inside a slot
    ///   (op_send, signal BIFs like bif_link/bif_unlink/bif_monitor). Producers
    ///   keep status `Waiting` and rely on the post-slot drain to flip.
    ///
    /// # Which states this drain handles
    ///
    /// | State        | Parked? | Action here                                    |
    /// |--------------|---------|------------------------------------------------|
    /// | `Waiting`    | yes     | Flip -> Runnable + enqueue (Category B producers + any pre-flip gap) |
    /// | `Runnable`   | no      | Enqueue only (Category A pre-flipped; also catches recovered wedges) |
    /// | `Exiting`    | n/a     | Enqueue so the scheduler drives exit_process   |
    /// | `Running`    | no      | Skip: already in a slot, will drain at LoopRec |
    /// | `TrapWaiting`| yes     | Skip unless mailbox-aware or interrupted by an observable exit |
    /// | `Created`    | no      | Skip: spawn-intent drain handles this          |
    /// | `Exited`     | n/a     | Skip: already removed from the Store           |
    ///
    /// OTP: `erts_proc_notify_new_sig` in `erl_proc_sig_queue.c` is the
    /// unified "signal-enqueued, schedule if parked" gate. DREAM splits it
    /// across this drain (for out-of-slot events) and the per-slot
    /// `signal_wakeups` drain (for in-slot BIF calls).
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub(super) fn drain_resident_signal_wakeups(&mut self) {
        // Take the list by value so the loop body can freely re-borrow the
        // process kernel. `drain` (not `into_iter`) keeps its capacity; hand it
        // back afterwards so steady-state slots
        // reuse one allocation instead of reallocating pending_wakeups from zero.
        let mut pending = self.kernel.take_pending_wakeups();
        for pid in pending.drain(..) {
            #[cfg(feature = "term-heap-kernel-migration")]
            if self.kernel.resident_has_pending_owner_exit(&pid) {
                continue;
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            if (self
                .kernel
                .resident_has_pending_lexical_semantic_service(&pid)
                || self
                    .kernel
                    .resident_has_pending_receive_removal_service(&pid))
                && !self.kernel.resident_has_staged_high_priority_signal(&pid)
            {
                // The semantic Service is the process-local ingress cutoff.
                // Leave ordinary staged work untouched until the same-IP body
                // settles. A direct kill remains the sole stronger producer.
                continue;
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            match self.kernel.drain_selected_resident_staging(&pid) {
                crate::process_kernel::ResidentStagedDrainOutcome::Missing => continue,
                crate::process_kernel::ResidentStagedDrainOutcome::PendingSpawn
                | crate::process_kernel::ResidentStagedDrainOutcome::Parked => {
                    self.nominate_selected_resident_service(&pid, 0);
                    continue;
                }
                crate::process_kernel::ResidentStagedDrainOutcome::Fatal(fatal) => {
                    self.kernel.finish_resident_staged_fatal(&pid, fatal);
                    continue;
                }
                crate::process_kernel::ResidentStagedDrainOutcome::Drained {
                    retirement_incident,
                } => {
                    if retirement_incident {
                        tracing::error!(
                            target: "dreamvm_sched::staged_delivery",
                            "staged delivery committed after contained owner retirement panic"
                        );
                    }
                }
                crate::process_kernel::ResidentStagedDrainOutcome::IntrospectBoundary {
                    retirement_incident,
                } => {
                    if retirement_incident {
                        tracing::error!(
                            target: "dreamvm_sched::staged_delivery",
                            "introspection prefix committed after contained owner retirement panic"
                        );
                    }
                    if !self.finish_drained_resident_signal_wakeup(&pid, true) {
                        self.nominate_selected_resident_service(&pid, 0);
                    }
                    continue;
                }
            }
            if !self.finish_drained_resident_signal_wakeup(&pid, false) {
                #[cfg(feature = "term-heap-kernel-migration")]
                self.nominate_selected_resident_service(&pid, 0);
            }
        }
        // `pending` is now empty but retains its capacity; give it back so the
        // next slot's wakeups reuse the allocation. If the loop body enqueued
        // fresh wakeups into the field, those are kept and this buffer dropped.
        self.kernel.restore_wakeups_buffer(pending);
    }

    /// Drive at most one exact-generation resident action under its owner.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(super) fn drain_resident_signal_wakeups(&mut self) {
        let frontier = self.kernel.pending_resident_action_len();
        for _ in 0..frontier {
            let Some(pid) = self.kernel.pending_resident_action_front() else {
                break;
            };
            if self.kernel.resident_has_pending_owner_exit(&pid) {
                break;
            }
            if self.kernel.resident_has_pending_service(&pid)
                && !(self.kernel.resident_has_staged_high_priority_signal(&pid)
                    || self.kernel.resident_has_staged_system_task_request(&pid))
            {
                break;
            }
            let outcome = self.kernel.drain_selected_resident_staging(&pid);
            match outcome {
                crate::process_kernel::ResidentStagedDrainOutcome::Missing => {}
                crate::process_kernel::ResidentStagedDrainOutcome::PendingSpawn
                | crate::process_kernel::ResidentStagedDrainOutcome::Parked => {
                    break;
                }
                crate::process_kernel::ResidentStagedDrainOutcome::Fatal(fatal) => {
                    self.kernel.finish_resident_staged_fatal(&pid, fatal);
                }
                crate::process_kernel::ResidentStagedDrainOutcome::Drained {
                    retirement_incident,
                } => {
                    if retirement_incident {
                        tracing::error!(
                            target: "dreamvm_sched::staged_delivery",
                            "staged delivery committed after contained owner retirement panic"
                        );
                    }
                    if self
                        .kernel
                        .with_resident(&pid, |process| process.has_pending_system_task_signal())
                        .unwrap_or(false)
                    {
                        self.nominate_selected_resident_service(&pid, 0);
                    }
                }
                crate::process_kernel::ResidentStagedDrainOutcome::IntrospectBoundary {
                    retirement_incident,
                } => {
                    if retirement_incident {
                        tracing::error!(
                            target: "dreamvm_sched::staged_delivery",
                            "introspection prefix committed after contained owner retirement panic"
                        );
                    }
                    break;
                }
            }
        }
    }

    /// Apply the full holder and status wake policy after arrival is drained.
    /// `false` retains selected signal-fold or system-task work behind its
    /// purpose-bound service retry rather than an allocating ordinary wake.
    fn finish_drained_resident_signal_wakeup(
        &mut self,
        pid: &DreamPid,
        service_authority: bool,
    ) -> bool {
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let _ = service_authority;
        #[cfg(feature = "term-heap-kernel-migration")]
        let service_already_pending = self.kernel.resident_has_pending_service(pid);
        #[cfg(feature = "term-heap-kernel-migration")]
        let may_service_selected_tasks = service_authority || !service_already_pending;
        let Some((status, wake_eligible)) = self.kernel.with_resident(pid, |process| {
            (process.status.clone(), process.wake_eligible())
        }) else {
            return true;
        };
        let execution_kind = self.kernel.resident_execution_kind(pid);
        if matches!(
            execution_kind,
            Some(crate::resident_store::ResidentExecutionKind::PendingSpawn)
        ) {
            return false;
        }

        if !matches!(
            execution_kind,
            Some(crate::resident_store::ResidentExecutionKind::Beam)
        ) {
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            self.drain_taskless_process_work(pid);
            #[cfg(feature = "term-heap-kernel-migration")]
            self.drain_taskless_process_work_with_service(pid, may_service_selected_tasks);
            let _ = self.route_fiber_trap_wake(pid);
            #[cfg(feature = "term-heap-kernel-migration")]
            return !may_service_selected_tasks
                || !self
                    .kernel
                    .with_resident(
                        pid,
                        dreamvm_process::Process::has_pending_selected_system_tasks,
                    )
                    .unwrap_or(false);
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            return true;
        }

        // A fiber remains trap-parked while it waits. Message, DOWN, and
        // timer producers use the ordinary wakeup queue, but waking a
        // fiber means publishing its trap for one readiness check, not
        // putting its synthetic bytecode entry back on the run queue.
        // Some delivery paths pre-flip a wake-eligible process to
        // `Runnable`; restore the fiber's authoritative `TrapWaiting`
        // state before publishing it.
        if self.route_fiber_trap_wake(pid) {
            return true;
        }
        #[cfg(feature = "term-heap-kernel-migration")]
        if status == ProcessStatus::TrapWaiting
            && self
                .kernel
                .with_resident(pid, |process| {
                    process.selected_mailbox_await_status().is_some()
                })
                .unwrap_or(false)
        {
            self.nominate_selected_receive_removal_service(pid, 0);
            return true;
        }
        #[cfg(feature = "term-heap-kernel-migration")]
        if may_service_selected_tasks
            && self
                .kernel
                .with_resident(pid, |process| {
                    process.has_pending_selected_introspect_signal()
                        || process.has_pending_system_task_signal()
                })
                .unwrap_or(false)
        {
            match self.fold_parked_signals(pid) {
                ParkedFoldOutcome::Drained => {}
                ParkedFoldOutcome::Yielded => return false,
                ParkedFoldOutcome::Terminated => return true,
            }
            if self
                .kernel
                .with_resident(
                    pid,
                    dreamvm_process::Process::has_pending_selected_system_tasks,
                )
                .unwrap_or(false)
            {
                return self.service_selected_parked_system_tasks(pid);
            }
        }
        #[cfg(feature = "term-heap-kernel-migration")]
        if may_service_selected_tasks
            && self
                .kernel
                .with_resident(
                    pid,
                    dreamvm_process::Process::has_pending_selected_system_tasks,
                )
                .unwrap_or(false)
        {
            return self.service_selected_parked_system_tasks(pid);
        }
        #[cfg(feature = "term-heap-kernel-migration")]
        if service_authority
            && status == ProcessStatus::Waiting
            && self
                .kernel
                .with_resident(pid, dreamvm_process::Process::has_pending_signals)
                .unwrap_or(false)
        {
            // `ResidentSignalServiceBoundary` parks a running interpreter at
            // the same instruction and nominates this exact General service.
            // Arrival draining alone only folds an `ArrivalOwnerClaim` into
            // the resident Inbox; it cannot consume a signal that was already
            // resident when a completed tail continuation reached its return
            // boundary. Settle that resident prefix before waking the same IP,
            // or the interpreter and General service can hand the unchanged
            // signal back and forth forever.
            match self.fold_parked_signals(pid) {
                ParkedFoldOutcome::Drained => {}
                ParkedFoldOutcome::Yielded => return false,
                ParkedFoldOutcome::Terminated => return true,
            }
        }
        match status {
            // Wake-eligible: a plain `Waiting` (Category B producer) OR a
            // mailbox-aware trap (`TrapWaiting` + `trap_wants_mailbox`). The
            // guard catches the latter before the `TrapWaiting` arm below so a
            // mailbox-aware trap wakes on message/DOWN like `Waiting` rather
            // than being confined to the EXIT-only trap arm.
            _ if wake_eligible => {
                // Status not pre-flipped. Flip here so Store queuing sees
                // Runnable and can link the resident.
                self.kernel.with_rescheduled_resident_mut(pid, |proc| {
                    proc.status = ProcessStatus::Runnable;
                });
                // Fault-injection seam (test-only, compiled OUT in the default
                // build via the `fault-inject` feature): stall between the
                // Waiting -> Runnable flip and Store lane linking, so a
                // concurrent thread can observe the Runnable status while the pid
                // is still absent from the run queue (the wedge TOCTOU), or
                // re-home the target in the gap.
                #[cfg(feature = "fault-inject")]
                dreamvm_resources::fault_inject::point(
                    dreamvm_resources::fault_inject::Point::AfterStatusFlipBeforeWake,
                );
                // If this wakeup came from a `receive ... after` timer
                // firing, advance the IP to the `after` clause before
                // re-enqueueing (timer expiry records the resume IP on
                // the process before pushing to pending_wakeups).
                self.resume_after_timeout(pid);
            }
            ProcessStatus::Runnable => {
                // Category A producer already flipped status. Just enqueue.
                // resume_after_timeout is still needed: the ReceiveTimeout
                // arm of expire_timers sets receive_timed_out before pushing.
                self.resume_after_timeout(pid);
                self.kernel.ensure_beam_queued(pid, false);
            }
            ProcessStatus::Exiting(_) => {
                // Exit cascade: the process is dying and needs the scheduler
                // to drive its exit_process sweep.
                self.kernel.ensure_beam_queued(pid, false);
            }
            ProcessStatus::Suspended => {
                // OTP keeps a suspended process off the ordinary run queue,
                // but its owning scheduler still handles process signals and
                // system tasks. This path never dispatches the saved BEAM
                // task or scans ordinary mailbox messages.
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                self.service_suspended_process_signals(pid);
                #[cfg(feature = "term-heap-kernel-migration")]
                if !self
                    .service_suspended_process_signals_with_service(pid, may_service_selected_tasks)
                {
                    return false;
                }
                #[cfg(feature = "term-heap-kernel-migration")]
                if self
                    .kernel
                    .with_resident(
                        pid,
                        dreamvm_process::Process::has_pending_selected_system_tasks,
                    )
                    .unwrap_or(false)
                {
                    return !may_service_selected_tasks;
                }
            }
            ProcessStatus::TrapWaiting => {
                // A trap-parked process must not wake on an ordinary
                // message or DOWN signal. It resumes only when its trap
                // future resolves (`resume_completed_traps`). Fatal exits
                // interrupt immediately. DREAM also interrupts a direct
                // `exit/2` so a supervised accept loop can shut down
                // promptly. A trapped linked exit stays queued until the I/O
                // completes, matching OTP ordering. For example, this lets
                // an HTTP callback finish sending its final body chunk
                // before observing its linked parent's exit.
                let interrupt = self
                    .kernel
                    .with_resident(pid, |p| p.has_pending_trap_interrupt_exit())
                    .unwrap_or(false);
                if interrupt {
                    self.interrupt_trap_with_exit_signal(pid);
                } else {
                    #[cfg(feature = "term-heap-kernel-migration")]
                    if self
                        .kernel
                        .with_resident(pid, |process| process.has_pending_system_task_signal())
                        .unwrap_or(false)
                    {
                        match self.fold_parked_signals(pid) {
                            ParkedFoldOutcome::Drained => {}
                            ParkedFoldOutcome::Yielded => return false,
                            ParkedFoldOutcome::Terminated => return true,
                        }
                    }
                    if self
                        .kernel
                        .with_resident(pid, |process| {
                            process.has_pending_process_liveness_barrier()
                        })
                        .unwrap_or(false)
                    {
                        self.service_parked_process_liveness(pid);
                    }
                }
                #[cfg(feature = "term-heap-kernel-migration")]
                if self
                    .kernel
                    .with_resident(
                        pid,
                        dreamvm_process::Process::has_pending_selected_system_tasks,
                    )
                    .unwrap_or(false)
                {
                    return !may_service_selected_tasks
                        || self.service_selected_parked_system_tasks(pid);
                }
                // With no interrupting exit, ordinary signals
                // and trapped linked exits are observed after I/O resumes.
            }
            ProcessStatus::Hibernated => {
                #[cfg(feature = "term-heap-kernel-migration")]
                if self
                    .kernel
                    .with_resident(pid, |process| {
                        process.has_high_priority_signal()
                            || process.has_pending_system_task_signal()
                    })
                    .unwrap_or(false)
                {
                    match self.fold_parked_signals(pid) {
                        ParkedFoldOutcome::Drained => {}
                        ParkedFoldOutcome::Yielded => return false,
                        ParkedFoldOutcome::Terminated => return true,
                    }
                }
                let has_pending_process_liveness = self
                    .kernel
                    .with_resident(pid, |process| {
                        process.has_pending_process_liveness_barrier()
                    })
                    .unwrap_or(false);
                if has_pending_process_liveness {
                    self.service_parked_process_liveness(pid);
                }
                #[cfg(feature = "term-heap-kernel-migration")]
                if self
                    .kernel
                    .with_resident(
                        pid,
                        dreamvm_process::Process::has_pending_selected_system_tasks,
                    )
                    .unwrap_or(false)
                {
                    return !may_service_selected_tasks
                        || self.service_selected_parked_system_tasks(pid);
                }
            }
            // Running: already in a slot -- signal will be drained at its
            //   next LoopRec boundary; no re-enqueue needed.
            // Created: spawn-intent drain handles this.
            // Exited: already removed from the Store, so wake is a no-op.
            _ => {}
        }
        true
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    pub(super) fn nominate_selected_resident_service(&mut self, pid: &DreamPid, attempt: u8) {
        let delay = if attempt == 0 {
            0
        } else {
            crate::process_kernel::selected_owner_exit_retry_delay_ms(attempt)
        };
        let deadline = dreamvm_timer::now_ms().saturating_add(delay);
        match self
            .kernel
            .nominate_pending_resident_service(pid, attempt, deadline)
        {
            Ok(()) | Err(crate::resident_store::ResidentSeatError::StaleDirectory) => {}
            Err(error) => {
                panic!("a live resident service nomination was pre-reserved: {error:?}")
            }
        }
        self.schedule_timer_wake(delay);
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    pub(super) fn nominate_selected_lexical_semantic_service(
        &mut self,
        pid: &DreamPid,
        attempt: u8,
    ) {
        let delay = if attempt == 0 {
            0
        } else {
            crate::process_kernel::selected_owner_exit_retry_delay_ms(attempt)
        };
        let deadline = dreamvm_timer::now_ms().saturating_add(delay);
        match self
            .kernel
            .nominate_pending_lexical_semantic_service(pid, attempt, deadline)
        {
            Ok(()) | Err(crate::resident_store::ResidentSeatError::StaleDirectory) => {}
            Err(error) => {
                panic!("a lexical semantic Service nomination was pre-reserved: {error:?}")
            }
        }
        self.schedule_timer_wake(delay);
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    pub(super) fn nominate_selected_receive_removal_service(
        &mut self,
        pid: &DreamPid,
        attempt: u8,
    ) {
        let delay = if attempt == 0 {
            0
        } else {
            crate::process_kernel::selected_owner_exit_retry_delay_ms(attempt)
        };
        let deadline = dreamvm_timer::now_ms().saturating_add(delay);
        match self
            .kernel
            .nominate_pending_receive_removal_service(pid, attempt, deadline)
        {
            Ok(()) | Err(crate::resident_store::ResidentSeatError::StaleDirectory) => {}
            Err(error) => {
                panic!("a receive-removal Service nomination was pre-reserved: {error:?}")
            }
        }
        self.schedule_timer_wake(delay);
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn wake_lexical_semantic_service(&mut self, pid: &DreamPid) -> bool {
        if self.kernel.resident_has_pending_owner_exit(pid) {
            return true;
        }
        if !matches!(
            self.kernel.resident_execution_kind(pid),
            Some(crate::resident_store::ResidentExecutionKind::Beam)
        ) {
            return true;
        }
        if self
            .kernel
            .with_resident(pid, |process| process.flags.is_fiber)
            .unwrap_or(false)
        {
            return self.kernel.publish_pending_trap(pid);
        }
        let Some(status) = self
            .kernel
            .with_resident(pid, |process| process.status.clone())
        else {
            return true;
        };
        match status {
            ProcessStatus::Waiting => {
                self.kernel.with_rescheduled_resident_mut(pid, |process| {
                    process.status = ProcessStatus::Runnable;
                });
                self.kernel.ensure_beam_queued(pid, false)
            }
            ProcessStatus::Runnable | ProcessStatus::Exiting(_) => {
                self.kernel.ensure_beam_queued(pid, false)
            }
            ProcessStatus::Exited => true,
            ProcessStatus::Created
            | ProcessStatus::Running
            | ProcessStatus::TrapWaiting
            | ProcessStatus::Hibernated
            | ProcessStatus::Suspended => false,
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn service_selected_mailbox_await(
        &mut self,
        pid: &DreamPid,
    ) -> SelectedMailboxAwaitServiceOutcome {
        if self.kernel.resident_has_pending_owner_exit(pid) {
            return SelectedMailboxAwaitServiceOutcome::Complete;
        }
        match self.fold_parked_signals(pid) {
            ParkedFoldOutcome::Terminated => {
                return SelectedMailboxAwaitServiceOutcome::Complete;
            }
            ParkedFoldOutcome::Yielded => return SelectedMailboxAwaitServiceOutcome::Retry,
            ParkedFoldOutcome::Drained => {}
        }
        if self.kernel.resident_has_pending_owner_exit(pid) {
            return SelectedMailboxAwaitServiceOutcome::Complete;
        }
        if self
            .kernel
            .with_resident(
                pid,
                dreamvm_process::Process::has_pending_selected_system_tasks,
            )
            .unwrap_or(false)
            && !self.service_selected_parked_system_tasks(pid)
        {
            return SelectedMailboxAwaitServiceOutcome::Retry;
        }
        if self.kernel.resident_has_pending_owner_exit(pid) {
            return SelectedMailboxAwaitServiceOutcome::Complete;
        }
        let mailbox_holder = self
            .kernel
            .with_resident(pid, |process| {
                process.selected_mailbox_await_status().is_some()
                    && process.trap_wants_mailbox
                    && process.pending_trap.is_none()
                    && matches!(
                        process.status,
                        ProcessStatus::TrapWaiting | ProcessStatus::Runnable
                    )
            })
            .unwrap_or(false);
        if !mailbox_holder {
            return SelectedMailboxAwaitServiceOutcome::Complete;
        }
        self.kernel.with_rescheduled_resident_mut(pid, |process| {
            process.status = ProcessStatus::TrapWaiting;
        });
        match self.kernel.drive_selected_mailbox_await_for(pid) {
            crate::process_kernel::SelectedMailboxAwaitDrive::Absent
            | crate::process_kernel::SelectedMailboxAwaitDrive::Parked => {
                SelectedMailboxAwaitServiceOutcome::Complete
            }
            crate::process_kernel::SelectedMailboxAwaitDrive::Progress => {
                SelectedMailboxAwaitServiceOutcome::Progress
            }
            crate::process_kernel::SelectedMailboxAwaitDrive::Retry => {
                SelectedMailboxAwaitServiceOutcome::Retry
            }
            crate::process_kernel::SelectedMailboxAwaitDrive::Installed => {
                let _ = self.kernel.ensure_beam_queued(pid, false);
                SelectedMailboxAwaitServiceOutcome::Complete
            }
            crate::process_kernel::SelectedMailboxAwaitDrive::Fatal { incident: None } => {
                self.terminate_process_immediately(pid, ExitReason::SystemLimit);
                SelectedMailboxAwaitServiceOutcome::Complete
            }
            crate::process_kernel::SelectedMailboxAwaitDrive::Fatal {
                incident: Some(incident),
            } => {
                self.terminate_process_immediately_with_incident(
                    pid,
                    ExitReason::SystemLimit,
                    incident,
                );
                SelectedMailboxAwaitServiceOutcome::Complete
            }
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn service_selected_parked_system_tasks(&mut self, pid: &DreamPid) -> bool {
        let pending_gc = self
            .kernel
            .with_resident(pid, dreamvm_process::Process::has_pending_system_gc)
            .unwrap_or(false);
        if pending_gc {
            let requested = self
                .kernel
                .with_resident(pid, |process| process.flags.gc_request)
                .flatten();
            if let Some(mode) = requested {
                let Ok(Some((stats, gc_reductions))) =
                    self.kernel.collect_parked_beam_process(pid, mode)
                else {
                    return false;
                };
                self.env.vm_registries.gc_accounting.record(&stats);
                self.charge_parked_system_reductions(pid, gc_reductions);
            }
            if !matches!(
                self.kernel.complete_parked_selected_system_gc(pid),
                Ok(true)
            ) {
                return false;
            }
        }

        let pending_code = self
            .kernel
            .with_resident(
                pid,
                dreamvm_process::Process::has_pending_system_code_checks,
            )
            .unwrap_or(false);
        if pending_code {
            let Ok(Some(completion)) = self
                .kernel
                .complete_parked_selected_system_code_checks(pid, &self.env.code_server)
            else {
                return false;
            };
            self.charge_parked_system_reductions(pid, completion.reductions);
            if let Some(incident) = completion.publication_incident {
                self.terminate_process_immediately_with_incident(
                    pid,
                    ExitReason::SystemLimit,
                    incident,
                );
                return true;
            }
        }

        let pending_introspect = self
            .kernel
            .with_resident(pid, |process| !process.pending_introspect_is_empty())
            .unwrap_or(false);
        if pending_introspect {
            let trap_parked_requester = self
                .kernel
                .with_resident(pid, |process| {
                    process.status == ProcessStatus::TrapWaiting && process.pending_trap.is_some()
                })
                .unwrap_or(false);
            let resume_target = self
                .kernel
                .with_resident(
                    pid,
                    dreamvm_process::Process::pending_selected_introspect_requires_resume,
                )
                .unwrap_or(false);
            match self.kernel.complete_parked_selected_introspect(pid) {
                Ok(true) => {
                    if resume_target && !trap_parked_requester {
                        self.kernel.with_rescheduled_resident_mut(pid, |process| {
                            process.status = ProcessStatus::Waiting;
                        });
                    }
                    if trap_parked_requester {
                        let _ = self.kernel.publish_pending_trap(pid);
                    }
                }
                Ok(false) => {}
                Err(crate::process_kernel::SelectedIntrospectTargetBuildFailure::Retry) => {
                    return false;
                }
                Err(crate::process_kernel::SelectedIntrospectTargetBuildFailure::Fatal) => {
                    self.terminate_process_immediately(pid, ExitReason::SystemLimit);
                    return true;
                }
                Err(crate::process_kernel::SelectedIntrospectTargetBuildFailure::Contained(
                    incident,
                )) => {
                    self.terminate_process_immediately_with_incident(
                        pid,
                        ExitReason::SystemLimit,
                        incident,
                    );
                    return true;
                }
            }
        }
        true
    }

    /// Drive one bounded FIFO pass over due stable-ingress and system-task
    /// service nominations. Observations remain indexed throughout service, so
    /// unwind or a retryable destination build cannot erase discoverability.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(super) fn drain_pending_resident_services(&mut self) {
        let now = dreamvm_timer::now_ms();
        let candidates = self.kernel.pending_resident_service_len();
        for _ in 0..candidates {
            let Some(observed) = self.kernel.pending_resident_service_due(now) else {
                break;
            };
            let pid = observed.pid().clone();
            if observed.retry.kind
                == crate::resident_store::PendingResidentServiceKind::ReceiveRemoval
                && self
                    .kernel
                    .with_resident(&pid, |process| {
                        process.selected_mailbox_await_status().is_some()
                    })
                    .unwrap_or(false)
            {
                let (next_attempt, delay) = match self.service_selected_mailbox_await(&pid) {
                    SelectedMailboxAwaitServiceOutcome::Complete => {
                        let _ = self.kernel.complete_pending_resident_service(&observed);
                        continue;
                    }
                    SelectedMailboxAwaitServiceOutcome::Progress => (0, 0),
                    SelectedMailboxAwaitServiceOutcome::Retry => {
                        let next_attempt = observed.retry.attempt.saturating_add(1);
                        let delay =
                            crate::process_kernel::selected_owner_exit_retry_delay_ms(next_attempt);
                        (next_attempt, delay)
                    }
                };
                let deadline = now.saturating_add(delay);
                match self
                    .kernel
                    .renew_pending_resident_service(&observed, next_attempt, deadline)
                {
                    Ok(()) | Err(crate::resident_store::ResidentSeatError::StaleDirectory) => {}
                    Err(error) => {
                        panic!("a mailbox-await Service retained Store authority: {error:?}")
                    }
                }
                self.schedule_timer_wake(delay);
                continue;
            }
            if matches!(
                observed.retry.kind,
                crate::resident_store::PendingResidentServiceKind::LexicalSemantic
                    | crate::resident_store::PendingResidentServiceKind::ReceiveRemoval
            ) && !(self.kernel.resident_has_staged_high_priority_signal(&pid)
                || self.kernel.resident_has_staged_system_task_request(&pid))
            {
                if self.wake_lexical_semantic_service(&pid) {
                    let _ = self.kernel.complete_pending_resident_service(&observed);
                    continue;
                }
                let next_attempt = observed.retry.attempt.saturating_add(1);
                let delay = crate::process_kernel::selected_owner_exit_retry_delay_ms(next_attempt);
                let deadline = now.saturating_add(delay);
                match self
                    .kernel
                    .renew_pending_resident_service(&observed, next_attempt, deadline)
                {
                    Ok(()) | Err(crate::resident_store::ResidentSeatError::StaleDirectory) => {}
                    Err(error) => {
                        panic!("a semantic Service retained Store authority: {error:?}")
                    }
                }
                self.schedule_timer_wake(delay);
                continue;
            }
            let completed = match self.kernel.drain_selected_resident_staging(&pid) {
                crate::process_kernel::ResidentStagedDrainOutcome::Missing => true,
                crate::process_kernel::ResidentStagedDrainOutcome::PendingSpawn
                | crate::process_kernel::ResidentStagedDrainOutcome::Parked => false,
                crate::process_kernel::ResidentStagedDrainOutcome::Fatal(fatal) => {
                    let _ = self.kernel.complete_pending_resident_service(&observed);
                    self.kernel.finish_resident_staged_fatal(&pid, fatal);
                    continue;
                }
                crate::process_kernel::ResidentStagedDrainOutcome::Drained {
                    retirement_incident,
                } => {
                    if retirement_incident {
                        tracing::error!(
                            target: "dreamvm_sched::staged_delivery",
                            "resident service committed after contained owner retirement panic"
                        );
                    }
                    if self
                        .kernel
                        .with_resident(&pid, |process| {
                            process.selected_mailbox_await_status().is_some()
                        })
                        .unwrap_or(false)
                    {
                        match self.service_selected_mailbox_await(&pid) {
                            SelectedMailboxAwaitServiceOutcome::Complete => true,
                            SelectedMailboxAwaitServiceOutcome::Retry => false,
                            SelectedMailboxAwaitServiceOutcome::Progress => {
                                match self
                                    .kernel
                                    .renew_pending_resident_service(&observed, 0, now)
                                {
                                    Ok(())
                                    | Err(
                                        crate::resident_store::ResidentSeatError::StaleDirectory,
                                    ) => {}
                                    Err(error) => panic!(
                                        "a progressing mailbox-await Service retained Store authority: {error:?}"
                                    ),
                                }
                                self.schedule_timer_wake(0);
                                continue;
                            }
                        }
                    } else {
                        self.finish_drained_resident_signal_wakeup(&pid, true)
                    }
                }
                crate::process_kernel::ResidentStagedDrainOutcome::IntrospectBoundary {
                    retirement_incident,
                } => {
                    if retirement_incident {
                        tracing::error!(
                            target: "dreamvm_sched::staged_delivery",
                            "resident introspection prefix committed after contained owner retirement panic"
                        );
                    }
                    if self
                        .kernel
                        .with_resident(&pid, |process| {
                            process.selected_mailbox_await_status().is_some()
                        })
                        .unwrap_or(false)
                    {
                        match self.service_selected_mailbox_await(&pid) {
                            SelectedMailboxAwaitServiceOutcome::Complete => true,
                            SelectedMailboxAwaitServiceOutcome::Retry => false,
                            SelectedMailboxAwaitServiceOutcome::Progress => {
                                match self
                                    .kernel
                                    .renew_pending_resident_service(&observed, 0, now)
                                {
                                    Ok(())
                                    | Err(
                                        crate::resident_store::ResidentSeatError::StaleDirectory,
                                    ) => {}
                                    Err(error) => panic!(
                                        "a progressing mailbox-await Service retained Store authority: {error:?}"
                                    ),
                                }
                                self.schedule_timer_wake(0);
                                continue;
                            }
                        }
                    } else {
                        self.finish_drained_resident_signal_wakeup(&pid, true)
                    }
                }
            };

            if completed {
                let _ = self.kernel.complete_pending_resident_service(&observed);
                continue;
            }

            let next_attempt = observed.retry.attempt.saturating_add(1);
            let delay = crate::process_kernel::selected_owner_exit_retry_delay_ms(next_attempt);
            let deadline = now.saturating_add(delay);
            match self
                .kernel
                .renew_pending_resident_service(&observed, next_attempt, deadline)
            {
                Ok(()) | Err(crate::resident_store::ResidentSeatError::StaleDirectory) => {}
                Err(error) => {
                    panic!("a due resident service retained Store authority: {error:?}")
                }
            }
            self.schedule_timer_wake(delay);
        }
    }

    /// Handle typed signal work for one suspended BEAM resident without
    /// publishing its execution task.
    ///
    /// OTP's suspended bit prevents ordinary process execution, not signal
    /// handling. The owner therefore folds signals at this scheduler boundary:
    /// fatal exits take the normal auxiliary teardown path, converting signals
    /// retain their arrival slot, and accepted system tasks run against saved
    /// scheduler-owned state. The process remains `Suspended` unless it dies.
    ///
    /// OTP: `erl_process.c` `schedule()` -- `ERTS_PSFLG_ACTIVE_SYS` overrides
    /// `ERTS_PSFLG_SUSPENDED` in the run decision, so a suspended process is
    /// still picked for `RUNNING_SYS`, runs `erts_proc_sig_handle_incoming`
    /// and `execute_sys_tasks`, and schedules back out without touching
    /// Erlang code.
    pub(crate) fn service_suspended_process_signals(&mut self, pid: &DreamPid) {
        #[cfg(feature = "term-heap-kernel-migration")]
        if self.kernel.resident_has_pending_owner_exit(pid) {
            return;
        }
        #[cfg(feature = "term-heap-kernel-migration")]
        let may_service = !self.kernel.resident_has_pending_service(pid);
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let may_service = true;
        if !self.service_suspended_process_signals_with_service(pid, may_service) {
            #[cfg(feature = "term-heap-kernel-migration")]
            self.nominate_selected_resident_service(pid, 0);
        }
    }

    fn service_suspended_process_signals_with_service(
        &mut self,
        pid: &DreamPid,
        may_service_selected_tasks: bool,
    ) -> bool {
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let _ = may_service_selected_tasks;
        if !self
            .kernel
            .with_resident(pid, |process| process.status == ProcessStatus::Suspended)
            .unwrap_or(false)
        {
            return true;
        }
        if !matches!(
            self.kernel.resident_execution_kind(pid),
            Some(crate::resident_store::ResidentExecutionKind::Beam)
        ) {
            // A suspended resident with no interpreter task (a native host or
            // lifecycle-only record) keeps its pre-existing owner-thread
            // service: the taskless drain converts and applies the same signal
            // stream without any run-queue publication.
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            self.drain_taskless_process_work(pid);
            #[cfg(feature = "term-heap-kernel-migration")]
            self.drain_taskless_process_work_with_service(pid, may_service_selected_tasks);
            #[cfg(feature = "term-heap-kernel-migration")]
            return !may_service_selected_tasks
                || !self
                    .kernel
                    .with_resident(
                        pid,
                        dreamvm_process::Process::has_pending_selected_system_tasks,
                    )
                    .unwrap_or(false);
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            return true;
        }

        match self.fold_parked_signals(pid) {
            ParkedFoldOutcome::Drained => {}
            ParkedFoldOutcome::Yielded => return false,
            ParkedFoldOutcome::Terminated => return true,
        }

        if !self
            .kernel
            .with_resident(pid, |process| process.status == ProcessStatus::Suspended)
            .unwrap_or(false)
        {
            return true;
        }
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        {
            self.serve_suspended_system_gc(pid);
            self.serve_suspended_system_code_checks(pid, pid);
        }
        #[cfg(feature = "term-heap-kernel-migration")]
        if may_service_selected_tasks && !self.service_selected_parked_system_tasks(pid) {
            return false;
        }
        true
    }

    /// Serve an ordered liveness barrier for a process whose continuation must
    /// remain parked.
    ///
    /// The target's arrival owner has already folded the accepted prefix. The
    /// ordinary signal fold therefore observes every prior message and signal
    /// before the barrier. It neither polls nor cancels a pending trap and it
    /// never enters bytecode. A bounded deferred-message build republishes its
    /// own wake, retaining the barrier for the next owner-service turn.
    fn service_parked_process_liveness(&mut self, pid: &DreamPid) {
        let should_serve = self
            .kernel
            .with_resident(pid, |process| {
                matches!(
                    process.status,
                    ProcessStatus::TrapWaiting | ProcessStatus::Hibernated
                ) && process.has_pending_process_liveness_barrier()
            })
            .unwrap_or(false);
        if !should_serve {
            return;
        }
        let _ = self.fold_parked_signals(pid);
    }

    /// Fold every signal queued for the off-slot resident `pid` through the
    /// interpreter's own reduction-boundary signal fold.
    ///
    /// One fold serves both ways a resident can be parked -- held by an
    /// explicit `suspend`, or waiting on an asynchronous operation -- so a
    /// signal means the same thing in both. Every variant keeps its arrival
    /// slot and its documented conversion: trappable exits and monitor DOWNs
    /// become mailbox messages, relationship operations apply to the resident,
    /// and the first fatal exit or port exit surfaces as an uncatchable exit
    /// exception rather than terminating the process inside the fold. The
    /// caller terminates, which keeps the complete auxiliary teardown (owned
    /// ports, ETS tables, resource owners, exit trace) that an off-slot death
    /// needs.
    ///
    /// The fold never enters the dispatch loop: no bytecode runs between a
    /// fatal signal and the death.
    ///
    /// OTP: `erl_proc_sig_queue.c::erts_proc_sig_handle_incoming` folds each
    /// signal it reaches and stops at the one that starts the exit;
    /// `erts_proc_sig_handle_exit` then drains what is left.
    fn fold_parked_signals(&mut self, pid: &DreamPid) -> ParkedFoldOutcome {
        #[cfg(feature = "term-heap-kernel-migration")]
        {
            // Selected signal payloads and live tokens never cross back into
            // the interpreter. The ProcessKernel owns their exact resident
            // fold and any secondary wake publication under Store authority.
            let _ = self
                .kernel
                .drain_native_process_signals_with_service_authority(pid);
            if !self.kernel.resident_is_alive(pid) {
                return ParkedFoldOutcome::Terminated;
            }
            if self
                .kernel
                .with_resident(pid, dreamvm_process::Process::has_pending_signals)
                .unwrap_or(false)
            {
                return ParkedFoldOutcome::Yielded;
            }
            return ParkedFoldOutcome::Drained;
        }

        #[cfg(not(feature = "term-heap-kernel-migration"))]
        {
            let mut secondary_wakeups = Vec::new();
            let scheduler_id = self.scheduler_id().get();
            let atom_table = &self.env.atom_table;
            let result = self
                .kernel
                .with_exact_current_resident_ops(pid, |residents| {
                    let result = dreamvm_interp::service_parked_process_signals(
                        residents,
                        atom_table,
                        &mut secondary_wakeups,
                        scheduler_id,
                        pid,
                    );
                    // `accept_system_task` arms the same one-shot that makes an
                    // in-slot target yield to its scheduler boundary. This target
                    // is already off-slot and its work is served by the caller,
                    // so consume the exact resident-owned one-shot before the
                    // lease returns to the Store.
                    let _ = residents.take_pending_self_system_task();
                    residents.queue_wakeups(secondary_wakeups);
                    result
                })
                .expect("a parked signal fold retains coherent Store authority")
                .expect("a parked signal fold retains its exact resident");

            match result {
                Ok(()) => ParkedFoldOutcome::Drained,
                Err(InterpError::Exception(exception)) => {
                    debug_assert_eq!(exception.class, ExceptionClass::Exit);
                    let reason = OffHeapTerm::detach(&exception.value).into_term();
                    self.terminate_process_immediately(pid, ExitReason::from_exit_term(reason));
                    ParkedFoldOutcome::Terminated
                }
                Err(InterpError::DeferredMessageBuildYielded { reductions }) => {
                    self.charge_parked_system_reductions(pid, reductions);
                    self.kernel
                        .with_resident_ops(|residents| residents.queue_wakeup(pid.clone()));
                    ParkedFoldOutcome::Yielded
                }
                Err(other) => {
                    // Framework invariant, not a reachable bytecode state: the
                    // parked fold has no dispatch loop, so the only error channels
                    // `drain_signals_inner` has are the exit-exception and
                    // deferred-build-yield arms handled above. `Yielded`,
                    // `WaitingForMessage`, `Trapped`, and the other control states
                    // are produced exclusively by instruction dispatch, which this
                    // service never invokes. Reaching this arm means the signal
                    // fold itself changed shape; fail fast per
                    // `docs/stewardship/resilience.md`.
                    panic!("parked signal service returned interpreter control state: {other}")
                }
            }
        }
    }

    fn charge_parked_system_reductions(&mut self, pid: &DreamPid, reductions: u32) {
        let reductions = u64::from(reductions);
        if reductions == 0 {
            return;
        }
        self.env
            .vm_registries
            .runtime_metrics
            .add_reductions(reductions);
        self.kernel.with_resident_mut(pid, |process| {
            process.reductions = process.reductions.saturating_add(reductions);
        });
    }

    /// Run an accepted system GC against the complete parked interpreter root
    /// inventory. Full X and Y extents are deliberate: no bytecode resume point
    /// is consulted while the process is suspended, and over-retention is safe
    /// where a guessed live bound would not be.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn serve_suspended_system_gc(&mut self, pid: &DreamPid) {
        let requested = self
            .kernel
            .with_resident(pid, |process| process.flags.gc_request.is_some())
            .unwrap_or(false);
        if !requested {
            return;
        }

        let mode = self
            .kernel
            .with_resident(pid, |process| process.flags.gc_request)
            .flatten()
            .expect("a requested parked GC retains its exact mode");
        let Ok(Some((stats, gc_reductions))) = self.kernel.collect_parked_beam_process(pid, mode)
        else {
            return;
        };

        let completed = self
            .kernel
            .with_resident_mut(pid, dreamvm_process::Process::drain_pending_system_gc)
            .unwrap_or_default();
        self.env.vm_registries.gc_accounting.record(&stats);
        self.charge_parked_system_reductions(pid, gc_reductions);
        for request in completed {
            let reply = Term::tuple(vec![
                Term::atom(erly_symbols::Atom::known("garbage_collect")),
                request.request_id.into_term(),
                Term::atom(erly_symbols::Atom::known("true")),
            ]);
            let _ = self.kernel.with_resident_ops(|residents| {
                residents.deliver_send(pid, &Term::pid(request.requester), &reply, true)
            });
        }
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn serve_suspended_system_code_checks(&mut self, pid: &DreamPid, resident_pid: &DreamPid) {
        let requests = self
            .kernel
            .with_resident_ops(|residents| residents.take_pending_system_code_checks(pid))
            .unwrap_or_default();
        for request in requests {
            let module = Term::atom_indexed(request.module);
            let (result, reductions) = self.check_process_code_from_task(resident_pid, &module);
            self.charge_parked_system_reductions(pid, reductions);
            let reply = Term::tuple(vec![
                Term::atom(erly_symbols::Atom::known("check_process_code")),
                request.request_id.into_term(),
                result,
            ]);
            let _ = self.kernel.with_resident_ops(|residents| {
                residents.deliver_send(pid, &Term::pid(request.requester), &reply, true)
            });
        }
    }

    /// Reclaim transient BEAM apply runners whose owning fiber has exited.
    pub(super) fn drain_fiber_apply_cancels(&mut self) {
        for runner in self.kernel.take_pending_fiber_apply_cancels() {
            if let Some(key) = self.apply_result_route_key(&runner) {
                self.io.apply_result_routes.remove(&key);
            }
            self.terminate_process_immediately(&runner, ExitReason::Kill);
        }
    }

    /// Drain the persistent [`DistInbox`] and apply queued events.
    ///
    /// Called at slot entry from [`Self::run_one`], after
    /// `resume_completed_traps` and before the next Store lease. The default
    /// runtime swaps out the complete pending batch. The selected
    /// runtime withdraws one exact FIFO head and restores it when destination
    /// publication needs another scheduler pass. Later distribution effects
    /// therefore cannot overtake an unpublished message.
    ///
    /// The inbox uses a short critical section to swap out the pending batch.
    /// Event handling happens after the lock has been released.
    pub(super) fn drain_dist_inbox(&mut self) {
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        {
            let events = self.io.dist_inbox_rx.drain();
            if !events.is_empty() {
                self.apply_dist_events(events);
            }
        }

        #[cfg(feature = "term-heap-kernel-migration")]
        if let Some(event) = self.io.dist_inbox_rx.take_front()
            && let Err(event) = self.apply_selected_dist_event(event)
        {
            self.io.dist_inbox_rx.restore_front(event);
        }
    }

    /// Drain selected arrival notices, exact PID controls, and raw controls.
    ///
    /// Arrival notices and exact controls are coherently re-resolved before any
    /// resident action. Raw records retain default compatibility and the
    /// scheduler controls which intentionally remain outside PID ingress.
    ///
    /// Called at slot entry from [`Self::run_one`], ordered alongside
    /// [`Self::drain_dist_inbox`] / [`Self::drain_host_ops`] and before
    /// Store lease selection, so a signal that unparks a target this slot is on
    /// a run lane before the `Drained` check. Draining swaps out the pending
    /// batch under a short lock and applies it after releasing the lock. A
    /// single-scheduler VM has no sibling producer, so the inbox stays empty.
    ///
    /// Returns whether any signal was applied. The caller uses that to decide
    /// whether this slot must re-poll trap completions: several arms here
    /// (`IntrospectReply`, the `{io_reply, Ref, _}` intercept a staged delivery
    /// runs) resolve a trapped process's reply slot, and the slot's earlier
    /// `resume_completed_traps` pass has already run by the time they do.
    pub(super) fn drain_scheduler_inbox(&mut self) -> bool {
        let mut applied = false;
        #[cfg(feature = "term-heap-kernel-migration")]
        if let Some(notice) = self.io.arrival_inbox_rx.take_front() {
            applied = true;
            #[cfg(feature = "test-observability")]
            self.work_observation.record_cross_home_process_signal();
            self.apply_arrival_notice(notice);
        }
        let routed = self.io.routed_pid_inbox_rx.drain();
        for signal in routed {
            applied = true;
            #[cfg(feature = "test-observability")]
            self.authority_observation.record_wake_drain();
            #[cfg(feature = "test-observability")]
            self.work_observation.record_cross_home_process_signal();
            self.apply_routed_pid_signal(signal);
        }
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        {
            let signals = self.io.sched_inbox_rx.drain();
            for signal in signals {
                applied = true;
                #[cfg(feature = "test-observability")]
                if matches!(&signal, CrossSchedSignal::Wake { .. }) {
                    self.authority_observation.record_wake_drain();
                }
                #[cfg(feature = "test-observability")]
                if Self::is_forwardable_cross_sched(&signal) {
                    self.work_observation.record_cross_home_process_signal();
                }
                self.apply_cross_sched_signal(signal);
            }
        }
        #[cfg(feature = "term-heap-kernel-migration")]
        if let Some(signal) = self.io.sched_inbox_rx.take_front() {
            applied = true;
            #[cfg(feature = "test-observability")]
            if Self::is_forwardable_cross_sched(&signal) {
                self.work_observation.record_cross_home_process_signal();
            }
            self.apply_cross_sched_signal(signal);
        }
        applied
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn apply_arrival_notice(&mut self, notice: dreamvm_process::ArrivalWakeNotice) {
        let notice = match self.kernel.state().re_resolve_pid_route(notice.route()) {
            PidRouteRelation::Current => notice,
            PidRouteRelation::Superseded { current } => match notice.restamp(current) {
                Ok(notice) => notice,
                Err(notice) => {
                    self.retire_arrival_notice(notice);
                    return;
                }
            },
            PidRouteRelation::NotLive
            | PidRouteRelation::StaleGeneration
            | PidRouteRelation::StaleProducer
            | PidRouteRelation::FutureEpoch
            | PidRouteRelation::CorruptTransition
            | PidRouteRelation::UnexpectedMoving => {
                self.retire_arrival_notice(notice);
                return;
            }
        };
        let Some(claim) = notice.into_owner_claim() else {
            return;
        };
        self.kernel.with_resident_owner(|owner| {
            dreamvm_process::ResidentOwner::commit_arrival_owner_claim(owner, claim)
        });
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn retire_arrival_notice(&mut self, notice: dreamvm_process::ArrivalWakeNotice) {
        let retired = notice.retire_for_shutdown();
        if retired.is_empty() {
            return;
        }
        let mut containment =
            crate::process_kernel::contain_failed_resident_staged_front(retired, None);
        if let Err(incident) = self.kernel.with_resident_owner(|owner| {
            crate::process_kernel::commit_contained_staged_failures(owner, &mut containment)
        }) {
            crate::host_attachment::retire_panic_contained(incident);
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn retire_arrival_notices_for_shutdown(&mut self) {
        let notices = self.io.arrival_inbox_rx.close_and_drain_owned();
        for notice in notices {
            self.retire_arrival_notice(notice);
        }
    }

    /// Settle scheduler-owned effects from a completed distribution
    /// incarnation without dispatching an ordinary BEAM process.
    ///
    /// The distribution owner calls this after peer node-down events have been
    /// emitted and worker ingress is quiescent. Node-down application may route
    /// relationship signals to sibling owners, so each scheduler performs both
    /// drains before the shared identity domain completes its reset.
    #[doc(hidden)]
    pub fn reset_distribution_incarnation(&mut self) {
        let _vm_global_guard = self.install_vm_globals();
        // A fenced native owner may have deposited its final reply or
        // termination effect. Apply those before node-down, then discard any
        // remote output they produced after the old peer pool is gone.
        self.drain_host_ops();
        self.drain_dist_inbox();
        let _ = self.drain_scheduler_inbox();
        self.drain_resident_signal_wakeups();
        self.kernel
            .state_mut()
            .clear_pending_distribution_incarnation();
        let _ = self.take_pending_dist_replies();
    }

    /// Reap parked introspection requests on a task-less process by delivering
    /// the frame-less fallback used by runtime-tool and observer-backend
    /// sweeps.
    ///
    /// A process with no BEAM `Task` (the `application_controller` placeholder
    /// `<0.1.0>` ghost, or any Rust-side process) never runs a dispatch slot, so
    /// it never serves its parked `pending_introspect` requests. The
    /// cross-process `process_info` intercept gates only on `is_alive` -- a ghost
    /// IS alive -- so a snapshot key (`current_function`, `current_stacktrace`,
    /// the list form, ...) parks a request that the ghost would NEVER serve, and
    /// the caller traps forever. Real introspection tools sweep
    /// `erlang:processes()` and call `process_info(P, Keys)` on every process
    /// (`etop`, `observer_backend:procs_info`, `recon`), so they all wedged on
    /// the ghost.
    ///
    /// A task-less process holds no layer-7 `ProcessImpl`, so every snapshot key
    /// resolves to its frame-less fallback -- the SAME value DREAM's layer-6
    /// cross-process `process_info` BIF returns for a non-frame-bearing target
    /// (`{current_function, undefined}`, `{current_stacktrace, []}`,
    /// `{dictionary, []}`, `{catchlevel, 0}`, ...). `CheckProcessCode` is a
    /// boolean frame scan -> unconditionally `false` (no live frame in any module
    /// instance). Delivering these here lets the trapped requester (or the
    /// purge orchestrator) resolve instead of hanging.
    ///
    /// Called from `run_one` when a dequeued pid turns out to be a ghost (no
    /// task). Every parked request is served and removed; none is left inert.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub(super) fn reap_taskless_introspect(&mut self, pid: &DreamPid) {
        let parked = self
            .kernel
            .with_resident_mut(pid, |proc| {
                if proc.pending_introspect_is_empty() {
                    return Vec::new();
                }
                proc.drain_pending_introspect()
            })
            .unwrap_or_default();
        for req in parked {
            // The frame-less fallback is built from constant atoms and empty
            // values, so it is safe to route cross-scheduler.
            // Local requester -> the poll-cell; sibling requester -> its home.
            let result = Self::frameless_introspect_reply(&req.items);
            self.kernel.with_resident_ops(|residents| {
                residents.route_or_deliver_introspect_reply(
                    &req.requester,
                    &req.req_ref,
                    result,
                    &req.reply,
                )
            });
        }
    }

    /// Serve owner-thread work for a process with no interpreter task.
    ///
    /// Native lifecycle signals are consumed from the unified inbox in their
    /// ordinary drain order. System tasks therefore cannot overtake an older
    /// exit or be acknowledged before their work. Frame introspection uses its
    /// established frame-less fallback after the signal stream is settled.
    /// Queue limits are checked on both sides of the fold because a trapped
    /// signal can become a mailbox message.
    pub(crate) fn drain_taskless_process_work(&mut self, pid: &DreamPid) {
        #[cfg(feature = "term-heap-kernel-migration")]
        if self.kernel.resident_has_pending_owner_exit(pid) {
            return;
        }
        #[cfg(feature = "term-heap-kernel-migration")]
        let may_service = !self.kernel.resident_has_pending_service(pid);
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let may_service = true;
        self.drain_taskless_process_work_with_service(pid, may_service);
    }

    fn drain_taskless_process_work_with_service(
        &mut self,
        pid: &DreamPid,
        may_service_selected_tasks: bool,
    ) {
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let _ = may_service_selected_tasks;
        if let Some(limit) =
            self.taskless_queue_limit_reached(pid, dreamvm_process::PendingWorkKind::PendingSignals)
        {
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            {
                let reason = Term::tuple2(
                    Term::atom(erly_symbols::Atom::known("signal_queue_overflow")),
                    Term::int(i64::from(limit)),
                );
                self.terminate_process_immediately(pid, ExitReason::Abnormal(reason));
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            self.terminate_pending_work_overflow_immediately(
                pid,
                dreamvm_process::PendingWorkKind::PendingSignals,
                limit,
            );
            return;
        }
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        self.drain_native_process_signals(pid);
        #[cfg(feature = "term-heap-kernel-migration")]
        if may_service_selected_tasks {
            self.kernel
                .drain_native_process_signals_with_service_authority(pid);
        } else {
            self.kernel
                .drain_native_process_signals_without_service(pid);
        }
        #[cfg(feature = "term-heap-kernel-migration")]
        if self
            .kernel
            .with_resident(
                pid,
                dreamvm_process::Process::has_pending_selected_system_tasks,
            )
            .unwrap_or(false)
        {
            if may_service_selected_tasks {
                self.nominate_selected_resident_service(pid, 0);
            }
            return;
        }
        if let Some(limit) = self
            .taskless_queue_limit_reached(pid, dreamvm_process::PendingWorkKind::PendingMessages)
        {
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            {
                let reason = Term::tuple2(
                    Term::atom(erly_symbols::Atom::known("message_queue_overflow")),
                    Term::int(i64::from(limit)),
                );
                self.terminate_process_immediately(pid, ExitReason::Abnormal(reason));
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            self.terminate_pending_work_overflow_immediately(
                pid,
                dreamvm_process::PendingWorkKind::PendingMessages,
                limit,
            );
            return;
        }
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        if self.kernel.with_resident(pid, |_| ()).is_some() {
            self.reap_taskless_introspect(pid);
        }
    }

    fn taskless_queue_limit_reached(
        &self,
        pid: &DreamPid,
        kind: dreamvm_process::PendingWorkKind,
    ) -> Option<dreamvm_process::PendingWorkLimit> {
        let limit = self.kernel.effective_pending_work_limit(pid, kind)?;
        let pending = self.kernel.with_resident(pid, |process| match kind {
            dreamvm_process::PendingWorkKind::PendingMessages => process.pending_message_len(),
            dreamvm_process::PendingWorkKind::PendingSignals => process.pending_signal_len(),
        })?;
        (pending as u64 >= limit.get()).then_some(limit)
    }

    /// Apply the production taskless pending-work observation for selected
    /// integration evidence without first folding resident arrival work.
    #[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
    #[doc(hidden)]
    pub fn test_taskless_pending_limit_reached(
        &mut self,
        pid: &DreamPid,
        kind: dreamvm_process::PendingWorkKind,
    ) -> Option<dreamvm_process::PendingWorkLimit> {
        self.claim_test_resident_home();
        self.taskless_queue_limit_reached(pid, kind)
    }

    /// Build the frame-less fallback reply for a parked introspect request on a
    /// task-less process.
    ///
    /// Mirrors the layer-6 cross-process `process_info` BIF fallback arms
    /// (`dreamvm-bif-erlang::process`) for a non-frame-bearing target, so the two
    /// paths agree on what a process with no live `ProcessImpl` reports:
    ///
    /// - `current_function` / `current_location` -> `{Key, undefined}`
    /// - `current_stacktrace` / `dictionary` / `garbage_collection_info`
    ///   / `backtrace`-as-empty -> `{Key, []}` / `<<>>`
    /// - `{dictionary, LookupKey}` -> `{{dictionary, LookupKey}, undefined}`
    /// - `stack_size` / `catchlevel` -> `{Key, 0}`
    /// - `label` -> `{label, undefined}`
    /// - `check_process_code` -> `false`
    /// - the list form -> `[{Key, Value}, ...]` in request order, with the
    ///   already-`Resolved` layer-6 entries emitted verbatim and the `Snapshot`
    ///   slots filled with their own frame-less fallback (ALWAYS_WRAP shape).
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn frameless_introspect_reply(items: &dreamvm_resources::cross_sched::IntrospectItems) -> Term {
        use dreamvm_resources::cross_sched::{IntrospectItems, KeyListItem};

        let atom = |s: &[u8]| Term::atom(erly_symbols::Atom::from_utf8(s).expect("ASCII atom"));
        let undefined = || atom(b"undefined");

        match items {
            IntrospectItems::CurrentStacktrace => {
                Term::tuple(vec![atom(b"current_stacktrace"), Term::nil()])
            }
            IntrospectItems::Dictionary => Term::tuple(vec![atom(b"dictionary"), Term::nil()]),
            IntrospectItems::DictionaryKey(lookup_key) => Term::tuple(vec![
                Term::tuple(vec![atom(b"dictionary"), lookup_key.as_term().clone()]),
                undefined(),
            ]),
            IntrospectItems::StackSize => Term::tuple(vec![atom(b"stack_size"), Term::int(0)]),
            IntrospectItems::CatchLevel => Term::tuple(vec![atom(b"catchlevel"), Term::int(0)]),
            IntrospectItems::Label => Term::tuple(vec![atom(b"label"), undefined()]),
            IntrospectItems::Backtrace => {
                Term::tuple(vec![atom(b"backtrace"), Term::binary(Vec::new())])
            }
            IntrospectItems::CurrentFunction => {
                Term::tuple(vec![atom(b"current_function"), undefined()])
            }
            IntrospectItems::CurrentLocation => {
                Term::tuple(vec![atom(b"current_location"), undefined()])
            }
            IntrospectItems::GcInfo => {
                Term::tuple(vec![atom(b"garbage_collection_info"), Term::nil()])
            }
            IntrospectItems::CheckProcessCode(_) => atom(b"false"),
            IntrospectItems::KeyList(list_items) => {
                // Assemble `[{Key, Value}, ...]` in request order: Resolved
                // layer-6 entries verbatim, Snapshot slots via their own
                // frame-less fallback. Build back-to-front so the head is the
                // first requested key.
                let mut list = Term::nil();
                for item in list_items.iter().rev() {
                    let entry = match item {
                        KeyListItem::Resolved(term) => term.as_term().clone(),
                        KeyListItem::Snapshot(snap) => Self::frameless_introspect_reply(snap),
                        // Owner-side entries are resolved before parking, so this
                        // is defensive fallback rather than an expected path.
                        KeyListItem::OwnerResolve(key) => {
                            Term::tuple(vec![key.as_term().clone(), Term::nil()])
                        }
                    };
                    list = Term::cons(entry, list);
                }
                list
            }
            // Pre-resolved before parking (the `IntrospectRequest` drain arm
            // converts these to `Snapshot`/`Resolved`/concrete terms), so the
            // reaper never sees them. Degrade to `undefined` defensively rather
            // than panic -- a frameless target has no layer-6 value either.
            IntrospectItems::OwnerLayer6(_) => undefined(),
        }
    }

    /// Resolve owner-side entries in a routed `process_info` key list.
    ///
    /// The cross-scheduler requester carries a sibling-owned target's layer-6 keys
    /// as `OwnerResolve` because its own Store lacks that target's `Process`
    /// record. This runs in the `IntrospectRequest` drain arm under the owning
    /// resident operation, before the target is woken, so the read sees the
    /// parked scheduling state (OTP's request-for-other correction,
    /// `erl_bif_info.c:1665-1685`). After this pass the parked `PendingIntrospect`
    /// holds only `Snapshot`/`Resolved` items, exactly what the local list path
    /// produces, so the existing serve points handle it unchanged.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn resolve_owner_layer6_keylist(
        &mut self,
        requester: &dreamvm_term::Pid,
        target_pid_term: &Term,
        list_items: Vec<dreamvm_resources::cross_sched::KeyListItem>,
    ) -> Vec<dreamvm_resources::cross_sched::KeyListItem> {
        use dreamvm_bif_erlang::process_info_single_key;
        use dreamvm_resources::cross_sched::KeyListItem;

        list_items
            .into_iter()
            .map(|item| match item {
                KeyListItem::OwnerResolve(key) => {
                    // ALWAYS_WRAP: `{Key, Value}` (a bare `[]` absence sentinel,
                    // e.g. unregistered `registered_name`, becomes `{Key, []}`); a
                    // dead/absent-target miss becomes `{Key, []}` via the Err arm.
                    let resolved = match self.kernel.with_resident_ops(|residents| {
                        process_info_single_key(
                            requester,
                            target_pid_term.clone(),
                            key.as_term().clone(),
                            residents,
                        )
                    }) {
                        Ok(v) => v,
                        Err(_) => Term::tuple(vec![key.as_term().clone(), Term::nil()]),
                    };
                    let wrapped = match resolved.view() {
                        ReprView::Tuple(_) => resolved,
                        _ => Term::tuple(vec![key.as_term().clone(), resolved]),
                    };
                    // The reply leaves this process's arena via the cross-sched
                    // inbox; detach off-heap ahead of any GC (flip-OFF: no-op).
                    KeyListItem::Resolved(dreamvm_term::OffHeapTerm::detach(&wrapped))
                }
                other => other,
            })
            .collect()
    }

    /// Resolve a single owner-side `process_info` key while the target is parked.
    ///
    /// The result is the bare single-key value expected by `process_info/2`.
    /// A missing or dead target maps to `undefined`. Because the value lives in
    /// the process record, this path does not need to wake the target.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn resolve_owner_layer6_single(
        &mut self,
        requester: &dreamvm_term::Pid,
        target_pid_term: Term,
        key: Term,
    ) -> Term {
        use dreamvm_bif_erlang::process_info_single_key;
        let value = self
            .kernel
            .with_resident_ops(|residents| {
                process_info_single_key(requester, target_pid_term, key, residents)
            })
            .unwrap_or_else(|_| {
                Term::atom(erly_symbols::Atom::from_utf8(b"undefined").expect("ASCII atom"))
            });
        #[cfg(feature = "unsafe-arena")]
        let value = value.copy_into(&mut dreamvm_term::Arena::off_heap());
        value
    }

    /// Route a fully-built introspection reply back to a (cross-scheduler)
    /// requester from the owner side, used by the `IntrospectRequest`
    /// drain arm for answers computed immediately (a dead target's
    /// `undefined`, a layer-6-only single key) -- the ones with no parked
    /// `PendingIntrospect` / poll-cell.
    ///
    /// The requester routed the request here, so it is sibling-owned: route a
    /// `CrossSchedSignal::IntrospectReply` to its home inbox, filling its
    /// `introspect_reply_waiters` slot at that scheduler's drain. If routing fails
    /// (for example because the requester just exited), the
    /// reply is harmlessly dropped: an exited requester is no longer trapped.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn route_introspect_reply_back(
        &mut self,
        requester: &dreamvm_term::Pid,
        req_ref: &dreamvm_term::Ref,
        result: Term,
    ) {
        // Sibling-owned requester (the common case -- the request routed here):
        // route the reply to its home inbox.
        let signal = CrossSchedSignal::IntrospectReply {
            target: requester.clone(),
            req_ref: req_ref.clone(),
            result: dreamvm_term::OffHeapTerm::detach(&result),
        };
        if self.kernel.try_route_cross_sched(signal) {
            return;
        }
        // Self-owned requester (a co-homed edge): fill its reply slot locally so
        // the trap resumes without an inbox round-trip.
        if requester
            .local_parts(self.kernel.state().identity_domain())
            .is_none()
            || req_ref
                .local_parts(self.kernel.state().identity_domain())
                .is_none()
        {
            return;
        }
        let slot = self
            .kernel
            .with_resident_mut(requester, |proc| {
                proc.rare_opt_mut()
                    .and_then(|r| r.introspect_reply_waiters.remove(req_ref))
            })
            .flatten();
        if let Some(slot) = slot
            && let Ok(mut guard) = slot.lock()
        {
            *guard = Some(dreamvm_term::OffHeapTerm::detach(&result));
            self.kernel.queue_wakeup(requester.clone());
        }
    }

    /// Route one selected sibling-control acknowledgement without a target
    /// process word or detached legacy term.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn route_introspect_reply_back(
        &mut self,
        requester: &dreamvm_term::Pid,
        req_ref: &dreamvm_term::Ref,
        result: dreamvm_term::OwnedTerm,
    ) {
        if !self
            .kernel
            .with_resident_ops(|residents| residents.target_is_home_local(requester))
        {
            let signal = CrossSchedSignal::IntrospectReply {
                target: requester.clone(),
                req_ref: req_ref.clone(),
                result,
            };
            let _ = self.kernel.try_route_cross_sched(signal);
            return;
        }
        if requester
            .local_parts(self.kernel.state().identity_domain())
            .is_none()
            || req_ref
                .local_parts(self.kernel.state().identity_domain())
                .is_none()
        {
            return;
        }
        let slot = self
            .kernel
            .with_resident_mut(requester, |proc| {
                proc.rare_opt_mut()
                    .and_then(|r| r.introspect_reply_waiters.remove(req_ref))
            })
            .flatten();
        if let Some(slot) = slot
            && let Ok(mut guard) = slot.lock()
        {
            *guard = Some(result);
            let _ = self.kernel.publish_pending_trap(requester);
        }
    }

    /// Serve parked introspection requests from scheduler-owned task state,
    /// for requests a target's own dispatch slot will never reach.
    ///
    /// Two classes of parked request are served here rather than at the
    /// target's slot:
    ///
    /// - **`CheckProcessCode` at any status.** A process blocked in a trapping
    ///   BIF cannot run the normal interpreter serve point until that trap
    ///   completes. Purge fan-out still needs its frame scan, because the
    ///   blocked task may hold continuations into an old module. The scheduler
    ///   owns the parked [`Task`] and reads its saved [`ProcessImpl`] at the
    ///   slot boundary. This is valid for any parked target. A plain `Waiting`
    ///   target can serve at its own slot, but answering here avoids a wakeup
    ///   round trip because the frame scan is status-independent.
    ///
    /// - **`process_info` snapshot or list keys for an off-slot target.** A
    ///   `process_info(Pid, current_function | current_stacktrace | status |
    ///   message_queue_len | ...)` (and the list form) on a target parked in
    ///   `TrapWaiting` / `Hibernated` / `Suspended` would strand the caller: the
    ///   request is parked onto the target and the target woken, but none of
    ///   those statuses reaches a dispatch slot. The scheduler builds the
    ///   snapshot from saved task state via
    ///   [`serve_parked_introspect_from_saved_state`] and serves it here.
    ///
    ///   A plain `Waiting` / `Runnable` / `Running` target is left for the
    ///   normal slot path, where it serves its live state.
    ///
    /// [`serve_parked_introspect_from_saved_state`]:
    ///     dreamvm_interp::serve_parked_introspect_from_saved_state
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub(super) fn serve_parked_check_process_code_requests(&mut self) {
        use dreamvm_resources::cross_sched::IntrospectItems;

        for pid in self.kernel.pids_with_pending_introspect() {
            // Read the target's status to decide which non-CPC introspect
            // requests are served off-slot here vs. left for its own slot. Only
            // the off-slot statuses (which never reach a dispatch slot) are
            // served from saved state; `Waiting` / `Runnable` / `Running` keep
            // the normal target-slot path.
            let off_slot = matches!(
                self.kernel.with_resident(&pid, |p| p.status.clone()),
                Some(
                    ProcessStatus::TrapWaiting
                        | ProcessStatus::Hibernated
                        | ProcessStatus::Suspended
                )
            );

            let parked = self.kernel.with_resident_mut(&pid, |proc| {
                if proc.pending_introspect_is_empty() {
                    return Vec::new();
                }

                let mut parked = Vec::new();
                let mut retained = Vec::new();
                for req in proc.drain_pending_introspect() {
                    let serve_here =
                        matches!(req.items, IntrospectItems::CheckProcessCode(_)) || off_slot;
                    if serve_here {
                        parked.push(req);
                    } else {
                        retained.push(req);
                    }
                }
                proc.pending_introspect_mut().extend(retained);
                parked
            });
            let Some(parked) = parked.filter(|parked| !parked.is_empty()) else {
                continue;
            };

            let Some(resident_pid) = self.kernel.resident_pid(&pid) else {
                continue;
            };
            for req in parked {
                let (result, reductions) = match &req.items {
                    IntrospectItems::CheckProcessCode(module) => {
                        self.check_process_code_from_task(&resident_pid, module)
                    }
                    // Off-slot snapshot / list form: build the reply from the
                    // saved task state without running the target.
                    items => (self.serve_introspect_from_task(&resident_pid, items), 0),
                };
                if reductions != 0 {
                    // This serve point runs before a target slot (and also serves
                    // hibernated/suspended targets that have no slot to debit),
                    // so fold the system-task work directly into the target's
                    // cumulative count. Active-slot serves use `fcalls` in the
                    // interpreter instead. Both paths charge the process that
                    // owns the scanned frames, as OTP does.
                    let reductions = u64::from(reductions);
                    self.env
                        .vm_registries
                        .runtime_metrics
                        .add_reductions(reductions);
                    self.kernel.with_resident_mut(&pid, |process| {
                        process.reductions = process.reductions.saturating_add(reductions);
                    });
                }
                // Deliver to the requester's local poll cell when it is owned
                // here, or route the reply back to a sibling-owned requester's home
                // so its trapped BIF resumes. (The off-slot serve term is built
                // from the SAVED task state, already heap-independent, so it is
                // safe to ship cross-scheduler.)
                self.kernel.with_resident_ops(|residents| {
                    residents.route_or_deliver_introspect_reply(
                        &req.requester,
                        &req.req_ref,
                        result,
                        &req.reply,
                    )
                });
            }
        }
    }

    /// Build a `process_info` snapshot / list reply for an OFF-SLOT parked
    /// target (`TrapWaiting` / `Hibernated` / `Suspended`) from its saved task
    /// state, via the shared interp builder.
    ///
    /// The GC counters and live reductions come from the layer-6 `Process`
    /// (the same source the in-slot serve point uses). The `hibernated` flag
    /// routes `current_function` / `current_location` / `current_stacktrace`
    /// to OTP's `{erlang, hibernate, 3}` / `[]` contract for a hibernated
    /// target (its saved frame is the resume MFA, not the BIF). A target with
    /// no live task (a `Suspended` Rust-side process, say) degrades to the
    /// frame-less fallback -- the same value the layer-6 BIF returns for a
    /// non-frame-bearing process.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn serve_introspect_from_task(
        &self,
        pid: &DreamPid,
        items: &dreamvm_resources::cross_sched::IntrospectItems,
    ) -> Term {
        // DREAM parks `erlang:hibernate/3` as `Waiting`, not as a distinct
        // status, so a hibernated target is woken and serves at its OWN slot --
        // it does NOT reach this off-slot drain. The marker lives on the saved
        // interpreter state (`interp.hibernating`); read it here too so the
        // contract holds for any future path that routes a hibernated target
        // through this serve (a `Suspended`-while-hibernated edge, say).
        let hibernated = self
            .kernel
            .with_beam_task(pid, |task| task.interp.hibernating)
            .unwrap_or(false);
        // Live reductions: cumulative folded counter + in-flight spend
        // of the current slot (`SLOT_BUDGET - fcalls`, clamped), the
        // OTP-faithful `erts_current_reductions`. The fcalls come from
        // the saved task; a task-less target has no in-flight spend.
        let in_flight = self
            .kernel
            .with_beam_task(pid, |t| {
                (<LatencyPolicy as SchedulingPolicy>::SLOT_BUDGET as i64 - t.interp.fcalls as i64)
                    .max(0) as u64
            })
            .unwrap_or(0);
        let (gc_info, live_reductions, sensitive) = match self.kernel.with_resident(pid, |p| {
            (
                p.gc_info_snapshot(),
                p.reductions.saturating_add(in_flight),
                p.flags.sensitive,
            )
        }) {
            Some((gc, reductions, sensitive)) => (Some(gc), Some(reductions), sensitive),
            None => (None, None, false),
        };

        self.kernel
            .with_beam_task(pid, |task| {
                dreamvm_interp::serve_parked_introspect_from_saved_state(
                    &task.interp,
                    &task.module,
                    items,
                    gc_info.as_ref(),
                    live_reductions,
                    hibernated,
                    sensitive,
                )
            })
            .unwrap_or_else(|| Self::frameless_introspect_reply(items))
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn check_process_code_from_task(&self, pid: &DreamPid, module: &Term) -> (Term, u32) {
        let false_atom = || {
            Term::atom(
                erly_symbols::Atom::from_utf8(b"false").expect("false is a valid ASCII atom"),
            )
        };
        let true_atom = || {
            Term::atom(erly_symbols::Atom::from_utf8(b"true").expect("true is a valid ASCII atom"))
        };

        let ReprView::Atom(name_idx) = module.view() else {
            return (false_atom(), 0);
        };
        let old = {
            let guard = self
                .env
                .code_server
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.old_code_scan_identity(name_idx.atom())
        };
        let Some(old) = old else {
            return (false_atom(), process_code_lookup_reductions());
        };
        self.kernel
            .with_beam_task(pid, |task| {
                let current_ip_matches_old = task
                    .interp
                    .current_dispatch_matches_old_code(&task.module, &old);
                let scan = scan_process_code(&task.interp, current_ip_matches_old, &old);
                if scan.has_live_frame {
                    (true_atom(), scan.reductions)
                } else {
                    (false_atom(), scan.reductions)
                }
            })
            .unwrap_or_else(|| (false_atom(), 0))
    }

    fn apply_routed_pid_signal(&mut self, routed: RoutedPidSignal) {
        match self.kernel.state().re_resolve_pid_route(routed.route()) {
            PidRouteRelation::Current => {
                #[cfg(feature = "test-observability")]
                self.authority_observation.record_routed_wake_current();
                self.route_classified_pid_signal(routed, false);
            }
            PidRouteRelation::Superseded { current } => {
                #[cfg(feature = "test-observability")]
                self.authority_observation.record_routed_wake_superseded();
                let (_, signal) = routed.into_parts();
                let restamped = RoutedPidSignal::new(current, signal)
                    .expect("a classified route advance retains the exact target");
                // Production can supersede a routed record only when a child
                // activates PendingSpawn -> Active at the same home, epoch,
                // and producer. This receiver is therefore the current
                // physical owner and can apply the freshly classified record
                // without an allocating repost or a receiver-close race.
                self.route_classified_pid_signal(restamped, false);
            }
            PidRouteRelation::NotLive => {
                #[cfg(feature = "test-observability")]
                self.authority_observation.record_routed_wake_not_live();
            }
            PidRouteRelation::StaleGeneration => {
                #[cfg(feature = "test-observability")]
                self.authority_observation
                    .record_routed_wake_stale_generation();
            }
            PidRouteRelation::StaleProducer => {
                #[cfg(feature = "test-observability")]
                self.authority_observation
                    .record_routed_wake_stale_producer();
            }
            PidRouteRelation::FutureEpoch => {
                #[cfg(feature = "test-observability")]
                self.authority_observation.record_routed_wake_future_epoch();
            }
            PidRouteRelation::CorruptTransition => {
                #[cfg(feature = "test-observability")]
                self.authority_observation
                    .record_routed_wake_corrupt_transition();
            }
            PidRouteRelation::UnexpectedMoving => {
                #[cfg(feature = "test-observability")]
                self.authority_observation
                    .record_routed_wake_unexpected_moving();
            }
        }
    }

    /// Route or apply a record whose observation was just classified.
    fn route_classified_pid_signal(&mut self, routed: RoutedPidSignal, force_repost: bool) {
        let target = routed.target().clone();
        if self.kernel.contains_resident(&target) {
            if force_repost {
                let Some(home) = Self::resolved_route_home(routed.route()) else {
                    #[cfg(feature = "test-observability")]
                    self.authority_observation.record_routed_wake_unroutable();
                    return;
                };
                let posted = self.kernel.state().repost_routed_pid_signal(home, routed);
                self.record_routed_wake_repost_result(posted);
            } else {
                #[cfg(feature = "test-observability")]
                self.authority_observation.record_routed_wake_applied();
                self.apply_local_routed_pid_signal(routed);
            }
            return;
        }

        let Some(local_home) = self.kernel.state().cross_sched_home() else {
            #[cfg(feature = "test-observability")]
            self.authority_observation.record_routed_wake_unroutable();
            return;
        };
        let Some(observed_home) = Self::resolved_route_home(routed.route()) else {
            #[cfg(feature = "test-observability")]
            self.authority_observation.record_routed_wake_unroutable();
            return;
        };
        if observed_home != local_home {
            let posted = self
                .kernel
                .state()
                .repost_routed_pid_signal(observed_home, routed);
            self.record_routed_wake_repost_result(posted);
        } else {
            #[cfg(feature = "test-observability")]
            self.authority_observation.record_routed_wake_unroutable();
        }
    }

    fn record_routed_wake_repost_result(&mut self, posted: bool) {
        #[cfg(feature = "test-observability")]
        if posted {
            self.authority_observation.record_routed_wake_repost();
        } else {
            self.authority_observation.record_routed_wake_unroutable();
        }
        #[cfg(not(feature = "test-observability"))]
        let _ = posted;
    }

    fn resolved_route_home(route: &ResolvedPidRoute) -> Option<usize> {
        match route.state() {
            ResolvedPidRouteState::PendingSpawn { home }
            | ResolvedPidRouteState::Active { home } => Some(home),
            ResolvedPidRouteState::Moving { .. } => None,
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn apply_local_routed_pid_signal(&mut self, routed: RoutedPidSignal) {
        let (route, signal) = routed.into_parts();
        match signal {
            CrossSchedSignal::ReleaseSuspend { target, suspender } => {
                if self.local_pid_key(&target).is_none() {
                    return;
                }
                let _ = self.kernel.commit_routed_resident_action(
                    dreamvm_process::PreparedResidentPostleaseReconcile::release_suspend(
                        route, suspender,
                    ),
                );
            }
            CrossSchedSignal::AutoloadReady { target: _ } => {
                let _ = self.kernel.commit_routed_resident_action(
                    dreamvm_process::PreparedResidentPostleaseReconcile::autoload_ready(route),
                );
            }
            _ => {
                debug_assert!(false, "the exact delivery lane carried another record");
            }
        }
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn apply_local_routed_pid_signal(&mut self, routed: RoutedPidSignal) {
        let (_, signal) = routed.into_parts();
        match signal {
            CrossSchedSignal::Wake { target } => self.apply_staged_delivery_wake(target),
            CrossSchedSignal::ReleaseSuspend { target, suspender } => {
                if self.local_pid_key(&target).is_none() {
                    return;
                }
                self.kernel.with_resident_ops(|residents| {
                    residents.release_suspend_of(&suspender, &target)
                });
            }
            _ => {
                debug_assert!(false, "the exact delivery lane carried another record");
            }
        }
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn apply_staged_delivery_wake(&mut self, target: DreamPid) {
        let Some(key) = self.local_pid_key(&target) else {
            return;
        };
        #[cfg(feature = "fault-inject")]
        dreamvm_resources::fault_inject::point(
            dreamvm_resources::fault_inject::Point::BeforeWakeIngest,
        );
        self.kernel
            .with_resident_ops(|residents| residents.ingest(&key));
        self.kernel.queue_wakeup(target);
    }

    /// Apply one raw scheduler-control or compatibility record.
    ///
    /// Production staged delivery reaches the typed exact lane instead. The raw
    /// delivery arms remain compatibility consumers for explicitly injected
    /// records and external-completion wakes until the later control cutover.
    /// A record whose target has already exited is a silent no-op.
    pub(crate) fn apply_cross_sched_signal(&mut self, signal: CrossSchedSignal) {
        // A raw PID-targeted record routed to the wrong scheduler is reposted to
        // the PID's fixed admission home. A single-scheduler VM has no sibling
        // route, so this guard is inert there.
        if Self::is_forwardable_cross_sched(&signal) {
            #[cfg(all(
                feature = "test-observability",
                not(feature = "term-heap-kernel-migration")
            ))]
            let is_wake = matches!(&signal, CrossSchedSignal::Wake { .. });
            #[cfg(all(feature = "test-observability", feature = "term-heap-kernel-migration"))]
            let is_wake = false;
            let target_pid = signal.target();
            if target_pid
                .local_parts(self.kernel.state().identity_domain())
                .is_none()
            {
                return;
            }
            let target = target_pid.clone();
            if !self.kernel.home_is_local(&target) {
                // If a sibling owns it, `try_route_cross_sched` enqueues onto
                // that sibling's inbox. If routing returns false the pid is gone
                // or remote, preserving OTP's dead-process no-op.
                //
                // The forward carries its own wake: `try_route_cross_sched`
                // pokes the destination's `sched_inbox_notify` on both the
                // staged-delivery and the raw-control branch, so a parked new
                // home drains this signal as an event rather than at its next
                // idle backstop. No second poke belongs here.
                if self.kernel.try_route_cross_sched(signal) {
                    #[cfg(feature = "test-observability")]
                    self.authority_observation
                        .record_stale_home_forward(is_wake);
                }
                return;
            }
        }
        #[cfg(feature = "term-heap-kernel-migration")]
        let signal = match self.apply_selected_cross_sched_delivery(signal) {
            Ok(None) => return,
            Ok(Some(signal)) => signal,
            Err(signal) => {
                self.io.sched_inbox_rx.restore_front(signal);
                return;
            }
        };
        self.apply_local_cross_sched_signal(signal);
    }

    /// Publish one selected cross-scheduler delivery through its exact
    /// destination recipe. `Ok(Some(_))` returns a rootless scheduler control
    /// to the legacy control switch; `Err(_)` preserves the exact FIFO head for
    /// a later capacity retry.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn apply_selected_cross_sched_delivery(
        &mut self,
        signal: CrossSchedSignal,
    ) -> Result<Option<CrossSchedSignal>, CrossSchedSignal> {
        let settle_relationship = |outcome| match outcome {
            crate::process_kernel::SelectedInboundRelationshipPublication::Retry => false,
            crate::process_kernel::SelectedInboundRelationshipPublication::Settled { incident } => {
                if let Some(incident) = incident {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                true
            }
        };
        match signal {
            CrossSchedSignal::SelectedTimerInfo {
                target,
                timer_ref,
                cancel,
                remaining,
            } => {
                let reference = timer_ref.clone();
                let plan = match PreparedTermBuildPlan::build(0, move |builder, roots| {
                    if !roots.is_empty() {
                        return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                    }
                    let tag = builder.atom(Atom::known(if cancel {
                        "cancel_timer"
                    } else {
                        "read_timer"
                    }))?;
                    let reference = builder.reference(reference)?;
                    let result = match remaining {
                        Some(ms) => builder.unsigned_integer(ms)?,
                        None => builder.atom(Atom::known("false"))?,
                    };
                    let message = builder.tuple(&[tag, reference, result])?;
                    builder.select_result(message)
                }) {
                    Ok(plan) => plan,
                    Err(_) => {
                        return Err(CrossSchedSignal::SelectedTimerInfo {
                            target,
                            timer_ref,
                            cancel,
                            remaining,
                        });
                    }
                };
                match self.kernel.publish_selected_message_build_plan(&target, plan, true) {
                    Ok(_) => Ok(None),
                    Err(
                        crate::process_kernel::ResidentMailboxPublicationFailure::UnsupportedExecution(_)
                        | crate::process_kernel::ResidentMailboxPublicationFailure::UnsupportedToken,
                    ) => Ok(None),
                    Err(_) => Err(CrossSchedSignal::SelectedTimerInfo {
                        target,
                        timer_ref,
                        cancel,
                        remaining,
                    }),
                }
            }
            CrossSchedSignal::Send { target, message } => {
                match self
                    .kernel
                    .publish_selected_message_envelope(&target, message.clone(), true)
                {
                    Ok(outcome) => {
                        if outcome.is_some_and(|outcome| outcome.retirement_incident) {
                            tracing::error!(
                                target: "dreamvm_sched::cross_sched",
                                "cross-scheduler message publication contained a retirement panic"
                            );
                        }
                        Ok(None)
                    }
                    Err(
                        crate::process_kernel::ResidentMailboxPublicationFailure::UnsupportedExecution(_)
                        | crate::process_kernel::ResidentMailboxPublicationFailure::UnsupportedToken,
                    ) => {
                        tracing::error!(
                            target: "dreamvm_sched::cross_sched",
                            "cross-scheduler message failed after source qualification"
                        );
                        Ok(None)
                    }
                    Err(_) => Err(CrossSchedSignal::Send { target, message }),
                }
            }
            CrossSchedSignal::Link { target, from } => {
                if settle_relationship(self.kernel.publish_selected_dist_link(&target, &from)) {
                    Ok(None)
                } else {
                    Err(CrossSchedSignal::Link { target, from })
                }
            }
            CrossSchedSignal::Unlink { target, from, id } => {
                if settle_relationship(self.kernel.publish_selected_dist_unlink(&target, &from, id))
                {
                    Ok(None)
                } else {
                    Err(CrossSchedSignal::Unlink { target, from, id })
                }
            }
            CrossSchedSignal::UnlinkAck { target, from, id } => {
                if settle_relationship(
                    self.kernel
                        .publish_selected_dist_unlink_ack(&target, &from, id),
                ) {
                    Ok(None)
                } else {
                    Err(CrossSchedSignal::UnlinkAck { target, from, id })
                }
            }
            CrossSchedSignal::Monitor {
                target,
                from,
                mref,
                registered_name,
            } => {
                let outcome = self.kernel.publish_selected_cross_sched_monitor(
                    &target,
                    &from,
                    &mref,
                    registered_name.clone(),
                );
                let settled = match outcome {
                    Ok(outcome) => settle_relationship(outcome),
                    Err(outcome) => settle_selected_nodedown_monitor_exit(outcome),
                };
                if settled {
                    Ok(None)
                } else {
                    Err(CrossSchedSignal::Monitor {
                        target,
                        from,
                        mref,
                        registered_name,
                    })
                }
            }
            CrossSchedSignal::Demonitor { target, mref } => {
                if settle_relationship(self.kernel.publish_selected_dist_demonitor(&target, &mref))
                {
                    Ok(None)
                } else {
                    Err(CrossSchedSignal::Demonitor { target, mref })
                }
            }
            CrossSchedSignal::MonitorDown {
                target,
                mref,
                object,
                reason,
            } => {
                let settled = settle_selected_nodedown_monitor_exit(
                    self.kernel.publish_selected_cross_sched_monitor_down(
                        &target,
                        &mref,
                        &object,
                        reason.clone(),
                    ),
                );
                if settled {
                    Ok(None)
                } else {
                    Err(CrossSchedSignal::MonitorDown {
                        target,
                        mref,
                        object,
                        reason,
                    })
                }
            }
            CrossSchedSignal::PortMonitorDown(down) => {
                let (target, mref, object, reason) = down.into_parts();
                let down = dreamvm_port::PortMonitorDown {
                    observer: target,
                    mref,
                    object: match object {
                        dreamvm_resources::CrossSchedPortMonitorObject::Handle(port) => {
                            dreamvm_port::PortDownObject::Handle(port)
                        }
                        dreamvm_resources::CrossSchedPortMonitorObject::Name(name) => {
                            dreamvm_port::PortDownObject::Name(name)
                        }
                    },
                    reason,
                };
                let prepared = dreamvm_port::prepare_selected_port_monitor_down_plan(
                    &down,
                    &self.kernel.state().local_node(),
                );
                let (plan, owned) = match prepared {
                    Ok(prepared) => prepared,
                    Err(_) => return Err(restore_routed_port_monitor_down(down)),
                };
                let publication = match self.kernel.publish_selected_message_owned_build_plan(
                    &down.observer,
                    plan,
                    owned,
                    true,
                ) {
                    Ok(publication) => publication,
                    Err(_) => return Err(restore_routed_port_monitor_down(down)),
                };
                if publication.is_some() {
                    let _ = self.kernel.with_resident_mut(&down.observer, |process| {
                        process.take_selected_port_monitor_origin(&down.mref)
                    });
                }
                if publication
                    .as_ref()
                    .is_some_and(|outcome| outcome.retirement_incident)
                {
                    tracing::error!(
                        target: "dreamvm_sched::port_delivery",
                        "routed port-monitor DOWN contained a destination retirement panic"
                    );
                }
                if let Err(incident) = down.retire() {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                Ok(None)
            }
            CrossSchedSignal::Exit {
                target,
                from,
                reason,
                link_exit,
                priority,
            } => match self.kernel.publish_selected_cross_sched_exit(
                &target,
                &from,
                reason.clone(),
                link_exit,
                priority,
            ) {
                crate::process_kernel::SelectedInboundExitPublication::Retry => {
                    Err(CrossSchedSignal::Exit {
                        target,
                        from,
                        reason,
                        link_exit,
                        priority,
                    })
                }
                crate::process_kernel::SelectedInboundExitPublication::Settled {
                    retirement_incident,
                    incident,
                }
                | crate::process_kernel::SelectedInboundExitPublication::Fatal {
                    retirement_incident,
                    incident,
                } => {
                    if let Some(incident) = incident {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                    if retirement_incident {
                        tracing::error!(
                            target: "dreamvm_sched::cross_sched",
                            "cross-scheduler exit publication contained a retirement panic"
                        );
                    }
                    Ok(None)
                }
            },
            CrossSchedSignal::GroupLeader {
                target,
                group_leader,
            } => {
                if settle_relationship(
                    self.kernel
                        .publish_selected_dist_group_leader(&target, &group_leader),
                ) {
                    Ok(None)
                } else {
                    Err(CrossSchedSignal::GroupLeader {
                        target,
                        group_leader,
                    })
                }
            }
            control => Ok(Some(control)),
        }
    }

    /// Whether a cross-scheduler signal targets a process and can be reposted.
    /// `AccessTimer` is routed by the arming scheduler's home to consult its
    /// wheel, so its requester pid must not redirect it.
    pub(super) fn is_forwardable_cross_sched(signal: &CrossSchedSignal) -> bool {
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        {
            !matches!(signal, CrossSchedSignal::AccessTimer { .. })
        }
        #[cfg(feature = "term-heap-kernel-migration")]
        {
            !matches!(signal, CrossSchedSignal::SelectedTimerAccess { .. })
        }
    }

    /// Validate an in-VM pid before using it as a scheduler-local resident
    /// identity.
    fn local_pid_key(&self, pid: &DreamPid) -> Option<DreamPid> {
        pid.local_parts(self.kernel.state().identity_domain())?;
        Some(pid.clone())
    }

    /// Whether a reference belongs to this VM.
    fn is_local_ref(&self, ref_: &DreamRef) -> bool {
        ref_.local_parts(self.kernel.state().identity_domain())
            .is_some()
    }

    /// Derive a scheduler-local registry key for a VM-owned reference.
    fn local_ref_registry_key(&self, ref_: &DreamRef) -> Option<Vec<u32>> {
        ref_.local_parts(self.kernel.state().identity_domain())
            .map(<[u32]>::to_vec)
    }

    /// Whether a port belongs to this VM.
    fn is_local_port(&self, port: &DreamPort) -> bool {
        port.local_parts(self.kernel.state().identity_domain())
            .is_some()
    }

    /// Derive the scheduler-local key for a VM-owned apply runner.
    pub(super) fn apply_result_route_key(&self, pid: &DreamPid) -> Option<(u32, u32)> {
        pid.local_parts(self.kernel.state().identity_domain())
    }

    /// Apply a cross-scheduler signal whose target is owned by this Store.
    /// The forward-on-miss guard in
    /// [`Self::apply_cross_sched_signal`] has already re-routed any signal for a
    /// sibling-owned pid, so every arm here either delivers locally or no-ops
    /// on a genuinely dead pid.
    fn apply_local_cross_sched_signal(&mut self, signal: CrossSchedSignal) {
        match signal {
            #[cfg(feature = "term-heap-kernel-migration")]
            CrossSchedSignal::SelectedTimerInfo { .. } => {
                unreachable!("selected timer info is consumed by the mailbox publication lane")
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            CrossSchedSignal::SelectedTimerAccess {
                requester,
                arming_home,
                timer_ref,
                cancel,
                completion,
            } => {
                let remaining = if self.kernel.state().cross_sched_home() == Some(arming_home) {
                    let now = dreamvm_timer::now_ms();
                    if cancel {
                        self.kernel.state_mut().timers_mut().cancel(&timer_ref, now)
                    } else {
                        self.kernel.state().timers().read(&timer_ref, now)
                    }
                } else {
                    None
                };
                match completion {
                    dreamvm_resources::SelectedTimerAccessCompletion::Sync(ack) => {
                        ack.complete(remaining);
                    }
                    dreamvm_resources::SelectedTimerAccessCompletion::Async { info: true } => {
                        self.apply_cross_sched_signal(CrossSchedSignal::SelectedTimerInfo {
                            target: requester,
                            timer_ref,
                            cancel,
                            remaining,
                        });
                    }
                    dreamvm_resources::SelectedTimerAccessCompletion::Async { info: false } => {}
                }
            }
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            CrossSchedSignal::Send {
                target,
                msg,
                token,
                priority,
            } => {
                let Some(key) = self.local_pid_key(&target) else {
                    return;
                };
                // Route through `send_msg_token_prio` (NOT the bare `send`): it runs
                // the `{io_reply, Ref, _}` intercept that fills a pending
                // `io_reply_waiters` trap slot and short-circuits the mailbox push.
                // The bare `send` skips that intercept, so a cross-scheduler
                // io_reply (a producer statically placed on a sibling, its `user` /
                // `standard_error` io-server replying from the primary) would land
                // in the mailbox and never resolve the producer's
                // `NativeOutcome::Trap` -- the producer hangs in `TrapWaiting` and
                // the VM never reaches `halt` (the N>1 `-eval` io-reply hang).
                //
                // `token` reconstructs the sender's three-state seq_trace token
                // from the layer-4 transport shape, so a tokenless USER send RESETS
                // (and an active one INSTALLS) the receiver's active token -- the
                // prior tokenless PRESERVE (`MsgToken::from_opt(None)`) dropped the
                // reset across the seam. `priority` carries the EEP-76 flag. This
                // per-scheduler-inbox arm is the no-directory fallback; the
                // production N>1 Send rides the decoupled producer path in
                // `try_route_cross_sched`. At N=1 this arm is never taken.
                if self.kernel.send_msg_token_prio(
                    &key,
                    &msg,
                    MsgToken::from_staged(token),
                    priority,
                ) {
                    self.kernel.queue_wakeup(target);
                }
            }

            #[cfg(not(feature = "term-heap-kernel-migration"))]
            CrossSchedSignal::Link { target, from } => {
                let Some(key) = self.local_pid_key(&target) else {
                    return;
                };
                if self
                    .kernel
                    .with_resident_mut(&key, |proc| proc.push_signal(Signal::Link { from }))
                    .is_some()
                {
                    self.kernel.queue_wakeup(target);
                }
            }

            #[cfg(not(feature = "term-heap-kernel-migration"))]
            CrossSchedSignal::Unlink { target, from, id } => {
                let Some(key) = self.local_pid_key(&target) else {
                    return;
                };
                // Carry the initiator's real unlink-id (NOT 0): the target
                // echoes it in its `UnlinkAck`, and the initiator matches it
                // against its `links_unlinking[from]` entry to clear its own
                // link half. A zeroed id never matches the initiator's real
                // id, so the cross-scheduler unlink would never complete.
                if self
                    .kernel
                    .with_resident_mut(&key, |proc| proc.push_signal(Signal::Unlink { from, id }))
                    .is_some()
                {
                    self.kernel.queue_wakeup(target);
                }
            }

            // The async-unlink-id ack routed back to the initiator's home
            // scheduler (multi-scheduler K-A 5b). The initiator clears its own
            // link half iff the id matches its in-flight `links_unlinking` entry
            // (a stale id is discarded). Mirrors the interp `Signal::UnlinkAck`
            // drain, but delivered across schedulers as a signal so the wakeup
            // fires.
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            CrossSchedSignal::UnlinkAck { target, from, id } => {
                let Some(key) = self.local_pid_key(&target) else {
                    return;
                };
                if self
                    .kernel
                    .with_resident_mut(&key, |proc| {
                        proc.push_signal(Signal::UnlinkAck { from, id });
                    })
                    .is_some()
                {
                    self.kernel.queue_wakeup(target);
                }
            }

            #[cfg(not(feature = "term-heap-kernel-migration"))]
            CrossSchedSignal::Monitor {
                target,
                from,
                mref,
                registered_name,
            } => {
                let Some(key) = self.local_pid_key(&target) else {
                    return;
                };
                // Residency is tested before the write rather than through
                // it, because the dead-target arm below still needs the
                // observer this signal names.
                if self.kernel.resident_pid(&key).is_some() {
                    self.kernel.with_resident_mut(&key, |proc| {
                        proc.push_signal(Signal::Monitor {
                            ref_id: mref.clone(),
                            by: from,
                            registered_name: registered_name.clone(),
                        });
                    });
                    self.kernel.queue_wakeup(target);
                } else {
                    // The monitored pid is DEAD: it is absent from its own home
                    // scheduler's Store. OTP delivers an immediate `noproc` DOWN
                    // to the watcher when monitoring a non-existent process
                    // (`erts_proc_sig_send_monitor` fires the DOWN inline once the
                    // target pid is provably dead). The N=1 / same-scheduler fast
                    // path handles this in `monitor_setup` via
                    // `deliver_immediate_down`, but a target pid homed on a
                    // *sibling* scheduler routes the monitor here -- and without
                    // this branch the DOWN is silently dropped and the watcher
                    // blocks forever. That is the Phoenix.Presence wedge:
                    // `Task.shutdown/2` calls `:erlang.monitor(:process, Pid)` on
                    // the already-exited async-diff task, expecting an immediate
                    // `noproc` DOWN; the missing DOWN hangs the Tracker.Shard's
                    // `handle_info`, so every `GenServer.call(Presence_shard,
                    // {:list, _})` times out and LiveView Presence is broken.
                    //
                    // A remote watcher cannot receive a local `MonitorDown`.
                    // Publish the exact relationship failure through the worker
                    // FIFO so the coordinator emits `MONITOR_P_EXIT(noproc)` on
                    // the owning connection.
                    if !self.kernel.state().is_local_node(&from.node_atom()) {
                        // A registered-name setup records its selected pid
                        // before routing here. Retire that shared binding now;
                        // otherwise a peer that correctly accepts this noproc
                        // reply without sending DEMONITOR_P would leave one
                        // stale entry until disconnect. Pid-target monitors do
                        // not have an entry, so this is harmless for them.
                        if let Ok(peer_node) = NodeName::parse(from.node_atom().as_str()) {
                            self.kernel
                                .state_mut()
                                .cancel_inbound_dist_name_monitor(&peer_node, &mref);
                        }
                        self.kernel
                            .state_mut()
                            .pending_dist_relationship_noprocs
                            .push(PendingDistRelationshipNoproc::Monitor {
                                local: target,
                                watcher: from,
                                ref_: mref,
                            });
                        return;
                    }
                    // A local watcher's `monitors_out[mref]` (and any OTP 24+
                    // `{tag, T}` custom DOWN tag) was recorded by its home owner
                    // by `monitor_setup`, so route the DOWN there. `noproc` is
                    // detached before crossing to an independently collected
                    // scheduler heap.
                    let noproc = Term::atom_indexed(
                        self.kernel
                            .state()
                            .atom_table()
                            .intern("noproc")
                            .expect("atom table cap exceeded"),
                    );
                    let object = match registered_name {
                        Some(name) => MonitorObject::Name {
                            name,
                            node: AtomIndex::pack(self.kernel.state().local_node(), 0, 0),
                        },
                        None => MonitorObject::Pid(target.clone()),
                    };
                    let routed = self
                        .kernel
                        .try_route_cross_sched(CrossSchedSignal::MonitorDown {
                            target: from.clone(),
                            mref: mref.clone(),
                            object: object.clone().into(),
                            reason: dreamvm_term::OffHeapTerm::detach(&noproc),
                        });
                    if !routed {
                        // The watcher is owned by THIS scheduler: deliver the
                        // `Signal::Down` directly (the local fallback the routed
                        // `MonitorDown` arm resolves to).
                        let Some(wkey) = self.local_pid_key(&from) else {
                            return;
                        };
                        if self
                            .kernel
                            .with_resident_mut(&wkey, |proc| {
                                // See `Process::settle_io_reply_on_down`.
                                proc.settle_io_reply_on_down(&mref);
                                proc.push_signal(Signal::Down {
                                    ref_id: mref,
                                    object,
                                    reason: noproc,
                                });
                            })
                            .is_some()
                        {
                            self.kernel.queue_wakeup(from);
                        }
                    }
                }
            }

            #[cfg(not(feature = "term-heap-kernel-migration"))]
            CrossSchedSignal::Demonitor { target, mref } => {
                let Some(key) = self.local_pid_key(&target) else {
                    return;
                };
                if self
                    .kernel
                    .with_resident_mut(&key, |proc| {
                        proc.push_signal(Signal::Demonitor { ref_id: mref });
                    })
                    .is_some()
                {
                    self.kernel.queue_wakeup(target);
                }
            }

            #[cfg(not(feature = "term-heap-kernel-migration"))]
            CrossSchedSignal::MonitorDown {
                target,
                mref,
                object,
                reason,
            } => {
                let Some(key) = self.local_pid_key(&target) else {
                    return;
                };
                if self
                    .kernel
                    .with_resident_mut(&key, |proc| {
                        // Same trap-slot settle as the resident DOWN path: a
                        // watcher parked on a synchronous io_request to the dead
                        // io-server never drains this signal.
                        proc.settle_io_reply_on_down(&mref);
                        proc.push_signal(Signal::Down {
                            ref_id: mref,
                            object: object.into(),
                            reason: reason.into_term(),
                        });
                    })
                    .is_some()
                {
                    self.kernel.queue_wakeup(target);
                }
            }

            #[cfg(not(feature = "term-heap-kernel-migration"))]
            CrossSchedSignal::Exit {
                target,
                from,
                reason,
                link_exit,
                priority,
            } => {
                // Materialize the detached reason and convert it to `ExitReason`
                // at the receiving scheduler's drain site, mirroring
                // `DistEvent::Exit`'s `term_to_exit_reason_sched` conversion.
                // `link_exit` rides the envelope (multi-scheduler K-A 5b): a
                // link-propagated exit from a crashing peer on a sibling
                // scheduler must apply the same trap semantics it would locally
                // (a `normal` link-exit is inert against a non-trapping partner;
                // the EXIT-message tagging differs from a direct `exit/2`).
                let exit_reason = term_to_exit_reason_sched(reason.into_term());
                let Some(key) = self.local_pid_key(&target) else {
                    return;
                };
                if self
                    .kernel
                    .with_resident_mut(&key, |proc| {
                        proc.push_signal(Signal::Exit {
                            from,
                            reason: exit_reason,
                            link_exit,
                            normal_kills: false,
                            trace_token: None,
                            // Rides the cross-scheduler envelope: `true` only for
                            // a `[priority]` exit through an active priority alias
                            // whose owner is homed on a sibling scheduler.
                            priority,
                        });
                    })
                    .is_some()
                {
                    self.kernel.queue_wakeup(target);
                }
            }

            #[cfg(not(feature = "term-heap-kernel-migration"))]
            CrossSchedSignal::GroupLeader {
                target,
                group_leader,
            } => {
                let Some(key) = self.local_pid_key(&target) else {
                    return;
                };
                if self
                    .kernel
                    .with_resident_mut(&key, |proc| {
                        proc.push_signal(Signal::SetGroupLeader {
                            new_leader: group_leader,
                        });
                    })
                    .is_some()
                {
                    self.kernel.queue_wakeup(target);
                }
            }

            #[cfg(feature = "term-heap-kernel-migration")]
            CrossSchedSignal::Send { .. }
            | CrossSchedSignal::Link { .. }
            | CrossSchedSignal::Unlink { .. }
            | CrossSchedSignal::UnlinkAck { .. }
            | CrossSchedSignal::Monitor { .. }
            | CrossSchedSignal::Demonitor { .. }
            | CrossSchedSignal::MonitorDown { .. }
            | CrossSchedSignal::PortMonitorDown(..)
            | CrossSchedSignal::Exit { .. }
            | CrossSchedSignal::GroupLeader { .. } => {
                unreachable!("selected deliveries settle before the control switch")
            }

            // The wakeup half of ADR-0022 decoupled delivery. Entries were staged
            // directly into `target`'s stable producer by the sender;
            // this hint says "ingest and schedule it." `ingest` folds the staged
            // messages/signals into the inbox in arrival order and runs the
            // io_reply intercept; then `target` is marked runnable. Idempotent and
            // order-free: a redundant or stale `Wake` just re-ingests an (empty)
            // producer, so it can never reorder the delivered stream. The
            // forward-on-miss guard above already re-routed a `Wake` whose target
            // belongs to another fixed owner, so here the target is resident (or a genuinely dead
            // pid, for which `ingest` is a no-op and the wakeup harmlessly finds
            // no process).
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            CrossSchedSignal::Wake { target } => {
                self.apply_staged_delivery_wake(target);
            }

            #[cfg(feature = "term-heap-kernel-migration")]
            CrossSchedSignal::AutoloadReady { target } => {
                let _ = self.kernel.publish_selected_autoload_ready(&target);
            }

            // A cross-process introspection request cannot be answered here:
            // the snapshot values
            // (call_stack / pdict / ip) live in the layer-7 `ProcessImpl`,
            // materialised only when the interpreter runs the target's slot.
            // Park it onto the target `Process`'s `pending_introspect` field and
            // wake the target; the interpreter drains it at its next slot,
            // snapshots its own state, and delivers the reply through the
            // request's reply cell. This is a *two-phase deferred signal*, the
            // one variant that parks-not-applies (mirroring how OTP queues the
            // process-info request signal for the target to self-serve).
            //
            // The local path parks the request directly. This arm carries the
            // same request across schedulers, and the reply returns through the
            // requester's reply slot.
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            CrossSchedSignal::IntrospectRequest {
                target,
                requester,
                req_ref,
                items,
            } => {
                use dreamvm_resources::cross_sched::IntrospectItems;
                let target_pid_term = Term::pid(target.clone());
                let Some(key) = self.local_pid_key(&target) else {
                    return;
                };

                // A dead/absent target: route the protocol's dead-target answer
                // straight back (no live record to read, no slot to park). An
                // `Exiting` record remains present while cleanup unwinds but
                // cannot serve new work, so presence alone is not an acceptance
                // check.
                if !self.kernel.resident_is_alive(&target) {
                    let result = if matches!(&items, IntrospectItems::CheckProcessCode(_)) {
                        Term::atom(erly_symbols::Atom::from_utf8(b"false").expect("ASCII atom"))
                    } else {
                        Term::atom(erly_symbols::Atom::from_utf8(b"undefined").expect("ASCII atom"))
                    };
                    self.route_introspect_reply_back(&requester, &req_ref, result);
                    return;
                }

                match items {
                    // LAYER-6-only single key: resolve + reply IMMEDIATELY against
                    // the parked Process record (no target wake; the value is fully
                    // available now, and reading it while parked gives OTP's
                    // request-for-other scheduling state). The reply is the BARE
                    // single-key value.
                    IntrospectItems::OwnerLayer6(layer6_key) => {
                        let value = self.resolve_owner_layer6_single(
                            &requester,
                            target_pid_term,
                            layer6_key.into_term(),
                        );
                        self.route_introspect_reply_back(&requester, &req_ref, value);
                    }
                    // LIST form: pre-resolve the `OwnerResolve` layer-6 entries
                    // against this Store now (target still parked, so correct
                    // scheduling state), leaving the layer-7 `Snapshot` entries for
                    // the target's own serve slot. Then park as the local list path
                    // does.
                    IntrospectItems::KeyList(list_items) => {
                        let resolved = self.resolve_owner_layer6_keylist(
                            &requester,
                            &target_pid_term,
                            list_items,
                        );
                        if self.kernel.with_resident_ops(|residents| {
                            residents.push_pending_introspect(
                                &key,
                                dreamvm_process::PendingIntrospect {
                                    requester: requester.clone(),
                                    req_ref: req_ref.clone(),
                                    items: IntrospectItems::KeyList(resolved),
                                    reply: dreamvm_resources::cross_sched::IntrospectReply::new(),
                                },
                            )
                        }) {
                            self.kernel.queue_wakeup(target.clone());
                        } else {
                            let undefined = Term::atom(
                                erly_symbols::Atom::from_utf8(b"undefined").expect("ASCII atom"),
                            );
                            self.route_introspect_reply_back(&requester, &req_ref, undefined);
                        }
                    }
                    // Pure layer-7 snapshot key (single form): park for the target's
                    // serve slot, exactly as the local fast path does.
                    items => {
                        let dead_result = if matches!(&items, IntrospectItems::CheckProcessCode(_))
                        {
                            Term::atom(erly_symbols::Atom::from_utf8(b"false").expect("ASCII atom"))
                        } else {
                            Term::atom(
                                erly_symbols::Atom::from_utf8(b"undefined").expect("ASCII atom"),
                            )
                        };
                        if self.kernel.with_resident_ops(|residents| {
                            residents.push_pending_introspect(
                                &key,
                                dreamvm_process::PendingIntrospect {
                                    requester: requester.clone(),
                                    req_ref: req_ref.clone(),
                                    items,
                                    reply: dreamvm_resources::cross_sched::IntrospectReply::new(),
                                },
                            )
                        }) {
                            self.kernel.queue_wakeup(target.clone());
                        } else {
                            self.route_introspect_reply_back(&requester, &req_ref, dead_result);
                        }
                    }
                }
            }

            // For a cross-scheduler introspection reply, the target's
            // owning scheduler computed the snapshot/boolean and routed it back to
            // the requester's home (here). Fill the requester's per-`req_ref`
            // reply slot directly -- the EXACT mechanism the `{io_reply, Ref, _}`
            // intercept uses (`io_reply_waiters`), applied to introspection. No
            // mailbox push: the slot is the rendezvous for the requester's trap
            // future, which polls it on the next `resume_completed_traps` pass.
            // A reply whose requester has since exited (its slot is gone) is a
            // silent no-op -- the requester is no longer trapped on it. At N=1 this
            // arm is never reached (the reply rides the in-process poll-cell).
            CrossSchedSignal::IntrospectReply {
                target,
                req_ref,
                result,
            } => {
                let Some(key) = self.local_pid_key(&target) else {
                    return;
                };
                if req_ref
                    .local_parts(self.kernel.state().identity_domain())
                    .is_none()
                {
                    return;
                }
                let slot = self
                    .kernel
                    .with_resident_mut(&key, |proc| {
                        proc.rare_opt_mut()
                            .and_then(|r| r.introspect_reply_waiters.remove(&req_ref))
                    })
                    .flatten();
                if let Some(slot) = slot
                    && let Ok(mut guard) = slot.lock()
                {
                    *guard = Some(result);
                    // Wake the requester so `resume_completed_traps` polls its
                    // now-resolvable trap promptly (the requester is `TrapWaiting`).
                    let _ = self.kernel.publish_pending_trap(&target);
                }
            }

            // A cross-process `check_process_code` live-frame request
            // (`soft_purge` / `purge`). This has the same park-not-apply
            // shape as `IntrospectRequest` -- the per-process op is a frame scan
            // that needs the layer-7 `ProcessImpl`, served at the target's next
            // slot. The carried `module` becomes a `CheckProcessCode` introspect
            // item; the boolean verdict rides the same reply cell.
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            CrossSchedSignal::CheckProcessCode {
                target,
                requester,
                req_ref,
                module,
            } => {
                let Some(key) = self.local_pid_key(&target) else {
                    return;
                };
                if self.kernel.with_resident_ops(|residents| {
                    residents.push_pending_introspect(
                        &key,
                        dreamvm_process::PendingIntrospect {
                            requester: requester.clone(),
                            req_ref: req_ref.clone(),
                            items:
                                dreamvm_resources::cross_sched::IntrospectItems::CheckProcessCode(
                                    module,
                                ),
                            reply: dreamvm_resources::cross_sched::IntrospectReply::new(),
                        },
                    )
                }) {
                    self.kernel.queue_wakeup(target);
                } else {
                    // The request raced target exit before admission. A dead
                    // process cannot retain an executable old-code frame.
                    let result =
                        Term::atom(erly_symbols::Atom::from_utf8(b"false").expect("ASCII atom"));
                    self.route_introspect_reply_back(&requester, &req_ref, result);
                }
            }

            // A suspender on another scheduler routed `suspend_process` for a
            // target owned here. The
            // per-suspender suspend count lives on our `Process` record, so we
            // apply it here under mutable owner access, matching the local
            // suspend BIF does against its own resident owner, then ack the boolean result
            // to the trapped requester via the shared `IntrospectReply` reply leg.
            //
            // `unless_suspending` is resolved here because its count is owner
            // state): ack `false` without incrementing when the requester already
            // suspends the target. A dead / raced-away target acks `badarg` (the
            // sync default's noproc; an async caller has already returned `true`
            // on its own scheduler, and its missing reply slot drops the ack
            // harmlessly).
            // A trace-flag write for a process this scheduler owns. Trace flags
            // live on the PCB, so only the owner may apply them; the calling
            // scheduler has already counted the match and recorded the tracee
            // in the VM-global session registry. Mirrors `apply_trace_to_pid`'s
            // resident path exactly, so a sibling-owned target ends up in the
            // same PCB state a self-owned one would.
            //
            // A target that exited between the caller's liveness check and this
            // drain is simply gone: the write is dropped, which is the same
            // outcome OTP reaches when its trace-change signal arrives after
            // the process is dead.
            CrossSchedSignal::SetTraceFlags {
                target,
                flags,
                tracer,
                how,
            } => {
                self.kernel.with_resident_mut(&target, |process| {
                    if how {
                        process.flags.trace_flags |= flags;
                        if flags != 0 {
                            process.flags.tracer = Some(tracer);
                        }
                    } else {
                        process.flags.trace_flags &= !flags;
                        if process.flags.trace_flags == 0 {
                            process.flags.tracer = None;
                        }
                    }
                });
            }
            CrossSchedSignal::SuspendProcess {
                target,
                requester,
                req_ref,
                unless_suspending,
            } => {
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                let atom =
                    |s: &[u8]| Term::atom(erly_symbols::Atom::from_utf8(s).expect("ASCII atom"));
                #[cfg(feature = "term-heap-kernel-migration")]
                let atom = |s: &[u8]| {
                    dreamvm_term::OwnedTerm::portable_atom(
                        erly_symbols::Atom::from_utf8(s).expect("ASCII atom"),
                    )
                };
                let Some(key) = self.local_pid_key(&target) else {
                    return;
                };
                let result = if !self.kernel.resident_is_alive(&target) {
                    atom(b"badarg")
                } else if unless_suspending
                    && self
                        .kernel
                        .with_resident(&key, |p| p.is_suspended_by(&requester))
                        .unwrap_or(false)
                {
                    atom(b"false")
                } else {
                    // Increment the requester's nested count on the target; the
                    // owner flips it to `Suspended` on the 0 -> 1 total edge. The
                    // origin half (`requester.suspending`) is a no-op here. The
                    // requester is not resident on this scheduler, which is
                    // correct: its home tracks the origin side.
                    self.kernel.with_resident_ops(|residents| {
                        residents.suspend_target(&requester, &target)
                    });
                    atom(b"true")
                };
                self.route_introspect_reply_back(&requester, &req_ref, result);
            }

            // Cross-scheduler `resume_process` mirrors
            // `SuspendProcess`. Decrement the requester's count on `target`
            // (re-enqueuing it when the total hits zero); ack `true`, or `badarg`
            // when the requester holds no suspend on it (OTP's "no previous suspend
            // or dead suspendee" -- `resume_target` returns `None` for an absent
            // target or a never-suspended one).
            CrossSchedSignal::ResumeProcess {
                target,
                requester,
                req_ref,
            } => {
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                let atom =
                    |s: &[u8]| Term::atom(erly_symbols::Atom::from_utf8(s).expect("ASCII atom"));
                #[cfg(feature = "term-heap-kernel-migration")]
                let atom = |s: &[u8]| {
                    dreamvm_term::OwnedTerm::portable_atom(
                        erly_symbols::Atom::from_utf8(s).expect("ASCII atom"),
                    )
                };
                if self.local_pid_key(&target).is_none() {
                    return;
                }
                let result = match self
                    .kernel
                    .with_resident_ops(|residents| residents.resume_target(&requester, &target))
                {
                    Some(_) => atom(b"true"),
                    None => atom(b"badarg"),
                };
                self.route_introspect_reply_back(&requester, &req_ref, result);
            }

            // A suspender that held a suspend on `target` has exited on another
            // scheduler; its exit path routed this fire-and-forget release. Drop
            // the dead suspender's whole nested count on `target` under our `&mut`
            // with the same `release_suspend_of` operation as the local exit path,
            // resuming
            // `target` if its total thereby reaches zero. No ack (the suspender is
            // gone); idempotent (a target that no longer carries the suspender is a
            // no-op). This is OTP's suspend-monitor DOWN auto-resume for a target
            // on a sibling scheduler.
            CrossSchedSignal::ReleaseSuspend { target, suspender } => {
                if self.local_pid_key(&target).is_none() {
                    return;
                }
                #[cfg(feature = "term-heap-kernel-migration")]
                {
                    let _ = self
                        .kernel
                        .commit_selected_release_suspend(&target, suspender);
                }
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                self.kernel.with_resident_ops(|residents| {
                    residents.release_suspend_of(&suspender, &target)
                });
            }

            // For cross-scheduler `cancel_timer` and `read_timer`, the caller
            // routes access to the scheduler that armed the timer, resolved
            // from the ref's word-one thread-id field. Consult that scheduler's
            // wheel using the same operation as the local BIF path.
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            CrossSchedSignal::AccessTimer {
                arming_home: _,
                timer_ref,
                requester,
                req_ref,
                cancel,
                async_mode,
                info,
            } => {
                let atom =
                    |s: &[u8]| Term::atom(erly_symbols::Atom::from_utf8(s).expect("ASCII atom"));
                let now = dreamvm_timer::now_ms();
                // `cancel` removes the entry; `read` peeks it. `None` = already
                // fired / cancelled / never here (OTP `time_left < 0 -> false`).
                let remaining = if cancel {
                    self.kernel.state_mut().timers_mut().cancel(&timer_ref, now)
                } else {
                    self.kernel.state_mut().timers_mut().read(&timer_ref, now)
                };
                // OTP `return_info` / `send_async_info`: remaining ms, or `false`.
                let remaining_term = match remaining {
                    Some(ms) => Term::int(ms as i64),
                    None => atom(b"false"),
                };
                if async_mode {
                    // The caller already returned `ok` on its own scheduler. When
                    // `info`, deliver the `{cancel_timer | read_timer, Ref, Result}`
                    // info message to it (routed cross-scheduler by `send`); when
                    // `!info`, nothing more to do (OTP `async && !info -> ok`).
                    if info {
                        let tag = if cancel {
                            atom(b"cancel_timer")
                        } else {
                            atom(b"read_timer")
                        };
                        let msg = Term::tuple(vec![
                            tag,
                            Term::reference(timer_ref.clone()),
                            remaining_term,
                        ]);
                        // Route to the caller wherever it lives (it is on another
                        // scheduler): `deliver_routed` is the cross-scheduler seam
                        // + wakeup the timer-fire path uses. A dead caller drops
                        // the message (BEAM's silent drop).
                        if self.local_pid_key(&requester).is_some() {
                            self.kernel.with_resident_ops(|residents| {
                                residents.deliver_routed(&requester, msg)
                            });
                        }
                    }
                } else {
                    // Sync: reply through the shared introspect-reply leg so the
                    // trapped caller resumes. `!info -> ok`, else the remaining ms /
                    // `false` (OTP `access_sched_local_btm` with `return_res`).
                    let result = if info { remaining_term } else { atom(b"ok") };
                    self.route_introspect_reply_back(&requester, &req_ref, result);
                }
            }
        }
    }

    /// Drain the [`HostOp`] effect channel under scheduler ownership.
    ///
    /// Host drive tasks cannot hold mutable resident state. Each queued
    /// effect is therefore applied here at the slot boundary, before dequeue.
    /// The channel is non-blocking when no host work is pending.
    pub(super) fn drain_host_ops(&mut self) {
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        for op in self.kernel.take_host_ops() {
            self.apply_host_op(op);
        }
        #[cfg(feature = "term-heap-kernel-migration")]
        {
            let mut external_taken = 0usize;
            'host_ops: loop {
                let mut progressed = false;
                // A ready Device FIFO is one ordered cutoff. Consume its finite
                // installed prefix before any native or external HostOp can
                // activate a different cutoff. A refusal retains the exact
                // head, schedules its retry, and admits no later work.
                loop {
                    match self.drive_one_pending_selected_device_apply_result() {
                        Some(SelectedDeviceApplySettlement::Retry) => break 'host_ops,
                        Some(SelectedDeviceApplySettlement::Settled) => progressed = true,
                        None => break,
                    }
                }
                if self.io.pending_selected_native_apply_result_head.is_some() {
                    let _ = self.drive_one_pending_selected_native_apply_result();
                    if self.io.pending_selected_native_apply_result_head.is_some() {
                        self.arm_selected_native_continuation_retry();
                        break;
                    }
                    progressed = true;
                }
                if self.io.pending_selected_apply_mfa.is_some() {
                    self.drive_pending_selected_apply_mfa();
                    if self.io.pending_selected_apply_mfa.is_some() {
                        self.arm_selected_native_continuation_retry();
                    }
                    break;
                }
                if self.io.pending_selected_native_apply_fun.is_some() {
                    self.drive_pending_selected_native_apply_fun();
                    if self.io.pending_selected_native_apply_fun.is_some() {
                        self.arm_selected_native_continuation_retry();
                    }
                    break;
                }
                if self.kernel.selected_off_vm_eval_pending() {
                    if let Some(request) = self.kernel.drive_selected_off_vm_eval() {
                        self.admit_selected_off_vm_eval(request);
                    }
                    progressed = true;
                }
                if self.kernel.drive_selected_off_vm_send() {
                    progressed = true;
                }
                if self.kernel.drive_selected_off_vm_call() {
                    progressed = true;
                }
                if self.kernel.selected_host_op_cutoff_active() {
                    break;
                }
                if let Some(op) = self.kernel.take_one_trusted_host_op() {
                    self.apply_host_op(op);
                    progressed = true;
                }
                if self.io.pending_selected_apply_mfa.is_some() {
                    self.arm_selected_native_continuation_retry();
                    break;
                }
                if self.io.pending_selected_native_apply_fun.is_some() {
                    self.arm_selected_native_continuation_retry();
                    break;
                }
                if self.kernel.selected_host_op_cutoff_active() {
                    break;
                }
                if external_taken < crate::process_kernel::EXTERNAL_INGRESS_BOUND
                    && let Some(op) = self.kernel.take_one_bounded_host_op()
                {
                    self.apply_host_op(op);
                    external_taken += 1;
                    progressed = true;
                }
                if self.io.pending_selected_apply_mfa.is_some() {
                    self.arm_selected_native_continuation_retry();
                    break;
                }
                if self.io.pending_selected_native_apply_fun.is_some() {
                    self.arm_selected_native_continuation_retry();
                    break;
                }
                if self.kernel.selected_host_op_cutoff_active() || !progressed {
                    break;
                }
            }
        }
    }

    /// Convert pending signals for installed native hosts into messages or exits.
    ///
    /// A native `RustProcess` runs no bytecode, so nothing drives its signal
    /// queue on its own: without this, a monitor `DOWN` (a supervised child's
    /// crash) or a linked `EXIT` delivered to a supervised host would sit in its
    /// signal queue forever and never reach `handle_message`. This mirrors the
    /// per-signal handling the interpreter's `LoopRec` drain performs: a `Down`
    /// becomes the OTP
    /// `{'DOWN', Ref, process, Object, Reason}` message (gated on the monitor
    /// still being live), a trapped `Exit` becomes `{'EXIT', From, Reason}` (or
    /// kills a non-trapping host), and `Monitor` / `Link` bookkeeping signals are
    /// folded in. Runs immediately before [`Self::drive_rust_hosts`] so the
    /// resulting messages are flushed through `handle_message` the same slot.
    pub(super) fn drain_rust_host_signals(&mut self) {
        if self.kernel.rust_hosts_is_empty() {
            return;
        }
        for pid in self.kernel.rust_host_pids() {
            self.drain_native_process_signals(&pid);
        }
    }

    /// Fold queued signals into the mailbox of a native process that has no
    /// interpreter loop of its own. Rust hosts and fibers share this path.
    fn drain_native_process_signals(&mut self, pid: &DreamPid) {
        self.kernel.drain_native_process_signals(pid);
        #[cfg(feature = "term-heap-kernel-migration")]
        if self
            .kernel
            .with_resident(pid, dreamvm_process::Process::has_deferred_message_builders)
            .unwrap_or(false)
        {
            // One native drain advances one bounded builder slice. Publish a
            // fresh owner-thread turn instead of looping through an unbounded
            // charlist in this one.
            let _ = self
                .kernel
                .nominate_pending_resident_service(pid, 0, dreamvm_timer::now_ms());
        }
    }

    /// Drive native-host mailboxes and the nonresident file-device service.
    ///
    /// A call to a native host first enters its process mailbox. Driving the
    /// host forwards that message to its asynchronous handler, whose resulting
    /// [`HostOp`] is applied by [`Self::drain_host_ops`]. This runs alongside the
    /// host-op drain in the slot prologue and is a no-op when no native driver
    /// is installed.
    pub(super) fn drive_rust_hosts(&mut self) {
        if self.kernel.native_drivers_are_empty() {
            return;
        }
        let pending_work_defaults = self.kernel.state().pending_work_defaults().get();
        let queue_checks_armed =
            !pending_work_defaults.is_empty() || self.kernel.has_pending_work_limited_residents();

        // A native host has no interpreter slot where the ordinary queue-cap
        // checks can run. Enforce the same owner-termination policy around its
        // signal fold and mailbox drive, using the process-owned pending counts
        // so work already handed to an async/thread/service bridge remains
        // visible. No individual message or signal is dropped.
        let signal_candidates = if pending_work_defaults.pending_signals().is_some() {
            self.kernel.rust_host_pids()
        } else if queue_checks_armed {
            self.kernel.pending_work_limited_rust_host_pids()
        } else {
            Vec::new()
        };
        let overloaded: Vec<_> = signal_candidates
            .into_iter()
            .filter_map(|pid| {
                let defaults = self.kernel.state().pending_work_defaults();
                self.kernel
                    .with_resident(&pid, |process| {
                        let limit = defaults
                            .effective(process.pending_work_limits())
                            .pending_signals()?;
                        (process.pending_signal_len() as u64 >= limit.get()).then_some(limit)
                    })
                    .flatten()
                    .map(|limit| (pid, limit))
            })
            .collect();
        for (pid, limit) in overloaded {
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            {
                let atom = self
                    .env
                    .atom_table
                    .intern("signal_queue_overflow")
                    .expect("atom table cap");
                let reason =
                    Term::tuple(vec![Term::atom_indexed(atom), Term::int(i64::from(limit))]);
                self.terminate_process_immediately(&pid, ExitReason::Abnormal(reason));
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            self.terminate_pending_work_overflow_immediately(
                &pid,
                dreamvm_process::PendingWorkKind::PendingSignals,
                limit,
            );
        }

        if self.kernel.native_drivers_are_empty() {
            return;
        }
        self.drain_rust_host_signals();

        let message_candidates = if pending_work_defaults.pending_messages().is_some() {
            self.kernel.rust_host_pids()
        } else if queue_checks_armed {
            self.kernel.pending_work_limited_rust_host_pids()
        } else {
            Vec::new()
        };
        let overloaded: Vec<_> = message_candidates
            .into_iter()
            .filter_map(|pid| {
                let defaults = self.kernel.state().pending_work_defaults();
                self.kernel
                    .with_resident(&pid, |process| {
                        let limit = defaults
                            .effective(process.pending_work_limits())
                            .pending_messages()?;
                        (process.pending_message_len() as u64 >= limit.get()).then_some(limit)
                    })
                    .flatten()
                    .map(|limit| (pid, limit))
            })
            .collect();
        for (pid, limit) in overloaded {
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            {
                let atom = self
                    .env
                    .atom_table
                    .intern("message_queue_overflow")
                    .expect("atom table cap");
                let reason =
                    Term::tuple(vec![Term::atom_indexed(atom), Term::int(i64::from(limit))]);
                self.terminate_process_immediately(&pid, ExitReason::Abnormal(reason));
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            self.terminate_pending_work_overflow_immediately(
                &pid,
                dreamvm_process::PendingWorkKind::PendingMessages,
                limit,
            );
        }

        if self.kernel.native_drivers_are_empty() {
            return;
        }
        let pass_start = std::time::Instant::now();
        let ledger = &mut self.drive_ledger;
        let (_progressed, fatal_exits) =
            self.kernel
                .drive_rust_hosts_with(|kind, messages, elapsed| {
                    ledger.record_driver(kind, messages, elapsed);
                });
        let _service_progressed =
            self.kernel
                .drive_file_device_service_with(|kind, messages, elapsed| {
                    ledger.record_driver(kind, messages, elapsed);
                });
        ledger.record_pass(pass_start.elapsed());
        for (pid, reason) in fatal_exits {
            self.terminate_process_immediately(&pid, reason);
        }
    }

    /// Drive the installed native hosts once for the diagnostic drive-pass bench.
    ///
    /// This hidden helper lets `benches/drive_pass.rs` measure the same host pass
    /// used by a scheduler slot without including the rest of [`Self::run_one`].
    #[doc(hidden)]
    pub fn drive_rust_hosts_for_bench(&mut self) {
        self.drive_rust_hosts();
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn finish_claimed_owner_child_close(
        &mut self,
        pid: &dreamvm_term::Pid,
        generation: dreamvm_process::DirectoryGeneration,
        close: crate::spawn_child::OwnerChildClose,
    ) {
        let (reason, ticket) = close.into_parts();
        let reason = match reason {
            crate::spawn_child::ChildCloseReason::Source(source) => {
                self.kernel.accept_selected_native_exit_source(
                    pid.clone(),
                    generation,
                    source,
                    Some((None, ticket)),
                );
                self.reap_pending_fiber_bootstrap(pid);
                return;
            }
            reason => reason,
        };
        let terminal = self
            .kernel
            .select_claimed_startup_close_request(pid, generation, reason, &ticket)
            .expect("an exact claimed child close retains terminal authority");
        match terminal {
            crate::process_kernel::ResidentTerminalStart::Ready(selected) => {
                self.finish_selected_process_immediately(selected, 0);
            }
            crate::process_kernel::ResidentTerminalStart::Prepared(prepared) => {
                let _ = self.finish_prepared_selected_process_immediately(prepared);
            }
            crate::process_kernel::ResidentTerminalStart::Deferred
            | crate::process_kernel::ResidentTerminalStart::Missing => {}
        }
        self.reap_pending_fiber_bootstrap(pid);
    }

    /// Run queued child factories and cleanup requests under `&mut Scheduler`.
    ///
    /// Rust hosts cannot borrow the scheduler, so they enqueue a
    /// [`crate::SpawnChildRequest`] and wait off-thread. The default drain takes
    /// the complete queued batch before invoking a factory. The selected drain
    /// releases the receiver borrow after each dequeue and consumes a FIFO
    /// prefix until a source installs the HostOp cutoff.
    ///
    /// Spawn requests run in queue order and return an armed child lease. A
    /// factory panic becomes [`crate::ChildFactoryPanic`] for the waiting host;
    /// it does not unwind through the scheduler thread. Reap requests cancel a
    /// pending fiber bootstrap before terminating the unclaimed child.
    pub(super) fn drain_spawn_child_requests(&mut self) {
        // Collect first in the default profile: a factory takes
        // `&mut Scheduler`, so the kernel must release its receiver borrow
        // before the factory runs.
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let mut requests = self.kernel.take_spawn_child_requests().into_iter();
        let cleanup = self.kernel.spawn_child_sender();
        loop {
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            let Some(req) = requests.next() else {
                break;
            };
            #[cfg(feature = "term-heap-kernel-migration")]
            // A selected source close may install the bounded off-VM build
            // cutoff. Consume the FIFO prefix request by request until the
            // channel is empty or a source installs that cutoff. In the
            // latter case every suffix remains in channel order for the
            // bounded continuation retry.
            let Some(req) = (!self.kernel.selected_host_op_cutoff_active())
                .then(|| self.kernel.take_one_spawn_child_request())
                .flatten()
            else {
                break;
            };
            match req.into_kind() {
                crate::spawn_child::SpawnChildRequestKind::Admit {
                    opts,
                    builder,
                    runtime_receiver,
                    ready_link,
                    ready_link_witness,
                    requester,
                    reply,
                } => {
                    let Ok(reply) = reply.try_accept() else {
                        continue;
                    };
                    let ready_link = match crate::spawn_child::resolve_child_request_link(
                        &self.kernel,
                        requester.as_deref(),
                        ready_link,
                        ready_link_witness,
                    ) {
                        Ok(ready_link) => ready_link,
                        Err(error) => {
                            let _ = reply.send(Err(Box::new(error)));
                            continue;
                        }
                    };
                    let mut admission = match crate::ChildAdmission::new(self, opts, ready_link) {
                        Ok(admission) => admission,
                        Err(error) => {
                            let _ = reply.send(Err(Box::new(error)));
                            continue;
                        }
                    };
                    let built = {
                        let _caught = dreamvm_resources::CaughtDispatch::new();
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            builder(&mut admission, runtime_receiver)
                        }))
                    };
                    let result = match built {
                        Ok(Ok(seat)) => admission.accept(seat, cleanup.clone()),
                        Ok(Err(error)) => {
                            admission.abort();
                            drop(admission);
                            Err(error)
                        }
                        Err(payload) => {
                            admission.abort();
                            drop(admission);
                            let message = payload
                                .downcast_ref::<&str>()
                                .map(|s| (*s).to_owned())
                                .or_else(|| payload.downcast_ref::<String>().cloned())
                                .unwrap_or_else(|| "non-string panic payload".to_owned());
                            let message =
                                dreamvm_resources::truncate_panic_message(&message).to_owned();
                            Err(Box::new(crate::ChildFactoryPanic::new(message))
                                as crate::ChildSpawnError)
                        }
                    };
                    if let Err(result) = reply.send(result)
                        && let Ok(receipt) = *result
                    {
                        let (pid, generation, close) = receipt.disarm_for_immediate_close();
                        let current = self
                            .kernel
                            .state()
                            .pid_directory_handle()
                            .directory_generation(&pid)
                            == Some(generation);
                        #[cfg(not(feature = "term-heap-kernel-migration"))]
                        if current {
                            self.reap_pending_fiber_bootstrap(&pid);
                            self.terminate_process_immediately(
                                &pid,
                                close.reason().into_exit_reason(),
                            );
                        }
                        #[cfg(not(feature = "term-heap-kernel-migration"))]
                        close.complete();
                        #[cfg(feature = "term-heap-kernel-migration")]
                        if current {
                            self.finish_claimed_owner_child_close(&pid, generation, close);
                        } else {
                            close.complete();
                        }
                    }
                }
                crate::spawn_child::SpawnChildRequestKind::Close {
                    pid,
                    generation,
                    kind,
                    reason,
                    ticket,
                } => {
                    #[cfg(not(feature = "term-heap-kernel-migration"))]
                    {
                        let reason = reason.into_exit_reason();
                        if let Some(selected) = self
                            .kernel
                            .select_startup_close_request(
                                &pid,
                                generation,
                                kind,
                                reason.clone(),
                                &ticket,
                            )
                            .expect("a matching startup close retains its exact terminal authority")
                        {
                            self.reap_pending_fiber_bootstrap(&pid);
                            let reason_term = reason.term_clone(&self.env.atom_table);
                            self.finish_selected_process_immediately(&pid, reason_term, selected);
                        }
                    }
                    #[cfg(feature = "term-heap-kernel-migration")]
                    {
                        let terminal = match reason {
                            crate::spawn_child::ChildCloseReason::Kill => {
                                self.kernel.select_owned_startup_close_request(
                                    &pid,
                                    generation,
                                    kind,
                                    dreamvm_process::SelectedStartupCloseReason::from_owned(
                                        OwnedTerm::portable_atom(Atom::known("killed")),
                                    ),
                                    &ticket,
                                )
                            }
                            crate::spawn_child::ChildCloseReason::Owned(reason) => {
                                self.kernel.select_owned_startup_close_request(
                                    &pid, generation, kind, reason, &ticket,
                                )
                            }
                            crate::spawn_child::ChildCloseReason::Source(source) => {
                                self.kernel.accept_selected_native_exit_source(
                                    pid.clone(),
                                    generation,
                                    source,
                                    Some((Some(kind), Arc::clone(&ticket))),
                                );
                                continue;
                            }
                        }
                        .expect("a matching startup close retains its exact terminal authority");
                        match terminal {
                            crate::process_kernel::ResidentTerminalStart::Ready(selected) => {
                                self.finish_selected_process_immediately(selected, 0);
                            }
                            crate::process_kernel::ResidentTerminalStart::Prepared(prepared) => {
                                let _ = self.finish_prepared_selected_process_immediately(prepared);
                            }
                            crate::process_kernel::ResidentTerminalStart::Deferred
                            | crate::process_kernel::ResidentTerminalStart::Missing => {}
                        }
                        self.reap_pending_fiber_bootstrap(&pid);
                    }
                }
                crate::spawn_child::SpawnChildRequestKind::Activate {
                    pid,
                    generation,
                    kind,
                    drive_gate,
                    runtime_slot,
                    reply,
                } => {
                    let mut owner_close = if reply.is_closed() {
                        runtime_slot
                            .claim_close_for_owner(crate::spawn_child::ChildCloseReason::Kill)
                    } else {
                        let result = match runtime_slot.run_while_armed(|| {
                            crate::spawn_child::activate_child(
                                self,
                                &pid,
                                generation,
                                kind,
                                &drive_gate,
                            )
                        }) {
                            Some(Ok(())) => Ok(crate::spawn_child::ChildActivationClaim::new(
                                pid.clone(),
                                generation,
                                kind,
                                drive_gate,
                                runtime_slot.clone(),
                            )),
                            Some(Err(_)) => Err(crate::ChildReadyError::ActivationFailed),
                            None => Err(crate::ChildReadyError::StartupTerminated),
                        };
                        let mut close = result
                            .is_err()
                            .then(|| {
                                runtime_slot.claim_close_for_owner(
                                    crate::spawn_child::ChildCloseReason::Kill,
                                )
                            })
                            .flatten();
                        match reply.send(result) {
                            Ok(()) => {}
                            Err(Ok(mut claim)) => {
                                close = claim.disarm_for_immediate_close().or(close);
                            }
                            Err(Err(_)) => {}
                        }
                        close
                    };
                    if let Some(close) = owner_close.take() {
                        let current = self
                            .kernel
                            .state()
                            .pid_directory_handle()
                            .directory_generation(&pid)
                            == Some(generation);
                        #[cfg(not(feature = "term-heap-kernel-migration"))]
                        if current {
                            self.reap_pending_fiber_bootstrap(&pid);
                            self.terminate_process_immediately(
                                &pid,
                                close.reason().into_exit_reason(),
                            );
                        }
                        #[cfg(not(feature = "term-heap-kernel-migration"))]
                        close.complete();
                        #[cfg(feature = "term-heap-kernel-migration")]
                        if current {
                            self.finish_claimed_owner_child_close(&pid, generation, close);
                        } else {
                            close.complete();
                        }
                    }
                }
                crate::spawn_child::SpawnChildRequestKind::ReleaseDrive {
                    pid,
                    generation,
                    kind,
                    drive_gate,
                } => {
                    if drive_gate.is_released() {
                        let _ = crate::spawn_child::release_child_drive(
                            self,
                            &pid,
                            generation,
                            kind,
                            &drive_gate,
                        );
                    } else if crate::spawn_child::child_drive_gate_matches(
                        self,
                        &pid,
                        generation,
                        kind,
                        &drive_gate,
                    ) {
                        let _ = cleanup.send(crate::SpawnChildRequest::release_drive(
                            pid, generation, kind, drive_gate,
                        ));
                    }
                }
                crate::spawn_child::SpawnChildRequestKind::ReleaseStartupWait {
                    pid,
                    generation,
                    kind,
                } => {
                    let _ = crate::spawn_child::release_child_startup_wait(
                        self, &pid, generation, kind,
                    );
                }
                crate::spawn_child::SpawnChildRequestKind::FinishReady {
                    pid,
                    generation,
                    link_to,
                    runtime_slot,
                    reply,
                } => {
                    let current = self
                        .kernel
                        .state()
                        .pid_directory_handle()
                        .directory_generation(&pid)
                        == Some(generation);
                    if reply.is_closed() {
                        if let Some(close) = runtime_slot
                            .claim_close_for_owner(crate::spawn_child::ChildCloseReason::Kill)
                        {
                            #[cfg(not(feature = "term-heap-kernel-migration"))]
                            if current {
                                self.reap_pending_fiber_bootstrap(&pid);
                                self.terminate_process_immediately(
                                    &pid,
                                    close.reason().into_exit_reason(),
                                );
                            }
                            #[cfg(not(feature = "term-heap-kernel-migration"))]
                            close.complete();
                            #[cfg(feature = "term-heap-kernel-migration")]
                            if current {
                                self.finish_claimed_owner_child_close(&pid, generation, close);
                            } else {
                                close.complete();
                            }
                        }
                        continue;
                    }
                    let mut terminal = crate::spawn_child::finish_child_ready(
                        self,
                        pid.clone(),
                        generation,
                        link_to,
                        runtime_slot,
                    );
                    if let Some(close) = terminal.take_failure_close() {
                        let current = self
                            .kernel
                            .state()
                            .pid_directory_handle()
                            .directory_generation(&pid)
                            == Some(generation);
                        #[cfg(not(feature = "term-heap-kernel-migration"))]
                        if current {
                            self.reap_pending_fiber_bootstrap(&pid);
                            self.terminate_process_immediately(
                                &pid,
                                close.reason().into_exit_reason(),
                            );
                        }
                        #[cfg(not(feature = "term-heap-kernel-migration"))]
                        close.complete();
                        #[cfg(feature = "term-heap-kernel-migration")]
                        if current {
                            self.finish_claimed_owner_child_close(&pid, generation, close);
                        } else {
                            close.complete();
                        }
                    }
                    if let Some(close) = terminal.acknowledge(reply) {
                        let current = self
                            .kernel
                            .state()
                            .pid_directory_handle()
                            .directory_generation(&pid)
                            == Some(generation);
                        #[cfg(not(feature = "term-heap-kernel-migration"))]
                        if current {
                            self.reap_pending_fiber_bootstrap(&pid);
                            self.terminate_process_immediately(
                                &pid,
                                close.reason().into_exit_reason(),
                            );
                        }
                        #[cfg(not(feature = "term-heap-kernel-migration"))]
                        close.complete();
                        #[cfg(feature = "term-heap-kernel-migration")]
                        if current {
                            self.finish_claimed_owner_child_close(&pid, generation, close);
                        } else {
                            close.complete();
                        }
                    }
                }
            }
        }
    }

    /// Answer queued substrate queries under scheduler-owned state.
    ///
    /// Host tasks cannot read ProcessState or the resident Store directly. They enqueue a
    /// [`SubstrateQuery`] with a reply channel, and this drain applies it on the
    /// scheduler thread after [`Self::drain_host_ops`]. That order makes an
    /// earlier host effect visible to a later query when both resolve to this
    /// worker. Cross-worker ordering requires the scheduler-set quiescence
    /// fence.
    ///
    /// Pid-scoped queries use the same fixed-home resolver as process signals.
    /// A query routed to another owner leaves this scheduler's batch. Node-wide
    /// query variants perform their own sibling fan-out and merge. A dropped
    /// reply receiver is benign because the caller no longer needs the answer.
    pub(super) fn drain_substrate_queries(&mut self) {
        for mut query in self.kernel.take_queries() {
            let process_target = query.process_target().and_then(|pid| {
                pid.local_parts(self.kernel.state().identity_domain())
                    .map(|_| pid.clone())
            });
            if let Some(pid) = process_target.as_ref()
                && !self.kernel.home_is_local(pid)
            {
                let Some(home) = self.kernel.state().coordination_owner_home(pid) else {
                    // A live Moving precursor has no production coordination
                    // owner. Drop the query fail-closed rather than applying it
                    // against this sibling's absent resident.
                    continue;
                };
                let Some(local_query) = self.kernel.route_substrate_query(home, query) else {
                    continue;
                };
                query = local_query;
            }
            self.apply_substrate_query(query);
        }
    }

    fn apply_substrate_query(&mut self, query: SubstrateQuery) {
        match query {
            SubstrateQuery::RustlerNifSend {
                caller,
                target,
                msg,
                reply,
            } => {
                #[cfg(feature = "term-heap-kernel-migration")]
                self.kernel
                    .admit_rustler_nif_send(caller, target, msg, reply);
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                {
                    let delivered = self.kernel.with_resident_ops(|residents| {
                        dreamvm_bif_erlang::trace::execute_nif_send(
                            residents,
                            &caller,
                            &target,
                            msg.into_term(),
                        )
                    });
                    let _ = reply.send(delivered);
                }
            }
            SubstrateQuery::IsProcessAlive { pid, reply } => {
                let alive = pid
                    .local_parts(self.kernel.services.identity_domain())
                    .is_none()
                    || self
                        .kernel
                        .with_resident_ops(|residents| residents.is_alive(&pid));
                // A dropped receiver means the host stopped waiting; ignore.
                let _ = reply.send(alive);
            }
            SubstrateQuery::CanonicalLocalPid { pid, reply } => {
                let canonical = self.kernel.services.canonical_local_pid(&pid);
                let _ = reply.send(canonical);
            }
            SubstrateQuery::Whereis { name, reply } => {
                let resolved = match self
                    .kernel
                    .services
                    .whereis_name(&AtomIndex::pack(name, 0, 0))
                {
                    Some(dreamvm_process::RegName::Pid(p)) => Some(p),
                    _ => None,
                };
                let _ = reply.send(resolved);
            }
            SubstrateQuery::BreakInfo {
                kind: BreakInfoKind::ProcInfo,
                reply,
            } => {
                if let Some(SubstrateQuery::BreakInfo { kind, reply }) = self
                    .kernel
                    .fanout_process_list_query(SubstrateQuery::BreakInfo {
                        kind: BreakInfoKind::ProcInfo,
                        reply,
                    })
                {
                    let _ = reply.send(self.render_break_info(kind));
                }
            }
            SubstrateQuery::BreakInfo {
                kind: BreakInfoKind::SystemInfo,
                reply,
            } => {
                let shared = self.break_system_info_shared();
                if let Some((reply, shared)) = self.kernel.fanout_system_info_query(reply, shared) {
                    let _ = reply.send(shared.render(self.break_system_info_process_stats()));
                }
            }
            SubstrateQuery::BreakInfo {
                kind: BreakInfoKind::DbTables,
                reply,
            } => {
                // ETS lives in the Environment shared by every scheduler. Take
                // one snapshot, then use the fan-out as an all-scheduler
                // availability barrier so shutdown cannot produce a plausible
                // partial node view.
                let entries = self.render_break_db_table_entries();
                if let Some((kind, reply)) =
                    self.kernel
                        .fanout_break_info_query(BreakInfoKind::DbTables, reply, entries)
                {
                    let _ = reply.send(self.render_break_info(kind));
                }
            }
            SubstrateQuery::BreakInfo {
                kind: BreakInfoKind::PortInfo,
                reply,
            } => {
                // Port tables are scheduler-owned. Every scheduler contributes
                // its records, and the aggregate restores OTP's ascending
                // node-wide port-table order.
                if let Some((kind, reply)) =
                    self.kernel
                        .fanout_break_info_query(BreakInfoKind::PortInfo, reply, Vec::new())
                {
                    let _ = reply.send(self.render_break_info(kind));
                }
            }
            SubstrateQuery::BreakInfo { kind, reply } => {
                // The centrally owned break-menu state dumps (`l`/`d`): the
                // SIGINT handler cannot reach the live tables, so it round-
                // trips here and we render under `&self` on the scheduler
                // thread. See `break_info.rs`. A dropped reply (handler timed
                // out / shell exited) is a benign no-op.
                let _ = reply.send(self.render_break_info(kind));
            }
            SubstrateQuery::ProcessKillerList { reply } => {
                // `k` sub-loop: hand the break handler the whole process
                // listing (newest-first, each entry carrying its resolved pid
                // + pre-rendered info block) so it can drive the interactive
                // `(k)ill (n)ext (r)eturn:` navigation over the tty. See
                // `break_info.rs`.
                if let Some(SubstrateQuery::ProcessKillerList { reply }) = self
                    .kernel
                    .fanout_process_list_query(SubstrateQuery::ProcessKillerList { reply })
                {
                    let mut entries = self.render_break_process_entries();
                    entries.sort_by_key(|e| std::cmp::Reverse(e.pid.id()));
                    let _ = reply.send(entries);
                }
            }
            SubstrateQuery::ProcessListPart { aggregation } => {
                aggregation.contribute(self.render_break_process_entries());
            }
            SubstrateQuery::SystemInfoPart { aggregation } => {
                aggregation.contribute(self.break_system_info_process_stats());
            }
            SubstrateQuery::BreakInfoPart { kind, aggregation } => match kind {
                BreakInfoKind::DbTables => aggregation.contribute(Vec::new()),
                BreakInfoKind::PortInfo => {
                    aggregation.contribute(self.render_break_port_entries());
                }
                _ => unreachable!("break-info parts are only ETS or ports"),
            },
            SubstrateQuery::KillProcess { pid, reply } => {
                // `k` sub-loop kill action: deliver an untrappable `kill`
                // exit signal to the selected process (OTP `break.c` sends
                // `am_kill` from init). Reply whether the target was alive.
                let _ = reply.send(self.kill_process_from_break(&pid));
            }
            // Typed introspection reads for off-VM callers.
            //
            // An off-VM caller cannot read scheduler-owned ProcessState
            // in place, so it round-trips here; we answer under `&mut self`
            // on the scheduler thread. Each mirrors the on-scheduler `Env`
            // read of the same name (`dreamvm_bif_traits::Env`), reading the
            // same state and node-substrate sources as their on-scheduler counterparts.
            SubstrateQuery::Registered { reply } => {
                let _ = reply.send(self.kernel.services.registered_atoms());
            }
            SubstrateQuery::Nodes { reply } => {
                // The same connected-node snapshot `erlang:nodes/0` and the
                // Env `nodes()` read use; an unparseable name is dropped.
                let names = dreamvm_bif_erlang::lifecycle::connected_node_names()
                    .iter()
                    .filter_map(|n| erly_symbols::NodeName::parse(n).ok())
                    .collect();
                let _ = reply.send(names);
            }
            SubstrateQuery::ProcessSummary { pid, reply } => {
                let summary = self
                    .kernel
                    .with_resident_ops(|residents| residents.process_summary(&pid));
                let _ = reply.send(summary);
            }
            SubstrateQuery::Memory { reply } => {
                self.kernel
                    .fanout_memory_query(SubstrateQuery::Memory { reply });
            }
            SubstrateQuery::MemoryPart { aggregation } => {
                aggregation.contribute(self.kernel.resident_memory_stats());
            }
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            SubstrateQuery::LargestProcessMemoryPart { pid, aggregation } => {
                let Some(pid_key) = self.local_pid_key(&pid) else {
                    aggregation.unavailable();
                    return;
                };
                let bytes = self
                    .kernel
                    .with_resident(&pid_key, |process| process.memory_bytes());
                aggregation.contribute(pid, bytes);
            }
        }
    }

    /// Apply a single [`HostOp`] through the scheduler-owned process kernel.
    ///
    /// Split out of [`Self::drain_host_ops`] so the per-op mapping reads as a
    /// flat `match` over the wire enum. Every arm is a thin adapter onto an
    /// existing primitive -- no new node-state machinery lives here.
    fn apply_host_op(&mut self, op: HostOp) {
        let op = match op {
            HostOp::Resident {
                subject,
                generation,
                op,
            } => {
                #[cfg(feature = "term-heap-kernel-migration")]
                let op = match op {
                    dreamvm_node_substrate::ResidentHostOp::SendSource { dest, source } => {
                        self.kernel.accept_selected_rust_host_send_source(
                            subject, generation, dest, source,
                        );
                        return;
                    }
                    dreamvm_node_substrate::ResidentHostOp::ExitSource { to, source, ack } => {
                        self.kernel
                            .accept_selected_host_exit_source(subject, generation, to, source, ack);
                        return;
                    }
                    dreamvm_node_substrate::ResidentHostOp::ReplySource { target, source } => {
                        self.kernel.accept_selected_rust_host_reply_source(
                            subject, generation, target, source,
                        );
                        return;
                    }
                    dreamvm_node_substrate::ResidentHostOp::TerminateSelfSource { envelope } => {
                        self.kernel.accept_selected_native_exit_source(
                            subject,
                            generation,
                            envelope.into_source(),
                            None,
                        );
                        return;
                    }
                    dreamvm_node_substrate::ResidentHostOp::ArmNativeTimerSource {
                        ref_,
                        destination,
                        after_ms,
                        source,
                        wrapped,
                        deferred,
                        ack,
                    } => {
                        self.kernel.accept_selected_native_timer_source(
                            subject,
                            generation,
                            ref_,
                            destination,
                            after_ms,
                            source,
                            wrapped,
                            deferred,
                            ack,
                        );
                        return;
                    }
                    dreamvm_node_substrate::ResidentHostOp::CommitNativeTimer { ref_ } => {
                        self.kernel
                            .commit_selected_native_timer(subject, generation, ref_);
                        return;
                    }
                    dreamvm_node_substrate::ResidentHostOp::CancelNativeTimer { ref_, ack } => {
                        self.kernel
                            .access_selected_native_timer(subject, generation, ref_, true, ack);
                        return;
                    }
                    dreamvm_node_substrate::ResidentHostOp::ReadNativeTimer { ref_, ack } => {
                        self.kernel.access_selected_native_timer(
                            subject,
                            generation,
                            ref_,
                            false,
                            Some(ack),
                        );
                        return;
                    }
                    dreamvm_node_substrate::ResidentHostOp::BeginHostedExitSource {
                        source,
                        ack,
                    } => {
                        self.kernel.accept_selected_rust_host_exit_source(
                            subject, generation, source, ack,
                        );
                        return;
                    }
                    op => op,
                };
                if self
                    .kernel
                    .state()
                    .pid_directory_handle()
                    .directory_generation(&subject)
                    != Some(generation)
                    || !self.kernel.contains_resident(&subject)
                {
                    op.reject_process_gone();
                    return;
                }
                self.apply_host_op(op.into_host_op(subject));
                return;
            }
            op => op,
        };
        let Some(op) = self.kernel.route_substrate_timer_op(op) else {
            return;
        };
        match op {
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            HostOp::Reply { from, to, msg } => {
                self.apply_host_send(from, SendDest::LocalPid(to), msg.into_term());
            }

            // Fire-and-forget send (OTP `!`). Local targets land in a mailbox +
            // wakeup; remote targets route onto the existing `pending_dist_sends`
            // queue the daemon already flushes.
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            HostOp::Send { from, dest, msg } => self.apply_host_send(from, dest, msg.into_term()),
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            HostOp::OffVmSend { from, dest, msg } => self.apply_off_vm_send(from, dest, msg),
            #[cfg(feature = "term-heap-kernel-migration")]
            HostOp::OffVmSendSource { from, dest, source } => {
                self.kernel.accept_selected_off_vm_send(from, dest, source)
            }

            #[cfg(not(feature = "term-heap-kernel-migration"))]
            HostOp::LargestProcessMemory { requester, tag } => {
                if requester
                    .local_parts(self.kernel.state().identity_domain())
                    .is_none()
                {
                    return;
                }
                if !self
                    .kernel
                    .fanout_largest_process_memory(requester.clone(), tag.clone())
                {
                    let message = self
                        .kernel
                        .largest_local_process_memory_message(tag.into_term());
                    self.apply_host_send(requester.clone(), SendDest::LocalPid(requester), message);
                }
            }

            // Bind `name` to `pid` in the scheduler's name table. A duplicate
            // registration (name taken / pid already named) is a host-side
            // logic error; the table returns Err and we drop it -- the host's
            // `spawn_local_named` already recorded the name in its snapshot, so
            // the table is the authority on conflict. Admit the host-supplied
            // atom into this VM's atom table before registering it. Inbound
            // distribution deliberately resolves registered names through that
            // admission table without interning peer-supplied bytes.
            HostOp::Register { name, pid } => {
                if let Ok(name) = self.env.atom_table.intern(name.as_str()) {
                    let _ = self
                        .kernel
                        .with_resident_ops(|residents| residents.register_name(name, pid));
                }
            }

            HostOp::Unregister { name } => {
                self.kernel
                    .state_mut()
                    .unregister_name(&AtomIndex::pack(name, 0, 0));
            }

            // Terminate a host-spawned process and reclaim its slot: the full
            // exit sequence (unregister name, EXIT to links, DOWN to monitors,
            // free slot). Idempotent on an unknown pid.
            //
            // `reason` selects the exit semantics: `None` is the orderly
            // `Normal` teardown (the trait-driven `terminate_local` path, byte-
            // identical to before this field existed -- a non-trapping linked
            // peer is undisturbed); `Some(term)` is the P2 exit-to-peers panic
            // path, an abnormal exit carrying `term` (a `{rust_panic, Msg}`
            // tuple) so links see `{'EXIT', .., term}` and monitors see
            // `{'DOWN', .., term}`. `from_exit_term` (via `term_to_exit_reason_
            // sched`) maps any non-sentinel term to `Abnormal`.
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            HostOp::TerminateLocal { pid, reason } => {
                let exit_reason = match reason {
                    None => ExitReason::Normal,
                    Some(term) => term_to_exit_reason_sched(term.into_term()),
                };
                if self.local_pid_key(&pid).is_some() {
                    self.terminate_process_immediately(&pid, exit_reason);
                }
            }

            #[cfg(not(feature = "term-heap-kernel-migration"))]
            HostOp::BeginHostedExit { pid, reason } => {
                let reason = term_to_exit_reason_sched(reason.into_term());
                if self.local_pid_key(&pid).is_some() {
                    self.kernel.mark_hosted_exit(&pid, &reason);
                }
            }

            #[cfg(feature = "term-heap-kernel-migration")]
            HostOp::BeginHostedExitSource { source, ack, .. } => {
                if let Some(ack) = ack {
                    ack.complete(dreamvm_node_substrate::SelectedHostedExitBuildOutcome::Rejected);
                }
                drop(source);
            }

            #[cfg(not(feature = "term-heap-kernel-migration"))]
            HostOp::CompleteHostedExit { pid, reason } => {
                let Some(pid_key) = self.local_pid_key(&pid) else {
                    return;
                };
                if !matches!(
                    self.kernel
                        .with_resident(&pid_key, |process| process.status.clone()),
                    Some(ProcessStatus::Exiting(_))
                ) {
                    return;
                }
                let reason = term_to_exit_reason_sched(reason.into_term());
                self.complete_hosted_exit_immediately(&pid, reason);
            }

            #[cfg(feature = "term-heap-kernel-migration")]
            HostOp::CompleteHostedExitOwned { pid } => {
                if self.local_pid_key(&pid).is_some() {
                    self.complete_hosted_exit_owned_immediately(&pid);
                }
            }

            HostOp::SupervisedHostTaskStopped { pid, role, outcome } => {
                if self.local_pid_key(&pid).is_some() {
                    self.fail_supervised_host_immediately(&pid, role, outcome);
                }
            }

            HostOp::Monitor {
                from,
                target,
                ref_,
                deferred,
                ack,
            } => {
                if deferred {
                    let outcome = self.validate_host_monitor(&from, &target);
                    if let Some(ack) = ack {
                        ack.complete(outcome);
                    }
                } else {
                    self.apply_host_monitor(from, target, ref_, ack);
                }
            }

            HostOp::CommitMonitor { from, target, ref_ } => {
                self.apply_host_monitor(from, target, ref_, None)
            }

            HostOp::Demonitor { from, ref_, ack } => self.apply_host_demonitor(from, ref_, ack),

            // Link and unlink use the same local, cross-scheduler, and
            // distribution paths as their BEAM BIF counterparts.
            HostOp::Link {
                from,
                to,
                deferred,
                ack,
            } => {
                let outcome = if deferred {
                    self.validate_process_link(&from, &to)
                } else {
                    self.apply_process_link(&from, &to)
                };
                if let Some(ack) = ack {
                    ack.complete(outcome);
                }
            }

            HostOp::CommitLink { from, to } => self.commit_process_link(&from, &to),

            HostOp::Unlink { from, to, ack } => {
                let outcome = self.apply_process_unlink(&from, &to);
                if let Some(ack) = ack {
                    ack.complete(outcome);
                }
            }

            HostOp::MonitorNodes { subscriber, ack } => {
                let Some(subscriber) = self.local_pid_key(&subscriber) else {
                    ack.complete(Err(ProcessEffectError::ProcessGone));
                    return;
                };
                let nodes = self.kernel.with_resident_mut(&subscriber, |process| {
                    process
                        .flags
                        .monitor_nodes_subscribe(dreamvm_process::MonitorNodesOpts::NATIVE_FULL);
                    process.flags.arm_kernel(dreamvm_process::KernelMask::NODES);
                    dreamvm_bif_erlang::lifecycle::connected_node_names()
                        .iter()
                        .filter_map(|name| erly_symbols::NodeName::parse(name).ok())
                        .collect()
                });
                match nodes {
                    Some(nodes) => {
                        ack.complete(Ok(ProcessEffectOutcome::NodeSnapshot(nodes)));
                    }
                    None => ack.complete(Err(ProcessEffectError::ProcessGone)),
                }
            }

            HostOp::TrapSignal {
                subscriber,
                signal,
                ack,
            } => {
                let Some(subscriber_key) = self.local_pid_key(&subscriber) else {
                    ack.complete(Err(ProcessEffectError::ProcessGone));
                    return;
                };
                if self
                    .kernel
                    .with_resident_mut(&subscriber_key, |process| {
                        process
                            .flags
                            .arm_kernel(dreamvm_process::KernelMask::SIGNALS);
                    })
                    .is_some()
                {
                    self.kernel
                        .state_mut()
                        .subscribe_signal(subscriber, signal.atom_name());
                    ack.complete(Ok(ProcessEffectOutcome::Done));
                } else {
                    ack.complete(Err(ProcessEffectError::ProcessGone));
                }
            }

            // Deliver an exit SIGNAL to `to` (the `exit/2` path): push
            // `Signal::Exit` into the target's queue + a wakeup, so a trapping
            // target converts it to `{'EXIT', From, Reason}` and a
            // non-trapping target dies. Distinct from `TerminateLocal`, which
            // unconditionally reclaims the slot. Mirrors `do_exit_2` in
            // `dreamvm-bif-erlang`, including the self-exit `normal_kills`
            // quirk when a native host exits its own backing process.
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            HostOp::Exit {
                from,
                to,
                reason,
                ack,
            } => {
                let require_live_source = ack.is_some();
                let outcome = self.apply_process_exit(&from, &to, reason, require_live_source);
                if let Some(ack) = ack {
                    ack.complete(outcome);
                }
            }

            // Reply to an inbound SPAWN_REQUEST (erpc): route onto the existing
            // `pending_dist_spawn_req_replies` queue the daemon flushes as a
            // DOP_SPAWN_REPLY wire frame.
            //
            // The requester pid is threaded through
            // `NodeSubstrate::reply_spawn_request(request_ref, requester, ...)`
            // (erly ADR 0035): it is the OTP `{DOP_SPAWN_REPLY, Ref, To, ...}`
            // `To`, not recoverable from `request_ref` alone. `peer_node`
            // independently retains the connection that carried the request;
            // deriving it from the semantic requester would misroute a request
            // that names a pid from another node. This is exactly the authority
            // split the BEAM-native `DistEvent::SpawnRequest` path retains, and
            // what `DreamNode::send_spawn_reply` + the daemon flush
            // (`flush_pending_dist_spawn_req_replies`) expect.
            HostOp::SpawnReply {
                peer_node,
                request_ref,
                requester,
                response,
            } => {
                let to = requester;
                let reply = match response {
                    SpawnReplyResponse::Accepted { pid } => PendingDistSpawnReply {
                        peer_node,
                        to,
                        request_id: request_ref,
                        result: Some(pid),
                        #[cfg(not(feature = "term-heap-kernel-migration"))]
                        error_reason: String::new(),
                        #[cfg(feature = "term-heap-kernel-migration")]
                        error_reason: Atom::known("undefined"),
                        link_setup: false,
                        monitor_setup: false,
                    },
                    SpawnReplyResponse::Refused { reason } => PendingDistSpawnReply {
                        peer_node,
                        to,
                        request_id: request_ref,
                        result: None,
                        #[cfg(not(feature = "term-heap-kernel-migration"))]
                        error_reason: reason.as_str().to_owned(),
                        #[cfg(feature = "term-heap-kernel-migration")]
                        error_reason: reason,
                        link_setup: false,
                        monitor_setup: false,
                    },
                };
                self.kernel
                    .state_mut()
                    .pending_dist_spawn_req_replies
                    .push(reply);
            }

            // Native file-device get_until VM-apply trampoline (KA-3): spawn a
            // transient process to evaluate one `catch module:function(args)`
            // tokenizer step. See `apply_host_apply_mfa`.
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            HostOp::ApplyMfa {
                device_pid,
                token,
                module,
                function,
                args,
            } => self.apply_host_apply_mfa(
                device_pid,
                token,
                module,
                function,
                args.into_iter()
                    .map(dreamvm_term::OffHeapTerm::into_term)
                    .collect(),
            ),
            #[cfg(feature = "term-heap-kernel-migration")]
            HostOp::ApplyMfa {
                device_pid,
                token,
                source,
            } => self.apply_host_apply_mfa(device_pid, token, source),

            // Native-callback-into-BEAM (dist coordinator / TLS hook / socket
            // op): evaluate `catch module:function(args)` and hand the outcome
            // back through a native one-shot channel. See `apply_host_apply_mfa_native`.
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            HostOp::ApplyMfaNative {
                token,
                module,
                function,
                args,
            } => self.apply_host_apply_mfa_native(
                token,
                module,
                function,
                args.into_iter()
                    .map(dreamvm_term::OffHeapTerm::into_term)
                    .collect(),
            ),
            #[cfg(feature = "term-heap-kernel-migration")]
            HostOp::ApplyMfaNative { token, source } => {
                self.apply_host_apply_mfa_native(token, source)
            }

            // Native-callback-into-BEAM, fun form (a TLS `sni_fun` / `verify_fun`
            // -- a closure value, not an `M:F`): enter the closure body and hand
            // the outcome back through a native one-shot channel. See
            // `apply_host_apply_fun_native`.
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            HostOp::ApplyFunNative { token, fun, args } => self.apply_host_apply_fun_native(
                token,
                fun.into_term(),
                args.into_iter()
                    .map(dreamvm_term::OffHeapTerm::into_term)
                    .collect(),
            ),
            #[cfg(feature = "term-heap-kernel-migration")]
            HostOp::ApplyFunNative { token, source } => {
                self.apply_host_apply_fun_native(token, source)
            }

            // Arm a native timer in this scheduler's wheel under the ref minted
            // by the caller. Process-home calls receive the result through
            // `ack`; the older substrate bridge is push-only and omits it.
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            HostOp::ArmNativeTimer {
                ref_,
                dest,
                after_ms,
                msg,
                wrapped,
                deferred,
                ack,
            } => {
                let outcome = if deferred {
                    self.kernel.state_mut().prepare_native_timer_with_ref(
                        ref_,
                        dest.as_term(),
                        after_ms,
                        msg.into_term(),
                        wrapped,
                    )
                } else {
                    self.kernel.state_mut().arm_native_timer_with_ref(
                        ref_,
                        dest.as_term(),
                        after_ms,
                        msg.into_term(),
                        wrapped,
                    )
                }
                .map(|()| ProcessEffectOutcome::Done)
                .map_err(|_| ProcessEffectError::UnroutableDestination);
                if let Some(ack) = ack {
                    ack.complete(outcome);
                }
            }

            #[cfg(not(feature = "term-heap-kernel-migration"))]
            HostOp::CommitNativeTimer { ref_ } => {
                self.kernel.state_mut().commit_prepared_native_timer(&ref_);
            }

            HostOp::ArmSubstrateTimer {
                owner: _,
                dest,
                after_ms,
                msg,
                wrapped,
                ack,
            } => {
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                {
                    let dest = Term::pid(dest);
                    match self.kernel.state_mut().arm_native_timer(
                        &dest,
                        after_ms,
                        msg.into_term(),
                        wrapped,
                    ) {
                        Ok(ref_) => {
                            ack.complete(dreamvm_node_substrate::SubstrateTimerOutcome::Armed(ref_))
                        }
                        Err(_) => {
                            ack.complete(dreamvm_node_substrate::SubstrateTimerOutcome::Rejected)
                        }
                    }
                }
                #[cfg(feature = "term-heap-kernel-migration")]
                match self
                    .kernel
                    .arm_selected_substrate_timer(dest, after_ms, msg, wrapped)
                {
                    Some(ref_) => {
                        ack.complete(dreamvm_node_substrate::SubstrateTimerOutcome::Armed(ref_))
                    }
                    None => ack.complete(dreamvm_node_substrate::SubstrateTimerOutcome::Rejected),
                }
            }

            // Cancel a timer under its caller-minted ref. The push-only
            // substrate bridge omits `ack`; process homes return the remaining
            // duration to their caller.
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            HostOp::CancelNativeTimer { ref_, ack } => {
                let remaining = self.kernel.state_mut().access_native_timer(&ref_, true);
                if let Some(ack) = ack {
                    ack.complete(Ok(ProcessEffectOutcome::TimerAccess(remaining)));
                }
            }

            HostOp::CancelSubstrateTimer {
                owner: _,
                ref_,
                ack,
            } => {
                let remaining = self.kernel.state_mut().access_native_timer(&ref_, true);
                ack.complete(dreamvm_node_substrate::SubstrateTimerOutcome::Cancelled(
                    remaining,
                ));
            }

            #[cfg(not(feature = "term-heap-kernel-migration"))]
            HostOp::ReadNativeTimer { ref_, ack } => {
                let remaining = self.kernel.state_mut().access_native_timer(&ref_, false);
                ack.complete(Ok(ProcessEffectOutcome::TimerAccess(remaining)));
            }

            // Off-VM `eval`: register the channel alias and spawn a
            // crash-isolated, BEAM-visible runner. See `apply_host_eval`.
            HostOp::Eval {
                alias,
                module,
                function,
                args,
            } => {
                #[cfg(feature = "term-heap-kernel-migration")]
                self.kernel
                    .accept_selected_off_vm_eval(alias, module, function, args);
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                self.apply_host_eval(
                    alias,
                    module,
                    function,
                    args.into_iter()
                        .map(dreamvm_term::OffHeapTerm::into_term)
                        .collect(),
                );
            }

            // Cancel a timed-out eval: unregister the alias and kill the runner.
            // See `apply_host_cancel_channel_alias`.
            HostOp::CancelChannelAlias { alias } => self.apply_host_cancel_channel_alias(alias),

            // Off-VM gen_call: register the reply channel alias and send
            // the '$gen_call' envelope to the server. See `apply_host_call`.
            HostOp::Call {
                alias,
                from,
                dest,
                envelope,
            } => {
                #[cfg(feature = "term-heap-kernel-migration")]
                self.kernel
                    .accept_selected_off_vm_call(alias, from, dest, envelope);
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                self.apply_host_call(alias, from, dest, envelope);
            }
            HostOp::Wait {
                alias,
                watcher,
                target,
            } => self.apply_host_wait(alias, watcher, target),
            HostOp::QuiescenceFence { ack } => self.kernel.accept_quiescence_fence(ack),
            HostOp::Resident { .. } => {
                unreachable!("resident effects are generation-validated before lowering")
            }
        }
    }

    /// Dispatch an off-VM [`HostOp::Call`] from `Node::call`.
    ///
    /// Pops the reply sender the [`EvalHandle`](dreamvm_node_substrate::EvalHandle)
    /// deposited under `alias`, registers it as a channel alias (so the server's
    /// alias-tagged `gen:reply` routes back to the off-VM caller via the
    /// `reply_gen_call` local-alias route), then delivers the `'$gen_call'`
    /// envelope to the resolved server through the ordinary send path. A `None`
    /// deposit-pop means the caller cancelled before the drain saw this op.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn apply_host_call(
        &mut self,
        alias: DreamRef,
        from: DreamPid,
        dest: SendDest,
        envelope: dreamvm_term::OffHeapTerm,
    ) {
        let sender = self.kernel.take_pending_eval(&alias);
        let Some(sender) = sender else {
            return;
        };
        if !self.is_local_ref(&alias) {
            return;
        }
        let Some(from_key) = self.local_pid_key(&from) else {
            return;
        };

        // OTP `gen:do_call/4` establishes the monitor before delivering the
        // request. Local calls do the same atomically at the scheduler-owned
        // boundary. Registered names are resolved once and the request is sent
        // to that exact pid, so a concurrent re-registration cannot make the
        // monitor and delivery refer to different servers.
        let local_target = match &dest {
            SendDest::LocalPid(pid) => Some(pid.clone()),
            SendDest::LocalName(name) => self
                .kernel
                .state()
                .whereis_name(&AtomIndex::pack(name.clone(), 0, 0))
                .and_then(|target| match target {
                    RegName::Pid(pid) => Some(pid),
                    RegName::Port(_) => None,
                }),
            SendDest::RemotePid(pid) => {
                self.kernel
                    .state_mut()
                    .insert_channel_alias(alias.clone(), sender);
                self.kernel.state_mut().queue_off_vm_remote_channel_monitor(
                    PendingOffVmRemoteChannelMonitor {
                        ref_: alias,
                        wire_watcher: from_key,
                        target: OffVmRemoteChannelTarget::Pid(pid.clone()),
                        action: OffVmRemoteAction::Call(envelope),
                    },
                );
                return;
            }
            SendDest::RemoteName { node, name } => {
                self.kernel
                    .state_mut()
                    .insert_channel_alias(alias.clone(), sender);
                self.kernel.state_mut().queue_off_vm_remote_channel_monitor(
                    PendingOffVmRemoteChannelMonitor {
                        ref_: alias,
                        wire_watcher: from_key,
                        target: OffVmRemoteChannelTarget::Name {
                            node: node_name_atom(node),
                            name: name.clone(),
                        },
                        action: OffVmRemoteAction::Call(envelope),
                    },
                );
                return;
            }
            SendDest::AliasRef { .. } | SendDest::LocalAliasRef { .. } => {
                self.kernel.state_mut().insert_channel_alias(alias, sender);
                self.apply_off_vm_send(from, dest, envelope);
                return;
            }
        };

        let Some(target) = local_target else {
            sender.server_down(Term::atom(erly_symbols::Atom::known("noproc")));
            return;
        };
        match self
            .kernel
            .state_mut()
            .insert_monitored_channel_alias(alias, target.clone(), sender)
        {
            Ok(()) => {
                let _ = from;
                self.kernel.deliver_off_vm_send(&target, envelope.as_term());
            }
            Err(sender) => {
                sender.server_down(Term::atom(erly_symbols::Atom::known("noproc")));
            }
        }
    }

    fn apply_host_wait(&mut self, alias: DreamRef, watcher: DreamPid, target: DreamPid) {
        let Some(sender) = self.kernel.take_pending_eval(&alias) else {
            return;
        };
        if !self.is_local_ref(&alias) {
            return;
        }
        let Some(watcher_key) = self.local_pid_key(&watcher) else {
            return;
        };
        if target
            .local_parts(self.kernel.state().identity_domain())
            .is_none()
        {
            self.kernel
                .state_mut()
                .insert_channel_alias(alias.clone(), sender);
            self.kernel.state_mut().queue_off_vm_remote_channel_monitor(
                PendingOffVmRemoteChannelMonitor {
                    ref_: alias,
                    wire_watcher: watcher_key,
                    target: OffVmRemoteChannelTarget::Pid(target),
                    action: OffVmRemoteAction::MonitorOnly,
                },
            );
            return;
        }
        match self
            .kernel
            .state_mut()
            .insert_monitored_channel_alias(alias, target, sender)
        {
            Ok(()) => {}
            Err(sender) => {
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                sender.server_down(Term::atom(erly_symbols::Atom::known("noproc")));
                #[cfg(feature = "term-heap-kernel-migration")]
                sender.server_down_owned(OwnedTerm::portable_atom(erly_symbols::Atom::known(
                    "noproc",
                )));
            }
        }
    }

    /// Dispatch an off-VM [`HostOp::Eval`].
    ///
    /// Pops the [`CompletionSender`](dreamvm_process::CompletionSender) the
    /// [`EvalHandle`](dreamvm_node_substrate::EvalHandle) deposited under `alias`
    /// (a boxed `FnOnce` cannot ride the `Clone + Eq` `HostOp` wire), registers it
    /// as a channel alias so the runner's outcome routes back to the off-VM
    /// caller, then spawns the crash-isolated runner via the shared
    /// [`Self::spawn_apply_trampoline`]. The runner is a REAL transient process:
    /// its exit (any reason) is the monitor -- the scheduler exit arm routes
    /// `{Ref, Outcome}` through the alias, preserving either `{return, Value}`
    /// or `{raise, Class, Reason, Stacktrace}`.
    ///
    /// A `None` from the deposit-pop means the caller cancelled before the drain
    /// saw this op: nothing to register, nothing to spawn.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn apply_host_eval(
        &mut self,
        alias: DreamRef,
        module: erly_symbols::Atom,
        function: erly_symbols::Atom,
        args: Vec<Term>,
    ) {
        let sender = self.kernel.take_pending_eval(&alias);
        let Some(sender) = sender else {
            // The caller cancelled before the drain: no reply route to register.
            return;
        };
        if !self.is_local_ref(&alias) {
            return;
        }
        // Register the channel alias so the runner's `{Ref, Outcome}` routes
        // to this off-VM caller. Taking the sender later IS the unregister.
        self.kernel
            .state_mut()
            .insert_channel_alias(alias.clone(), sender);

        // Spawn or park the runner operation. The shared trampoline records
        // the runner when immediate resolution succeeds or autoload resumes it.
        self.spawn_apply_trampoline(
            module,
            function,
            args,
            crate::io::ApplyResultRoute::EvalAlias {
                alias: alias.clone(),
            },
        );
    }

    /// Admit one fully built selected off-VM eval without losing either the
    /// reply sender or any canonical argument owner on capacity rejection.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn admit_selected_off_vm_eval(
        &mut self,
        request: crate::process_kernel::PreparedSelectedOffVmEval,
    ) {
        if request.undef_stacktrace.is_some() {
            let crate::process_kernel::PreparedSelectedOffVmEval {
                alias,
                module: _,
                function: _,
                arguments,
                undef_stacktrace,
            } = request;
            let stacktrace =
                undef_stacktrace.expect("an absent-target eval carries one completed stacktrace");
            drop(arguments);
            if let Some(sender) = self.kernel.take_pending_eval(&alias) {
                sender.complete_eval(dreamvm_process::SelectedEvalCompletion::Raise {
                    class: ExceptionClass::Error,
                    reason: OwnedTerm::portable_atom(Atom::known("undef")),
                    stacktrace,
                });
            }
            return;
        }

        if !self.is_local_ref(&request.alias)
            || self.io.apply_result_routes.try_reserve(1).is_err()
            || self.io.eval_runners.try_reserve(1).is_err()
            || self.io.module_load_intents.try_reserve(1).is_err()
        {
            self.kernel.restore_selected_off_vm_eval(request);
            return;
        }
        let Some(sender) = self.kernel.take_pending_eval(&request.alias) else {
            drop(request);
            return;
        };
        if let Err(sender) = self
            .kernel
            .state_mut()
            .try_insert_channel_alias(request.alias.clone(), sender)
        {
            self.kernel
                .restore_pending_eval(request.alias.clone(), sender);
            self.kernel.restore_selected_off_vm_eval(request);
            return;
        }
        self.continue_selected_off_vm_eval(request, true);
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn continue_selected_off_vm_eval(
        &mut self,
        mut request: crate::process_kernel::PreparedSelectedOffVmEval,
        allow_autoload: bool,
    ) {
        debug_assert!(request.undef_stacktrace.is_none());
        let arity = match u32::try_from(request.arguments.len()) {
            Ok(arity) => arity,
            Err(_) => {
                self.complete_selected_eval_alias(
                    request.alias,
                    dreamvm_process::SelectedEvalCompletion::SystemLimit,
                );
                drop(request.arguments);
                return;
            }
        };
        let module_idx = AtomIndex::pack(request.module.clone(), 0, 0);
        let function_idx = AtomIndex::pack(request.function.clone(), 0, 0);
        let native_entry = self
            .env
            .native_entry(module_idx.atom(), function_idx.atom(), arity);

        if allow_autoload
            && native_entry.is_none()
            && self.env.boot_mode.get() != dreamvm_config::BootMode::Embedded
            && !self.env.modules.contains(&module_idx)
        {
            let operation = crate::io::PendingHostApply::Mfa {
                module: request.module,
                function: request.function,
                args: request.arguments,
                route: crate::io::ApplyResultRoute::EvalAlias {
                    alias: request.alias,
                },
            };
            let Some(operation) = self.park_host_apply_for_autoload(&module_idx, operation) else {
                return;
            };
            let crate::io::PendingHostApply::Mfa {
                module,
                function,
                args,
                route: crate::io::ApplyResultRoute::EvalAlias { alias },
            } = operation
            else {
                unreachable!("a selected eval autoload retains its typed MFA operation")
            };
            request = crate::process_kernel::PreparedSelectedOffVmEval {
                alias,
                module,
                function,
                arguments: args,
                undef_stacktrace: None,
            };
        }

        let eval = crate::task::PreparedResidentFiberEval {
            module: request.module.clone(),
            function: request.function.clone(),
            deadline_ms: u64::MAX,
            arguments: request.arguments,
        };
        match self.spawn_selected_fiber_eval_runner(eval) {
            super::SelectedFiberEvalAdmission::Ready(runner) => {
                let route = crate::io::ApplyResultRoute::EvalAlias {
                    alias: request.alias,
                };
                let key = self
                    .apply_result_route_key(&runner)
                    .expect("a selected off-VM eval runner belongs to this VM");
                self.register_apply_runner_for_route(&route, &runner);
                self.io.apply_result_routes.insert(key, route);
            }
            super::SelectedFiberEvalAdmission::Retry(eval) => {
                let request = crate::process_kernel::PreparedSelectedOffVmEval {
                    alias: request.alias,
                    module: eval.module,
                    function: eval.function,
                    arguments: eval.arguments,
                    undef_stacktrace: None,
                };
                self.restore_selected_off_vm_eval_after_admission(request);
            }
            super::SelectedFiberEvalAdmission::Unavailable(eval) => {
                let request = crate::process_kernel::PreparedSelectedOffVmEval {
                    alias: request.alias,
                    module: eval.module,
                    function: eval.function,
                    arguments: eval.arguments,
                    undef_stacktrace: None,
                };
                self.stage_selected_off_vm_eval_undef(request);
            }
            super::SelectedFiberEvalAdmission::Fatal => {
                self.complete_selected_eval_alias(
                    request.alias,
                    dreamvm_process::SelectedEvalCompletion::SystemLimit,
                );
            }
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn restore_selected_off_vm_eval_after_admission(
        &mut self,
        request: crate::process_kernel::PreparedSelectedOffVmEval,
    ) {
        let Some(sender) = self.kernel.state_mut().take_channel_alias(&request.alias) else {
            drop(request);
            return;
        };
        self.kernel
            .restore_pending_eval(request.alias.clone(), sender);
        self.kernel.restore_selected_off_vm_eval(request);
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn stage_selected_off_vm_eval_undef(
        &mut self,
        request: crate::process_kernel::PreparedSelectedOffVmEval,
    ) {
        let recipe = match dreamvm_nif::SelectedEncodeRecipe::try_from_borrowed(
            &SelectedOffVmEvalUndefStack {
                module: &request.module,
                function: &request.function,
                arguments: &request.arguments,
            },
        ) {
            Ok(recipe) => recipe,
            Err(failure) => {
                drop(failure);
                self.complete_selected_eval_alias(
                    request.alias,
                    dreamvm_process::SelectedEvalCompletion::SystemLimit,
                );
                drop(request.arguments);
                return;
            }
        };
        let Some(sender) = self.kernel.state_mut().take_channel_alias(&request.alias) else {
            drop((request, recipe));
            return;
        };
        let alias = request.alias.clone();
        let (owned, plan) = recipe.into_parts();
        self.kernel.restore_pending_eval(alias, sender);
        self.kernel
            .restore_selected_off_vm_eval_undef(request, owned, plan);
    }

    /// Dispatch a [`HostOp::CancelChannelAlias`].
    ///
    /// Unregisters the channel alias (a late reply then hits a spent alias and
    /// drops silently) and, if the runner is still alive, removes its transient
    /// result route and kills it (`exit(runner, kill)`): an abandoned eval must
    /// not run forever -- OTP's `erpc` kills the runner on timeout too. Also drops
    /// any reply sender still in `eval_pending` (a cancel that raced ahead of the
    /// `Eval` op's drain), which closes the caller's reply route.
    fn apply_host_cancel_channel_alias(&mut self, alias: DreamRef) {
        if !self.is_local_ref(&alias) {
            return;
        }
        let _ = self.kernel.state_mut().take_channel_alias(&alias);
        self.kernel.cancel_pending_eval(&alias);
        self.cancel_pending_eval_autoload(&alias);
        let alias_key = self
            .local_ref_registry_key(&alias)
            .expect("a cancellable eval alias belongs to this VM");
        if let Some(runner) = self.io.eval_runners.remove(&alias_key) {
            // Drop the runner's result route first so its teardown cannot try to
            // deliver a (now-unregistered) reply, then reclaim the slot with an
            // untrappable kill (`ExitReason::Kill` -> `killed`).
            if let Some(key) = self.apply_result_route_key(&runner) {
                self.io.apply_result_routes.remove(&key);
            }
            self.terminate_process_immediately(&runner, ExitReason::Kill);
        }
    }

    /// Spawn the transient applier for a `HostOp::ApplyMfa` (KA-3 get_until
    /// trampoline) and register its result route.
    ///
    /// The native file device yields one `catch module:function(args)` tokenizer
    /// step (always `io_lib:get_until` driving `erl_scan:tokens`). That apply is
    /// arbitrary loaded bytecode, so it runs on the VM: a transient process
    /// enters `function(args)` against `module` and -- because `io_lib:get_until`
    /// / `erl_scan:tokens` are pure (no sends/receives) -- runs to completion in
    /// one scheduler slice. A route keyed on the transient pid is recorded so
    /// `run_one` delivers its captured outcome (the return value, or
    /// `{'EXIT', Reason}` if it raised, mirroring OTP `catch`) to the device as
    /// `{'$file_io_apply_result', token, Result}`; the `FileDeviceDriver` picks
    /// that up next slot and resumes the loop.
    ///
    /// If `module:function/arity` cannot be resolved (unloaded module / absent
    /// function), the apply would `undef`. `Scheduler::spawn_module_arc` retires
    /// such a process synchronously (it never enqueues a task, so `run_one` never
    /// sees it), which would strand the device. So this path is handled here:
    /// deliver `{'EXIT', undef}` directly, exactly the `{'EXIT', _}` shape the
    /// device maps to `{error, Func}`. In practice `io_lib`/`erl_scan` are core
    /// stdlib and always loaded, so this is a robustness guard, not a hot path.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn apply_host_apply_mfa(
        &mut self,
        device_pid: DreamPid,
        token: u64,
        module: erly_symbols::Atom,
        function: erly_symbols::Atom,
        args: Vec<Term>,
    ) {
        if self.local_pid_key(&device_pid).is_none() {
            return;
        }
        self.spawn_apply_trampoline(
            module,
            function,
            args,
            crate::io::ApplyResultRoute::Device {
                device_pid,
                token,
                #[cfg(feature = "term-heap-kernel-migration")]
                pending: None,
                #[cfg(feature = "term-heap-kernel-migration")]
                pending_next: None,
            },
        );
    }

    /// Spawn the transient applier for a [`HostOp::ApplyMfaNative`], the
    /// native-callback-into-BEAM primitive.
    ///
    /// Pops the one-shot sender the [`NativeCallbackHandle`](crate::NativeCallbackHandle)
    /// deposited under `token` (a sender cannot ride the `Clone + Eq` `HostOp`
    /// wire, so it is handed off via the shared registry), then drives the exact
    /// same `catch module:function(args)` trampoline the KA-3 file device uses --
    /// only the result SINK differs (a native one-shot channel vs a device
    /// mailbox). If the receiver was already dropped (the native caller cancelled
    /// before the drain) there is nothing to resume, so the op is discarded.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn apply_host_apply_mfa_native(
        &mut self,
        token: u64,
        module: erly_symbols::Atom,
        function: erly_symbols::Atom,
        args: Vec<Term>,
    ) {
        let reply = self
            .io
            .native_apply_pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&token);
        let Some(reply) = reply else {
            // No pending sender: the native caller dropped the receiver before
            // the drain (or a duplicate token). Nothing to resume.
            return;
        };
        self.spawn_apply_trampoline(
            module,
            function,
            args,
            crate::io::ApplyResultRoute::Native {
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                reply,
                #[cfg(feature = "term-heap-kernel-migration")]
                pending: crate::io::SelectedNativeApplyResult::awaiting(reply),
            },
        );
    }

    /// Retain one selected file-device MFA source at the HostOp FIFO head.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn apply_host_apply_mfa(
        &mut self,
        device_pid: DreamPid,
        token: u64,
        source: dreamvm_node_substrate::SelectedApplyMfaSource,
    ) {
        if self.local_pid_key(&device_pid).is_none() {
            drop(source);
            return;
        }
        self.retain_selected_apply_mfa(
            source,
            crate::io::ApplyResultRoute::Device {
                device_pid,
                token,
                pending: None,
                pending_next: None,
            },
        );
    }

    /// Retain one selected native-callback MFA source and its exact reply route.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn apply_host_apply_mfa_native(
        &mut self,
        token: u64,
        source: dreamvm_node_substrate::SelectedApplyMfaSource,
    ) {
        let reply = self
            .io
            .native_apply_pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&token);
        let Some(reply) = reply else {
            drop(source);
            return;
        };
        self.retain_selected_apply_mfa(
            source,
            crate::io::ApplyResultRoute::Native {
                pending: crate::io::SelectedNativeApplyResult::awaiting(reply),
            },
        );
    }

    /// Install one selected MFA continuation before another HostOp may dequeue.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn retain_selected_apply_mfa(
        &mut self,
        source: dreamvm_node_substrate::SelectedApplyMfaSource,
        route: crate::io::ApplyResultRoute,
    ) {
        assert!(
            self.io.pending_selected_apply_mfa.is_none(),
            "one selected MFA owns the HostOp FIFO head"
        );
        self.io.pending_selected_apply_mfa = Some(crate::io::PendingSelectedApplyMfa {
            state: crate::io::PendingSelectedApplyMfaState::Source(source),
            route,
        });
    }

    /// Advance one selected MFA state transition without admitting later work.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn drive_pending_selected_apply_mfa(&mut self) {
        use crate::io::{PendingSelectedApplyMfa, PendingSelectedApplyMfaState};

        let Some(pending) = self.io.pending_selected_apply_mfa.take() else {
            return;
        };
        let PendingSelectedApplyMfa { state, route } = pending;
        match state {
            PendingSelectedApplyMfaState::Source(source) => {
                #[cfg(test)]
                if std::mem::take(&mut self.io.selected_apply_mfa_capacity_fault) {
                    self.io.pending_selected_apply_mfa = Some(PendingSelectedApplyMfa {
                        state: PendingSelectedApplyMfaState::Source(source),
                        route,
                    });
                    return;
                }
                let mut arguments = Vec::new();
                if arguments.try_reserve_exact(source.value_count()).is_err() {
                    self.io.pending_selected_apply_mfa = Some(PendingSelectedApplyMfa {
                        state: PendingSelectedApplyMfaState::Source(source),
                        route,
                    });
                    return;
                }
                let (module, function, mut remaining) = source.into_parts();
                remaining.reverse();
                self.io.pending_selected_apply_mfa = Some(PendingSelectedApplyMfa {
                    state: PendingSelectedApplyMfaState::Build {
                        module,
                        function,
                        remaining,
                        current: None,
                        arguments,
                    },
                    route,
                });
            }
            PendingSelectedApplyMfaState::Build {
                module,
                function,
                mut remaining,
                mut current,
                mut arguments,
            } => {
                if current.is_none() {
                    let Some(source) = remaining.pop() else {
                        self.io.pending_selected_apply_mfa = Some(PendingSelectedApplyMfa {
                            state: PendingSelectedApplyMfaState::Ready {
                                module,
                                function,
                                arguments,
                            },
                            route,
                        });
                        return;
                    };
                    match source.prepare_plan() {
                        Ok(plan) => current = Some((Vec::new(), plan)),
                        Err(RegionSetTermBuildRejection::Allocation) => {
                            remaining.push(source);
                            self.io.pending_selected_apply_mfa = Some(PendingSelectedApplyMfa {
                                state: PendingSelectedApplyMfaState::Build {
                                    module,
                                    function,
                                    remaining,
                                    current: None,
                                    arguments,
                                },
                                route,
                            });
                            return;
                        }
                        Err(_) => {
                            drop((source, remaining, arguments));
                            self.fail_selected_apply_result_route(route);
                            return;
                        }
                    }
                }
                let (owned, plan) = current
                    .take()
                    .expect("one selected MFA argument build is current");
                match dreamvm_gc::ProcessHeap::build_off_vm_owned_plan_recoverable(
                    self.kernel.state().term_domain_lease(),
                    owned,
                    plan,
                    |atom: erly_symbols::Atom| {
                        self.kernel.state().atom_table().intern(atom.as_str())
                    },
                ) {
                    Ok((argument, retirement_incident)) => {
                        if retirement_incident {
                            tracing::error!(
                                target: "dreamvm_sched::apply_mfa",
                                "selected MFA argument retirement contained a panic"
                            );
                        }
                        arguments.push(argument);
                    }
                    Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Retry {
                        owned,
                        plan,
                    }) => current = Some((owned, plan)),
                    Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Fatal {
                        retirement_incident,
                    }) => {
                        if retirement_incident {
                            tracing::error!(
                                target: "dreamvm_sched::apply_mfa",
                                "selected MFA argument publication contained a panic"
                            );
                        }
                        drop((remaining, arguments));
                        self.fail_selected_apply_result_route(route);
                        return;
                    }
                }
                self.io.pending_selected_apply_mfa = Some(PendingSelectedApplyMfa {
                    state: PendingSelectedApplyMfaState::Build {
                        module,
                        function,
                        remaining,
                        current,
                        arguments,
                    },
                    route,
                });
            }
            PendingSelectedApplyMfaState::Ready {
                module,
                function,
                arguments,
            } => {
                self.io.pending_selected_apply_mfa = Some(PendingSelectedApplyMfa {
                    state: PendingSelectedApplyMfaState::Spawn(
                        crate::task::PreparedResidentFiberEval {
                            module,
                            function,
                            deadline_ms: u64::MAX,
                            arguments,
                        },
                    ),
                    route,
                });
            }
            PendingSelectedApplyMfaState::Spawn(request) => {
                self.admit_selected_apply_mfa(request, route, true);
            }
        }
    }

    /// Publish one selected MFA runner only after reserving its result route.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn admit_selected_apply_mfa(
        &mut self,
        mut request: crate::task::PreparedResidentFiberEval,
        mut route: crate::io::ApplyResultRoute,
        allow_autoload: bool,
    ) {
        let module_idx = AtomIndex::pack(request.module.clone(), 0, 0);
        let arity = match u32::try_from(request.arguments.len()) {
            Ok(arity) => arity,
            Err(_) => {
                self.fail_selected_apply_result_route(route);
                return;
            }
        };
        if allow_autoload
            && self.env.boot_mode.get() != dreamvm_config::BootMode::Embedded
            && self
                .env
                .native_entry(&request.module, &request.function, arity)
                .is_none()
            && !self.env.modules.contains(&module_idx)
        {
            let operation = crate::io::PendingHostApply::Mfa {
                module: request.module,
                function: request.function,
                args: request.arguments,
                route,
            };
            let Some(operation) = self.park_host_apply_for_autoload(&module_idx, operation) else {
                return;
            };
            let crate::io::PendingHostApply::Mfa {
                module,
                function,
                args,
                route: resumed_route,
            } = operation
            else {
                unreachable!("an MFA autoload retains its typed operation")
            };
            request = crate::task::PreparedResidentFiberEval {
                module,
                function,
                deadline_ms: u64::MAX,
                arguments: args,
            };
            route = resumed_route;
        }
        if self.io.apply_result_routes.try_reserve(1).is_err() {
            self.io.pending_selected_apply_mfa = Some(crate::io::PendingSelectedApplyMfa {
                state: crate::io::PendingSelectedApplyMfaState::Spawn(request),
                route,
            });
            return;
        }
        let identity_domain = self.kernel.state().identity_domain().clone();
        match self.spawn_selected_fiber_eval_runner_after_join(
            request,
            route,
            move |io, runner, route| {
                debug_assert!(matches!(
                    &route,
                    crate::io::ApplyResultRoute::Device { .. }
                        | crate::io::ApplyResultRoute::Native { .. }
                ));
                let key = runner
                    .local_parts(&identity_domain)
                    .expect("a selected MFA runner belongs to this VM");
                assert!(
                    io.apply_result_routes.insert(key, route).is_none(),
                    "a private selected MFA runner receives one result route"
                );
            },
        ) {
            super::SelectedFiberEvalJoinedAdmission::Ready(_) => {}
            super::SelectedFiberEvalJoinedAdmission::Retry(request, route) => {
                self.io.pending_selected_apply_mfa = Some(crate::io::PendingSelectedApplyMfa {
                    state: crate::io::PendingSelectedApplyMfaState::Spawn(request),
                    route,
                });
            }
            super::SelectedFiberEvalJoinedAdmission::Unavailable(request, route) => {
                drop(request);
                self.fail_selected_apply_result_route(route);
            }
            super::SelectedFiberEvalJoinedAdmission::Fatal(route) => {
                self.fail_selected_apply_result_route(route);
            }
        }
    }

    /// Spawn the transient applier for a [`HostOp::ApplyFunNative`], the fun form
    /// of the native-callback-into-BEAM primitive.
    ///
    /// Unlike [`Self::apply_host_apply_mfa_native`] the target is a CLOSURE value,
    /// not an `M:F`. `fun` arrives as a wire-decoded `NEW_FUN_EXT` closure (a
    /// `sni_fun` / `verify_fun` the consumer encoded to ETF, decoded by the
    /// handle): its `function` atom is a placeholder and its `fun_label` is the
    /// `u32::MAX` sentinel. It is resolved to its loaded lambda's real
    /// `(function, fun_label)` via the interpreter's own
    /// [`resolve_wire_decoded_local_fun`](dreamvm_interp::resolve_wire_decoded_local_fun)
    /// -- the exact fixup `apply/2` / `apply_fun` do for a `binary_to_term`-sourced
    /// fun -- so entering the closure lands on the real lambda body.
    ///
    /// The lambda function DREAM lowers for `fun/N` with `M` free variables has
    /// arity `N + M` and its entry label IS the closure's `fun_label`; the closure
    /// calling convention lays the `N` args first, then the `M` captured env
    /// values (`setup_closure_entry`). So entering the lambda function with args
    /// = `[actual_args.., env..]` reuses [`Self::spawn_apply_trampoline`]
    /// verbatim: the `(function, N + M)` resolution finds that lambda, the
    /// autoload + `{'EXIT', undef}`-on-unresolvable guard applies unchanged, and
    /// the applier's exit routes the outcome to the native sink. The arity-0
    /// fun-spawn path (`decompose_spawn_target`) already relies on this same
    /// `(lambda function, env)` entry, so no new closure-entry machinery is
    /// introduced here.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn apply_host_apply_fun_native(&mut self, token: u64, fun: Term, args: Vec<Term>) {
        let reply = self
            .io
            .native_apply_pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&token);
        let Some(reply) = reply else {
            // No pending sender: the native caller dropped the receiver before
            // the drain (or a duplicate token). Nothing to resume.
            return;
        };
        self.spawn_apply_fun_trampoline(fun, args, crate::io::ApplyResultRoute::Native { reply });
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn spawn_apply_fun_trampoline(
        &mut self,
        fun: Term,
        args: Vec<Term>,
        route: crate::io::ApplyResultRoute,
    ) -> Option<DreamPid> {
        let ReprView::Fun(closure) = fun.view() else {
            // Not a closure: the native consumer handed a non-fun through the fun
            // path. Deliver `{'EXIT', undef}` (the unresolvable-target shape) so
            // the caller stops rather than hanging.
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            {
                let undef = Term::tuple(vec![self.intern_atom("EXIT"), self.intern_atom("undef")]);
                self.deliver_apply_outcome(route, undef);
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            self.fail_selected_apply_result_route(route);
            return None;
        };
        let defining_module = closure.module.clone();
        if self.env.boot_mode.get() != dreamvm_config::BootMode::Embedded
            && !self.env.modules.contains(&defining_module)
        {
            let operation = crate::io::PendingHostApply::Fun {
                fun: OffHeapTerm::detach(&fun),
                args: args.iter().map(OffHeapTerm::detach).collect(),
                route,
            };
            let operation = self.park_host_apply_for_autoload(&defining_module, operation)?;
            let crate::io::PendingHostApply::Fun { fun, args, route } = operation else {
                unreachable!("ready fun apply retains its typed operation")
            };
            return self.spawn_apply_fun_trampoline_ready(
                fun.into_term(),
                args.into_iter().map(OffHeapTerm::into_term).collect(),
                route,
            );
        }

        self.spawn_apply_fun_trampoline_ready(fun, args, route)
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn spawn_apply_fun_trampoline_ready(
        &mut self,
        fun: Term,
        args: Vec<Term>,
        route: crate::io::ApplyResultRoute,
    ) -> Option<DreamPid> {
        let ReprView::Fun(closure) = fun.view() else {
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            {
                let undef = Term::tuple(vec![self.intern_atom("EXIT"), self.intern_atom("undef")]);
                self.deliver_apply_outcome(route, undef);
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            self.fail_selected_apply_result_route(route);
            return None;
        };

        // Recover the real `(function, fun_label)` for a wire-decoded fun (no-op
        // for a locally-minted closure that already carries a real label). The
        // applier has no home module, so resolution consults the module table.
        let module_table = self.acquire_current_dispatch_snapshot();
        let closure =
            dreamvm_interp::resolve_wire_decoded_local_fun(closure, None, Some(&module_table));

        // Enter the lambda function `[args.., env..]`: spawn_apply_trampoline
        // resolves `(function, N + M)` to the lambda, spawns the transient
        // applier at its entry (the closure body), and registers the native
        // result route -- or delivers `{'EXIT', undef}` if the fun is stale /
        // alien (the placeholder function survived resolution).
        let mut combined = args;
        combined.extend(closure.env.iter().cloned());
        // `spawn_apply_trampoline` re-packs the bare atoms into `AtomIndex`
        // (module/function pack bits 0); hand it the atoms the closure's indices
        // wrap (ADR 0004).
        self.spawn_apply_trampoline_ready(
            closure.module.atom().clone(),
            closure.function.atom().clone(),
            combined,
            route,
        )
    }

    /// Retain one selected native fun callback at the scheduler FIFO head.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn apply_host_apply_fun_native(
        &mut self,
        token: u64,
        source: dreamvm_node_substrate::SelectedNativeApplyFunSource,
    ) {
        let reply = self
            .io
            .native_apply_pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&token);
        let Some(reply) = reply else {
            drop(source);
            return;
        };
        assert!(
            self.io.pending_selected_native_apply_fun.is_none(),
            "one selected native fun callback owns the HostOp FIFO head"
        );
        self.io.pending_selected_native_apply_fun =
            Some(crate::io::PendingSelectedNativeApplyFun {
                state: crate::io::PendingSelectedNativeApplyFunState::Source(source),
                route: crate::io::ApplyResultRoute::Native {
                    pending: crate::io::SelectedNativeApplyResult::awaiting(reply),
                },
            });
    }

    /// Advance one selected native fun state transition without allowing a
    /// later HostOp to overtake a recoverable preparation or admission retry.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn drive_pending_selected_native_apply_fun(&mut self) {
        use crate::io::{PendingSelectedNativeApplyFun, PendingSelectedNativeApplyFunState};

        let Some(pending) = self.io.pending_selected_native_apply_fun.take() else {
            return;
        };
        let PendingSelectedNativeApplyFun { state, route } = pending;
        match state {
            PendingSelectedNativeApplyFunState::Source(source) => {
                let mut values = Vec::new();
                if values.try_reserve_exact(source.value_count()).is_err() {
                    self.io.pending_selected_native_apply_fun =
                        Some(PendingSelectedNativeApplyFun {
                            state: PendingSelectedNativeApplyFunState::Source(source),
                            route,
                        });
                    return;
                }
                let (target, mut remaining) = source.into_parts();
                remaining.reverse();
                self.io.pending_selected_native_apply_fun = Some(PendingSelectedNativeApplyFun {
                    state: PendingSelectedNativeApplyFunState::Build {
                        target,
                        remaining,
                        current: None,
                        values,
                    },
                    route,
                });
            }
            PendingSelectedNativeApplyFunState::Build {
                target,
                mut remaining,
                mut current,
                mut values,
            } => {
                if current.is_none() {
                    let Some(source) = remaining.pop() else {
                        self.io.pending_selected_native_apply_fun =
                            Some(PendingSelectedNativeApplyFun {
                                state: PendingSelectedNativeApplyFunState::Ready { target, values },
                                route,
                            });
                        return;
                    };
                    match source.prepare_plan() {
                        Ok(plan) => current = Some((Vec::new(), plan)),
                        Err(RegionSetTermBuildRejection::Allocation) => {
                            remaining.push(source);
                            self.io.pending_selected_native_apply_fun =
                                Some(PendingSelectedNativeApplyFun {
                                    state: PendingSelectedNativeApplyFunState::Build {
                                        target,
                                        remaining,
                                        current: None,
                                        values,
                                    },
                                    route,
                                });
                            return;
                        }
                        Err(_) => {
                            drop((source, target, remaining, values));
                            self.fail_selected_apply_result_route(route);
                            return;
                        }
                    }
                }
                let (owned, plan) = current
                    .take()
                    .expect("one selected native fun value build is current");
                match dreamvm_gc::ProcessHeap::build_off_vm_owned_plan_recoverable(
                    self.kernel.state().term_domain_lease(),
                    owned,
                    plan,
                    |atom: erly_symbols::Atom| {
                        self.kernel.state().atom_table().intern(atom.as_str())
                    },
                ) {
                    Ok((value, retirement_incident)) => {
                        if retirement_incident {
                            tracing::error!(
                                target: "dreamvm_sched::native_apply_fun",
                                "selected native fun value retirement contained a panic"
                            );
                        }
                        values.push(value);
                    }
                    Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Retry {
                        owned,
                        plan,
                    }) => current = Some((owned, plan)),
                    Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Fatal {
                        retirement_incident,
                    }) => {
                        if retirement_incident {
                            tracing::error!(
                                target: "dreamvm_sched::native_apply_fun",
                                "selected native fun publication contained a panic"
                            );
                        }
                        drop((target, remaining, values));
                        self.fail_selected_apply_result_route(route);
                        return;
                    }
                }
                self.io.pending_selected_native_apply_fun = Some(PendingSelectedNativeApplyFun {
                    state: PendingSelectedNativeApplyFunState::Build {
                        target,
                        remaining,
                        current,
                        values,
                    },
                    route,
                });
            }
            PendingSelectedNativeApplyFunState::Ready { target, values } => {
                self.continue_selected_native_apply_fun(target, values, route, true);
            }
            PendingSelectedNativeApplyFunState::Spawn(request) => {
                self.admit_selected_native_apply_fun(request, route);
            }
        }
    }

    /// Resolve or autoload one fully owner-built selected native fun target.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn continue_selected_native_apply_fun(
        &mut self,
        mut target: dreamvm_node_substrate::SelectedNativeApplyFunTarget,
        mut values: Vec<OwnedTerm>,
        route: crate::io::ApplyResultRoute,
        allow_autoload: bool,
    ) {
        use dreamvm_node_substrate::SelectedNativeApplyFunTarget;

        let Some(module) = target.module().cloned() else {
            drop(values);
            self.fail_selected_apply_result_route(route);
            return;
        };
        let module_index = AtomIndex::pack(module, 0, 0);
        if allow_autoload
            && self.env.boot_mode.get() != dreamvm_config::BootMode::Embedded
            && !self.env.modules.contains(&module_index)
        {
            let operation = crate::io::PendingHostApply::Fun {
                target,
                values,
                route,
            };
            let Some(operation) = self.park_host_apply_for_autoload(&module_index, operation)
            else {
                return;
            };
            let crate::io::PendingHostApply::Fun {
                target: ready_target,
                values: ready_values,
                route: ready_route,
            } = operation
            else {
                unreachable!("ready selected fun apply retains its typed operation")
            };
            target = ready_target;
            values = ready_values;
            return self.continue_selected_native_apply_fun(target, values, ready_route, false);
        }

        let (module, function) = match target {
            SelectedNativeApplyFunTarget::Invalid => {
                drop(values);
                self.fail_selected_apply_result_route(route);
                return;
            }
            SelectedNativeApplyFunTarget::External {
                module,
                function,
                arity: _,
            } => (module, function),
            SelectedNativeApplyFunTarget::Local {
                module,
                arity,
                index,
                new_uniq,
                environment_len,
            } => {
                if environment_len > values.len() {
                    drop(values);
                    self.fail_selected_apply_result_route(route);
                    return;
                }
                let module_index = AtomIndex::pack(module.clone(), 0, 0);
                let Some(activated) = self.acquire_current_dispatch_module(&module_index) else {
                    drop(values);
                    self.fail_selected_apply_result_route(route);
                    return;
                };
                let Some(resolution) = activated
                    .module()
                    .resolve_wire_lambda(index, arity, new_uniq)
                else {
                    drop(values);
                    self.fail_selected_apply_result_route(route);
                    return;
                };
                let Some(function) = activated.atom(resolution.function) else {
                    drop(values);
                    self.fail_selected_apply_result_route(route);
                    return;
                };
                (module, function.atom().clone())
            }
        };
        self.io.pending_selected_native_apply_fun =
            Some(crate::io::PendingSelectedNativeApplyFun {
                state: crate::io::PendingSelectedNativeApplyFunState::Spawn(
                    crate::task::PreparedResidentFiberEval {
                        module,
                        function,
                        deadline_ms: u64::MAX,
                        arguments: values,
                    },
                ),
                route,
            });
    }

    /// Publish one private selected callback runner after reserving its route.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn admit_selected_native_apply_fun(
        &mut self,
        request: crate::task::PreparedResidentFiberEval,
        route: crate::io::ApplyResultRoute,
    ) {
        if self.io.apply_result_routes.try_reserve(1).is_err() {
            self.io.pending_selected_native_apply_fun =
                Some(crate::io::PendingSelectedNativeApplyFun {
                    state: crate::io::PendingSelectedNativeApplyFunState::Spawn(request),
                    route,
                });
            return;
        }
        match self.spawn_selected_fiber_eval_runner(request) {
            super::SelectedFiberEvalAdmission::Ready(runner) => {
                let key = self
                    .apply_result_route_key(&runner)
                    .expect("a selected native fun runner belongs to this VM");
                self.register_apply_runner_for_route(&route, &runner);
                self.io.apply_result_routes.insert(key, route);
            }
            super::SelectedFiberEvalAdmission::Retry(request) => {
                self.io.pending_selected_native_apply_fun =
                    Some(crate::io::PendingSelectedNativeApplyFun {
                        state: crate::io::PendingSelectedNativeApplyFunState::Spawn(request),
                        route,
                    });
            }
            super::SelectedFiberEvalAdmission::Unavailable(request) => {
                drop(request);
                self.fail_selected_apply_result_route(route);
            }
            super::SelectedFiberEvalAdmission::Fatal => {
                self.fail_selected_apply_result_route(route);
            }
        }
    }

    /// Shared core of the VM-apply trampoline (KA-3 file device +
    /// native-callback-into-BEAM): resolve `module:function/arity` with the same
    /// native-BIF precedence as an ordinary BEAM call, then spawn a transient
    /// BEAM process to evaluate it (recording `route` so `run_one`'s exit arm
    /// delivers the outcome to the route's sink). If neither a native target nor
    /// a loaded export exists, deliver `{'EXIT', undef}` directly so the caller
    /// stops rather than hanging.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn spawn_apply_trampoline(
        &mut self,
        module: erly_symbols::Atom,
        function: erly_symbols::Atom,
        args: Vec<Term>,
        route: crate::io::ApplyResultRoute,
    ) -> Option<DreamPid> {
        let arity = args.len() as u32;
        let module_idx = AtomIndex::pack(module, 0, 0);
        let function_idx = AtomIndex::pack(function, 0, 0);

        // Host-originated evaluation is still an Erlang apply. A registered
        // native BIF therefore wins over a loaded module's `nif_error` stub in
        // exactly the same way it does at every interpreter call site. The
        // immutable catalog returns the already-activated grouped entry module;
        // no raw or per-call trampoline exists.
        let native_entry = self
            .env
            .native_entry(module_idx.atom(), function_idx.atom(), arity);

        if native_entry.is_none()
            && self.env.boot_mode.get() != dreamvm_config::BootMode::Embedded
            && !self.env.modules.contains(&module_idx)
        {
            #[cfg(feature = "term-heap-kernel-migration")]
            {
                drop(args);
                self.fail_selected_apply_result_route(route);
                return None;
            }
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            {
                let operation = crate::io::PendingHostApply::Mfa {
                    module: module_idx.atom().clone(),
                    function: function_idx.atom().clone(),
                    args: args.iter().map(OffHeapTerm::detach).collect(),
                    route,
                };
                let operation = self.park_host_apply_for_autoload(&module_idx, operation)?;
                let crate::io::PendingHostApply::Mfa {
                    module,
                    function,
                    args,
                    route,
                } = operation
                else {
                    unreachable!("ready MFA apply retains its typed operation")
                };
                return self.spawn_apply_trampoline_ready(
                    module,
                    function,
                    args.into_iter().map(OffHeapTerm::into_term).collect(),
                    route,
                );
            }
        }

        self.spawn_apply_trampoline_ready(
            module_idx.atom().clone(),
            function_idx.atom().clone(),
            args,
            route,
        )
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn spawn_apply_trampoline_ready(
        &mut self,
        module: erly_symbols::Atom,
        function: erly_symbols::Atom,
        args: Vec<Term>,
        route: crate::io::ApplyResultRoute,
    ) -> Option<DreamPid> {
        let arity = args.len() as u32;
        let module_idx = AtomIndex::pack(module, 0, 0);
        let function_idx = AtomIndex::pack(function, 0, 0);
        let native_entry = self
            .env
            .native_entry(module_idx.atom(), function_idx.atom(), arity);

        let module_arc = if let Some((module, _entry_ip)) = native_entry {
            module
        } else {
            // Resolve the module + confirm the function exists. If either is
            // missing the apply is `undef`: deliver `{'EXIT', undef}` so the
            // caller stops rather than hanging (see the fn doc).
            let module_arc = self.acquire_current_dispatch_module(&module_idx);
            let resolvable = module_arc.as_ref().is_some_and(|m| {
                m.module().functions.iter().any(|f| {
                    m.module()
                        .atom(f.name)
                        .is_some_and(|name| name == function_idx.atom() && f.arity == arity)
                })
            });
            let Some(module_arc) = module_arc.filter(|_| resolvable) else {
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                {
                    // OTP's apply of an absent M:F/arity raises `{undef, [{M, F,
                    // Args, []}]}` (the same shape the spawn path builds); `catch`
                    // wraps it as `{'EXIT', Reason}`. The trace names the target so
                    // a native caller can classify a stale target structurally.
                    let (reason, stacktrace) =
                        self.build_undef_exception(&module_idx, &function_idx, &args);
                    match route {
                        crate::io::ApplyResultRoute::EvalAlias { alias } => {
                            self.deliver_eval_raise(
                                alias,
                                ExceptionClass::Error,
                                reason,
                                stacktrace,
                            );
                        }
                        crate::io::ApplyResultRoute::FiberEval { fiber } => {
                            self.deliver_fiber_eval_raise(
                                fiber,
                                ExceptionClass::Error,
                                reason,
                                stacktrace,
                            );
                        }
                        route => {
                            let reason = Term::tuple(vec![reason, stacktrace]);
                            let caught = Term::tuple(vec![self.intern_atom("EXIT"), reason]);
                            self.deliver_apply_outcome(route, caught);
                        }
                    }
                }
                #[cfg(feature = "term-heap-kernel-migration")]
                self.fail_selected_apply_result_route(route);
                return None;
            };
            module_arc
        };

        // Spawn the transient applier and register its one-shot result route
        // before it can run (the spawn only enqueues a Task; it is dequeued on a
        // later slot, by which time the route is in place).
        let applier_pid = self
            .try_spawn_activated_module(
                module_arc,
                crate::EntryPoint {
                    function: function_idx,
                    args,
                },
                SpawnOpts::default(),
            )
            .unwrap_or_else(|error| panic!("transient apply runner admission failed: {error}"));
        let applier_key = self
            .apply_result_route_key(&applier_pid)
            .expect("a transient applier belongs to this VM");
        self.register_apply_runner_for_route(&route, &applier_pid);
        self.io.apply_result_routes.insert(applier_key, route);
        Some(applier_pid)
    }

    fn register_apply_runner_for_route(
        &mut self,
        route: &crate::io::ApplyResultRoute,
        runner: &DreamPid,
    ) {
        match route {
            crate::io::ApplyResultRoute::EvalAlias { alias } => {
                let alias_key = self
                    .local_ref_registry_key(alias)
                    .expect("an eval alias belongs to this VM");
                self.io.eval_runners.insert(alias_key, runner.clone());
            }
            crate::io::ApplyResultRoute::FiberEval { fiber } => {
                self.kernel.with_resident_mut(fiber, |process| {
                    if let Some(FiberPark::EvalPending { deadline_ms, .. }) = process.fiber_park() {
                        process.set_fiber_park(FiberPark::EvalPending {
                            runner: Some(runner.clone()),
                            deadline_ms: *deadline_ms,
                        });
                    }
                });
            }
            crate::io::ApplyResultRoute::FiberResolver(payload) => {
                self.kernel.with_resident_mut(&payload.fiber, |process| {
                    if matches!(
                        process.fiber_park(),
                        Some(FiberPark::ResolverPending { .. })
                    ) {
                        process.set_fiber_park(FiberPark::ResolverPending {
                            runner: Some(runner.clone()),
                        });
                    }
                });
            }
            _ => {}
        }
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub(super) fn resume_host_apply_after_autoload(
        &mut self,
        operation: crate::io::PendingHostApply,
        _completion: crate::autoload::AutoloadCompletion,
    ) {
        match operation {
            crate::io::PendingHostApply::Mfa {
                module,
                function,
                args,
                route,
            } => {
                self.spawn_apply_trampoline_ready(
                    module,
                    function,
                    args.into_iter().map(OffHeapTerm::into_term).collect(),
                    route,
                );
            }
            crate::io::PendingHostApply::Fun { fun, args, route } => {
                self.spawn_apply_fun_trampoline_ready(
                    fun.into_term(),
                    args.into_iter().map(OffHeapTerm::into_term).collect(),
                    route,
                );
            }
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    pub(super) fn resume_host_apply_after_autoload(
        &mut self,
        operation: crate::io::PendingHostApply,
        _completion: crate::autoload::AutoloadCompletion,
    ) {
        match operation {
            crate::io::PendingHostApply::Mfa {
                module,
                function,
                args,
                route: crate::io::ApplyResultRoute::EvalAlias { alias },
            } => self.continue_selected_off_vm_eval(
                crate::process_kernel::PreparedSelectedOffVmEval {
                    alias,
                    module,
                    function,
                    arguments: args,
                    undef_stacktrace: None,
                },
                false,
            ),
            crate::io::PendingHostApply::Mfa {
                module,
                function,
                args,
                route,
            } => self.admit_selected_apply_mfa(
                crate::task::PreparedResidentFiberEval {
                    module,
                    function,
                    deadline_ms: u64::MAX,
                    arguments: args,
                },
                route,
                false,
            ),
            crate::io::PendingHostApply::Fun {
                target,
                values,
                route,
            } => self.continue_selected_native_apply_fun(target, values, route, false),
        }
    }

    /// Spawn the `enabled/3` stage of a custom `erl_tracer` module trace event.
    ///
    /// Applies `Module:enabled(Tag, State, Tracee)` on a transient BEAM process
    /// (the native-callback-into-BEAM trampoline). The follow-on `trace/5`
    /// payload -- `State`, `Tag`, `TraceTerm`, `Opts` -- is detached into the
    /// [`ApplyResultRoute::ModuleTraceEnabled`] route so it survives to the
    /// applier's exit (a later slot), where [`Self::handle_module_trace_enabled`]
    /// inspects the `enabled/3` verdict. Retaining DREAM terms avoids an
    /// unnecessary ETF round trip and preserves exact identity provenance and
    /// opaque in-VM resources.
    ///
    /// OTP: `send_to_tracer_nif` calls `enabled` then, on `trace`, the trace
    /// callback (`erl_trace.c` `call_enabled_tracer` + `send_to_tracer_nif_raw`).
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn spawn_module_trace_enabled(&mut self, intent: dreamvm_bif_erlang::trace::ModuleTraceIntent) {
        let dreamvm_bif_erlang::trace::ModuleTraceIntent {
            module,
            state,
            tracee,
            tag,
            term,
            opts,
        } = intent;

        let payload = Box::new(crate::io::ModuleTracePayload {
            module: module.clone(),
            tracee: tracee.clone(),
            state: OffHeapTerm::detach(&state),
            tag: OffHeapTerm::detach(&tag),
            term: OffHeapTerm::detach(&term),
            opts: OffHeapTerm::detach(&opts),
        });

        // `enabled(Tag, State, Tracee)` -- VM-term args, valid this slot.
        let enabled_fn = erly_symbols::Atom::from_utf8(b"enabled").expect("static atom");
        // The event was admitted while the tracee was live. Its exact pid
        // remains callback data even if exit cleanup has since removed it.
        if tracee
            .local_parts(self.kernel.state().identity_domain())
            .is_none()
        {
            return;
        }
        let args = vec![tag, state, Term::pid(tracee)];
        self.spawn_apply_trampoline(
            module,
            enabled_fn,
            args,
            crate::io::ApplyResultRoute::ModuleTraceEnabled(payload),
        );
    }

    /// Handle the `enabled/3` verdict of a custom `erl_tracer` module.
    ///
    /// - atom `trace`  -> spawn `Module:trace(Tag, State, Tracee, TraceTerm,
    ///   Opts)` (outcome discarded; OTP ignores the `trace/5` return).
    /// - atom `remove` -> untrace the tracee (`remove_module_tracer`).
    /// - anything else (`discard`, an `{'EXIT', _}` raise, an unresolvable
    ///   `enabled/3`) -> drop the event.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn handle_module_trace_enabled(
        &mut self,
        payload: crate::io::ModuleTracePayload,
        result: Term,
    ) {
        let verdict = match result.view() {
            ReprView::Atom(a) => a.atom().as_str().to_string(),
            _ => return,
        };
        match verdict.as_str() {
            "trace" => {
                let trace_fn = erly_symbols::Atom::from_utf8(b"trace").expect("static atom");
                // `enabled/3` runs asynchronously, so residency cannot gate the
                // already-admitted follow-on callback either.
                if payload
                    .tracee
                    .local_parts(self.kernel.state().identity_domain())
                    .is_none()
                {
                    return;
                }
                let args = vec![
                    payload.tag.into_term(),
                    payload.state.into_term(),
                    Term::pid(payload.tracee),
                    payload.term.into_term(),
                    payload.opts.into_term(),
                ];
                self.spawn_apply_trampoline(
                    payload.module,
                    trace_fn,
                    args,
                    crate::io::ApplyResultRoute::Discard,
                );
            }
            "remove" => {
                // This runs in the scheduler epilogue (the enabled applier's
                // exit arm), where the per-slot `CURRENT_VM` is usually absent;
                // install this scheduler's VM so `remove_module_tracer` clears
                // the entry in the right `module_tracers` map, then put back
                // whatever was there. `run_entry` holds an outer installation
                // for the whole entry run, so clearing unconditionally here
                // would strand every later registry read on the fallback VM.
                let previous = dreamvm_bif_erlang::snapshot_current_vm();
                dreamvm_bif_erlang::set_current_vm(Arc::clone(&self.env.vm_registries));
                let Some(tracee) = self.kernel.resident_pid(&payload.tracee) else {
                    dreamvm_bif_erlang::restore_current_vm(previous);
                    return;
                };
                self.kernel.with_resident_ops(|residents| {
                    dreamvm_bif_erlang::trace::remove_module_tracer(residents, &tracee);
                });
                dreamvm_bif_erlang::restore_current_vm(previous);
            }
            // `discard` and any other outcome: no trace generated.
            _ => {}
        }
    }

    /// If `pid` is a registered transient applier (KA-3 file device or
    /// native-callback), deliver its captured `result` to the route's sink and
    /// consume the route. A no-op (single `is_empty` check) for every other
    /// process, so the per-exit cost on the hot path is negligible.
    ///
    /// Called from `run_one`'s exit arms with the applier's outcome: the return
    /// value on a normal return, or `{'EXIT', Reason}` on a raise (OTP `catch`).
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub(super) fn route_transient_apply_result(&mut self, pid: &DreamPid, result: Term) {
        if self.io.apply_result_routes.is_empty() {
            return;
        }
        let Some(key) = self.apply_result_route_key(pid) else {
            return;
        };
        if let Some(route) = self.io.apply_result_routes.remove(&key) {
            self.deliver_apply_outcome(route, result);
        }
    }

    /// Route one selected transient-applier result without projecting its
    /// owner-backed value into a `Term` delivery surface.
    ///
    /// Device results remain in the route table across every prepublication
    /// refusal. Their borrowed attempt shares one immutable role into the
    /// destination owner transaction, which publishes the mailbox placeholder
    /// before committing the wake. Every other route retains its existing
    /// one-shot terminal.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(super) fn route_transient_apply_result(&mut self, pid: &DreamPid, result: OwnedTerm) {
        if self.io.apply_result_routes.is_empty() {
            return;
        }
        let Some(key) = self.apply_result_route_key(pid) else {
            return;
        };
        let Some(route) = self.io.apply_result_routes.remove(&key) else {
            return;
        };
        match route {
            crate::io::ApplyResultRoute::Device {
                device_pid,
                token,
                pending: Some(pending),
                pending_next,
            } => {
                retire_selected_device_apply_value(result);
                assert!(
                    self.io
                        .apply_result_routes
                        .insert(
                            key,
                            crate::io::ApplyResultRoute::Device {
                                device_pid,
                                token,
                                pending: Some(pending),
                                pending_next,
                            },
                        )
                        .is_none(),
                    "one retained device result keeps its route key"
                );
            }
            crate::io::ApplyResultRoute::Device {
                device_pid,
                token,
                pending: None,
                pending_next: None,
            } => {
                let route = crate::io::ApplyResultRoute::Device {
                    device_pid,
                    token,
                    pending: Some(crate::io::SelectedDeviceApplyOutcome::returned(result)),
                    pending_next: None,
                };
                self.settle_or_retain_selected_device_apply_route(key, route);
            }
            crate::io::ApplyResultRoute::Native { mut pending } if pending.is_awaiting() => {
                pending.state = Some(crate::io::SelectedNativeApplyResultState::Encoding {
                    kind: crate::io::SelectedNativeApplyResultKind::Return,
                    session: SelectedOwnedEtfEncodeSession::new(result),
                });
                self.enqueue_selected_native_apply_result(key, pending, true);
            }
            crate::io::ApplyResultRoute::Native { pending } => {
                retire_selected_device_apply_value(result);
                assert!(
                    self.io
                        .apply_result_routes
                        .insert(key, crate::io::ApplyResultRoute::Native { pending })
                        .is_none(),
                    "a duplicate native return restores its linked encoding route"
                );
            }
            crate::io::ApplyResultRoute::EvalAlias { alias } => {
                self.complete_selected_eval_alias(
                    alias,
                    dreamvm_process::SelectedEvalCompletion::Return(result),
                );
            }
            crate::io::ApplyResultRoute::FiberEval { fiber } => {
                self.deliver_selected_fiber_eval_return(fiber, result);
            }
            crate::io::ApplyResultRoute::FiberResolver(payload) => {
                self.continue_selected_fiber_after_resolver(*payload, result);
            }
            route => {
                drop(result);
                self.fail_selected_apply_result_route(route);
            }
        }
    }

    /// Retry one retained device result before admitting later host work.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn drive_one_pending_selected_device_apply_result(
        &mut self,
    ) -> Option<SelectedDeviceApplySettlement> {
        let key = self.io.pending_selected_device_apply_head?;
        let route = self
            .io
            .apply_result_routes
            .remove(&key)
            .expect("one pending device route remains installed until its retry");
        let next = match &route {
            crate::io::ApplyResultRoute::Device {
                pending: Some(_),
                pending_next,
                ..
            } => *pending_next,
            _ => unreachable!("the selected Device FIFO contains only ready Device routes"),
        };
        match self.try_publish_selected_device_apply_route(&route) {
            SelectedDeviceApplySettlement::Settled => {
                self.io.pending_selected_device_apply_head = next;
                if next.is_none() {
                    self.io.pending_selected_device_apply_tail = None;
                }
                drop(route);
                Some(SelectedDeviceApplySettlement::Settled)
            }
            SelectedDeviceApplySettlement::Retry => {
                assert!(self.io.apply_result_routes.insert(key, route).is_none());
                self.schedule_timer_wake(
                    crate::process_kernel::selected_owner_exit_retry_delay_ms(1),
                );
                Some(SelectedDeviceApplySettlement::Retry)
            }
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn settle_or_retain_selected_device_apply_route(
        &mut self,
        key: (u32, u32),
        route: crate::io::ApplyResultRoute,
    ) {
        if self.io.pending_selected_device_apply_head.is_some() {
            self.enqueue_selected_device_apply_retry(key, route, false);
            return;
        }
        match self.try_publish_selected_device_apply_route(&route) {
            SelectedDeviceApplySettlement::Settled => drop(route),
            SelectedDeviceApplySettlement::Retry => {
                self.enqueue_selected_device_apply_retry(key, route, true);
            }
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn enqueue_selected_device_apply_retry(
        &mut self,
        key: (u32, u32),
        mut route: crate::io::ApplyResultRoute,
        schedule_wake: bool,
    ) {
        let crate::io::ApplyResultRoute::Device {
            pending: Some(_),
            pending_next,
            ..
        } = &mut route
        else {
            unreachable!("only a ready Device route can enter its retry FIFO")
        };
        assert!(
            pending_next.is_none(),
            "a Device route links into its retry FIFO exactly once"
        );
        assert!(self.io.apply_result_routes.insert(key, route).is_none());
        if let Some(tail) = self.io.pending_selected_device_apply_tail {
            let tail_route = self
                .io
                .apply_result_routes
                .get_mut(&tail)
                .expect("the Device retry tail remains installed");
            let crate::io::ApplyResultRoute::Device {
                pending: Some(_),
                pending_next,
                ..
            } = tail_route
            else {
                unreachable!("the Device retry tail names one ready Device route")
            };
            assert!(
                pending_next.replace(key).is_none(),
                "the Device retry tail has no successor before append"
            );
        } else {
            assert!(
                self.io
                    .pending_selected_device_apply_head
                    .replace(key)
                    .is_none(),
                "an empty Device retry FIFO has no head"
            );
        }
        self.io.pending_selected_device_apply_tail = Some(key);
        if schedule_wake {
            self.schedule_timer_wake(crate::process_kernel::selected_owner_exit_retry_delay_ms(1));
        }
    }

    /// Append one ready native result to the scheduler-local continuation FIFO.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn enqueue_selected_native_apply_result(
        &mut self,
        key: (u32, u32),
        pending: crate::io::SelectedNativeApplyResult,
        schedule_wake: bool,
    ) {
        assert!(
            pending.pending_next.is_none(),
            "a native result continuation links into its FIFO exactly once"
        );
        if let Some(tail) = self.io.pending_selected_native_apply_result_tail {
            let tail_route = self
                .io
                .apply_result_routes
                .get_mut(&tail)
                .expect("the native result FIFO tail remains installed");
            let crate::io::ApplyResultRoute::Native { pending } = tail_route else {
                unreachable!("the native result FIFO contains only Native routes")
            };
            assert!(
                pending.pending_next.replace(key).is_none(),
                "the native result FIFO tail has no successor before append"
            );
        } else {
            assert!(
                self.io
                    .pending_selected_native_apply_result_head
                    .replace(key)
                    .is_none(),
                "an empty native result FIFO has no head"
            );
        }
        self.io.pending_selected_native_apply_result_tail = Some(key);
        assert!(
            self.io
                .apply_result_routes
                .insert(key, crate::io::ApplyResultRoute::Native { pending })
                .is_none(),
            "one transient applier has one result route"
        );
        if schedule_wake {
            self.arm_selected_native_continuation_retry();
        }
    }

    /// Advance one bounded selected native-result stage at the FIFO head.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn drive_one_pending_selected_native_apply_result(
        &mut self,
    ) -> Option<SelectedNativeApplySettlement> {
        use crate::io::SelectedNativeApplyResultState;

        let key = self.io.pending_selected_native_apply_result_head?;
        let route = self
            .io
            .apply_result_routes
            .remove(&key)
            .expect("one native result route remains installed until terminal");
        let crate::io::ApplyResultRoute::Native { mut pending } = route else {
            unreachable!("the native result FIFO contains only Native routes")
        };
        let next = pending.pending_next;
        let receiver_closed = pending
            .reply
            .as_ref()
            .is_none_or(dreamvm_node_substrate::NativeCallbackSender::is_closed);
        let settlement = if receiver_closed {
            SelectedNativeApplySettlement::Settled
        } else {
            let state = pending
                .state
                .take()
                .expect("one native result continuation owns one state");
            match state {
                SelectedNativeApplyResultState::Awaiting => {
                    unreachable!("an awaiting native result is not in the result FIFO")
                }
                SelectedNativeApplyResultState::Encoding { kind, session } => {
                    #[cfg(test)]
                    let force_capacity_failure =
                        core::mem::take(&mut self.io.selected_native_apply_capacity_fault);
                    #[cfg(not(test))]
                    let force_capacity_failure = false;
                    if force_capacity_failure {
                        let mut session = session;
                        let error = session
                            .reserve_work_capacity(usize::MAX)
                            .expect_err("an impossible exact reserve must reject");
                        Self::settle_selected_native_apply_encoding_failure(
                            &mut pending,
                            session.into_source(),
                            dreamvm_node_substrate::NativeCallbackProjectionError::EncodingCapacity(
                                error,
                            ),
                        );
                        SelectedNativeApplySettlement::Settled
                    } else {
                        match session.resume(SELECTED_NATIVE_APPLY_ETF_WORK_BUDGET) {
                            SelectedOwnedEtfEncodeProgress::Pending {
                                session,
                                work_charged,
                            } => {
                                debug_assert!(
                                    work_charged <= SELECTED_NATIVE_APPLY_ETF_WORK_BUDGET
                                );
                                pending.state = Some(SelectedNativeApplyResultState::Encoding {
                                    kind,
                                    session,
                                });
                                SelectedNativeApplySettlement::Pending
                            }
                            SelectedOwnedEtfEncodeProgress::NeedCapacity {
                                mut session,
                                work_charged,
                                required,
                            } => {
                                debug_assert!(
                                    work_charged <= SELECTED_NATIVE_APPLY_ETF_WORK_BUDGET
                                );
                                match session.reserve_work_capacity(required) {
                                    Ok(()) => {
                                        pending.state =
                                            Some(SelectedNativeApplyResultState::Encoding {
                                                kind,
                                                session,
                                            });
                                        SelectedNativeApplySettlement::Pending
                                    }
                                    Err(error) => {
                                        Self::settle_selected_native_apply_encoding_failure(
                                        &mut pending,
                                        session.into_source(),
                                        dreamvm_node_substrate::NativeCallbackProjectionError::EncodingCapacity(error),
                                    );
                                        SelectedNativeApplySettlement::Settled
                                    }
                                }
                            }
                            SelectedOwnedEtfEncodeProgress::Ready {
                                encoded,
                                work_charged,
                            } => {
                                debug_assert!(
                                    work_charged <= SELECTED_NATIVE_APPLY_ETF_WORK_BUDGET
                                );
                                let reply = pending
                                    .reply
                                    .take()
                                    .expect("one native result owns its reply until publication");
                                let result = dreamvm_node_substrate::SelectedNativeApplyReply::new(
                                    kind.public(),
                                    encoded,
                                );
                                if let Err(result) = reply.send_selected(result) {
                                    drop(result);
                                }
                                SelectedNativeApplySettlement::Settled
                            }
                            SelectedOwnedEtfEncodeProgress::Failed {
                                source,
                                error,
                                work_charged,
                            } => {
                                debug_assert!(
                                    work_charged <= SELECTED_NATIVE_APPLY_ETF_WORK_BUDGET
                                );
                                Self::settle_selected_native_apply_encoding_failure(
                                    &mut pending,
                                    source,
                                    dreamvm_node_substrate::NativeCallbackProjectionError::Encoding(
                                        error,
                                    ),
                                );
                                SelectedNativeApplySettlement::Settled
                            }
                        }
                    }
                }
            }
        };
        match settlement {
            SelectedNativeApplySettlement::Settled => {
                self.io.pending_selected_native_apply_result_head = next;
                if next.is_none() {
                    self.io.pending_selected_native_apply_result_tail = None;
                }
                drop(pending);
            }
            SelectedNativeApplySettlement::Pending => {
                assert!(
                    self.io
                        .apply_result_routes
                        .insert(key, crate::io::ApplyResultRoute::Native { pending })
                        .is_none(),
                    "one pending native result retains one route key"
                );
                self.arm_selected_native_continuation_retry();
            }
        }
        Some(settlement)
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn settle_selected_native_apply_encoding_failure(
        pending: &mut crate::io::SelectedNativeApplyResult,
        source: OwnedTerm,
        error: dreamvm_node_substrate::NativeCallbackProjectionError,
    ) {
        tracing::error!(
            target: "dreamvm_sched::native_callback",
            %error,
            "selected native callback result cannot be encoded"
        );
        if retire_selected_device_apply_value(source) {
            tracing::error!(
                target: "dreamvm_sched::native_callback",
                "selected native callback source retirement panicked after the earlier encoding failure"
            );
        }
        let reply = pending
            .reply
            .take()
            .expect("one native encoding failure owns its reply until terminal");
        if let Err(rejected) = reply.send_selected_failure(error) {
            drop(rejected);
        }
    }

    /// Attempt one destination-owned file-device result publication.
    ///
    /// `Retry` is returned only before mailbox publication. The route still
    /// owns its original result while the failed attempt's shared roles retire,
    /// so a later pass can repeat the exact transaction without rebuilding the
    /// tokenizer result or waking the device early.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn try_publish_selected_device_apply_route(
        &mut self,
        route: &crate::io::ApplyResultRoute,
    ) -> SelectedDeviceApplySettlement {
        let crate::io::ApplyResultRoute::Device {
            device_pid,
            token,
            pending: Some(outcome),
            ..
        } = route
        else {
            unreachable!("only a ready device apply route reaches publication")
        };
        let recipe = match dreamvm_nif::SelectedEncodeRecipe::try_from_borrowed(
            &SelectedDeviceApplyMessage {
                token: *token,
                outcome,
            },
        ) {
            Ok(recipe) => recipe,
            Err(failure) => {
                let (roles, rejection, incident) = failure.into_parts();
                let retry = incident.is_none()
                    && rejection.is_some_and(|rejection| {
                        matches!(
                            rejection,
                            dreamvm_nif::SelectedEncodeRejection::Storage
                                | dreamvm_nif::SelectedEncodeRejection::Plan(
                                    RegionSetTermBuildRejection::Allocation
                                )
                        )
                    });
                let retirement_incident = retire_selected_device_apply_value(roles);
                let encoder_incident = incident.is_some();
                if let Some(incident) = incident {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                if retirement_incident || encoder_incident {
                    return SelectedDeviceApplySettlement::Settled;
                }
                if retry {
                    return SelectedDeviceApplySettlement::Retry;
                }
                tracing::error!(
                    target: "dreamvm_sched::file_device",
                    "selected device apply-result preparation failed structurally"
                );
                return SelectedDeviceApplySettlement::Settled;
            }
        };
        let (owned, plan) = recipe.into_parts();
        #[cfg(test)]
        let publication_fault = self.io.selected_device_apply_publication_fault.take();
        #[cfg(test)]
        if matches!(
            publication_fault,
            Some(crate::io::SelectedDeviceApplyPublicationFault::Structural)
        ) {
            if retire_selected_device_apply_value((owned, plan)) {
                return SelectedDeviceApplySettlement::Settled;
            }
            return match publication_fault.expect("one selected fault was matched") {
                crate::io::SelectedDeviceApplyPublicationFault::Structural => {
                    tracing::error!(
                        target: "dreamvm_sched::file_device",
                        "selected device apply-result publication failed structurally"
                    );
                    SelectedDeviceApplySettlement::Settled
                }
                crate::io::SelectedDeviceApplyPublicationFault::Postcommit => {
                    unreachable!("a postcommit fault reaches the destination transaction")
                }
                crate::io::SelectedDeviceApplyPublicationFault::RootScratch => {
                    unreachable!("a root-scratch fault reaches the destination transaction")
                }
            };
        }
        let publication = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.kernel.publish_selected_device_apply_message(
                device_pid,
                plan,
                owned,
                #[cfg(test)]
                matches!(
                    publication_fault,
                    Some(crate::io::SelectedDeviceApplyPublicationFault::RootScratch)
                ),
                #[cfg(test)]
                matches!(
                    publication_fault,
                    Some(crate::io::SelectedDeviceApplyPublicationFault::Postcommit)
                ),
            )
        }));
        match publication {
            Err(incident) => {
                crate::host_attachment::retire_panic_contained(incident);
                SelectedDeviceApplySettlement::Settled
            }
            Ok(crate::process_kernel::SelectedDeviceApplyPublication::Retry) => {
                SelectedDeviceApplySettlement::Retry
            }
            Ok(crate::process_kernel::SelectedDeviceApplyPublication::Absent {
                retirement_incident,
            }) => {
                if retirement_incident {
                    tracing::error!(
                        target: "dreamvm_sched::file_device",
                        "absent selected Device retired a temporary apply-result role with an incident"
                    );
                }
                SelectedDeviceApplySettlement::Settled
            }
            Ok(crate::process_kernel::SelectedDeviceApplyPublication::Fatal {
                failure,
                retirement_incident,
            }) => {
                tracing::error!(
                    target: "dreamvm_sched::file_device",
                    ?failure,
                    retirement_incident,
                    "selected device apply-result publication failed structurally"
                );
                SelectedDeviceApplySettlement::Settled
            }
            Ok(crate::process_kernel::SelectedDeviceApplyPublication::Published {
                outcome,
                postcommit_failure,
            }) => {
                if outcome.retirement_incident || postcommit_failure.is_some() {
                    tracing::error!(
                        target: "dreamvm_sched::file_device",
                        retirement_incident = outcome.retirement_incident,
                        ?postcommit_failure,
                        "selected device apply-result publication completed with a contained incident"
                    );
                }
                SelectedDeviceApplySettlement::Settled
            }
        }
    }

    /// Deliver a transient applier's outcome to its route sink.
    ///
    /// - [`ApplyResultRoute::Device`]: `{'$file_io_apply_result', token,
    ///   Result}` into the device mailbox (the file device resumes next slot).
    /// - [`ApplyResultRoute::Native`]: ETF-encode `result` (heap-independent,
    ///   `Send`) and send it down the native caller's one-shot channel. A dropped
    ///   receiver (caller cancelled) or an unencodable term (a NIF resource the
    ///   ETF codec rejects) is a benign no-op -- the native caller observes the
    ///   channel error and surfaces it as a failed callback.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn deliver_apply_outcome(&mut self, route: crate::io::ApplyResultRoute, result: Term) {
        match route {
            crate::io::ApplyResultRoute::Device {
                device_pid, token, ..
            } => {
                self.deliver_apply_result(device_pid, token, result);
            }
            crate::io::ApplyResultRoute::Native { reply } => {
                match dreamvm_etf::dream_to_etf(&result) {
                    Ok(etf) => {
                        let _ = reply.send(etf);
                    }
                    Err(_) => {
                        // Unencodable outcome: drop the sender so the native
                        // caller sees a `RecvError` rather than hanging.
                    }
                }
            }
            crate::io::ApplyResultRoute::FiberResolver(payload) => {
                self.continue_fiber_after_resolver(*payload, result);
            }
            crate::io::ApplyResultRoute::FiberEval { fiber } => {
                self.deliver_fiber_eval_return(fiber, result);
            }
            crate::io::ApplyResultRoute::ModuleTraceEnabled(payload) => {
                self.handle_module_trace_enabled(*payload, result);
            }
            crate::io::ApplyResultRoute::Discard => {
                // The `erl_tracer` `trace/5` callback returns `ok`; OTP ignores
                // it. Nothing to route.
            }
            crate::io::ApplyResultRoute::EvalAlias { alias } => {
                self.deliver_eval_return(alias, result);
            }
        }
    }

    /// Terminalize one selected apply-result route without crossing a mailbox
    /// or raw-term boundary.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn fail_selected_apply_result_route(&mut self, route: crate::io::ApplyResultRoute) {
        match route {
            crate::io::ApplyResultRoute::Device {
                device_pid,
                token,
                pending: None,
                pending_next: None,
            } => {
                // file_io_server catches a failed tokenizer apply and sends
                // {error, Func} to the waiting io caller. Feed that same
                // caught-exit shape through the destination-owned device
                // mailbox transaction, including its retry FIFO.
                let Some(key) = self.apply_result_route_key(&device_pid) else {
                    return;
                };
                let route = crate::io::ApplyResultRoute::Device {
                    device_pid,
                    token,
                    pending: Some(crate::io::SelectedDeviceApplyOutcome::raised(
                        OwnedTerm::portable_atom(Atom::known("undef")),
                    )),
                    pending_next: None,
                };
                self.settle_or_retain_selected_device_apply_route(key, route);
            }
            crate::io::ApplyResultRoute::Device { .. } => {
                unreachable!("a completed device terminal does not fail before publication")
            }
            crate::io::ApplyResultRoute::ModuleTraceEnabled(_)
            | crate::io::ApplyResultRoute::Discard => {
                // These routes have no additive caller to resume.
            }
            crate::io::ApplyResultRoute::Native { pending } => {
                // Unresolved target parity remains a later input/lifecycle cut.
                // Consuming the awaiting holder closes the receiver today.
                assert!(
                    pending.is_awaiting(),
                    "generic native route failure is restricted to an unlinked awaiting owner"
                );
                drop(pending);
            }
            crate::io::ApplyResultRoute::FiberResolver(payload) => {
                self.fail_selected_fiber_resolver(*payload);
            }
            crate::io::ApplyResultRoute::FiberEval { fiber } => {
                self.fail_selected_fiber_eval(fiber);
            }
            crate::io::ApplyResultRoute::EvalAlias { alias } => {
                self.fail_selected_eval_alias(alias);
            }
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn fail_selected_fiber_eval(&mut self, fiber: DreamPid) {
        let pending = self.kernel.with_resident_mut(&fiber, |process| {
            if !matches!(process.fiber_park(), Some(FiberPark::EvalPending { .. })) {
                return false;
            }
            process.set_fiber_park(FiberPark::Deliver(FiberDeliver::EvalUnavailable));
            true
        }) == Some(true);
        if !pending {
            return;
        }
        self.kernel.clear_fiber_wake(&fiber);
        self.kernel
            .with_resident_ops(|residents| residents.publish_pending_trap(&fiber));
    }

    /// Cross the selected Eval postlease gate into one private child admission.
    ///
    /// This runs only after the source fiber's running owner, heap scope, and
    /// complete root inventory have ended. A retry restores the exact canonical
    /// argument owners to the same fiber Task and keeps every callback behind
    /// its EvalPending park. A published child receives its route before any
    /// later scheduler slot can execute it.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(super) fn start_selected_fiber_eval(
        &mut self,
        fiber: DreamPid,
        request: crate::task::PreparedResidentFiberEval,
    ) {
        let pending = self.kernel.with_resident(&fiber, |process| {
            matches!(process.fiber_park(), Some(FiberPark::EvalPending { .. }))
        }) == Some(true);
        if !pending {
            drop(request);
            return;
        }
        if dreamvm_timer::now_ms() >= request.deadline_ms {
            drop(request);
            let pending = self.kernel.with_resident_mut(&fiber, |process| {
                if !matches!(process.fiber_park(), Some(FiberPark::EvalPending { .. })) {
                    return false;
                }
                process.set_fiber_park(FiberPark::Deliver(FiberDeliver::EvalTimedOut));
                true
            }) == Some(true);
            if pending {
                self.kernel.clear_fiber_wake(&fiber);
                self.kernel
                    .with_resident_ops(|residents| residents.publish_pending_trap(&fiber));
            }
            return;
        }
        if self.io.apply_result_routes.try_reserve(1).is_err() {
            self.restore_selected_fiber_eval_request(fiber, request);
            return;
        }

        match self.spawn_selected_fiber_eval_runner(request) {
            super::SelectedFiberEvalAdmission::Ready(runner) => {
                let route = crate::io::ApplyResultRoute::FiberEval {
                    fiber: fiber.clone(),
                };
                let key = self
                    .apply_result_route_key(&runner)
                    .expect("a selected Eval runner belongs to this VM");
                self.register_apply_runner_for_route(&route, &runner);
                self.io.apply_result_routes.insert(key, route);
            }
            super::SelectedFiberEvalAdmission::Retry(request) => {
                self.restore_selected_fiber_eval_request(fiber, request);
            }
            super::SelectedFiberEvalAdmission::Unavailable(request) => {
                drop(request);
                self.fail_selected_fiber_eval(fiber);
            }
            super::SelectedFiberEvalAdmission::Fatal => {
                self.terminate_process_immediately(&fiber, ExitReason::SystemLimit);
            }
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn restore_selected_fiber_eval_request(
        &mut self,
        fiber: DreamPid,
        request: crate::task::PreparedResidentFiberEval,
    ) {
        let crate::task::PreparedResidentFiberEval {
            module,
            function,
            deadline_ms,
            arguments,
        } = request;
        let pending = crate::task::PendingResidentFiberEval::from_parts(
            module,
            function,
            deadline_ms,
            Vec::new(),
            None,
            arguments,
        );
        let installed = self.kernel.with_beam_task_mut(&fiber, |task| {
            assert!(
                task.pending_resident_materialization
                    .replace(crate::task::PendingResidentMaterialization::FiberEval(
                        pending
                    ))
                    .is_none(),
                "one selected Eval retains one postlease retry"
            );
        });
        if installed.is_none() {
            return;
        }
        self.kernel
            .with_rescheduled_resident_mut(&fiber, |process| {
                process.status = ProcessStatus::Runnable;
            });
    }

    /// Cross one selected resolver request into a private `whereis_name/1`
    /// child after the source fiber's running owner and inventory have ended.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(super) fn start_selected_fiber_resolver(
        &mut self,
        fiber: DreamPid,
        request: crate::task::PreparedResidentFiberResolver,
    ) {
        let pending = self.kernel.with_resident(&fiber, |process| {
            matches!(
                process.fiber_park(),
                Some(FiberPark::ResolverPending { .. })
            )
        }) == Some(true);
        if !pending {
            drop(request);
            return;
        }
        if self.io.apply_result_routes.try_reserve(1).is_err() {
            self.restore_selected_fiber_resolver_request(fiber, request);
            return;
        }

        match self.spawn_selected_fiber_resolver_runner(request) {
            super::SelectedFiberResolverAdmission::Ready { runner, operation } => {
                let operation = match operation {
                    crate::task::PreparedResidentFiberResolverOperation::Send { message } => {
                        crate::io::FiberResolvedOperation::Send { msg: message }
                    }
                    crate::task::PreparedResidentFiberResolverOperation::Call {
                        request,
                        deadline_ms,
                    } => crate::io::FiberResolvedOperation::Call {
                        req: request,
                        deadline_ms,
                    },
                };
                let route = crate::io::ApplyResultRoute::FiberResolver(Box::new(
                    crate::io::FiberResolverPayload {
                        fiber: fiber.clone(),
                        operation,
                    },
                ));
                let key = self
                    .apply_result_route_key(&runner)
                    .expect("a selected resolver runner belongs to this VM");
                self.register_apply_runner_for_route(&route, &runner);
                self.io.apply_result_routes.insert(key, route);
            }
            super::SelectedFiberResolverAdmission::Retry(request) => {
                self.restore_selected_fiber_resolver_request(fiber, request);
            }
            super::SelectedFiberResolverAdmission::Unavailable(operation) => {
                let operation = match operation {
                    crate::task::PreparedResidentFiberResolverOperation::Send { message } => {
                        crate::io::FiberResolvedOperation::Send { msg: message }
                    }
                    crate::task::PreparedResidentFiberResolverOperation::Call {
                        request,
                        deadline_ms,
                    } => crate::io::FiberResolvedOperation::Call {
                        req: request,
                        deadline_ms,
                    },
                };
                let payload = crate::io::FiberResolverPayload { fiber, operation };
                self.fail_selected_fiber_resolver(payload);
            }
            super::SelectedFiberResolverAdmission::Fatal => {
                self.terminate_process_immediately(&fiber, ExitReason::SystemLimit);
            }
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn restore_selected_fiber_resolver_request(
        &mut self,
        fiber: DreamPid,
        request: crate::task::PreparedResidentFiberResolver,
    ) {
        let crate::task::PreparedResidentFiberResolver {
            module,
            name,
            operation,
        } = request;
        let operation = match operation {
            crate::task::PreparedResidentFiberResolverOperation::Send { message } => {
                crate::task::PendingResidentFiberResolverOperation::Send {
                    message: crate::task::PendingNativeResidentSendSource::Owned(message),
                }
            }
            crate::task::PreparedResidentFiberResolverOperation::Call {
                request,
                deadline_ms,
            } => crate::task::PendingResidentFiberResolverOperation::Call {
                request: crate::task::PendingNativeResidentSendSource::Owned(request),
                deadline_ms,
            },
        };
        let pending = crate::task::PendingResidentFiberResolver::from_parts(
            module,
            None,
            Some(name),
            operation,
        );
        let installed = self.kernel.with_beam_task_mut(&fiber, |task| {
            assert!(
                task.pending_resident_materialization
                    .replace(crate::task::PendingResidentMaterialization::FiberResolver(
                        pending,
                    ))
                    .is_none(),
                "one selected resolver retains one postlease retry"
            );
        });
        if installed.is_none() {
            return;
        }
        self.kernel
            .with_rescheduled_resident_mut(&fiber, |process| {
                process.status = ProcessStatus::Runnable;
            });
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn fail_selected_fiber_resolver(&mut self, payload: crate::io::FiberResolverPayload) {
        let crate::io::FiberResolverPayload { fiber, operation } = payload;
        let delivery = match &operation {
            crate::io::FiberResolvedOperation::Send { .. } => FiberDeliver::EffectUnroutable,
            crate::io::FiberResolvedOperation::Call { .. } => FiberDeliver::CallUnroutable,
        };
        if let Err(incident) =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(operation)))
        {
            crate::host_attachment::retire_panic_contained(incident);
        }
        let pending = self.kernel.with_resident_mut(&fiber, |process| {
            if !matches!(
                process.fiber_park(),
                Some(FiberPark::ResolverPending { .. })
            ) {
                return false;
            }
            process.set_fiber_park(FiberPark::Deliver(delivery));
            true
        }) == Some(true);
        if pending {
            self.kernel
                .with_resident_ops(|residents| residents.publish_pending_trap(&fiber));
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn fail_selected_eval_alias(&mut self, alias: DreamRef) {
        self.complete_selected_eval_alias(
            alias,
            dreamvm_process::SelectedEvalCompletion::SystemLimit,
        );
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn complete_selected_eval_alias(
        &mut self,
        alias: DreamRef,
        completion: dreamvm_process::SelectedEvalCompletion,
    ) {
        if let Some(alias_key) = self.local_ref_registry_key(&alias) {
            self.io.eval_runners.remove(&alias_key);
        }
        if let Some(sender) = self.kernel.state_mut().take_channel_alias(&alias) {
            sender.complete_eval(completion);
        } else {
            drop(completion);
        }
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn continue_fiber_after_resolver(
        &mut self,
        payload: crate::io::FiberResolverPayload,
        result: Term,
    ) {
        let crate::io::FiberResolverPayload { fiber, operation } = payload;
        if self.kernel.with_resident(&fiber, |process| {
            matches!(
                process.fiber_park(),
                Some(FiberPark::ResolverPending { .. })
            )
        }) != Some(true)
        {
            return;
        }
        let resolved = match result.view() {
            ReprView::Pid(pid) => Some(Term::pid(pid.clone())),
            _ => None,
        };
        match (operation, resolved) {
            (crate::io::FiberResolvedOperation::Send { msg }, Some(destination)) => {
                let msg = msg.into_term();
                self.emit_native_send_trace(&fiber, destination.clone(), msg.clone());
                let _ = self.kernel.with_resident_ops(|residents| {
                    residents.deliver_send(&fiber, &destination, &msg, true)
                });
                self.kernel.with_resident_mut(&fiber, |process| {
                    process.set_fiber_park(FiberPark::Deliver(FiberDeliver::EffectDone));
                });
            }
            (crate::io::FiberResolvedOperation::Send { .. }, None) => {
                self.kernel.with_resident_mut(&fiber, |process| {
                    process.set_fiber_park(FiberPark::Deliver(FiberDeliver::EffectUnroutable));
                });
            }
            (crate::io::FiberResolvedOperation::Call { req, deadline_ms }, Some(destination)) => {
                self.apply_fiber_gen_call(&fiber, destination, req.into_term(), deadline_ms);
            }
            (crate::io::FiberResolvedOperation::Call { .. }, None) => {
                self.kernel.with_resident_mut(&fiber, |process| {
                    process.set_fiber_park(FiberPark::Deliver(FiberDeliver::CallNoProc));
                });
            }
        }
        self.kernel
            .with_resident_ops(|residents| residents.publish_pending_trap(&fiber));
    }

    /// Continue one selected resolver result without exposing its resident
    /// representation or rebuilding the retained application payload.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn continue_selected_fiber_after_resolver(
        &mut self,
        payload: crate::io::FiberResolverPayload,
        result: OwnedTerm,
    ) {
        fn retire<T>(value: T) {
            if let Err(incident) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(value)))
            {
                crate::host_attachment::retire_panic_contained(incident);
            }
        }

        fn decode_pid(result: OwnedTerm) -> Result<(OwnedTerm, DreamPid), OwnedTerm> {
            use dreamvm_nif::{OwnedDecodeProgress, OwnedDecodeSession};

            let first = OwnedDecodeSession::<DreamPid>::new(result).resume(1);
            let session = match first {
                OwnedDecodeProgress::Ready { source, value, .. } => {
                    return Ok((source, value));
                }
                OwnedDecodeProgress::Pending { session, .. } => session,
                OwnedDecodeProgress::NeedCapacity { session, .. } => {
                    return Err(session.into_source());
                }
                OwnedDecodeProgress::Failed { source, .. } => return Err(source),
            };
            match session.resume(1) {
                OwnedDecodeProgress::Ready { source, value, .. } => Ok((source, value)),
                OwnedDecodeProgress::Pending { session, .. }
                | OwnedDecodeProgress::NeedCapacity { session, .. } => Err(session.into_source()),
                OwnedDecodeProgress::Failed { source, .. } => Err(source),
            }
        }

        let crate::io::FiberResolverPayload { fiber, operation } = payload;
        if self.kernel.with_resident(&fiber, |process| {
            matches!(
                process.fiber_park(),
                Some(FiberPark::ResolverPending { .. })
            )
        }) != Some(true)
        {
            retire((operation, result));
            return;
        }

        let target = match decode_pid(result) {
            Ok((source, target)) => {
                retire(source);
                target
            }
            Err(source) => {
                retire(source);
                let delivery = match &operation {
                    crate::io::FiberResolvedOperation::Send { .. } => {
                        FiberDeliver::EffectUnroutable
                    }
                    crate::io::FiberResolvedOperation::Call { .. } => FiberDeliver::CallNoProc,
                };
                retire(operation);
                self.kernel.with_resident_mut(&fiber, |process| {
                    process.set_fiber_park(FiberPark::Deliver(delivery));
                });
                self.kernel
                    .with_resident_ops(|residents| residents.publish_pending_trap(&fiber));
                return;
            }
        };

        let pending = match operation {
            crate::io::FiberResolvedOperation::Send { msg } => {
                crate::task::PendingResidentMaterialization::Send(
                    crate::task::PendingResidentSend::native_owned(
                        dreamvm_messaging::runtime::ReplyTarget::Pid(target),
                        msg,
                    ),
                )
            }
            crate::io::FiberResolvedOperation::Call { req, deadline_ms } => {
                let reply_ref = self.kernel.state().mint_ref();
                let deadline_abs = super::absolute_deadline(dreamvm_timer::now_ms(), deadline_ms);
                if let Some(delay_ms) = deadline_ms {
                    self.schedule_timer_wake(delay_ms);
                }
                crate::task::PendingResidentMaterialization::FiberGenCall(
                    crate::task::PendingResidentFiberGenCall::from_parts(
                        crate::task::PendingResidentFiberGenCallTarget::Pid(target),
                        crate::task::PendingResidentFiberGenCallSource::Request(
                            crate::task::PendingNativeResidentSendSource::Owned(req),
                        ),
                        reply_ref,
                        deadline_abs,
                    ),
                )
            }
        };
        let installed = self.kernel.with_beam_task_mut(&fiber, |task| {
            assert!(
                task.pending_resident_materialization
                    .replace(pending)
                    .is_none(),
                "one selected resolver installs one follow-on transaction"
            );
        });
        if installed.is_none() {
            return;
        }
        self.kernel
            .with_rescheduled_resident_mut(&fiber, |process| {
                process.status = ProcessStatus::Runnable;
            });
    }

    /// Route a transient applier's raised exception without first collapsing
    /// it into OTP `catch`'s `{'EXIT', Reason}` shape. Eval callers receive the
    /// class, reason, and stacktrace separately; legacy apply consumers retain
    /// their existing catch-shaped result.
    ///
    /// Returns whether a waiting caller took delivery of the exception. That
    /// answer decides whether the emulator also logs an uncaught-error report:
    /// a transient applier with a route is DREAM's `erpc:execute_call`, whose
    /// `try ... catch` is what keeps C BEAM's `EXF_LOG` clear. Measured against
    /// the pinned OTP 29.0.5: `erpc:call(node(), erlang, error, [boom])` returns
    /// the exception to its caller and prints no crash report. A routeless
    /// applier -- nobody is waiting -- is an ordinary uncaught death and is
    /// reported.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub(super) fn route_transient_apply_exception(
        &mut self,
        pid: &DreamPid,
        class: ExceptionClass,
        reason: Term,
        stacktrace: Term,
        caught_reason: Term,
    ) -> bool {
        if self.io.apply_result_routes.is_empty() {
            return false;
        }
        let Some(key) = self.apply_result_route_key(pid) else {
            return false;
        };
        let Some(route) = self.io.apply_result_routes.remove(&key) else {
            return false;
        };
        match route {
            crate::io::ApplyResultRoute::EvalAlias { alias } => {
                self.deliver_eval_raise(alias, class, reason, stacktrace);
            }
            crate::io::ApplyResultRoute::FiberEval { fiber } => {
                self.deliver_fiber_eval_raise(fiber, class, reason, stacktrace);
            }
            route => {
                let caught = Term::tuple(vec![self.intern_atom("EXIT"), caught_reason]);
                self.deliver_apply_outcome(route, caught);
            }
        }
        true
    }

    /// Route one selected transient-applier exception through the same
    /// destination-owned device terminal as a normal return.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(super) fn route_transient_apply_exception(
        &mut self,
        pid: &DreamPid,
        class: ExceptionClass,
        reason: OwnedTerm,
        stacktrace: OwnedTerm,
        caught_reason: OwnedTerm,
    ) -> bool {
        if self.io.apply_result_routes.is_empty() {
            return false;
        }
        let Some(key) = self.apply_result_route_key(pid) else {
            return false;
        };
        let Some(route) = self.io.apply_result_routes.remove(&key) else {
            return false;
        };
        match route {
            crate::io::ApplyResultRoute::Device {
                device_pid,
                token,
                pending: Some(pending),
                pending_next,
            } => {
                retire_selected_device_apply_value((class, reason, stacktrace, caught_reason));
                assert!(
                    self.io
                        .apply_result_routes
                        .insert(
                            key,
                            crate::io::ApplyResultRoute::Device {
                                device_pid,
                                token,
                                pending: Some(pending),
                                pending_next,
                            },
                        )
                        .is_none(),
                    "one retained device exception keeps its route key"
                );
            }
            crate::io::ApplyResultRoute::Device {
                device_pid,
                token,
                pending: None,
                pending_next: None,
            } => {
                retire_selected_device_apply_value((class, reason, stacktrace));
                let route = crate::io::ApplyResultRoute::Device {
                    device_pid,
                    token,
                    pending: Some(crate::io::SelectedDeviceApplyOutcome::raised(caught_reason)),
                    pending_next: None,
                };
                self.settle_or_retain_selected_device_apply_route(key, route);
            }
            crate::io::ApplyResultRoute::Native { mut pending } if pending.is_awaiting() => {
                retire_selected_device_apply_value((class, reason, stacktrace));
                pending.state = Some(crate::io::SelectedNativeApplyResultState::Encoding {
                    kind: crate::io::SelectedNativeApplyResultKind::CaughtExit,
                    session: SelectedOwnedEtfEncodeSession::new(caught_reason),
                });
                self.enqueue_selected_native_apply_result(key, pending, true);
            }
            crate::io::ApplyResultRoute::Native { pending } => {
                retire_selected_device_apply_value((class, reason, stacktrace, caught_reason));
                assert!(
                    self.io
                        .apply_result_routes
                        .insert(key, crate::io::ApplyResultRoute::Native { pending })
                        .is_none(),
                    "a duplicate native exception restores its linked encoding route"
                );
            }
            crate::io::ApplyResultRoute::EvalAlias { alias } => {
                drop(caught_reason);
                self.complete_selected_eval_alias(
                    alias,
                    dreamvm_process::SelectedEvalCompletion::Raise {
                        class,
                        reason,
                        stacktrace,
                    },
                );
            }
            crate::io::ApplyResultRoute::FiberEval { fiber } => {
                drop(caught_reason);
                self.deliver_selected_fiber_eval_raise(fiber, class, reason, stacktrace);
            }
            crate::io::ApplyResultRoute::FiberResolver(payload) => {
                drop((class, reason, stacktrace, caught_reason));
                self.fail_selected_fiber_resolver(*payload);
            }
            route => {
                drop((class, reason, stacktrace, caught_reason));
                self.fail_selected_apply_result_route(route);
            }
        }
        true
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn deliver_selected_fiber_eval_return(&mut self, fiber: DreamPid, result: OwnedTerm) {
        let now = dreamvm_timer::now_ms();
        let delivered = self.kernel.with_resident_mut(&fiber, |process| {
            let Some(FiberPark::EvalPending { deadline_ms, .. }) = process.fiber_park() else {
                return false;
            };
            let outcome = if now >= *deadline_ms {
                drop(result);
                FiberDeliver::EvalTimedOut
            } else {
                FiberDeliver::EvalReturn(result)
            };
            process.set_fiber_park(FiberPark::Deliver(outcome));
            true
        }) == Some(true);
        if delivered {
            self.kernel.clear_fiber_wake(&fiber);
            self.kernel
                .with_resident_ops(|residents| residents.publish_pending_trap(&fiber));
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn deliver_selected_fiber_eval_raise(
        &mut self,
        fiber: DreamPid,
        class: ExceptionClass,
        reason: OwnedTerm,
        stacktrace: OwnedTerm,
    ) {
        let now = dreamvm_timer::now_ms();
        let delivered = self.kernel.with_resident_mut(&fiber, |process| {
            let Some(FiberPark::EvalPending { deadline_ms, .. }) = process.fiber_park() else {
                return false;
            };
            let outcome = if now >= *deadline_ms {
                drop((reason, stacktrace));
                FiberDeliver::EvalTimedOut
            } else {
                FiberDeliver::EvalRaised {
                    class,
                    reason,
                    stacktrace,
                }
            };
            process.set_fiber_park(FiberPark::Deliver(outcome));
            true
        }) == Some(true);
        if delivered {
            self.kernel.clear_fiber_wake(&fiber);
            self.kernel
                .with_resident_ops(|residents| residents.publish_pending_trap(&fiber));
        }
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn deliver_fiber_eval_return(&mut self, fiber: DreamPid, result: Term) {
        let Some(deadline_ms) = self.fiber_eval_deadline(&fiber) else {
            return;
        };
        self.kernel.clear_fiber_wake(&fiber);
        self.kernel.with_resident_mut(&fiber, |process| {
            let outcome = if dreamvm_timer::now_ms() >= deadline_ms {
                FiberPark::Deliver(FiberDeliver::EvalTimedOut)
            } else {
                FiberPark::Deliver(FiberDeliver::EvalReturn(dreamvm_term::OffHeapTerm::detach(
                    &result,
                )))
            };
            process.set_fiber_park(outcome);
        });
        self.kernel
            .with_resident_ops(|residents| residents.publish_pending_trap(&fiber));
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn deliver_fiber_eval_raise(
        &mut self,
        fiber: DreamPid,
        class: ExceptionClass,
        reason: Term,
        stacktrace: Term,
    ) {
        let Some(deadline_ms) = self.fiber_eval_deadline(&fiber) else {
            return;
        };
        self.kernel.clear_fiber_wake(&fiber);
        self.kernel.with_resident_mut(&fiber, |process| {
            let outcome = if dreamvm_timer::now_ms() >= deadline_ms {
                FiberPark::Deliver(FiberDeliver::EvalTimedOut)
            } else {
                FiberPark::Deliver(FiberDeliver::EvalRaised {
                    class,
                    reason: dreamvm_term::OffHeapTerm::detach(&reason),
                    stacktrace: dreamvm_term::OffHeapTerm::detach(&stacktrace),
                })
            };
            process.set_fiber_park(outcome);
        });
        self.kernel
            .with_resident_ops(|residents| residents.publish_pending_trap(&fiber));
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn fiber_eval_deadline(&self, fiber: &DreamPid) -> Option<u64> {
        self.kernel
            .with_resident(fiber, |process| match process.fiber_park()? {
                FiberPark::EvalPending { deadline_ms, .. } => Some(*deadline_ms),
                _ => None,
            })?
    }

    /// Deliver an eval runner's outcome `{Ref, Outcome}` through its channel
    /// alias to the waiting off-VM caller. Taking the channel alias is
    /// the unregister, so a runner that finishes after cancellation (which
    /// already took the alias) drops silently, matching BEAM's reply-to-a-spent
    /// alias hygiene. Clears the `eval_runners` bookkeeping for a normally
    /// completing runner (a no-op after a cancel already removed it).
    ///
    /// The reply term is detached off-heap before it crosses the channel to the
    /// off-VM caller's thread (the boundary-detach discipline the alias
    /// resolution point itself follows).
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn deliver_eval_return(&mut self, alias: DreamRef, result: Term) {
        let outcome = Term::tuple(vec![self.intern_atom("return"), result]);
        self.deliver_eval_outcome(alias, outcome);
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn deliver_eval_raise(
        &mut self,
        alias: DreamRef,
        class: ExceptionClass,
        reason: Term,
        stacktrace: Term,
    ) {
        let outcome = Term::tuple(vec![
            self.intern_atom("raise"),
            self.intern_atom(class.as_str()),
            reason,
            stacktrace,
        ]);
        self.deliver_eval_outcome(alias, outcome);
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn deliver_eval_outcome(&mut self, alias: DreamRef, outcome: Term) {
        if let Some(alias_key) = self.local_ref_registry_key(&alias) {
            self.io.eval_runners.remove(&alias_key);
        }
        let alias_term = Term::reference(alias.clone());
        let reply = Term::tuple(vec![alias_term, outcome]);
        #[cfg(feature = "unsafe-arena")]
        let reply = reply.copy_into(&mut dreamvm_term::Arena::off_heap());
        if let Some(sender) = self.kernel.state_mut().take_channel_alias(&alias) {
            sender.send(reply);
        }
    }

    /// Build `{'$file_io_apply_result', token, result}` and deliver it into the
    /// device pid's mailbox; the `FileDeviceDriver` drains it next slot and
    /// resumes the suspended get_until loop.
    ///
    /// The message must be heap-independent: the device reads it on a LATER slot,
    /// after this slot's process arena may have collected (the same escape the
    /// message-send seam makes -- `Mailbox::push` stores the term verbatim, so
    /// the caller owns the off-heaping).
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn deliver_apply_result(&mut self, device_pid: DreamPid, token: u64, result: Term) {
        let msg = Term::tuple(vec![
            self.intern_atom("$file_io_apply_result"),
            Term::int(token as i64),
            result,
        ]);
        #[cfg(feature = "unsafe-arena")]
        let msg = msg.copy_into(&mut dreamvm_term::Arena::off_heap());
        // A dropped device (closed before the result arrived) is a benign no-op:
        // `send` returns false and the result is discarded.
        self.kernel
            .with_resident_ops(|residents| residents.send(&device_pid, msg));
    }

    /// Apply a [`HostOp::Send`] through the ordinary process-send route.
    ///
    /// Native effects act on behalf of the process named by `from`. Using
    /// `deliver_send` preserves its send tracing and sequence-trace token while
    /// routing local pids, registered names, and aliases to their fixed owner.
    /// Remote targets enter the same distribution queue as
    /// a BEAM `!` operation.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn apply_host_send(&mut self, from: DreamPid, dest: SendDest, msg: Term) {
        let target = match dest {
            SendDest::LocalPid(pid) | SendDest::RemotePid(pid) => Term::pid(pid),
            SendDest::LocalName(name) => Term::atom(name),
            SendDest::RemoteName { node, name } => {
                Term::tuple2(Term::atom(name), Term::atom(node_name_atom(&node)))
            }
            SendDest::AliasRef { alias_ref, .. } | SendDest::LocalAliasRef { alias_ref } => {
                Term::reference(alias_ref)
            }
        };
        let Some(from_key) = self.local_pid_key(&from) else {
            return;
        };
        self.emit_native_send_trace(&from, target.clone(), msg.clone());
        let _ = self
            .kernel
            .with_resident_ops(|residents| residents.deliver_send(&from_key, &target, &msg, true));
    }

    /// Apply an [`EvalHandle`](dreamvm_node_substrate::EvalHandle) send whose
    /// synthetic wire caller deliberately has no resident Store slot.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn apply_off_vm_send(&mut self, from: DreamPid, dest: SendDest, msg: OffHeapTerm) {
        if from
            .local_parts(self.kernel.state().identity_domain())
            .is_none()
        {
            return;
        }
        match dest {
            SendDest::LocalPid(target) => {
                self.kernel.deliver_off_vm_send(&target, msg.as_term());
            }
            SendDest::LocalName(name) => {
                let target = self
                    .kernel
                    .state()
                    .whereis_name(&AtomIndex::pack(name, 0, 0))
                    .and_then(|target| match target {
                        RegName::Pid(pid) => Some(pid),
                        RegName::Port(_) => None,
                    });
                if let Some(target) = target {
                    self.kernel.deliver_off_vm_send(&target, msg.as_term());
                }
            }
            SendDest::RemotePid(target) => {
                self.kernel
                    .state_mut()
                    .pending_dist_sends
                    .push(PendingDistSend::new(
                        DistSendTarget::Pid {
                            pid: target,
                            priority: false,
                        },
                        from,
                        msg,
                        None,
                    ));
            }
            SendDest::RemoteName { node, name } => {
                let name = self.kernel.state().intern_atom_for_dist(&name);
                let node = self
                    .kernel
                    .state()
                    .intern_atom_for_dist(&node_name_atom(&node));
                self.kernel
                    .state_mut()
                    .pending_dist_sends
                    .push(PendingDistSend::new(
                        DistSendTarget::RegName {
                            name,
                            node,
                            priority: false,
                        },
                        from,
                        msg,
                        None,
                    ));
            }
            SendDest::AliasRef { alias_ref } => {
                self.kernel
                    .state_mut()
                    .pending_dist_sends
                    .push(PendingDistSend::new(
                        DistSendTarget::AliasRef {
                            alias: alias_ref,
                            priority: false,
                        },
                        from,
                        msg,
                        None,
                    ));
            }
            SendDest::LocalAliasRef { alias_ref } => {
                self.kernel
                    .deliver_external_alias(&alias_ref, msg.into_term(), None, false);
            }
        }
    }

    fn apply_process_monitor(
        &mut self,
        watcher: &DreamPid,
        target: &DreamPid,
        ref_: DreamRef,
    ) -> Result<ProcessEffectOutcome, ProcessEffectError> {
        let Some(watcher_key) = self.local_pid_key(watcher) else {
            return Err(ProcessEffectError::ProcessGone);
        };
        if !self.is_local_ref(&ref_) {
            return Err(ProcessEffectError::ProcessGone);
        }
        if target
            .local_parts(self.kernel.state().identity_domain())
            .is_some()
        {
            let routed_monitor = CrossSchedSignal::Monitor {
                target: target.clone(),
                from: watcher.clone(),
                mref: ref_.clone(),
                registered_name: None,
            };
            let routed = self.kernel.try_route_cross_sched(routed_monitor);
            if routed {
                self.kernel.with_resident_mut(&watcher_key, |process| {
                    process
                        .rare_mut()
                        .monitors_out
                        .insert(ref_.clone(), OutgoingMonitorTarget::Pid(target.clone()));
                });
                return Ok(ProcessEffectOutcome::Done);
            }
            if self
                .kernel
                .with_resident_ops(|residents| residents.monitor(watcher, target, ref_.clone()))
                .is_none()
            {
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                self.kernel
                    .deliver_immediate_pid_down(&watcher_key, &ref_, target);
                #[cfg(feature = "term-heap-kernel-migration")]
                match self.kernel.publish_selected_immediate_monitor_down(
                    &watcher_key,
                    &ref_,
                    MonitorObject::Pid(target.clone()),
                    Atom::known("noproc"),
                ) {
                    crate::process_kernel::SelectedInboundMonitorExitPublication::Retry => {
                        return Err(ProcessEffectError::EncodingUnavailable);
                    }
                    crate::process_kernel::SelectedInboundMonitorExitPublication::Settled {
                        incident: None,
                        ..
                    } => {}
                    crate::process_kernel::SelectedInboundMonitorExitPublication::Settled {
                        incident: Some(incident),
                        ..
                    }
                    | crate::process_kernel::SelectedInboundMonitorExitPublication::Fatal {
                        incident: Some(incident),
                        ..
                    } => {
                        self.terminate_process_immediately_with_incident(
                            &watcher_key,
                            ExitReason::SystemLimit,
                            incident,
                        );
                    }
                    crate::process_kernel::SelectedInboundMonitorExitPublication::Fatal {
                        incident: None,
                        ..
                    } => {
                        self.terminate_process_immediately(&watcher_key, ExitReason::SystemLimit);
                    }
                }
            }
            return Ok(ProcessEffectOutcome::Done);
        }
        if !self.kernel.state().has_distribution_identity() {
            return Err(ProcessEffectError::RemoteUnsupported);
        }

        self.kernel.with_resident_mut(&watcher_key, |process| {
            process
                .rare_mut()
                .monitors_out
                .insert(ref_.clone(), OutgoingMonitorTarget::Pid(target.clone()));
        });
        NodeName::parse(target.node_atom().as_str())
            .map_err(|_| ProcessEffectError::RemoteUnsupported)?;
        self.kernel
            .state_mut()
            .pending_dist_monitors
            .push(PendingDistMonitor {
                watcher: watcher.clone(),
                target: DistMonitorTarget::Pid(target.clone()),
                ref_,
            });
        dreamvm_bif_erlang::lifecycle::enqueue_auto_connect(target.node_atom().as_str());
        Ok(ProcessEffectOutcome::Done)
    }

    /// Deliver a direct `exit/2` signal from one native process.
    ///
    /// A missing local target is a successful no-op. A sibling target uses the
    /// stable signal route, and a remote target is queued as
    /// `DOP_EXIT2` when this VM has distribution identity. This is the same
    /// distinction OTP makes in `send_exit_signal_bif`: target liveness is not
    /// an acknowledgement, but a runtime with no distribution carrier cannot
    /// accept a remote effect from the Rust API.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn apply_process_exit(
        &mut self,
        from: &DreamPid,
        to: &DreamPid,
        reason: dreamvm_term::OffHeapTerm,
        require_live_source: bool,
    ) -> Result<ProcessEffectOutcome, ProcessEffectError> {
        if self.local_pid_key(from).is_none() {
            return Err(ProcessEffectError::ProcessGone);
        }
        if require_live_source && !self.kernel.resident_is_alive(from) {
            return Err(ProcessEffectError::ProcessGone);
        }

        if to
            .local_parts(self.kernel.state().identity_domain())
            .is_none()
        {
            if !self.kernel.state().has_distribution_identity() {
                return Err(ProcessEffectError::RemoteUnsupported);
            }
            let target_node = NodeName::parse(to.node_atom().as_str())
                .map_err(|_| ProcessEffectError::RemoteUnsupported)?;
            self.kernel
                .state_mut()
                .pending_dist_exits
                .push(PendingDistExit {
                    target_node,
                    from: from.clone(),
                    to: DistExitTarget::Pid(to.clone()),
                    reason,
                    priority: false,
                });
            return Ok(ProcessEffectOutcome::Done);
        }

        let normal_kills = from == to;
        let reason_term = reason.into_term();

        if !normal_kills
            && self.kernel.try_route_cross_sched(CrossSchedSignal::Exit {
                target: to.clone(),
                from: from.clone(),
                reason: dreamvm_term::OffHeapTerm::detach(&reason_term),
                link_exit: false,
                priority: false,
            })
        {
            return Ok(ProcessEffectOutcome::Done);
        }

        if self.kernel.state().inbox_directory_installed() {
            self.kernel
                .with_resident_ops(|residents| residents.ingest(to));
        }
        if self.kernel.resident_is_alive(to)
            && self
                .kernel
                .with_resident_mut(to, |process| {
                    process.push_signal(Signal::Exit {
                        from: from.clone(),
                        reason: term_to_exit_reason_sched(reason_term),
                        link_exit: false,
                        normal_kills,
                        trace_token: None,
                        priority: false,
                    });
                })
                .is_some()
        {
            self.kernel.queue_wakeup(to.clone());
        }
        Ok(ProcessEffectOutcome::Done)
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn apply_process_demonitor(&mut self, watcher: &DreamPid, ref_: DreamRef) -> bool {
        let Some(watcher_key) = self.local_pid_key(watcher) else {
            return false;
        };
        if !self.is_local_ref(&ref_) {
            return false;
        }
        let target = self
            .kernel
            .with_resident(&watcher_key, |process| {
                process
                    .rare_opt()
                    .and_then(|rare| rare.monitors_out.get(&ref_).cloned())
            })
            .flatten();
        let Some(target) = target else {
            return false;
        };

        match &target {
            OutgoingMonitorTarget::Pid(pid)
                if pid
                    .local_parts(self.kernel.state().identity_domain())
                    .is_none() =>
            {
                if NodeName::parse(pid.node_atom().as_str()).is_ok() {
                    self.kernel
                        .state_mut()
                        .pending_dist_demonitors
                        .push(PendingDistDemonitor {
                            watcher: watcher.clone(),
                            target: DistMonitorTarget::Pid(pid.clone()),
                            ref_: ref_.clone(),
                        });
                }
            }
            OutgoingMonitorTarget::Name {
                name,
                node,
                resolved_local_pid: None,
            } => {
                self.kernel
                    .state_mut()
                    .pending_dist_demonitors
                    .push(PendingDistDemonitor {
                        watcher: watcher.clone(),
                        target: DistMonitorTarget::Name {
                            node: {
                                #[cfg(feature = "term-heap-kernel-migration")]
                                {
                                    node.as_atom().clone()
                                }
                                #[cfg(not(feature = "term-heap-kernel-migration"))]
                                {
                                    node.atom().clone()
                                }
                            },
                            name: name.atom().clone(),
                        },
                        ref_: ref_.clone(),
                    });
            }
            _ => {
                if let Some(pid) = target.process_pid()
                    && !self.kernel.home_is_local(pid)
                {
                    self.kernel
                        .try_route_cross_sched(CrossSchedSignal::Demonitor {
                            target: pid.clone(),
                            mref: ref_.clone(),
                        });
                }
            }
        }
        self.kernel.with_resident_ops(|residents| {
            residents.demonitor_target(&watcher_key, &target, &MonitorRef(ref_), false)
        })
    }

    fn apply_process_link(
        &mut self,
        from: &DreamPid,
        to: &DreamPid,
    ) -> Result<ProcessEffectOutcome, ProcessEffectError> {
        let Some(from_key) = self.local_pid_key(from) else {
            return Err(ProcessEffectError::ProcessGone);
        };
        if !self.kernel.resident_is_alive(from) {
            return Err(ProcessEffectError::ProcessGone);
        }
        if to
            .local_parts(self.kernel.state().identity_domain())
            .is_some()
        {
            let routed_link = CrossSchedSignal::Link {
                target: to.clone(),
                from: from.clone(),
            };
            if self.kernel.try_route_cross_sched(routed_link) {
                self.kernel.with_resident_mut(&from_key, |process| {
                    let rare = process.rare_mut();
                    rare.links.insert(to.clone());
                    rare.links_unlinking.remove(to);
                });
                return Ok(ProcessEffectOutcome::Done);
            }
            return if self
                .kernel
                .with_resident_ops(|residents| residents.link(&from_key, to))
            {
                Ok(ProcessEffectOutcome::Done)
            } else {
                Err(ProcessEffectError::NoProcess)
            };
        }
        if !self.kernel.state().has_distribution_identity() {
            return Err(ProcessEffectError::RemoteUnsupported);
        }

        self.kernel.with_resident_mut(&from_key, |process| {
            let rare = process.rare_mut();
            rare.links.insert(to.clone());
            rare.links_unlinking.remove(to);
        });
        self.kernel
            .state_mut()
            .pending_dist_links
            .push(PendingDistLink {
                target_node: NodeName::parse(to.node_atom().as_str())
                    .map_err(|_| ProcessEffectError::RemoteUnsupported)?,
                local: from.clone(),
                remote: to.clone(),
            });
        Ok(ProcessEffectOutcome::Done)
    }

    /// Validate an async link without publishing either half.
    fn validate_process_link(
        &self,
        from: &DreamPid,
        to: &DreamPid,
    ) -> Result<ProcessEffectOutcome, ProcessEffectError> {
        let Some(from_key) = self.local_pid_key(from) else {
            return Err(ProcessEffectError::ProcessGone);
        };
        if !self.kernel.resident_is_alive(from) {
            return Err(ProcessEffectError::ProcessGone);
        }
        if to
            .local_parts(self.kernel.state().identity_domain())
            .is_some()
        {
            return if self.kernel.resident_is_alive_observed(to) {
                let commit = from != to
                    && self
                        .kernel
                        .with_resident(&from_key, |process| {
                            process
                                .rare_opt()
                                .is_none_or(|rare| !rare.links.contains(to))
                        })
                        .unwrap_or(true);
                Ok(ProcessEffectOutcome::LinkPrepared { commit })
            } else {
                Err(ProcessEffectError::NoProcess)
            };
        }
        if self.kernel.state().has_distribution_identity() {
            let commit = self
                .kernel
                .with_resident(&from_key, |process| {
                    process
                        .rare_opt()
                        .is_none_or(|rare| !rare.links.contains(to))
                })
                .unwrap_or(true);
            Ok(ProcessEffectOutcome::LinkPrepared { commit })
        } else {
            Err(ProcessEffectError::RemoteUnsupported)
        }
    }

    /// Publish a validated link without another fallible acknowledgement.
    fn commit_process_link(&mut self, from: &DreamPid, to: &DreamPid) {
        if to
            .local_parts(self.kernel.state().identity_domain())
            .is_some()
            && !self
                .kernel
                .with_resident_ops(|residents| residents.is_alive_observed(to))
        {
            self.publish_link_noproc(from, to);
            return;
        }
        match self.apply_process_link(from, to) {
            Ok(ProcessEffectOutcome::Done) => {}
            Err(ProcessEffectError::NoProcess) => {
                // The target exited after validation. OTP has already created
                // the source half at this point and reports the race as a linked
                // noproc exit, not a second synchronous error.
                self.publish_link_noproc(from, to);
            }
            Err(ProcessEffectError::ProcessGone | ProcessEffectError::RemoteUnsupported) => {}
            Ok(other) => unreachable!("link commit returned {other:?}"),
            Err(other) => unreachable!("link commit returned {other:?}"),
        }
    }

    fn publish_link_noproc(&mut self, from: &DreamPid, to: &DreamPid) {
        let Some(from_key) = self.local_pid_key(from) else {
            return;
        };
        #[cfg(feature = "term-heap-kernel-migration")]
        {
            let reason = OwnedTerm::portable_atom(Atom::known("noproc"));
            match self
                .kernel
                .publish_selected_cross_sched_exit(&from_key, to, reason, true, false)
            {
                crate::process_kernel::SelectedInboundExitPublication::Settled {
                    incident: None,
                    ..
                } => {
                    self.kernel.with_resident_mut(&from_key, |process| {
                        process.rare_mut().links.insert(to.clone());
                    });
                }
                crate::process_kernel::SelectedInboundExitPublication::Settled {
                    incident: Some(incident),
                    ..
                }
                | crate::process_kernel::SelectedInboundExitPublication::Fatal {
                    incident: Some(incident),
                    ..
                } => self.terminate_process_immediately_with_incident(
                    &from_key,
                    ExitReason::SystemLimit,
                    incident,
                ),
                crate::process_kernel::SelectedInboundExitPublication::Retry
                | crate::process_kernel::SelectedInboundExitPublication::Fatal {
                    incident: None,
                    ..
                } => self.terminate_process_immediately(&from_key, ExitReason::SystemLimit),
            }
            return;
        }
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        if self.kernel.with_resident_mut(&from_key, |process| {
            process.rare_mut().links.insert(to.clone());
            process.push_signal(Signal::Exit {
                from: to.clone(),
                reason: ExitReason::Abnormal(Term::atom(Atom::known("noproc"))),
                link_exit: true,
                normal_kills: false,
                trace_token: None,
                priority: false,
            });
            process.wake_eligible() || process.status == ProcessStatus::TrapWaiting
        }) == Some(true)
        {
            self.kernel.queue_wakeup(from.clone());
        }
    }

    fn apply_process_unlink(
        &mut self,
        from: &DreamPid,
        to: &DreamPid,
    ) -> Result<ProcessEffectOutcome, ProcessEffectError> {
        let Some(from_key) = self.local_pid_key(from) else {
            return Err(ProcessEffectError::ProcessGone);
        };
        if !self.kernel.resident_is_alive(from) {
            return Err(ProcessEffectError::ProcessGone);
        }
        if to
            .local_parts(self.kernel.state().identity_domain())
            .is_some()
        {
            let (linked, unlinking) = self
                .kernel
                .with_resident(&from_key, |process| {
                    process.rare_opt().map_or((false, false), |rare| {
                        (
                            rare.links.contains(to),
                            rare.links_unlinking.contains_key(to),
                        )
                    })
                })
                .unwrap_or((false, false));
            if linked && !unlinking && !self.kernel.home_is_local(to) {
                let id = self
                    .kernel
                    .with_resident(&from_key, dreamvm_process::Process::next_unlink_id)
                    .expect("a linked resident retains its unlink counter");
                if self.kernel.try_route_cross_sched(CrossSchedSignal::Unlink {
                    target: to.clone(),
                    from: from.clone(),
                    id,
                }) {
                    self.kernel.with_resident_mut(&from_key, |process| {
                        process.rare_mut().links_unlinking.insert(to.clone(), id);
                    });
                    return Ok(ProcessEffectOutcome::Done);
                }
            }
            let _ = self
                .kernel
                .with_resident_ops(|residents| residents.unlink(from, to));
            return Ok(ProcessEffectOutcome::Done);
        }
        if !self.kernel.state().has_distribution_identity() {
            return Err(ProcessEffectError::RemoteUnsupported);
        }

        let Some(link_state) = self.kernel.with_resident(&from_key, |process| {
            process.rare_opt().map(|rare| {
                (
                    rare.links.contains(to),
                    rare.links_unlinking.contains_key(to),
                )
            })
        }) else {
            return Err(ProcessEffectError::ProcessGone);
        };
        let Some((linked, unlinking)) = link_state else {
            return Ok(ProcessEffectOutcome::Done);
        };
        if !linked || unlinking {
            return Ok(ProcessEffectOutcome::Done);
        }
        let id = self
            .kernel
            .with_resident(&from_key, dreamvm_process::Process::next_unlink_id)
            .expect("a linked resident retains its unlink counter");
        self.kernel.with_resident_mut(&from_key, |process| {
            process.rare_mut().links_unlinking.insert(to.clone(), id);
        });
        self.kernel
            .state_mut()
            .pending_dist_unlinks
            .push(PendingDistUnlink {
                target_node: NodeName::parse(to.node_atom().as_str())
                    .map_err(|_| ProcessEffectError::RemoteUnsupported)?,
                id,
                local: from.clone(),
                remote: to.clone(),
            });
        Ok(ProcessEffectOutcome::Done)
    }

    /// Validate a deferred monitor without making it observable.
    fn validate_host_monitor(
        &self,
        from: &DreamPid,
        target: &HostMonitorTarget,
    ) -> Result<ProcessEffectOutcome, ProcessEffectError> {
        if self.local_pid_key(from).is_none() {
            return Err(ProcessEffectError::ProcessGone);
        }
        if !self.kernel.resident_is_alive(from) {
            return Err(ProcessEffectError::ProcessGone);
        }
        match target {
            HostMonitorTarget::Pid(pid)
                if pid
                    .local_parts(self.kernel.state().identity_domain())
                    .is_none()
                    && !self.kernel.state().has_distribution_identity() =>
            {
                Err(ProcessEffectError::RemoteUnsupported)
            }
            HostMonitorTarget::Pid(_) | HostMonitorTarget::Name(_) => {
                Ok(ProcessEffectOutcome::Done)
            }
        }
    }

    /// Apply a [`HostOp::Monitor`] (local primitive or remote dist queue).
    fn apply_host_monitor(
        &mut self,
        from: DreamPid,
        target: HostMonitorTarget,
        ref_: DreamRef,
        ack: Option<ProcessEffectAck>,
    ) {
        let Some(from_key) = self.local_pid_key(&from) else {
            if let Some(ack) = ack {
                ack.complete(Err(ProcessEffectError::ProcessGone));
            }
            return;
        };
        if ref_
            .local_parts(self.kernel.state().identity_domain())
            .is_none()
        {
            if let Some(ack) = ack {
                ack.complete(Err(ProcessEffectError::ProcessGone));
            }
            return;
        }
        if !self.kernel.resident_is_alive(&from) {
            if let Some(ack) = ack {
                ack.complete(Err(ProcessEffectError::ProcessGone));
            }
            return;
        }
        match target {
            HostMonitorTarget::Pid(target_pid) => {
                let outcome = self.apply_process_monitor(&from, &target_pid, ref_.clone());
                match (ack, outcome) {
                    (Some(ack), outcome) => ack.complete(outcome),
                    (None, Err(ProcessEffectError::RemoteUnsupported)) => {
                        // `DreamSubstrateTx::monitor` is intentionally
                        // push-only: it has already returned the reference and
                        // has no acknowledgement channel on which to surface
                        // this scheduler-side refusal. Match monitor/2 by
                        // resolving that reference with an immediate DOWN.
                        #[cfg(not(feature = "term-heap-kernel-migration"))]
                        self.kernel.deliver_immediate_pid_down_reason(
                            &from_key,
                            &ref_,
                            &target_pid,
                            "noconnection",
                        );
                        #[cfg(feature = "term-heap-kernel-migration")]
                        match self.kernel.publish_selected_immediate_monitor_down(
                            &from_key,
                            &ref_,
                            MonitorObject::Pid(target_pid),
                            Atom::known("noconnection"),
                        ) {
                            crate::process_kernel::SelectedInboundMonitorExitPublication::Settled {
                                incident: None,
                                ..
                            } => {}
                            crate::process_kernel::SelectedInboundMonitorExitPublication::Settled {
                                incident: Some(incident),
                                ..
                            }
                            | crate::process_kernel::SelectedInboundMonitorExitPublication::Fatal {
                                incident: Some(incident),
                                ..
                            } => self.terminate_process_immediately_with_incident(
                                &from_key,
                                ExitReason::SystemLimit,
                                incident,
                            ),
                            crate::process_kernel::SelectedInboundMonitorExitPublication::Retry
                            | crate::process_kernel::SelectedInboundMonitorExitPublication::Fatal {
                                incident: None,
                                ..
                            } => self.terminate_process_immediately(
                                &from_key,
                                ExitReason::SystemLimit,
                            ),
                        }
                    }
                    #[cfg(feature = "term-heap-kernel-migration")]
                    (None, Err(ProcessEffectError::EncodingUnavailable)) => {
                        self.terminate_process_immediately(&from_key, ExitReason::SystemLimit)
                    }
                    (None, _) => {}
                }
            }
            HostMonitorTarget::Name(name) => {
                // Local registered name (the seam's MonitorTarget::Name is
                // always local; remote named monitoring is a distribution op,
                // not a substrate op). The DOWN object
                // for a name-target monitor is `{Name, node()}`, not the
                // resolved pid, and an unregistered name fires a synchronous
                // `DOWN(noproc)` (OTP `erts_monitor` resolves the name at
                // monitor-creation time and delivers the noproc DOWN on a miss).
                let name_idx = AtomIndex::pack(name, 0, 0);
                let outcome = if !self.kernel.monitor_by_name(&from, &name_idx, ref_.clone()) {
                    // Unregistered (or raced-to-exit) name: deliver the
                    // synchronous noproc DOWN carrying the `{Name, node()}`
                    // object + wake the watcher.
                    #[cfg(not(feature = "term-heap-kernel-migration"))]
                    {
                        self.kernel.with_resident_ops(|residents| {
                            residents
                                .deliver_immediate_named_down(&from_key, &ref_, &name_idx, "noproc")
                        });
                        Ok(ProcessEffectOutcome::Done)
                    }
                    #[cfg(feature = "term-heap-kernel-migration")]
                    {
                        let node = AtomIndex::pack(self.kernel.state().local_node(), 0, 0);
                        match self.kernel.publish_selected_immediate_monitor_down(
                            &from_key,
                            &ref_,
                            MonitorObject::Name {
                                name: name_idx,
                                node,
                            },
                            Atom::known("noproc"),
                        ) {
                            crate::process_kernel::SelectedInboundMonitorExitPublication::Retry => {
                                Err(ProcessEffectError::EncodingUnavailable)
                            }
                            crate::process_kernel::SelectedInboundMonitorExitPublication::Settled {
                                incident: None,
                                ..
                            } => Ok(ProcessEffectOutcome::Done),
                            crate::process_kernel::SelectedInboundMonitorExitPublication::Settled {
                                incident: Some(incident),
                                ..
                            }
                            | crate::process_kernel::SelectedInboundMonitorExitPublication::Fatal {
                                incident: Some(incident),
                                ..
                            } => {
                                self.terminate_process_immediately_with_incident(
                                    &from_key,
                                    ExitReason::SystemLimit,
                                    incident,
                                );
                                Ok(ProcessEffectOutcome::Done)
                            }
                            crate::process_kernel::SelectedInboundMonitorExitPublication::Fatal {
                                incident: None,
                                ..
                            } => {
                                self.terminate_process_immediately(
                                    &from_key,
                                    ExitReason::SystemLimit,
                                );
                                Ok(ProcessEffectOutcome::Done)
                            }
                        }
                    }
                } else {
                    Ok(ProcessEffectOutcome::Done)
                };
                match (ack, outcome) {
                    (Some(ack), outcome) => ack.complete(outcome),
                    #[cfg(feature = "term-heap-kernel-migration")]
                    (None, Err(ProcessEffectError::EncodingUnavailable)) => {
                        self.terminate_process_immediately(&from_key, ExitReason::SystemLimit)
                    }
                    (None, _) => {}
                }
            }
        }
    }

    /// Apply a [`HostOp::Demonitor`].
    ///
    /// The host holds only the monitor `ref_` (the trait is `demonitor(from,
    /// ref)`); the local resident demonitor primitive needs the target
    /// pid. Resolve the target from the observer's `monitors_out[ref]`. If the
    /// observer no longer holds the ref (already demonitored / observer gone),
    /// it is a no-op locally. A remote target routes onto the dist-demonitor
    /// queue before the observer-side record is removed.
    fn apply_host_demonitor(
        &mut self,
        from: DreamPid,
        ref_: DreamRef,
        ack: Option<ProcessEffectAck>,
    ) {
        if self.local_pid_key(&from).is_none() {
            if let Some(ack) = ack {
                ack.complete(Err(ProcessEffectError::ProcessGone));
            }
            return;
        }
        if !self.kernel.resident_is_alive(&from) {
            if let Some(ack) = ack {
                ack.complete(Err(ProcessEffectError::ProcessGone));
            }
            return;
        }
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let active = self.apply_process_demonitor(&from, ref_);
        #[cfg(feature = "term-heap-kernel-migration")]
        let active = match self.kernel.commit_selected_host_demonitor(&from, &ref_) {
            Ok(active) => active,
            Err(()) => {
                if let Some(ack) = ack {
                    ack.complete(Err(ProcessEffectError::EncodingUnavailable));
                } else {
                    self.terminate_process_immediately(&from, ExitReason::SystemLimit);
                }
                return;
            }
        };
        if let Some(ack) = ack {
            ack.complete(Ok(ProcessEffectOutcome::Demonitored(active)));
        }
    }

    /// Apply a batch of [`DistEvent`]s to local ProcessState and residents.
    ///
    /// The distribution coordinator collects events without mutable access to
    /// scheduler-owned process state. `drain_dist_inbox` calls this method at the
    /// scheduler boundary where those process mutations are legal. Replies that
    /// require wire I/O are queued for the distribution owner to send.
    ///
    /// # Asynchronous demonitoring
    ///
    /// OTP also has an async window between a peer sending `DEMONITOR_P` and
    /// the target draining the signal (demonitor is async at the target's
    /// signal drain in OTP). DREAM matches that: a spurious DOWN arriving in
    /// this window is silently ignored by the local monitor-resolve logic
    /// (unknown ref is dropped). Confirmed BEAM-compat.
    ///
    /// # Panics
    ///
    /// Panics on [`DistEvent::MonitorPName`] if re-parsing `name` (a
    /// `String`) back into an `erly_symbols::Atom` fails. `name` originates
    /// as `MonitorTarget::Name(Atom)` (an already-validated atom: at or
    /// under the 255-character cap, valid UTF-8) and is only ever
    /// stringified with `Atom::as_str().to_owned()` before reaching this
    /// event, so re-parsing those same bytes can never trip either of
    /// `Atom::from_utf8`'s failure modes (`TooLong`, `InvalidUtf8`) -- this
    /// is a round-trip identity, not an independent validation.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[cfg_attr(feature = "unsafe-arena", allow(unsafe_code))]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn apply_dist_events(&mut self, events: Vec<DistEvent>) {
        use dreamvm_process::signal_queue::Signal;

        for event in events {
            // Re-resolve the distribution coordinator's initial shard choice at
            // the owning-scheduler boundary and forward the complete event,
            // including trace tokens and detached payloads, before materializing
            // any process-local terms.
            if self.forward_dist_event_to_current_owner(&event) {
                continue;
            }
            match event {
                DistEvent::Send {
                    to,
                    msg,
                    trace_token,
                } => {
                    // Inbound dist `DOP_SEND` (op 2) / `DOP_SEND_TT` (op 12) is a
                    // USER message: a tokenless send carries `NIL` on the wire and
                    // RESETS the receiver's active seq_trace token, a `_TT` send
                    // INSTALLS the carried 5-tuple (`dist.c:2493` + `remove_message`).
                    // `deliver_external_user` classifies by `trace_token`'s presence
                    // (`None` -> RESET, `Some` -> INSTALL) -- never PRESERVE (the
                    // #96a inbound-dist reset residual).
                    if self.local_pid_key(&to).is_some() {
                        self.kernel.deliver_external_user(
                            &to,
                            msg.into_term(),
                            trace_token.map(dreamvm_term::OffHeapTerm::into_term),
                        );
                    }
                }

                DistEvent::RegSend {
                    to_name,
                    msg,
                    trace_token,
                } => {
                    // Resolve name via the scheduler's own atom table. `by_name`
                    // is a pure lookup (no intern side effect).
                    let Some(name_idx) = self.env.atom_table.by_name(&to_name) else {
                        continue;
                    };
                    let Some(dreamvm_process::RegName::Pid(target)) =
                        self.kernel.services.whereis_name(&name_idx)
                    else {
                        continue;
                    };
                    // Inbound dist `DOP_REG_SEND` (op 6) / `DOP_REG_SEND_TT` (op 16)
                    // is a USER message: `deliver_external_user` INSTALLS the carried
                    // `_TT` token and RESETS on the tokenless (`NIL`) plain send --
                    // the receiver never PRESERVES for a user message (#96a).
                    self.kernel.deliver_external_user(
                        &target,
                        msg.into_term(),
                        trace_token.map(dreamvm_term::OffHeapTerm::into_term),
                    );
                }

                DistEvent::Exit {
                    to,
                    from,
                    reason: reason_term,
                    link_exit,
                    trace_token,
                } => {
                    let exit_reason = term_to_exit_reason_sched(reason_term.into_term());
                    // Decode the raw trace token Term (from DOP_EXIT_TT / DOP_EXIT2_TT)
                    // to SeqTraceToken. The sched layer imports SeqTraceToken from
                    // dreamvm-process.
                    let decoded_token = trace_token
                        .as_ref()
                        .and_then(|term| SeqTraceToken::try_from_dist_term(term.as_term()));
                    // `Signal::Exit.from` is `dreamvm_term::Pid` -- `from` already is.
                    let signal = Signal::Exit {
                        from,
                        reason: exit_reason,
                        link_exit,
                        normal_kills: false,
                        trace_token: decoded_token,
                        // Plain dist EXIT/EXIT2 is never priority; link-exit
                        // priority is re-derived at the receiver.
                        priority: false,
                    };
                    let Some(key) = self.local_pid_key(&to) else {
                        continue;
                    };
                    if self
                        .kernel
                        .with_resident_mut(&key, |proc| proc.push_signal(signal))
                        .is_some()
                    {
                        self.kernel.queue_wakeup(to);
                    }
                }

                DistEvent::Link { to, from } => {
                    let routed_link = CrossSchedSignal::Link {
                        target: to.clone(),
                        from: from.clone(),
                    };
                    let routed = to
                        .local_parts(self.kernel.state().identity_domain())
                        .is_some()
                        && self.kernel.try_route_cross_sched(routed_link);
                    if routed {
                        continue;
                    }
                    let delivered = self.local_pid_key(&to).and_then(|key| {
                        self.kernel.with_resident_mut(&key, |proc| {
                            proc.push_signal(Signal::Link { from: from.clone() });
                        })
                    });
                    if delivered.is_some() {
                        self.kernel.queue_wakeup(to.clone());
                    } else {
                        // OTP `dist.c`'s DOP_LINK arm replies with `noproc` when
                        // the local target is already gone (including an old
                        // incarnation retained as External) and retires the
                        // exact connection-owned link entry. Never project a
                        // stale pid to a resident-process key.
                        self.kernel
                            .state_mut()
                            .pending_dist_relationship_noprocs
                            .push(PendingDistRelationshipNoproc::Link {
                                local: to,
                                remote: from,
                            });
                    }
                }

                DistEvent::MonitorP {
                    peer_node,
                    to,
                    ref_,
                    by,
                } => {
                    let routed_monitor = CrossSchedSignal::Monitor {
                        target: to.clone(),
                        from: by.clone(),
                        mref: ref_.clone(),
                        registered_name: None,
                    };
                    let routed = to
                        .local_parts(self.kernel.state().identity_domain())
                        .is_some()
                        && self.kernel.try_route_cross_sched(routed_monitor);
                    if routed {
                        continue;
                    }
                    // Live target: deliver Signal::Monitor. The by-pid is
                    // cloned rather than moved because the noproc arm below
                    // still names the watcher.
                    let delivered = self.local_pid_key(&to).and_then(|key| {
                        self.kernel.with_resident_mut(&key, |proc| {
                            proc.push_signal(Signal::Monitor {
                                ref_id: ref_.clone(),
                                by: by.clone(),
                                registered_name: None,
                            });
                        })
                    });
                    if delivered.is_some() {
                        self.kernel.queue_wakeup(to);
                    } else {
                        // Noproc: target is absent.  OTP replies immediately with
                        // `DOP_MONITOR_P_EXIT reason=noproc` (`dist.c:2379-2412`)
                        // so the remote `monitor/2` resolves instead of hanging.
                        // Park the reply; the daemon drains it via
                        // `take_pending_dist_replies` and routes it through
                        // `DreamNode::send_monitor_p_exit_noproc`.
                        self.io.pending_dist_replies.push(NoprocReply {
                            peer_node,
                            watcher: by,
                            watched: DistMonitorTarget::Pid(to),
                            ref_,
                        });
                    }
                }

                DistEvent::DemonitorP { to, ref_ } => {
                    let routed_demonitor = CrossSchedSignal::Demonitor {
                        target: to.clone(),
                        mref: ref_.clone(),
                    };
                    let routed = to
                        .local_parts(self.kernel.state().identity_domain())
                        .is_some()
                        && self.kernel.try_route_cross_sched(routed_demonitor);
                    if routed {
                        continue;
                    }
                    // Keep monitor and demonitor in the target's signal
                    // order. The monitor may still be queued even though its
                    // wire event was drained first; mutating `monitors_in`
                    // here would let that older signal recreate the
                    // relationship after cancellation.
                    let delivered = self.local_pid_key(&to).and_then(|key| {
                        self.kernel.with_resident_mut(&key, |proc| {
                            proc.push_signal(Signal::Demonitor { ref_id: ref_ });
                        })
                    });
                    if delivered.is_some() {
                        self.kernel.queue_wakeup(to);
                    }
                }

                // OTP's inbound registered-name monitor is keyed by ref and
                // remains attached to the process selected at monitor time.
                DistEvent::DemonitorPName {
                    peer_node,
                    name: _,
                    ref_,
                } => {
                    let Some(target) = self
                        .kernel
                        .state_mut()
                        .cancel_inbound_dist_name_monitor(&peer_node, &ref_)
                    else {
                        continue;
                    };
                    self.route_inbound_dist_name_demonitor(target, ref_);
                }

                DistEvent::MonitorPExit {
                    recipient,
                    ref_,
                    from,
                    reason,
                } => {
                    // The distribution collector already maps a peer-echoed
                    // wire ref back to the connection table's canonical key.
                    // Keep that key verbatim: a statically named node mints
                    // monitor refs under its public node atom, while a dynamic
                    // node keeps `nonode@nohost` internally. Re-localizing here
                    // collapsed both forms to the process state's bootstrap
                    // atom and made static-node DOWN signals miss monitors_out.
                    let reason = reason.into_term();
                    let DistMonitorRecipient::Process(to) = recipient else {
                        self.kernel
                            .state_mut()
                            .complete_channel_alias_server_down(&ref_, reason);
                        continue;
                    };
                    let Some(key) = self.local_pid_key(&to) else {
                        continue;
                    };
                    let delivered = self.kernel.with_resident_mut(&key, |proc| {
                        let object = match from {
                            DistMonitorObject::Pid(pid) => MonitorObject::Pid(pid),
                            DistMonitorObject::Name(_) => {
                                let (name, node) = proc
                                    .rare_opt()
                                    .and_then(|rare| rare.monitors_out.get(&ref_))
                                    .and_then(OutgoingMonitorTarget::name_object)
                                    .map(|(name, node)| (name.clone(), node.clone()))?;
                                MonitorObject::Name { name, node }
                            }
                        };
                        proc.push_signal(Signal::Down {
                            ref_id: ref_,
                            object,
                            reason,
                        });
                        Some(())
                    });
                    if delivered == Some(Some(())) {
                        self.kernel.queue_wakeup(to);
                    }
                }

                DistEvent::Unlink { to, from, id } => {
                    // `Signal::Unlink.from` is `dreamvm_term::Pid`.
                    // Pass the distribution id through so drain_signals can ack.
                    let signal = Signal::Unlink {
                        from: from.clone(),
                        id,
                    };
                    let Some(key) = self.local_pid_key(&to) else {
                        continue;
                    };
                    if self
                        .kernel
                        .with_resident_mut(&key, |proc| proc.push_signal(signal))
                        .is_some()
                    {
                        self.kernel.queue_wakeup(to);
                        if id != 0 {
                            // The distribution owner is responsible for the
                            // corresponding UNLINK_ID_ACK wire reply.
                        }
                    }
                }

                // UnlinkAck -- DOP_UNLINK_ID_ACK: the peer acked a local-initiated
                // unlink. Push Signal::UnlinkAck; drain_signals removes `from` from
                // `to`'s links iff `links_unlinking[from] == id` (replay-safe).
                //
                // OTP: `dist.c case DOP_UNLINK_ID_ACK`; initiator removal at
                // `erl_proc_sig_queue.c:6752`.
                DistEvent::UnlinkAck { to, from, id } => {
                    let signal = Signal::UnlinkAck { from, id };
                    let Some(key) = self.local_pid_key(&to) else {
                        continue;
                    };
                    if self
                        .kernel
                        .with_resident_mut(&key, |proc| proc.push_signal(signal))
                        .is_some()
                    {
                        self.kernel.queue_wakeup(to);
                    }
                    // Initiator gone: silent drop.
                }

                // SetGroupLeader -- DOP_GROUP_LEADER: update a process's group
                // leader. Queue Signal::SetGroupLeader; drain_signals applies.
                //
                // OTP: `dist.c:2871-2882`; applied by `handle_group_leader`
                // via `erts_set_group_leader` (`erl_proc_sig_queue.c:5305`).
                DistEvent::SetGroupLeader { to, leader } => {
                    let signal = Signal::SetGroupLeader { new_leader: leader };
                    let Some(key) = self.local_pid_key(&to) else {
                        continue;
                    };
                    if self
                        .kernel
                        .with_resident_mut(&key, |proc| proc.push_signal(signal))
                        .is_some()
                    {
                        self.kernel.queue_wakeup(to);
                    }
                    // Dead pid: silent drop per OTP.
                }

                // MonitorPName -- DOP_MONITOR_P targeting a registered name.
                // Resolve the name; deliver Signal::Monitor or queue noproc.
                //
                // OTP: dist.c:2375-2412 (`is_atom(watched)` branch).
                DistEvent::MonitorPName {
                    peer_node,
                    name,
                    ref_,
                    by,
                } => {
                    // For a name-target monitor the wire noproc reply must name
                    // the *watched name* in the `Watched` slot (OTP `dist.c:2407`
                    // -- `watched` is the atom from the `is_atom(watched)` branch
                    // at 2367-2371), so the remote watcher delivers the
                    // immediate DOWN as `{Name, Node}`. Keep that alternative
                    // typed instead of fabricating a pid-shaped sentinel.
                    let watched = DistMonitorTarget::Name {
                        node: self.kernel.state().local_node(),
                        name: erly_symbols::Atom::from_utf8(name.as_bytes())
                            .expect("distribution names are valid atoms"),
                    };
                    let noproc_reply = || crate::NoprocReply {
                        peer_node: peer_node.clone(),
                        watcher: by.clone(),
                        watched: watched.clone(),
                        ref_: ref_.clone(),
                    };
                    let Some(name_idx) = self.env.atom_table.by_name(&name) else {
                        // Name not interned: cannot be registered -> noproc.
                        self.io.pending_dist_replies.push(noproc_reply());
                        continue;
                    };
                    let target_pid_opt = match self.kernel.services.whereis_name(&name_idx) {
                        Some(dreamvm_process::RegName::Pid(p)) => Some(p),
                        _ => None,
                    };
                    match target_pid_opt {
                        Some(target) => {
                            let routed_monitor = CrossSchedSignal::Monitor {
                                target: target.clone(),
                                from: by.clone(),
                                mref: ref_.clone(),
                                // The connection table retains the registered
                                // name for disconnect and exit routing.
                                registered_name: None,
                            };
                            let routed = self.kernel.try_route_cross_sched(routed_monitor);
                            if routed {
                                // Registered names are node-global, so the name
                                // can resolve to a process owned by a sibling
                                // scheduler. Keep the connection-side binding on
                                // this scheduler (the distribution connection's
                                // owner), while the ordered monitor signal takes
                                // the ordinary cross-scheduler delivery path.
                                self.kernel.state_mut().bind_inbound_dist_name_monitor(
                                    peer_node.clone(),
                                    ref_.clone(),
                                    target,
                                );
                            } else if self
                                .kernel
                                .with_resident_mut(&target, |proc| {
                                    proc.push_signal(Signal::Monitor {
                                        ref_id: ref_.clone(),
                                        by: by.clone(),
                                        registered_name: None,
                                    });
                                })
                                .is_some()
                            {
                                self.kernel.queue_wakeup(target.clone());
                                self.kernel.state_mut().bind_inbound_dist_name_monitor(
                                    peer_node.clone(),
                                    ref_.clone(),
                                    target,
                                );
                            } else {
                                // Name resolved but process gone: noproc.
                                self.io.pending_dist_replies.push(noproc_reply());
                            }
                        }
                        None => {
                            // Unregistered name or port target: noproc.
                            self.io.pending_dist_replies.push(noproc_reply());
                        }
                    }
                }

                // RegExit -- ALTACT_SIG_SEND exit (op 37) targeting a registered
                // name. Resolve the name; if it names a live local pid, push a
                // direct (exit/2-style, NOT link-propagated) exit. An unresolved
                // name is silently dropped -- OTP resolves the name with
                // `erts_whereis_name_to_id` and drops the message when the result
                // is not an internal pid (NO noproc reply for an ALTACT name exit).
                //
                // OTP: dist.c:2654-2683 (NAME flag -> whereis; drop if not an
                // internal pid; EXIT flag -> erts_proc_sig_send_dist_exit).
                DistEvent::RegExit {
                    name,
                    from,
                    reason: reason_term,
                    trace_token,
                } => {
                    let Some(name_idx) = self.env.atom_table.by_name(&name) else {
                        continue; // name never interned: drop
                    };
                    let Some(dreamvm_process::RegName::Pid(target)) =
                        self.kernel.services.whereis_name(&name_idx)
                    else {
                        continue; // unregistered name or port target: drop
                    };
                    let exit_reason = term_to_exit_reason_sched(reason_term.into_term());
                    // OTP reads the op-37 token once for the whole opcode and
                    // hands it to `erts_proc_sig_send_dist_exit` for every
                    // target form, so a name-targeted exit installs it exactly
                    // as the pid-targeted `DistEvent::Exit` arm above does.
                    let decoded_token = trace_token
                        .as_ref()
                        .and_then(|term| SeqTraceToken::try_from_dist_term(term.as_term()));
                    let signal = Signal::Exit {
                        from,
                        reason: exit_reason,
                        link_exit: false, // ALTACT exit is a direct exit/2
                        normal_kills: false,
                        trace_token: decoded_token,
                        // RegExit (name-targeted exit) is a plain EXIT2; the prio
                        // bit is not read for a name-targeted exit.
                        priority: false,
                    };
                    if self
                        .kernel
                        .with_resident_mut(&target, |proc| proc.push_signal(signal))
                        .is_some()
                    {
                        self.kernel.queue_wakeup(target);
                    }
                }

                // AliasExit -- ALTACT_SIG_SEND exit (op 37) targeting a process
                // alias. Resolve the alias to its owning pid; push a direct (NOT
                // link-propagated) exit. A deregistered / unaliased ref is a
                // no-op, matching OTP (which passes the ref to
                // `erts_proc_sig_send_dist_exit` and resolves the owner there).
                //
                // OTP: dist.c:2649-2683 (ALIAS flag keeps `to` a ref; EXIT flag
                // -> erts_proc_sig_send_dist_exit resolves the alias owner).
                DistEvent::AliasExit {
                    alias,
                    from,
                    reason: reason_term,
                    priority,
                    trace_token,
                } => {
                    let Some(owner) = self.kernel.state().resolve_alias(&alias) else {
                        continue; // alias deregistered / unaliased: no-op
                    };
                    // EEP-76: honour the wire prio bit ONLY when the resolved
                    // alias is an active priority alias (OTP's receiver-side
                    // `prio & ERTS_ML_FLG_PRIO_ALIAS` gate,
                    // `erl_proc_sig_queue.c:4670`) -- the exit-signal twin of the
                    // AliasSend priority gate below.
                    let is_prio = priority && self.kernel.state().is_priority_alias(&alias);
                    let exit_reason = term_to_exit_reason_sched(reason_term.into_term());
                    // Same opcode-level token the pid- and name-targeted arms
                    // install; `erts_proc_sig_send_dist_exit` receives it for
                    // every `DOP_ALTACT_SIG_SEND` target form.
                    let decoded_token = trace_token
                        .as_ref()
                        .and_then(|term| SeqTraceToken::try_from_dist_term(term.as_term()));
                    let signal = Signal::Exit {
                        from,
                        reason: exit_reason,
                        link_exit: false, // ALTACT exit is a direct exit/2
                        normal_kills: false,
                        trace_token: decoded_token,
                        priority: is_prio,
                    };
                    if self
                        .kernel
                        .with_resident_mut(&owner, |proc| proc.push_signal(signal))
                        .is_some()
                    {
                        self.kernel.queue_wakeup(owner);
                    }
                }

                // AliasSend -- deliver a message via a process or off-VM
                // channel alias.
                //
                // Resolve `alias` in ProcessState's alias registry; deliver to the
                // owning pid.  Silent drop when the alias is absent (deregistered
                // via `erlang:unalias/1` or demonitor-with-flush), matching OTP
                // `erts_proc_sig_send_alias_msg` semantics.
                //
                // `trace_token` is the op-34 (`DOP_ALIAS_SEND_TT`) or op-37
                // TOKEN-flagged wire token. An alias send is a USER message, so
                // the receiver INSTALLs a carried token and RESETs on a
                // tokenless one (`erts_proc_sig_send_dist_altact_msg` is
                // reached with `token = NIL` in that case).
                //
                // OTP citation: `dist.c:2555-2576`.
                DistEvent::AliasSend {
                    alias,
                    msg,
                    priority,
                    trace_token,
                } => {
                    self.kernel.deliver_external_alias(
                        &alias,
                        msg.into_term(),
                        trace_token.map(OffHeapTerm::into_term),
                        priority,
                    );
                }

                // NodeUp -- deliver {nodeup, Node} / {nodeup, Node, Info} to
                // every process whose monitor_nodes_count is non-zero.
                //
                // The node coordinator pushes `DistEvent::NodeUp` when a peer
                // joins, and the scheduler fan-out fires at slot entry.
                //
                // OTP citation: `net_kernel.erl::mark_nodeup_send` fans
                // `{nodeup, Node, Info}` to each monitor_nodes/2 subscriber.
                DistEvent::NodeUp {
                    node,
                    connection_id,
                    is_hidden,
                } => {
                    if self.kernel.state().scheduler_home() == Some(0)
                        && let Some(routes) = self.io.dist_inbox_routes.as_ref()
                    {
                        for (destination, notify) in routes.iter().skip(1) {
                            destination.push(DistEvent::NodeUpShard {
                                node: node.clone(),
                                connection_id,
                                is_hidden,
                            });
                            notify.notify_one();
                        }
                    }
                    apply_nodeup_to_subscribers(
                        &node,
                        connection_id,
                        is_hidden,
                        &mut self.kernel,
                        &self.env.atom_table,
                    );
                    // Also forward the event into the net_kernel host's mailbox;
                    // this is a no-op when no host is
                    // registered).
                    forward_node_event_to_net_kernel(
                        &node,
                        true,
                        "",
                        &mut self.kernel,
                        &self.env.atom_table,
                    );
                }

                DistEvent::NodeUpShard {
                    node,
                    connection_id,
                    is_hidden,
                } => {
                    apply_nodeup_to_subscribers(
                        &node,
                        connection_id,
                        is_hidden,
                        &mut self.kernel,
                        &self.env.atom_table,
                    );
                }

                // NodeDown -- synthesize EXIT signals (links), DOWN signals
                // (local-origin monitors), and {nodedown, Node} deliveries
                // (monitor_nodes subscribers).
                //
                // The node coordinator pushes `DistEvent::NodeDown` when a peer
                // drops, and the scheduler
                // applies all three delivery categories at slot entry.
                //
                // OTP citation: `erts/emulator/beam/dist.c::erts_do_net_exits`;
                // `lib/kernel/src/net_kernel.erl` nodedown subscriber fan-out.
                DistEvent::NodeDown {
                    node,
                    cause,
                    is_hidden,
                    notify_node_observers,
                    link_pairs,
                    local_monitors,
                } => {
                    // OTP schedules each connection-owned link and monitor
                    // completion to the process that owns it. Preserve the same
                    // shape across DREAM's scheduler shards: targeted events
                    // re-resolve residency at every receiver, while one shard
                    // event handles table-local pending state and node observers.
                    let connection_links: Arc<[(DreamPid, DreamPid)]> = Arc::from(link_pairs);
                    let reason = self
                        .env
                        .atom_table
                        .intern(cause.exit_reason_atom())
                        .ok()
                        .map(Term::atom_indexed)
                        .map(|reason| dreamvm_term::OffHeapTerm::detach(&reason));
                    let mut relationship_events = Vec::with_capacity(
                        connection_links.len().saturating_add(local_monitors.len()),
                    );
                    if let Some(reason) = reason.as_ref() {
                        relationship_events.extend(connection_links.iter().map(
                            |(local, remote)| DistEvent::Exit {
                                to: local.clone(),
                                from: remote.clone(),
                                reason: reason.clone(),
                                link_exit: true,
                                trace_token: None,
                            },
                        ));
                    }
                    let mut channel_monitors = Vec::new();
                    for (recipient, ref_, object) in local_monitors {
                        match (recipient, reason.as_ref()) {
                            (recipient @ DistMonitorRecipient::Process(_), Some(reason)) => {
                                relationship_events.push(DistEvent::MonitorPExit {
                                    recipient,
                                    ref_,
                                    from: object,
                                    reason: reason.clone(),
                                });
                            }
                            (DistMonitorRecipient::Process(_), None) => {}
                            (recipient @ DistMonitorRecipient::ChannelAlias, _) => {
                                channel_monitors.push((recipient, ref_, object));
                            }
                        }
                    }
                    if !relationship_events.is_empty() {
                        self.apply_dist_events(relationship_events);
                    }

                    if self.kernel.state().scheduler_home() == Some(0)
                        && let Some(routes) = self.io.dist_inbox_routes.as_ref()
                    {
                        for (destination, notify) in routes.iter().skip(1) {
                            destination.push(DistEvent::NodeDownShard {
                                node: node.clone(),
                                cause,
                                is_hidden,
                                notify_node_observers,
                                connection_links: Arc::clone(&connection_links),
                            });
                            notify.notify_one();
                        }
                    }
                    // A name-target monitor can already have reached its
                    // selected process while its connection-table bind is
                    // still queued on the coordinator. The connection cannot
                    // enumerate that setup on node-down, so retire every
                    // scheduler-side binding for this peer as well. Bound
                    // entries may also arrive as target-specific DemonitorP
                    // events immediately after this event; a duplicate
                    // demonitor signal is harmless.
                    let inbound_name_monitors = self
                        .kernel
                        .state_mut()
                        .cancel_inbound_dist_name_monitors_for_peer(&node);
                    apply_nodedown_to_kernel(
                        &node,
                        cause,
                        is_hidden,
                        notify_node_observers,
                        &connection_links,
                        channel_monitors,
                        &mut self.kernel,
                        &self.env.atom_table,
                    );
                    for (ref_, target) in inbound_name_monitors {
                        self.route_inbound_dist_name_demonitor(target, ref_);
                    }
                    // Forward the nodedown into the net_kernel
                    // host's mailbox carrying the wire-level cause atom (the same
                    // `nodedown_reason` the emulator subscriber fan-out uses).
                    if notify_node_observers {
                        let reason = cause.nodedown_reason_atom();
                        forward_node_event_to_net_kernel(
                            &node,
                            false,
                            reason,
                            &mut self.kernel,
                            &self.env.atom_table,
                        );
                    }
                }

                // SpawnRequest -- a remote node asked us to spawn a local process.
                //
                // Spawn the process, record the MFA intent, and park a
                // PendingDistSpawnReply so the daemon can send the
                // DOP_SPAWN_REPLY wire frame back to the requester.
                //
                // OTP citation: `dist.c case DOP_SPAWN_REQUEST`.
                DistEvent::SpawnRequest {
                    peer_node,
                    request_id,
                    from,
                    group_leader,
                    module,
                    function,
                    arity: _,
                    args,
                    options,
                } => {
                    use dreamvm_process::{DistSpawnOutcome, PendingDistSpawnReply};

                    let from_inner = from.clone();
                    let request_ref = request_id.clone();

                    // Atom-table exhaustion is the one pre-spawn failure: a
                    // flooding peer cannot mint unbounded module/function atoms.
                    // OTP replies `system_limit` on `erl_create_process`
                    // failure (`dist.c:3003`); an interning failure here is the
                    // same class of resource-cap failure.
                    let (Ok(module_idx), Ok(func_idx)) = (
                        self.env.atom_table.intern(&module),
                        self.env.atom_table.intern(&function),
                    ) else {
                        self.kernel.state_mut().pending_dist_spawn_req_replies.push(
                            PendingDistSpawnReply {
                                peer_node,
                                to: from_inner,
                                request_id: request_ref,
                                result: None,
                                error_reason: "system_limit".to_owned(),
                                link_setup: false,
                                monitor_setup: false,
                            },
                        );
                        continue;
                    };

                    let spawn_args = collect_list_terms(&args);
                    let outcome = self.kernel.apply_dist_spawn_request(
                        &from_inner,
                        &request_ref,
                        group_leader,
                        module_idx,
                        func_idx,
                        spawn_args,
                        options.as_term(),
                    );

                    let reply = match outcome {
                        DistSpawnOutcome::Spawned {
                            child,
                            link_setup,
                            monitor_setup,
                        } => PendingDistSpawnReply {
                            peer_node,
                            to: from_inner,
                            request_id: request_ref.clone(),
                            result: Some(child),
                            error_reason: String::new(),
                            // The daemon's `send_spawn_reply` inserts the
                            // (child, remote_parent) pair into the peer's
                            // `dist_links` when `link_setup` is true, wiring the
                            // reverse DOP_EXIT on the child's death.
                            link_setup,
                            // Parallel to `link_setup`: when true the daemon
                            // inserts the (spawn_ref, child, remote_watcher)
                            // triple into `dist_monitors`, wiring the reverse
                            // DOP_MONITOR_P_EXIT on the child's death, and sets
                            // reply bit 1 (ERTS_DIST_SPAWN_FLAG_MONITOR).
                            monitor_setup,
                        },
                        DistSpawnOutcome::Failed => PendingDistSpawnReply {
                            peer_node,
                            to: from_inner,
                            request_id: request_ref,
                            result: None,
                            error_reason: "system_limit".to_owned(),
                            link_setup: false,
                            monitor_setup: false,
                        },
                        // Option list outside the accepted set: `badopt` with a
                        // zero flag word, connection untouched. OTP
                        // `dist.c:2930-2977`.
                        DistSpawnOutcome::BadOpt => PendingDistSpawnReply {
                            peer_node,
                            to: from_inner,
                            request_id: request_ref,
                            result: None,
                            error_reason: "badopt".to_owned(),
                            link_setup: false,
                            monitor_setup: false,
                        },
                    };
                    self.kernel
                        .state_mut()
                        .pending_dist_spawn_req_replies
                        .push(reply);
                }

                // SpawnReply -- a remote spawn we requested completed.
                // Deliver {spawn_reply, Ref, ok|error, Pid|Reason} to the caller.
                //
                // OTP: the preloaded erlang.erl spawn_opt/5 arm waits for this.
                DistEvent::SpawnReply {
                    to,
                    request_id,
                    ok,
                    pid,
                    error_reason,
                    link,
                    monitor,
                } => {
                    let reply = self.kernel.apply_dist_spawn_reply(DistSpawnReplyInput {
                        requester: to,
                        request_ref: request_id,
                        result: if ok {
                            DistSpawnReplyResult::Accepted(pid)
                        } else {
                            DistSpawnReplyResult::Refused(error_reason)
                        },
                        link_confirmed: link,
                        monitor_confirmed: monitor,
                    });
                    for action in reply.actions {
                        match action {
                            DistSpawnReplyAction::Demonitor(entry) => {
                                self.kernel.state_mut().pending_dist_demonitors.push(entry)
                            }
                            DistSpawnReplyAction::Link(entry) => {
                                self.kernel.state_mut().pending_dist_spawn_links.push(entry);
                            }
                            DistSpawnReplyAction::Monitor(entry) => {
                                self.kernel
                                    .state_mut()
                                    .pending_dist_spawn_monitors
                                    .push(entry);
                            }
                        }
                    }
                    if let Some(requester) = reply.delivered_to {
                        self.kernel.ensure_beam_queued(&requester, false);
                    }
                }

                DistEvent::NodeDownShard {
                    node,
                    cause,
                    is_hidden,
                    notify_node_observers,
                    connection_links,
                } => {
                    apply_nodedown_to_kernel(
                        &node,
                        cause,
                        is_hidden,
                        notify_node_observers,
                        &connection_links,
                        Vec::new(),
                        &mut self.kernel,
                        &self.env.atom_table,
                    );
                }

                DistEvent::BusyDistPort { sus_pid, dist_port } => {
                    // `busy_dist_port` system-monitor hook.
                    // A local process that drove a peer's outbound distribution
                    // queue over `+zdbbl` (recorded by
                    // `PeerConnection::take_busy_dist_suspends`) gets a
                    // `{monitor, SusPid, busy_dist_port, DistPort}` delivered to
                    // the `system_monitor` process -- the distribution-send
                    // analogue of the local-port `busy_port` drain in `run_one`.
                    //
                    // Gated on `system_monitor` actually having the
                    // `busy_dist_port` flag (OTP's
                    // `erts_system_monitor_busy_dist_port_cnt` guard); otherwise
                    // the event is discarded. OTP: `dist.c:3746`
                    // `monitor_busy_dist_port(ctx->c_p, cid)` ->
                    // `erl_trace.c:1942` `monitor_generic(p, am_busy_dist_port,
                    // spec)` -> `TUPLE4(am_monitor, p->id, am_busy_dist_port, cid)`.
                    if !dreamvm_bif_erlang::trace::system_monitor_busy_dist_port_on(
                        &self.env.vm_registries,
                    ) {
                        continue;
                    }
                    let snap = dreamvm_bif_erlang::trace::get_system_monitor_snapshot_on(
                        &self.env.vm_registries,
                    );
                    if snap.busy_dist_port
                        && let Some(mon_pid) = snap.pid.as_ref()
                    {
                        let mon_pid = mon_pid.clone();
                        let Some(mon_key) = self.local_pid_key(&mon_pid) else {
                            continue;
                        };
                        let port_term = Term::port(dist_port);
                        let msg = build_busy_port_monitor_msg(
                            &sus_pid,
                            port_term,
                            true,
                            &self.env.atom_table,
                        );
                        self.kernel
                            .with_resident_ops(|residents| residents.send(&mon_key, msg));
                        // Wake the monitor if it was parked on receive (the same
                        // park/unpark contract as the busy_port drain).
                        if self
                            .kernel
                            .with_resident(&mon_key, |p| p.wake_eligible())
                            .unwrap_or(false)
                        {
                            self.kernel.with_rescheduled_resident_mut(&mon_key, |proc| {
                                proc.status = ProcessStatus::Runnable;
                            });
                            self.kernel.ensure_beam_queued(&mon_pid, false);
                        }
                    }
                }

                DistEvent::SuspendDistSender { sus_pid, dist_port } => {
                    // TRUE busy_dist_port back-pressure suspend. A local sender
                    // drove a peer's outbound queue over `+zdbbl` and the queue
                    // STAYED busy (the accumulating-producer path): park the
                    // sender off the run queue via the PORT-keyed suspend set
                    // until a `ResumeDistSenders` on the down-crossing releases
                    // it. Unconditional -- the suspend is core back-pressure, not
                    // an observability hook, so it fires regardless of whether
                    // `system_monitor` has the `busy_dist_port` flag (unlike the
                    // BusyDistPort monitor arm above).
                    //
                    // OTP: `dist.c:3746` `erts_suspend` of `ctx->c_p` on the busy
                    // up-crossing, adding it to `dep->suspended`.
                    if self.local_pid_key(&sus_pid).is_none() {
                        continue;
                    }
                    if !self.is_local_port(&dist_port) {
                        continue;
                    }
                    self.kernel.suspend_on_dist_port(&sus_pid, &dist_port);
                }

                DistEvent::ResumeDistSenders { dist_port }
                | DistEvent::ResumeDistSendersShard { dist_port } => {
                    // busy_dist_port down-crossing: the peer's outbound queue
                    // drained below `+zdbbl / 2`, so EVERY sender parked on this
                    // port resumes at once (the port-keyed resume-all). Each
                    // resumed sender with no other suspend hold is flipped to
                    // Runnable and pushed onto `pending_wakeups`; the
                    // `drain_resident_signal_wakeups()` later in this same slot
                    // (run_loop/mod.rs, after the inbox drain) re-enqueues them --
                    // the identical park/unpark contract the cross-scheduler
                    // `resume_process` arm uses.
                    //
                    // OTP: `dist.c:4720`
                    // `erts_resume_processes(get_suspended_on_de(dep))`.
                    if self.is_local_port(&dist_port) {
                        self.kernel.resume_dist_port(&dist_port);
                    }
                }
            }
        }
    }

    /// Apply one selected inbound message while retaining the exact FIFO head
    /// across destination-capacity and resident-owner retry.
    ///
    /// `Ok(())` commits or deliberately drops the front according to OTP's
    /// dead-pid, absent-name, and absent-alias rules. `Err(event)` returns the
    /// untouched front to [`dreamvm_resources::DistInboxReceiver`]. Only the
    /// live selected message family is admitted here; later event families
    /// remain durably blocked behind their original front until they acquire a
    /// selected consumer.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn apply_selected_dist_event(&mut self, event: DistEvent) -> Result<(), DistEvent> {
        match &event {
            DistEvent::NodeUp {
                node,
                connection_id,
                is_hidden,
            } => {
                let node = node.clone();
                let connection_id = *connection_id;
                let is_hidden = *is_hidden;
                self.apply_selected_nodeup_event(event, node, connection_id, is_hidden, true)
            }
            DistEvent::NodeUpShard {
                node,
                connection_id,
                is_hidden,
            } => {
                let node = node.clone();
                let connection_id = *connection_id;
                let is_hidden = *is_hidden;
                self.apply_selected_nodeup_event(event, node, connection_id, is_hidden, false)
            }
            DistEvent::NodeDown { .. } => self.apply_selected_nodedown_event(event, true),
            DistEvent::NodeDownShard { .. } => self.apply_selected_nodedown_event(event, false),
            DistEvent::Send { to, message } => {
                if self.forward_dist_event_to_owner(&event, to) {
                    return Ok(());
                }
                self.publish_selected_dist_message(to, message.clone())
                    .map_err(|_| event)
            }
            DistEvent::RegSend { to_name, message } => {
                let Some(name) = self.env.atom_table.by_name(to_name) else {
                    return Ok(());
                };
                let Some(RegName::Pid(target)) = self.kernel.services.whereis_name(&name) else {
                    return Ok(());
                };
                if self.forward_dist_event_to_owner(&event, &target) {
                    return Ok(());
                }
                self.publish_selected_dist_message(&target, message.clone())
                    .map_err(|_| event)
            }
            DistEvent::AliasSend { alias, message } => {
                let Some(target) = self.kernel.state().resolve_alias(alias) else {
                    return match self
                        .kernel
                        .publish_selected_channel_alias_envelope(alias, message.clone())
                    {
                        crate::process_kernel::SelectedInboundChannelAliasPublication::Missing => {
                            Ok(())
                        }
                        crate::process_kernel::SelectedInboundChannelAliasPublication::Retry => {
                            Err(event)
                        }
                        crate::process_kernel::SelectedInboundChannelAliasPublication::Installed {
                            retirement_incident,
                        } => {
                            if retirement_incident {
                                tracing::error!(
                                    target: "dreamvm_sched::distribution",
                                    "inbound channel alias build contained a retirement panic"
                                );
                            }
                            Ok(())
                        }
                        crate::process_kernel::SelectedInboundChannelAliasPublication::Fatal {
                            retirement_incident,
                            incident,
                        } => {
                            if let Some(incident) = incident {
                                crate::host_attachment::retire_panic_contained(incident);
                            }
                            tracing::error!(
                                target: "dreamvm_sched::distribution",
                                retirement_incident,
                                "inbound channel alias publication failed after qualification"
                            );
                            Ok(())
                        }
                    };
                };
                if self.forward_dist_event_to_owner(&event, &target) {
                    return Ok(());
                }
                let priority = self.kernel.state().is_priority_alias(alias);
                self.publish_selected_dist_message(&target, message.clone().gate_priority(priority))
                    .map_err(|_| event)
            }
            DistEvent::Exit {
                to,
                from,
                envelope,
                link_exit,
            } => {
                if self.forward_dist_event_to_owner(&event, to) {
                    return Ok(());
                }
                match self.kernel.publish_selected_dist_exit(
                    to,
                    from,
                    envelope.clone(),
                    *link_exit,
                    crate::process_kernel::SelectedInboundExitTargetKind::Process,
                ) {
                    crate::process_kernel::SelectedInboundExitPublication::Settled {
                        retirement_incident,
                        incident,
                    } => {
                        if let Some(incident) = incident {
                            crate::host_attachment::retire_panic_contained(incident);
                            tracing::error!(
                                target: "dreamvm_sched::distribution",
                                "inbound exit published with a contained wake incident"
                            );
                        }
                        if retirement_incident {
                            tracing::error!(
                                target: "dreamvm_sched::distribution",
                                "inbound exit build contained a retirement panic"
                            );
                        }
                        Ok(())
                    }
                    crate::process_kernel::SelectedInboundExitPublication::Retry => Err(event),
                    crate::process_kernel::SelectedInboundExitPublication::Fatal {
                        retirement_incident,
                        incident,
                    } => {
                        if let Some(incident) = incident {
                            crate::host_attachment::retire_panic_contained(incident);
                        }
                        tracing::error!(
                            target: "dreamvm_sched::distribution",
                            retirement_incident,
                            "inbound exit publication failed after source qualification"
                        );
                        Ok(())
                    }
                }
            }
            DistEvent::RegExit {
                name,
                from,
                envelope,
            } => {
                let Some(name) = self.env.atom_table.by_name(name) else {
                    return Ok(());
                };
                let Some(RegName::Pid(target)) = self.kernel.services.whereis_name(&name) else {
                    return Ok(());
                };
                if self.forward_dist_event_to_owner(&event, &target) {
                    return Ok(());
                }
                match self.kernel.publish_selected_dist_exit(
                    &target,
                    from,
                    envelope.clone(),
                    false,
                    crate::process_kernel::SelectedInboundExitTargetKind::Process,
                ) {
                    crate::process_kernel::SelectedInboundExitPublication::Settled {
                        retirement_incident,
                        incident,
                    } => {
                        if let Some(incident) = incident {
                            crate::host_attachment::retire_panic_contained(incident);
                        }
                        if retirement_incident {
                            tracing::error!(
                                target: "dreamvm_sched::distribution",
                                "inbound registered-name exit build contained a retirement panic"
                            );
                        }
                        Ok(())
                    }
                    crate::process_kernel::SelectedInboundExitPublication::Retry => Err(event),
                    crate::process_kernel::SelectedInboundExitPublication::Fatal {
                        retirement_incident,
                        incident,
                    } => {
                        if let Some(incident) = incident {
                            crate::host_attachment::retire_panic_contained(incident);
                        }
                        tracing::error!(
                            target: "dreamvm_sched::distribution",
                            retirement_incident,
                            "inbound registered-name exit failed after source qualification"
                        );
                        Ok(())
                    }
                }
            }
            DistEvent::AliasExit {
                alias,
                from,
                envelope,
                priority,
            } => {
                let Some(target) = self
                    .kernel
                    .state()
                    .resolve_selected_inbound_alias_exit(alias, *priority)
                else {
                    return Ok(());
                };
                let (target, priority) = target.into_parts();
                if self.forward_dist_event_to_owner(&event, &target) {
                    return Ok(());
                }
                match self.kernel.publish_selected_dist_exit(
                    &target,
                    from,
                    envelope.clone(),
                    false,
                    crate::process_kernel::SelectedInboundExitTargetKind::Alias { priority },
                ) {
                    crate::process_kernel::SelectedInboundExitPublication::Settled {
                        retirement_incident,
                        incident,
                    } => {
                        if let Some(incident) = incident {
                            crate::host_attachment::retire_panic_contained(incident);
                        }
                        if retirement_incident {
                            tracing::error!(
                                target: "dreamvm_sched::distribution",
                                "inbound alias exit build contained a retirement panic"
                            );
                        }
                        Ok(())
                    }
                    crate::process_kernel::SelectedInboundExitPublication::Retry => Err(event),
                    crate::process_kernel::SelectedInboundExitPublication::Fatal {
                        retirement_incident,
                        incident,
                    } => {
                        if let Some(incident) = incident {
                            crate::host_attachment::retire_panic_contained(incident);
                        }
                        tracing::error!(
                            target: "dreamvm_sched::distribution",
                            retirement_incident,
                            "inbound alias exit failed after source qualification"
                        );
                        Ok(())
                    }
                }
            }
            DistEvent::Link { to, from } => {
                if self.forward_dist_event_to_owner(&event, to) {
                    return Ok(());
                }
                match self.kernel.publish_selected_dist_link(to, from) {
                    crate::process_kernel::SelectedInboundRelationshipPublication::Settled {
                        incident,
                    } => {
                        if let Some(incident) = incident {
                            crate::host_attachment::retire_panic_contained(incident);
                            tracing::error!(
                                target: "dreamvm_sched::distribution",
                                "inbound link published with a contained wake incident"
                            );
                        }
                        Ok(())
                    }
                    crate::process_kernel::SelectedInboundRelationshipPublication::Retry => {
                        Err(event)
                    }
                }
            }
            DistEvent::SetGroupLeader { to, leader } => {
                if self.forward_dist_event_to_owner(&event, to) {
                    return Ok(());
                }
                match self.kernel.publish_selected_dist_group_leader(to, leader) {
                    crate::process_kernel::SelectedInboundRelationshipPublication::Settled {
                        incident,
                    } => {
                        if let Some(incident) = incident {
                            crate::host_attachment::retire_panic_contained(incident);
                            tracing::error!(
                                target: "dreamvm_sched::distribution",
                                "inbound group-leader signal published with a contained wake incident"
                            );
                        }
                        Ok(())
                    }
                    crate::process_kernel::SelectedInboundRelationshipPublication::Retry => {
                        Err(event)
                    }
                }
            }
            DistEvent::MonitorP {
                peer_node: _,
                to,
                ref_,
                by,
            } => {
                if self.forward_dist_event_to_owner(&event, to) {
                    return Ok(());
                }
                match self.kernel.publish_selected_dist_monitor(to, by, ref_) {
                    crate::process_kernel::SelectedInboundRelationshipPublication::Settled {
                        incident,
                    } => {
                        if let Some(incident) = incident {
                            crate::host_attachment::retire_panic_contained(incident);
                            tracing::error!(
                                target: "dreamvm_sched::distribution",
                                "inbound monitor published with a contained wake incident"
                            );
                        }
                        Ok(())
                    }
                    crate::process_kernel::SelectedInboundRelationshipPublication::Retry => {
                        Err(event)
                    }
                }
            }
            DistEvent::DemonitorP { to, ref_ } => {
                if self.forward_dist_event_to_owner(&event, to) {
                    return Ok(());
                }
                match self.kernel.publish_selected_dist_demonitor(to, ref_) {
                    crate::process_kernel::SelectedInboundRelationshipPublication::Settled {
                        incident,
                    } => {
                        if let Some(incident) = incident {
                            crate::host_attachment::retire_panic_contained(incident);
                            tracing::error!(
                                target: "dreamvm_sched::distribution",
                                "inbound demonitor published with a contained wake incident"
                            );
                        }
                        Ok(())
                    }
                    crate::process_kernel::SelectedInboundRelationshipPublication::Retry => {
                        Err(event)
                    }
                }
            }
            DistEvent::MonitorPName {
                peer_node,
                name,
                ref_,
                by,
            } => {
                let name_atom = erly_symbols::Atom::from_utf8(name.as_bytes())
                    .expect("distribution monitor names are validated atoms");
                let target = self.env.atom_table.by_name(name).and_then(|name| {
                    match self.kernel.services.whereis_name(&name) {
                        Some(dreamvm_process::RegName::Pid(target)) => Some(target),
                        _ => None,
                    }
                });
                match self
                    .kernel
                    .publish_selected_dist_name_monitor(peer_node, name_atom, target, by, ref_)
                {
                    crate::process_kernel::SelectedInboundRelationshipPublication::Settled {
                        incident,
                    } => {
                        if let Some(incident) = incident {
                            crate::host_attachment::retire_panic_contained(incident);
                            tracing::error!(
                                target: "dreamvm_sched::distribution",
                                "inbound name monitor published with a contained wake incident"
                            );
                        }
                        Ok(())
                    }
                    crate::process_kernel::SelectedInboundRelationshipPublication::Retry => {
                        Err(event)
                    }
                }
            }
            DistEvent::DemonitorPName {
                peer_node,
                name: _,
                ref_,
            } => {
                match self
                    .kernel
                    .publish_selected_dist_name_demonitor(peer_node, ref_)
                {
                    crate::process_kernel::SelectedInboundRelationshipPublication::Settled {
                        incident,
                    } => {
                        if let Some(incident) = incident {
                            crate::host_attachment::retire_panic_contained(incident);
                            tracing::error!(
                                target: "dreamvm_sched::distribution",
                                "inbound name demonitor published with a contained wake incident"
                            );
                        }
                        Ok(())
                    }
                    crate::process_kernel::SelectedInboundRelationshipPublication::Retry => {
                        Err(event)
                    }
                }
            }
            DistEvent::MonitorPExit {
                recipient,
                ref_,
                from,
                reason,
            } => {
                let outcome = match recipient {
                    DistMonitorRecipient::Process(target) => {
                        if self.forward_dist_event_to_owner(&event, target) {
                            return Ok(());
                        }
                        self.kernel.publish_selected_dist_monitor_exit(
                            target,
                            ref_,
                            from,
                            reason.clone(),
                        )
                    }
                    DistMonitorRecipient::ChannelAlias => self
                        .kernel
                        .publish_selected_dist_channel_monitor_exit(ref_, reason.clone()),
                };
                match outcome {
                    crate::process_kernel::SelectedInboundMonitorExitPublication::Settled {
                        retirement_incident,
                        incident,
                    } => {
                        if let Some(incident) = incident {
                            crate::host_attachment::retire_panic_contained(incident);
                        }
                        if retirement_incident {
                            tracing::error!(
                                target: "dreamvm_sched::distribution",
                                "inbound monitor-exit build contained a retirement panic"
                            );
                        }
                        Ok(())
                    }
                    crate::process_kernel::SelectedInboundMonitorExitPublication::Retry => {
                        Err(event)
                    }
                    crate::process_kernel::SelectedInboundMonitorExitPublication::Fatal {
                        retirement_incident,
                        incident,
                    } => {
                        if let Some(incident) = incident {
                            crate::host_attachment::retire_panic_contained(incident);
                        }
                        tracing::error!(
                            target: "dreamvm_sched::distribution",
                            retirement_incident,
                            "inbound monitor-exit failed after source qualification"
                        );
                        Ok(())
                    }
                }
            }
            DistEvent::SpawnRequest {
                peer_node,
                request_id,
                from,
                group_leader,
                request,
            } => {
                use dreamvm_resources::{
                    SelectedInboundDistSpawnRejection as Rejection,
                    SelectedInboundDistSpawnRequest as Request,
                };

                let admission = match self.kernel.state().prepare_selected_dist_spawn_reply() {
                    Ok(admission) => admission,
                    Err(()) => return Err(event),
                };
                let Request::Build {
                    module,
                    function,
                    arity,
                    arguments,
                    options,
                } = request
                else {
                    let reason = match request {
                        Request::Reject(Rejection::BadOpt) => Atom::known("badopt"),
                        Request::Reject(Rejection::SystemLimit) => Atom::known("system_limit"),
                        Request::Build { .. } => unreachable!(),
                    };
                    commit_selected_inbound_dist_spawn_rejection(
                        self.kernel.state_mut(),
                        admission,
                        peer_node.clone(),
                        from.clone(),
                        request_id.clone(),
                        reason,
                    );
                    return Ok(());
                };

                let defaults = self.kernel.state().spawn_defaults().get();
                let spawn = match selected_inbound_dist_spawn_options(
                    options,
                    &defaults,
                    self.scheduler_count() as usize,
                ) {
                    Ok(spawn) => spawn,
                    Err(reason) => {
                        commit_selected_inbound_dist_spawn_rejection(
                            self.kernel.state_mut(),
                            admission,
                            peer_node.clone(),
                            from.clone(),
                            request_id.clone(),
                            reason,
                        );
                        return Ok(());
                    }
                };
                let module = self
                    .env
                    .atom_table
                    .intern(module.as_str())
                    .expect("the distribution producer admitted the module atom");
                let function = self
                    .env
                    .atom_table
                    .intern(function.as_str())
                    .expect("the distribution producer admitted the function atom");
                let (source, retirement_incident) = match self
                    .kernel
                    .build_selected_inbound_exit_role(arguments.as_ref())
                {
                    Ok(source) => source,
                    Err(crate::process_kernel::SelectedInboundExitRoleBuildFailure::Retry) => {
                        return Err(event);
                    }
                    Err(crate::process_kernel::SelectedInboundExitRoleBuildFailure::Fatal) => {
                        tracing::error!(
                            target: "dreamvm_sched::distribution",
                            "inbound spawn argument build failed after source qualification"
                        );
                        return Ok(());
                    }
                };
                let argument_count = usize::try_from(*arity)
                    .expect("the selected ETF recipe has a host-sized argument count");
                let arguments = if argument_count == 0 {
                    if retire_native_resume_owner(source) {
                        tracing::error!(
                            target: "dreamvm_sched::distribution",
                            "inbound zero-arity spawn source retirement panicked"
                        );
                        return Ok(());
                    }
                    Vec::new()
                } else {
                    let mut paths = Vec::new();
                    if paths.try_reserve_exact(argument_count).is_err()
                        || paths.capacity() != argument_count
                    {
                        if retire_native_resume_owner(source) {
                            return Ok(());
                        }
                        return Err(event);
                    }
                    let mut cursor = dreamvm_term::OwnedTermRolePath::root();
                    for _ in 0..argument_count {
                        let Ok(head) = cursor.cons_head() else {
                            if retire_native_resume_owner(source) {
                                return Ok(());
                            }
                            return Err(event);
                        };
                        paths.push(head);
                        let Ok(tail) = cursor.cons_tail() else {
                            if retire_native_resume_owner(source) {
                                return Ok(());
                            }
                            return Err(event);
                        };
                        cursor = tail;
                    }
                    match source.select_same_backing_roles(paths.into_boxed_slice()) {
                        Ok(selection) => selection.into_roles(),
                        Err(failure)
                            if failure.rejection
                                == dreamvm_term::OwnedTermRoleSelectionRejection::Storage =>
                        {
                            if retire_native_resume_owner(failure) {
                                return Ok(());
                            }
                            return Err(event);
                        }
                        Err(failure) => {
                            let _ = retire_native_resume_owner(failure);
                            tracing::error!(
                                target: "dreamvm_sched::distribution",
                                "validated inbound spawn argument roles failed qualification"
                            );
                            return Ok(());
                        }
                    }
                };
                if retirement_incident {
                    tracing::error!(
                        target: "dreamvm_sched::distribution",
                        "inbound spawn temporary owner retirement contained a panic"
                    );
                }
                let intent =
                    dreamvm_process::SpawnIntent::resident_mfa(module, function, arguments);
                match self.kernel.admit_selected_dist_spawn_child(
                    spawn.spawn_opts,
                    intent,
                    peer_node.clone(),
                    from.clone(),
                    group_leader.clone(),
                    request_id.clone(),
                    spawn.link,
                    spawn.monitor,
                    admission,
                ) {
                    Ok(_) => Ok(()),
                    Err(crate::resident_store::SelectedDistSpawnAdmissionFailure::SystemLimit(
                        admission,
                    )) => {
                        commit_selected_inbound_dist_spawn_rejection(
                            self.kernel.state_mut(),
                            admission,
                            peer_node.clone(),
                            from.clone(),
                            request_id.clone(),
                            Atom::known("system_limit"),
                        );
                        Ok(())
                    }
                    Err(crate::resident_store::SelectedDistSpawnAdmissionFailure::Fatal) => {
                        tracing::error!(
                            target: "dreamvm_sched::distribution",
                            "inbound spawn private publication failed"
                        );
                        Ok(())
                    }
                }
            }
            DistEvent::SpawnRequestReplyLost {
                child,
                remote_parent,
                request_id,
                link,
                monitor,
            } => {
                if self.forward_dist_event_to_owner(&event, child) {
                    return Ok(());
                }
                self.kernel.rollback_selected_dist_spawn_reply(
                    child,
                    remote_parent,
                    request_id,
                    *link,
                    *monitor,
                );
                Ok(())
            }
            DistEvent::SpawnReply {
                to,
                request_id,
                ok,
                pid,
                error_reason,
                link,
                monitor,
            } => {
                if self.forward_dist_event_to_owner(&event, to) {
                    return Ok(());
                }
                let result = if *ok {
                    DistSpawnReplyResult::Accepted(pid.clone())
                } else {
                    DistSpawnReplyResult::Refused(error_reason.clone())
                };
                match self
                    .kernel
                    .publish_selected_dist_spawn_reply(to, request_id, &result, *link, *monitor)
                {
                    crate::process_kernel::SelectedDistSpawnReplyPublication::Settled {
                        incident,
                        retirement_incident,
                    } => {
                        if let Some(incident) = incident {
                            crate::host_attachment::retire_panic_contained(incident);
                        }
                        if retirement_incident {
                            tracing::error!(
                                target: "dreamvm_sched::distribution",
                                "distributed-spawn reply build contained a retirement panic"
                            );
                        }
                        Ok(())
                    }
                    crate::process_kernel::SelectedDistSpawnReplyPublication::Retry => Err(event),
                    crate::process_kernel::SelectedDistSpawnReplyPublication::Fatal {
                        incident,
                        retirement_incident,
                    } => {
                        if let Some(incident) = incident {
                            crate::host_attachment::retire_panic_contained(incident);
                        }
                        tracing::error!(
                            target: "dreamvm_sched::distribution",
                            retirement_incident,
                            "distributed-spawn reply failed after source qualification"
                        );
                        Ok(())
                    }
                }
            }
            DistEvent::Unlink { to, from, id } => {
                if self.forward_dist_event_to_owner(&event, to) {
                    return Ok(());
                }
                match self.kernel.publish_selected_dist_unlink(to, from, *id) {
                    crate::process_kernel::SelectedInboundRelationshipPublication::Settled {
                        incident,
                    } => {
                        if let Some(incident) = incident {
                            crate::host_attachment::retire_panic_contained(incident);
                            tracing::error!(
                                target: "dreamvm_sched::distribution",
                                "inbound unlink published with a contained wake incident"
                            );
                        }
                        Ok(())
                    }
                    crate::process_kernel::SelectedInboundRelationshipPublication::Retry => {
                        Err(event)
                    }
                }
            }
            DistEvent::UnlinkAck { to, from, id } => {
                if self.forward_dist_event_to_owner(&event, to) {
                    return Ok(());
                }
                match self.kernel.publish_selected_dist_unlink_ack(to, from, *id) {
                    crate::process_kernel::SelectedInboundRelationshipPublication::Settled {
                        incident,
                    } => {
                        if let Some(incident) = incident {
                            crate::host_attachment::retire_panic_contained(incident);
                            tracing::error!(
                                target: "dreamvm_sched::distribution",
                                "inbound unlink acknowledgement published with a contained wake incident"
                            );
                        }
                        Ok(())
                    }
                    crate::process_kernel::SelectedInboundRelationshipPublication::Retry => {
                        Err(event)
                    }
                }
            }
            DistEvent::BusyDistPort { sus_pid, dist_port } => {
                if self.local_pid_key(sus_pid).is_none() || !self.is_local_port(dist_port) {
                    return Ok(());
                }
                let snapshot = dreamvm_bif_erlang::trace::get_system_monitor_snapshot_on(
                    &self.env.vm_registries,
                );
                if !snapshot.busy_dist_port {
                    return Ok(());
                }
                let Some(monitor) = snapshot.pid else {
                    return Ok(());
                };
                let plan =
                    match dreamvm_port::prepare_selected_busy_dist_port_plan(sus_pid, dist_port) {
                        Ok(plan) => plan,
                        Err(_) => return Err(event),
                    };
                match self
                    .kernel
                    .publish_selected_message_build_plan(&monitor, plan, true)
                {
                    Ok(publication) => {
                        if publication
                            .as_ref()
                            .is_some_and(|outcome| outcome.retirement_incident)
                        {
                            tracing::error!(
                                target: "dreamvm_sched::distribution",
                                "busy distribution port monitor publication contained a retirement panic"
                            );
                        }
                        Ok(())
                    }
                    Err(_) => Err(event),
                }
            }
            DistEvent::SuspendDistSender { sus_pid, dist_port } => {
                if self.local_pid_key(sus_pid).is_none() || !self.is_local_port(dist_port) {
                    return Ok(());
                }
                if self.forward_dist_event_to_owner(&event, sus_pid) {
                    return Ok(());
                }
                self.kernel
                    .settle_selected_dist_port_suspend(sus_pid, dist_port)
                    .map_err(|_| event)
            }
            DistEvent::ResumeDistSenders { dist_port } => {
                let dist_port = dist_port.clone();
                self.apply_selected_dist_port_resume(event, dist_port, true)
            }
            DistEvent::ResumeDistSendersShard { dist_port } => {
                let dist_port = dist_port.clone();
                self.apply_selected_dist_port_resume(event, dist_port, false)
            }
            _ => Err(event),
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn apply_selected_dist_port_resume(
        &mut self,
        event: DistEvent,
        dist_port: dreamvm_term::Port,
        primary: bool,
    ) -> Result<(), DistEvent> {
        if !self.is_local_port(&dist_port) {
            return Ok(());
        }
        let mut pending = match self.io.pending_selected_dist_port_resume.take() {
            Some(pending) => {
                assert_eq!(
                    pending.dist_port, dist_port,
                    "busy-dist resume retry changed its exact port"
                );
                pending
            }
            None => {
                let senders = match self
                    .kernel
                    .try_snapshot_selected_dist_port_parked(&dist_port)
                {
                    Ok(senders) => senders,
                    Err(()) => return Err(event),
                };
                let route_end = if primary && self.kernel.state().scheduler_home() == Some(0) {
                    self.io
                        .dist_inbox_routes
                        .as_ref()
                        .map_or(0, |routes| routes.len())
                } else {
                    0
                };
                crate::io::PendingSelectedDistPortResume {
                    dist_port,
                    next_route: usize::from(route_end != 0),
                    route_end,
                    senders,
                    next_sender: 0,
                }
            }
        };

        if pending.next_route < pending.route_end {
            let route = pending.next_route;
            let routes = self
                .io
                .dist_inbox_routes
                .as_ref()
                .expect("a retained busy-dist resume cursor keeps its route set");
            let (destination, notify) = routes
                .get(route)
                .expect("a retained busy-dist resume route remains in range");
            destination.push(DistEvent::ResumeDistSendersShard {
                dist_port: pending.dist_port.clone(),
            });
            notify.notify_one();
            pending.next_route += 1;
            self.io.pending_selected_dist_port_resume = Some(pending);
            return Err(event);
        }

        if let Some(sender) = pending.senders.get(pending.next_sender).cloned() {
            if self
                .kernel
                .settle_selected_dist_port_resume_sender(&sender, &pending.dist_port)
                .is_err()
            {
                self.io.pending_selected_dist_port_resume = Some(pending);
                return Err(event);
            }
            pending.next_sender += 1;
            if pending.next_sender < pending.senders.len() {
                self.io.pending_selected_dist_port_resume = Some(pending);
                return Err(event);
            }
        }
        Ok(())
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn prepare_selected_nodeup_fanout(
        &self,
        node: NodeName,
        connection_id: Option<u64>,
        is_hidden: bool,
        primary: bool,
    ) -> Result<crate::io::PendingSelectedNodeUpFanout, ()> {
        let mut subscriber_count = Some(0usize);
        self.kernel.visit_residents(|process| {
            for opts in process
                .flags
                .monitor_nodes
                .iter()
                .copied()
                .filter(|opts| opts.node_type.admits(is_hidden))
            {
                let _ = opts;
                subscriber_count = subscriber_count.and_then(|count| count.checked_add(1));
            }
        });
        let subscriber_count = subscriber_count.ok_or(())?;
        let mut subscribers = Vec::new();
        subscribers
            .try_reserve_exact(subscriber_count)
            .map_err(|_| ())?;
        self.kernel.visit_residents(|process| {
            for opts in process
                .flags
                .monitor_nodes
                .iter()
                .copied()
                .filter(|opts| opts.node_type.admits(is_hidden))
            {
                subscribers.push(crate::io::SelectedNodeUpSubscriber {
                    pid: process.pid.clone(),
                    opts,
                });
            }
        });
        debug_assert_eq!(subscribers.len(), subscriber_count);

        let route_end = if primary && self.kernel.state().scheduler_home() == Some(0) {
            self.io
                .dist_inbox_routes
                .as_ref()
                .map_or(0, |routes| routes.len())
        } else {
            0
        };
        let next_route = usize::from(route_end != 0);
        let net_kernel = if primary {
            self.env
                .atom_table
                .by_name("net_kernel")
                .and_then(|name| self.kernel.services.whereis_name(&name))
                .and_then(|registered| match registered {
                    RegName::Pid(pid) => Some(pid),
                    RegName::Port(_) => None,
                })
        } else {
            None
        };
        Ok(crate::io::PendingSelectedNodeUpFanout {
            node,
            connection_id,
            is_hidden,
            next_route,
            route_end,
            subscribers,
            next_subscriber: 0,
            net_kernel,
        })
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[allow(clippy::too_many_arguments)]
    fn prepare_selected_nodedown_fanout(
        &self,
        node: NodeName,
        cause: dreamvm_resources::DistInboxNodeDownCause,
        is_hidden: bool,
        notify_node_observers: bool,
        primary: bool,
        connection_links: &[(DreamPid, DreamPid)],
    ) -> Result<crate::io::PendingSelectedNodeDownFanout, ()> {
        let mut retained_connection_links = Vec::new();
        retained_connection_links
            .try_reserve_exact(connection_links.len())
            .map_err(|_| ())?;
        retained_connection_links.extend_from_slice(connection_links);
        let connection_links = Arc::<[(DreamPid, DreamPid)]>::from(retained_connection_links);
        let mut backstop_count = Some(0usize);
        let mut subscriber_count = Some(0usize);
        let mut node_monitor_count = Some(0usize);
        let mut pending_spawn_reply_count = Some(0usize);
        self.kernel.visit_residents(|process| {
            if let Some(rare) = process.rare_opt() {
                for remote in rare.links.iter().filter(|remote| {
                    remote.node_atom().as_str() == node.as_str()
                        && !connection_links
                            .iter()
                            .any(|(local, candidate)| local == &process.pid && candidate == *remote)
                }) {
                    let _ = remote;
                    backstop_count = backstop_count.and_then(|count| count.checked_add(1));
                }
                if notify_node_observers {
                    for watched in rare
                        .node_monitors
                        .iter()
                        .filter(|watched| watched.as_str() == node.as_str())
                    {
                        let _ = watched;
                        node_monitor_count =
                            node_monitor_count.and_then(|count| count.checked_add(1));
                    }
                }
                for state in rare
                    .dist_spawn_reply_state
                    .values()
                    .filter(|state| state.peer_node == node)
                {
                    let _ = state;
                    pending_spawn_reply_count =
                        pending_spawn_reply_count.and_then(|count| count.checked_add(1));
                }
            }
            if notify_node_observers {
                for opts in process
                    .flags
                    .monitor_nodes
                    .iter()
                    .filter(|opts| opts.node_type.admits(is_hidden))
                {
                    let _ = opts;
                    subscriber_count = subscriber_count.and_then(|count| count.checked_add(1));
                }
            }
        });
        let backstop_count = backstop_count.ok_or(())?;
        let subscriber_count = subscriber_count.ok_or(())?;
        let node_monitor_count = node_monitor_count.ok_or(())?;
        let pending_spawn_reply_count = pending_spawn_reply_count.ok_or(())?;
        let mut backstop_links = Vec::new();
        let mut subscribers = Vec::new();
        let mut node_monitors = Vec::new();
        let mut pending_spawn_replies = Vec::new();
        backstop_links
            .try_reserve_exact(backstop_count)
            .map_err(|_| ())?;
        subscribers
            .try_reserve_exact(subscriber_count)
            .map_err(|_| ())?;
        node_monitors
            .try_reserve_exact(node_monitor_count)
            .map_err(|_| ())?;
        pending_spawn_replies
            .try_reserve_exact(pending_spawn_reply_count)
            .map_err(|_| ())?;
        self.kernel.visit_residents(|process| {
            if let Some(rare) = process.rare_opt() {
                for remote in rare.links.iter().filter(|remote| {
                    remote.node_atom().as_str() == node.as_str()
                        && !connection_links
                            .iter()
                            .any(|(local, candidate)| local == &process.pid && candidate == *remote)
                }) {
                    backstop_links.push((process.pid.clone(), remote.clone()));
                }
                if notify_node_observers {
                    for _ in rare
                        .node_monitors
                        .iter()
                        .filter(|watched| watched.as_str() == node.as_str())
                    {
                        node_monitors.push(crate::io::SelectedNodeMonitorDown {
                            pid: process.pid.clone(),
                        });
                    }
                }
                pending_spawn_replies.extend(
                    rare.dist_spawn_reply_state
                        .iter()
                        .filter(|(_, state)| state.peer_node == node)
                        .map(|(request_ref, _)| crate::io::SelectedNodeDownSpawnReply {
                            requester: process.pid.clone(),
                            request_ref: request_ref.clone(),
                        }),
                );
            }
            if notify_node_observers {
                for opts in process
                    .flags
                    .monitor_nodes
                    .iter()
                    .copied()
                    .filter(|opts| opts.node_type.admits(is_hidden))
                {
                    subscribers.push(crate::io::SelectedNodeUpSubscriber {
                        pid: process.pid.clone(),
                        opts,
                    });
                }
            }
        });
        debug_assert_eq!(backstop_links.len(), backstop_count);
        debug_assert_eq!(subscribers.len(), subscriber_count);
        debug_assert_eq!(node_monitors.len(), node_monitor_count);
        debug_assert_eq!(pending_spawn_replies.len(), pending_spawn_reply_count);

        let state = self.kernel.state();
        let pending_spawn_monitor_count = state
            .pending_dist_spawn_monitors
            .iter()
            .filter(|entry| entry.peer_node == node)
            .count();
        let mut pending_spawn_monitors = Vec::new();
        pending_spawn_monitors
            .try_reserve_exact(pending_spawn_monitor_count)
            .map_err(|_| ())?;
        pending_spawn_monitors.extend(
            state
                .pending_dist_spawn_monitors
                .iter()
                .filter(|entry| entry.peer_node == node)
                .cloned(),
        );
        let pending_monitor_count = state
            .pending_dist_monitors
            .iter()
            .filter(|entry| entry.target.node_atom().as_str() == node.as_str())
            .count();
        let mut pending_monitors = Vec::new();
        pending_monitors
            .try_reserve_exact(pending_monitor_count)
            .map_err(|_| ())?;
        pending_monitors.extend(
            state
                .pending_dist_monitors
                .iter()
                .filter(|entry| entry.target.node_atom().as_str() == node.as_str())
                .cloned(),
        );
        let pending_channel_monitor_count = state
            .pending_off_vm_remote_channel_monitors
            .iter()
            .filter(|entry| entry.target.node_atom().as_str() == node.as_str())
            .count();
        let mut pending_channel_monitors = Vec::new();
        pending_channel_monitors
            .try_reserve_exact(pending_channel_monitor_count)
            .map_err(|_| ())?;
        pending_channel_monitors.extend(
            state
                .pending_off_vm_remote_channel_monitors
                .iter()
                .filter(|entry| entry.target.node_atom().as_str() == node.as_str())
                .map(|entry| entry.ref_.clone()),
        );
        let inbound_name_monitors = state
            .snapshot_selected_inbound_name_monitors_for_peer(&node)
            .map_err(|()| ())?;

        let route_end = if primary && self.kernel.state().scheduler_home() == Some(0) {
            self.io
                .dist_inbox_routes
                .as_ref()
                .map_or(0, |routes| routes.len())
        } else {
            0
        };
        let next_route = usize::from(route_end != 0);
        let net_kernel = if primary && notify_node_observers {
            self.env
                .atom_table
                .by_name("net_kernel")
                .and_then(|name| self.kernel.services.whereis_name(&name))
                .and_then(|registered| match registered {
                    RegName::Pid(pid) => Some(pid),
                    RegName::Port(_) => None,
                })
        } else {
            None
        };
        let mut noconnection = String::new();
        noconnection
            .try_reserve_exact("noconnection".len())
            .map_err(|_| ())?;
        noconnection.push_str("noconnection");
        let noconnection_result = DistSpawnReplyResult::Refused(noconnection);
        let spawn_cleanups = self
            .kernel
            .state()
            .take_selected_dist_spawn_cleanups_for_node(&node)?;
        Ok(crate::io::PendingSelectedNodeDownFanout {
            node,
            cause,
            is_hidden,
            notify_node_observers,
            primary,
            connection_links,
            next_connection_link: 0,
            next_connection_monitor: 0,
            backstop_links,
            next_backstop_link: 0,
            pending_spawn_monitors,
            next_pending_spawn_monitor: 0,
            pending_spawn_replies,
            next_pending_spawn_reply: 0,
            noconnection_result,
            spawn_cleanups,
            next_spawn_cleanup: 0,
            pending_monitors,
            next_pending_monitor: 0,
            pending_channel_monitors,
            next_pending_channel_monitor: 0,
            inbound_name_monitors,
            next_inbound_name_monitor: 0,
            next_route,
            route_end,
            subscribers,
            next_subscriber: 0,
            node_monitors,
            next_node_monitor: 0,
            net_kernel,
            incident: None,
        })
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn apply_selected_nodeup_event(
        &mut self,
        event: DistEvent,
        node: NodeName,
        connection_id: Option<u64>,
        is_hidden: bool,
        primary: bool,
    ) -> Result<(), DistEvent> {
        let mut pending = match self.io.pending_selected_nodeup.take() {
            Some(pending) => {
                assert_eq!(pending.node, node, "node-up retry changed its exact node");
                assert_eq!(
                    pending.connection_id, connection_id,
                    "node-up retry changed its connection id"
                );
                assert_eq!(
                    pending.is_hidden, is_hidden,
                    "node-up retry changed its visibility"
                );
                pending
            }
            None => {
                match self.prepare_selected_nodeup_fanout(node, connection_id, is_hidden, primary) {
                    Ok(pending) => pending,
                    Err(()) => return Err(event),
                }
            }
        };

        if pending.next_route < pending.route_end {
            let route = pending.next_route;
            let routes = self
                .io
                .dist_inbox_routes
                .as_ref()
                .expect("a retained node-up sibling cursor keeps its route set");
            let (destination, notify) = routes
                .get(route)
                .expect("a retained node-up sibling cursor remains in range");
            destination.push(DistEvent::NodeUpShard {
                node: pending.node.clone(),
                connection_id: pending.connection_id,
                is_hidden: pending.is_hidden,
            });
            notify.notify_one();
            pending.next_route += 1;
            self.io.pending_selected_nodeup = Some(pending);
            return Err(event);
        }

        if let Some(subscriber) = pending.subscribers.get(pending.next_subscriber).cloned() {
            let plan = match prepare_selected_nodeup_message_plan(
                &pending.node,
                pending.connection_id,
                pending.is_hidden,
                subscriber.opts,
            ) {
                SelectedNodeUpPlanPreparation::Ready(plan) => plan,
                SelectedNodeUpPlanPreparation::Retry => {
                    self.io.pending_selected_nodeup = Some(pending);
                    return Err(event);
                }
                SelectedNodeUpPlanPreparation::Fatal => {
                    tracing::error!(
                        target: "dreamvm_sched::distribution",
                        "selected node-up subscriber plan rejected its bounded scalar shape"
                    );
                    return Ok(());
                }
            };
            match self
                .kernel
                .publish_selected_message_build_plan(&subscriber.pid, plan, true)
            {
                Ok(outcome) => {
                    if outcome.is_some_and(|outcome| outcome.retirement_incident) {
                        tracing::error!(
                            target: "dreamvm_sched::distribution",
                            "selected node-up publication contained a retirement panic"
                        );
                    }
                    pending.next_subscriber += 1;
                    if pending.next_subscriber < pending.subscribers.len()
                        || pending.net_kernel.is_some()
                    {
                        self.io.pending_selected_nodeup = Some(pending);
                        return Err(event);
                    }
                    return Ok(());
                }
                Err(_) => {
                    self.io.pending_selected_nodeup = Some(pending);
                    return Err(event);
                }
            }
        }

        if let Some(net_kernel) = pending.net_kernel.as_ref() {
            let plan = match prepare_selected_nodeup_host_plan(&pending.node) {
                SelectedNodeUpPlanPreparation::Ready(plan) => plan,
                SelectedNodeUpPlanPreparation::Retry => {
                    self.io.pending_selected_nodeup = Some(pending);
                    return Err(event);
                }
                SelectedNodeUpPlanPreparation::Fatal => {
                    tracing::error!(
                        target: "dreamvm_sched::distribution",
                        "selected net_kernel node-up plan rejected its bounded scalar shape"
                    );
                    return Ok(());
                }
            };
            match self
                .kernel
                .publish_selected_message_build_plan(net_kernel, plan, true)
            {
                Ok(outcome) => {
                    if outcome.is_some_and(|outcome| outcome.retirement_incident) {
                        tracing::error!(
                            target: "dreamvm_sched::distribution",
                            "selected net_kernel node-up publication contained a retirement panic"
                        );
                    }
                    pending.net_kernel = None;
                }
                Err(_) => {
                    self.io.pending_selected_nodeup = Some(pending);
                    return Err(event);
                }
            }
        }
        Ok(())
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn apply_selected_nodedown_event(
        &mut self,
        event: DistEvent,
        primary: bool,
    ) -> Result<(), DistEvent> {
        let (node, cause, is_hidden, notify_node_observers) = match &event {
            DistEvent::NodeDown {
                node,
                cause,
                is_hidden,
                notify_node_observers,
                ..
            }
            | DistEvent::NodeDownShard {
                node,
                cause,
                is_hidden,
                notify_node_observers,
                ..
            } => (node.clone(), *cause, *is_hidden, *notify_node_observers),
            _ => unreachable!("selected node-down service requires its retained FIFO head"),
        };
        let connection_links: &[(DreamPid, DreamPid)] = match &event {
            DistEvent::NodeDown { link_pairs, .. } => link_pairs,
            DistEvent::NodeDownShard {
                connection_links, ..
            } => connection_links,
            _ => unreachable!("selected node-down service requires its retained FIFO head"),
        };
        let mut pending = match self.io.pending_selected_nodedown.take() {
            Some(pending) => {
                assert_eq!(pending.node, node, "node-down retry changed its exact node");
                assert_eq!(
                    pending.cause, cause,
                    "node-down retry changed its exact disconnect cause"
                );
                assert_eq!(
                    pending.is_hidden, is_hidden,
                    "node-down retry changed its visibility"
                );
                assert_eq!(
                    pending.notify_node_observers, notify_node_observers,
                    "node-down retry changed its observer disposition"
                );
                assert_eq!(
                    pending.primary, primary,
                    "node-down retry changed its scheduler role"
                );
                pending
            }
            None => match self.prepare_selected_nodedown_fanout(
                node,
                cause,
                is_hidden,
                notify_node_observers,
                primary,
                connection_links,
            ) {
                Ok(pending) => pending,
                Err(()) => return Err(event),
            },
        };

        if let Some(spawn_reply) = pending
            .pending_spawn_replies
            .get(pending.next_pending_spawn_reply)
        {
            let requester = spawn_reply.requester.clone();
            let request_ref = spawn_reply.request_ref.clone();
            if let Some(request) = self
                .kernel
                .state_mut()
                .take_selected_pending_dist_spawn_request(&requester, &request_ref)
                && let Err(incident) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(request)))
            {
                pending.retain_incident(incident);
            }
            match self.kernel.publish_selected_dist_spawn_reply(
                &requester,
                &request_ref,
                &pending.noconnection_result,
                false,
                false,
            ) {
                crate::process_kernel::SelectedDistSpawnReplyPublication::Retry => {
                    self.io.pending_selected_nodedown = Some(pending);
                    return Err(event);
                }
                crate::process_kernel::SelectedDistSpawnReplyPublication::Settled {
                    incident,
                    retirement_incident,
                }
                | crate::process_kernel::SelectedDistSpawnReplyPublication::Fatal {
                    incident,
                    retirement_incident,
                } => {
                    if let Some(incident) = incident {
                        pending.retain_incident(incident);
                    }
                    if retirement_incident {
                        tracing::error!(
                            target: "dreamvm_sched::distribution",
                            "selected node-down spawn reply contained a retirement panic"
                        );
                    }
                }
            }
            pending.next_pending_spawn_reply += 1;
            self.io.pending_selected_nodedown = Some(pending);
            return Err(event);
        }

        if pending.next_spawn_cleanup < pending.spawn_cleanups.len() {
            let cleanup = pending.spawn_cleanups[pending.next_spawn_cleanup]
                .take()
                .expect("one selected node-down cleanup slot is consumed once");
            if let Err(incident) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(cleanup)))
            {
                pending.retain_incident(incident);
            }
            pending.next_spawn_cleanup += 1;
            self.io.pending_selected_nodedown = Some(pending);
            return Err(event);
        }

        if primary {
            let connection_link = match &event {
                DistEvent::NodeDown { link_pairs, .. } => {
                    link_pairs.get(pending.next_connection_link).cloned()
                }
                _ => None,
            };
            if let Some((local, remote)) = connection_link {
                let relationship = DistEvent::Exit {
                    to: local,
                    from: remote,
                    envelope: dreamvm_resources::SelectedEtfExitEnvelope::new(
                        dreamvm_resources::SelectedEtfExitReason::Noconnection,
                        None,
                    ),
                    link_exit: true,
                };
                if self.apply_selected_dist_event(relationship).is_err() {
                    self.io.pending_selected_nodedown = Some(pending);
                    return Err(event);
                }
                pending.next_connection_link += 1;
                self.io.pending_selected_nodedown = Some(pending);
                return Err(event);
            }

            let connection_monitor = match &event {
                DistEvent::NodeDown { local_monitors, .. } => {
                    local_monitors.get(pending.next_connection_monitor).cloned()
                }
                _ => None,
            };
            if let Some((recipient, ref_, object)) = connection_monitor {
                let outcome = match recipient {
                    DistMonitorRecipient::Process(target) => {
                        let relationship = DistEvent::MonitorPExit {
                            recipient: DistMonitorRecipient::Process(target),
                            ref_,
                            from: object,
                            reason: dreamvm_resources::SelectedEtfExitReason::Noconnection,
                        };
                        self.apply_selected_dist_event(relationship).is_ok()
                    }
                    DistMonitorRecipient::ChannelAlias => settle_selected_nodedown_monitor_exit(
                        self.kernel.publish_selected_dist_channel_monitor_exit(
                            &ref_,
                            dreamvm_resources::SelectedEtfExitReason::Noconnection,
                        ),
                    ),
                };
                if !outcome {
                    self.io.pending_selected_nodedown = Some(pending);
                    return Err(event);
                }
                pending.next_connection_monitor += 1;
                self.io.pending_selected_nodedown = Some(pending);
                return Err(event);
            }
        }

        if let Some((local, remote)) = pending
            .backstop_links
            .get(pending.next_backstop_link)
            .cloned()
        {
            let relationship = DistEvent::Exit {
                to: local,
                from: remote,
                envelope: dreamvm_resources::SelectedEtfExitEnvelope::new(
                    dreamvm_resources::SelectedEtfExitReason::Noconnection,
                    None,
                ),
                link_exit: true,
            };
            if self.apply_selected_dist_event(relationship).is_err() {
                self.io.pending_selected_nodedown = Some(pending);
                return Err(event);
            }
            pending.next_backstop_link += 1;
            self.io.pending_selected_nodedown = Some(pending);
            return Err(event);
        }

        if let Some(stale) = pending
            .pending_spawn_monitors
            .get(pending.next_pending_spawn_monitor)
            .cloned()
        {
            let relationship = DistEvent::MonitorPExit {
                recipient: DistMonitorRecipient::Process(stale.watcher.clone()),
                ref_: stale.ref_.clone(),
                from: DistMonitorObject::Pid(stale.child.clone()),
                reason: dreamvm_resources::SelectedEtfExitReason::Noconnection,
            };
            if self.apply_selected_dist_event(relationship).is_err() {
                self.io.pending_selected_nodedown = Some(pending);
                return Err(event);
            }
            if !self
                .kernel
                .state_mut()
                .commit_selected_nodedown_spawn_monitor(&stale)
            {
                tracing::error!(
                    target: "dreamvm_sched::distribution",
                    "selected node-down spawn-monitor source changed before commit"
                );
            }
            pending.next_pending_spawn_monitor += 1;
            self.io.pending_selected_nodedown = Some(pending);
            return Err(event);
        }

        if let Some(stale) = pending
            .pending_monitors
            .get(pending.next_pending_monitor)
            .cloned()
        {
            if !settle_selected_nodedown_monitor_exit(
                self.kernel.publish_selected_nodedown_pending_monitor(
                    &stale,
                    dreamvm_resources::SelectedEtfExitReason::Noconnection,
                ),
            ) {
                self.io.pending_selected_nodedown = Some(pending);
                return Err(event);
            }
            if !self
                .kernel
                .state_mut()
                .commit_selected_nodedown_pending_monitor(&stale)
            {
                tracing::error!(
                    target: "dreamvm_sched::distribution",
                    "selected node-down pending-monitor source changed before commit"
                );
            }
            pending.next_pending_monitor += 1;
            self.io.pending_selected_nodedown = Some(pending);
            return Err(event);
        }

        if let Some(ref_) = pending
            .pending_channel_monitors
            .get(pending.next_pending_channel_monitor)
            .cloned()
        {
            if !settle_selected_nodedown_monitor_exit(
                self.kernel.publish_selected_dist_channel_monitor_exit(
                    &ref_,
                    dreamvm_resources::SelectedEtfExitReason::Noconnection,
                ),
            ) {
                self.io.pending_selected_nodedown = Some(pending);
                return Err(event);
            }
            pending.next_pending_channel_monitor += 1;
            self.io.pending_selected_nodedown = Some(pending);
            return Err(event);
        }

        if let Some((ref_, _target)) = pending
            .inbound_name_monitors
            .get(pending.next_inbound_name_monitor)
            .cloned()
        {
            match self
                .kernel
                .publish_selected_dist_name_demonitor(&pending.node, &ref_)
            {
                crate::process_kernel::SelectedInboundRelationshipPublication::Retry => {
                    self.io.pending_selected_nodedown = Some(pending);
                    return Err(event);
                }
                crate::process_kernel::SelectedInboundRelationshipPublication::Settled {
                    incident,
                } => {
                    if let Some(incident) = incident {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                }
            }
            pending.next_inbound_name_monitor += 1;
            self.io.pending_selected_nodedown = Some(pending);
            return Err(event);
        }

        if pending.next_route < pending.route_end {
            let route = pending.next_route;
            let routes = self
                .io
                .dist_inbox_routes
                .as_ref()
                .expect("a retained node-down sibling cursor keeps its route set");
            let (destination, notify) = routes
                .get(route)
                .expect("a retained node-down sibling cursor remains in range");
            destination.push(DistEvent::NodeDownShard {
                node: pending.node.clone(),
                cause: pending.cause,
                is_hidden: pending.is_hidden,
                notify_node_observers: pending.notify_node_observers,
                connection_links: Arc::clone(&pending.connection_links),
            });
            notify.notify_one();
            pending.next_route += 1;
            self.io.pending_selected_nodedown = Some(pending);
            return Err(event);
        }

        if let Some(subscriber) = pending.subscribers.get(pending.next_subscriber).cloned() {
            let plan = match prepare_selected_nodedown_message_plan(
                &pending.node,
                pending.cause,
                pending.is_hidden,
                subscriber.opts,
            ) {
                SelectedNodeUpPlanPreparation::Ready(plan) => plan,
                SelectedNodeUpPlanPreparation::Retry => {
                    self.io.pending_selected_nodedown = Some(pending);
                    return Err(event);
                }
                SelectedNodeUpPlanPreparation::Fatal => {
                    tracing::error!(
                        target: "dreamvm_sched::distribution",
                        "selected node-down subscriber plan rejected its bounded scalar shape"
                    );
                    pending.next_subscriber += 1;
                    self.io.pending_selected_nodedown = Some(pending);
                    return Err(event);
                }
            };
            match self
                .kernel
                .publish_selected_message_build_plan(&subscriber.pid, plan, true)
            {
                Ok(outcome) => {
                    if outcome.is_some_and(|outcome| outcome.retirement_incident) {
                        tracing::error!(
                            target: "dreamvm_sched::distribution",
                            "selected node-down publication contained a retirement panic"
                        );
                    }
                    pending.next_subscriber += 1;
                }
                Err(_) => {
                    self.io.pending_selected_nodedown = Some(pending);
                    return Err(event);
                }
            }
            self.io.pending_selected_nodedown = Some(pending);
            return Err(event);
        }

        if let Some(monitor) = pending
            .node_monitors
            .get(pending.next_node_monitor)
            .cloned()
        {
            let plan = match prepare_selected_nodedown_message_plan(
                &pending.node,
                pending.cause,
                pending.is_hidden,
                dreamvm_process::MonitorNodesOpts::BARE,
            ) {
                SelectedNodeUpPlanPreparation::Ready(plan) => plan,
                SelectedNodeUpPlanPreparation::Retry => {
                    self.io.pending_selected_nodedown = Some(pending);
                    return Err(event);
                }
                SelectedNodeUpPlanPreparation::Fatal => {
                    tracing::error!(
                        target: "dreamvm_sched::distribution",
                        "selected monitor_node plan rejected its bounded scalar shape"
                    );
                    pending.next_node_monitor += 1;
                    self.io.pending_selected_nodedown = Some(pending);
                    return Err(event);
                }
            };
            match self
                .kernel
                .publish_selected_message_build_plan(&monitor.pid, plan, true)
            {
                Ok(outcome) => {
                    if outcome.is_some_and(|outcome| outcome.retirement_incident) {
                        tracing::error!(
                            target: "dreamvm_sched::distribution",
                            "selected monitor_node publication contained a retirement panic"
                        );
                    }
                    self.kernel
                        .commit_selected_node_monitor_down(&monitor.pid, pending.node.as_atom());
                    pending.next_node_monitor += 1;
                }
                Err(_) => {
                    self.io.pending_selected_nodedown = Some(pending);
                    return Err(event);
                }
            }
            self.io.pending_selected_nodedown = Some(pending);
            return Err(event);
        }

        if let Some(net_kernel) = pending.net_kernel.as_ref() {
            let plan = match prepare_selected_nodedown_host_plan(&pending.node, pending.cause) {
                SelectedNodeUpPlanPreparation::Ready(plan) => plan,
                SelectedNodeUpPlanPreparation::Retry => {
                    self.io.pending_selected_nodedown = Some(pending);
                    return Err(event);
                }
                SelectedNodeUpPlanPreparation::Fatal => {
                    tracing::error!(
                        target: "dreamvm_sched::distribution",
                        "selected net_kernel node-down plan rejected its bounded scalar shape"
                    );
                    pending.net_kernel = None;
                    self.io.pending_selected_nodedown = Some(pending);
                    return Err(event);
                }
            };
            match self
                .kernel
                .publish_selected_message_build_plan(net_kernel, plan, true)
            {
                Ok(outcome) => {
                    if outcome.is_some_and(|outcome| outcome.retirement_incident) {
                        tracing::error!(
                            target: "dreamvm_sched::distribution",
                            "selected net_kernel node-down publication contained a retirement panic"
                        );
                    }
                    pending.net_kernel = None;
                }
                Err(_) => {
                    self.io.pending_selected_nodedown = Some(pending);
                    return Err(event);
                }
            }
            self.io.pending_selected_nodedown = Some(pending);
            return Err(event);
        }

        let mut spawn_cleanup_pending = self
            .kernel
            .state()
            .pending_dist_spawn_requests
            .iter()
            .any(|request| request.target_node == pending.node);
        if !spawn_cleanup_pending {
            self.kernel.visit_residents(|process| {
                spawn_cleanup_pending |= process.rare_opt().is_some_and(|rare| {
                    rare.dist_spawn_reply_state
                        .iter()
                        .any(|(_, state)| state.peer_node == pending.node)
                });
            });
        }
        if spawn_cleanup_pending {
            self.io.pending_selected_nodedown = Some(pending);
            return Err(event);
        }
        Ok(())
    }

    /// Publish one immutable selected distribution recipe under the exact
    /// destination root inventory.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn publish_selected_dist_message(
        &mut self,
        target: &DreamPid,
        message: dreamvm_resources::OwnedMessageEnvelope,
    ) -> Result<(), crate::process_kernel::ResidentMailboxPublicationFailure> {
        if let Some(outcome) = self
            .kernel
            .publish_selected_message_envelope(target, message, true)?
            && outcome.retirement_incident
        {
            tracing::error!(
                target: "dreamvm_sched::distribution",
                "inbound distribution publication contained a destination retirement panic"
            );
        }
        Ok(())
    }

    /// Route an inbound named-monitor cancellation to the process selected at
    /// monitor time.
    fn route_inbound_dist_name_demonitor(&mut self, target: DreamPid, mref: DreamRef) {
        if target
            .local_parts(self.kernel.state().identity_domain())
            .is_none()
        {
            return;
        }
        let routed_demonitor = CrossSchedSignal::Demonitor {
            target: target.clone(),
            mref: mref.clone(),
        };
        let routed = self.kernel.try_route_cross_sched(routed_demonitor);
        if routed {
            return;
        }
        if self
            .kernel
            .with_rescheduled_resident_mut(&target, |proc| {
                proc.push_signal(Signal::Demonitor { ref_id: mref });
                if proc.wake_eligible() {
                    proc.status = ProcessStatus::Runnable;
                }
            })
            .is_some()
        {}
    }

    fn forward_dist_event_to_current_owner(&self, event: &DistEvent) -> bool {
        let Some(target) = event.target_pid() else {
            return false;
        };
        self.forward_dist_event_to_owner(event, target)
    }

    /// Re-resolve one known target after registered-name or alias lookup.
    fn forward_dist_event_to_owner(&self, event: &DistEvent, target: &DreamPid) -> bool {
        if target
            .local_parts(self.kernel.state().identity_domain())
            .is_none()
        {
            return false;
        }
        if self.kernel.with_resident(target, |_| ()).is_some() {
            return false;
        }
        let Some(home) = self.kernel.state().inbox_owner(target) else {
            return false;
        };
        if self.kernel.state().scheduler_home() == Some(home) {
            return false;
        }
        let Some(routes) = self.io.dist_inbox_routes.as_ref() else {
            return false;
        };
        let Some((destination, notify)) = routes.get(home) else {
            return false;
        };
        destination.push(event.clone());
        notify.notify_one();
        true
    }

    /// Deliver asynchronous socket and port messages into owner mailboxes, then
    /// wake any parked owners.
    ///
    /// This is the scheduler-side half of the reader-task-to-mailbox pumps:
    ///
    /// - **Sockets:** `setopts({active, _})` arms a Tokio reader task that
    ///   pushes `SocketMessage`s onto a channel held by
    ///   `dreamvm_resources::socket_delivery`. `socket_delivery::drain` applies
    ///   the active-mode state machine (once / N / true) and returns the
    ///   deliveries; each becomes `{tcp|ssl, Socket, Data}` /
    ///   `{tcp|ssl_closed, Socket}` / `{tcp|ssl_error, Socket, Reason}`, with a
    ///   trailing `{tcp|ssl_passive, Socket}` when active:N reaches zero.
    /// - **Ports:** each `PortMessage` becomes `{Port, {data, Data}}` /
    ///   `{Port, eof}` / `{Port, {exit_status, N}}` / `{Port, closed}`.
    ///
    /// Delivery uses resident operations, which append to the mailbox without
    /// changing process status; the scheduler is the sole authority on the
    /// Waiting -> Runnable transition, so a parked owner is explicitly woken
    /// here. An owner that has already exited is
    /// simply skipped -- the message is dropped, matching OTP, where a message
    /// to a dead pid is silently discarded.
    ///
    /// OTP message shapes: sockets -- `erts/emulator/drivers/common/inet_drv.c`
    /// (`tcp_message`/`tcp_closed_message`/`tcp_error_message`/
    /// `packet_passive_message`); ports -- `erts/emulator/beam/io.c`
    /// `deliver_read_message`.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn settle_selected_os_signal_recipient(
        &mut self,
        mut pending: crate::io::PendingSelectedOsSignalFanout,
        delivery: dreamvm_resources::os_signal_inbox::SelectedOsSignalDelivery,
        prune_missing_native: bool,
    ) {
        let completed = pending
            .claim
            .as_mut()
            .expect("one selected OS-signal holder retains its front claim")
            .advance();
        if prune_missing_native && delivery.recipient().is_native() {
            self.env
                .vm_registries
                .os_signal_inbox
                .prune_subscriber(delivery.signal_name(), delivery.recipient().target());
        }
        if completed {
            pending
                .claim
                .take()
                .expect("one completed selected OS-signal holder retains its claim")
                .commit();
        } else {
            self.io.pending_selected_os_signal = Some(pending);
        }
    }

    /// Advance one bounded selected trace-delivery marker transition.
    ///
    /// Barrier fan-out and marker materialization share the origin FIFO but
    /// never a process heap. The marker route is resolved only after every
    /// physical scheduler acknowledges, so caller exit retires the completion
    /// while target exit has no effect on the already validated identity.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn drive_selected_trace_delivered(&mut self) {
        use crate::io::SelectedTraceDeliveredMarkerState;

        self.io.drive_trace_delivered_fanout();
        let Some(mut completion) = self.io.trace_delivered_completion_rx.take_front() else {
            return;
        };
        let state = completion
            .state
            .take()
            .expect("one selected trace completion retains its exact stage");
        match state {
            SelectedTraceDeliveredMarkerState::Pending(result) => {
                if result.failed.load(std::sync::atomic::Ordering::Acquire) {
                    #[cfg(feature = "test-observability")]
                    {
                        self.io.trace_delivered_observation.failed_retirements += 1;
                    }
                    return;
                }
                let route = match self
                    .kernel
                    .state()
                    .prepare_resident_delivery_route(&result.caller)
                {
                    Ok(Some(route)) => route,
                    Ok(None) => {
                        #[cfg(feature = "test-observability")]
                        {
                            self.io
                                .trace_delivered_observation
                                .missing_caller_retirements += 1;
                        }
                        return;
                    }
                    Err(()) => {
                        completion.state = Some(SelectedTraceDeliveredMarkerState::Pending(result));
                        self.io
                            .trace_delivered_completion_rx
                            .restore_front(completion);
                        return;
                    }
                };
                completion.state = Some(SelectedTraceDeliveredMarkerState::Source {
                    route,
                    source: crate::io::SelectedTraceDeliveredMessage {
                        target: result.target.clone(),
                        reference: result.reference.clone(),
                    },
                });
                self.io
                    .trace_delivered_completion_rx
                    .restore_front(completion);
            }
            SelectedTraceDeliveredMarkerState::Source { route, source } => {
                match dreamvm_nif::SelectedEncodeRecipe::try_from_owned(source) {
                    Ok(recipe) => {
                        let (owned, plan) = recipe.into_parts();
                        completion.state =
                            Some(SelectedTraceDeliveredMarkerState::Build { route, owned, plan });
                    }
                    Err(failure) => {
                        let dreamvm_nif::SelectedEncodeFailure {
                            source,
                            owned_roles,
                            rejection: _,
                        } = failure;
                        drop(owned_roles);
                        completion.state =
                            Some(SelectedTraceDeliveredMarkerState::Source { route, source });
                    }
                }
                self.io
                    .trace_delivered_completion_rx
                    .restore_front(completion);
            }
            SelectedTraceDeliveredMarkerState::Build { route, owned, plan } => {
                match dreamvm_gc::ProcessHeap::build_off_vm_owned_plan_recoverable(
                    self.kernel.state().term_domain_lease(),
                    owned,
                    plan,
                    |atom: erly_symbols::Atom| {
                        self.kernel.state().atom_table().intern(atom.as_str())
                    },
                ) {
                    Ok((message, retirement_incident)) => {
                        if retirement_incident {
                            tracing::error!(
                                target: "dreamvm_sched::trace_delivered",
                                "selected trace marker build contained a retirement panic"
                            );
                        }
                        completion.state =
                            Some(SelectedTraceDeliveredMarkerState::Owned { route, message });
                        self.io
                            .trace_delivered_completion_rx
                            .restore_front(completion);
                    }
                    Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Retry {
                        owned,
                        plan,
                    }) => {
                        completion.state =
                            Some(SelectedTraceDeliveredMarkerState::Build { route, owned, plan });
                        self.io
                            .trace_delivered_completion_rx
                            .restore_front(completion);
                    }
                    Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Fatal {
                        retirement_incident,
                    }) => {
                        if retirement_incident {
                            tracing::error!(
                                target: "dreamvm_sched::trace_delivered",
                                "selected trace marker build failed after owner commit"
                            );
                        }
                    }
                }
            }
            SelectedTraceDeliveredMarkerState::Owned { route, message } => {
                match dreamvm_process::ResidentStagedMessage::try_from_selected_system_payload(
                    message,
                ) {
                    Ok(message) => {
                        completion.state =
                            Some(SelectedTraceDeliveredMarkerState::Staged { route, message });
                    }
                    Err(message) => {
                        completion.state =
                            Some(SelectedTraceDeliveredMarkerState::Owned { route, message });
                    }
                }
                self.io
                    .trace_delivered_completion_rx
                    .restore_front(completion);
            }
            SelectedTraceDeliveredMarkerState::Staged { route, message } => {
                completion.state = Some(match route.prepare_user_message_recover(message) {
                    Ok(publication) => SelectedTraceDeliveredMarkerState::Prepared { publication },
                    Err((route, message)) => {
                        SelectedTraceDeliveredMarkerState::Staged { route, message }
                    }
                });
                self.io
                    .trace_delivered_completion_rx
                    .restore_front(completion);
            }
            SelectedTraceDeliveredMarkerState::Prepared { publication } => {
                match self.kernel.with_resident_owner(|owner| {
                    dreamvm_process::commit_prepared_resident_signal_delivery(owner, publication)
                }) {
                    Ok(true) => {
                        #[cfg(feature = "test-observability")]
                        {
                            self.io.trace_delivered_observation.markers_committed += 1;
                        }
                    }
                    Ok(false) => {}
                    Err(incident) => {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                }
            }
        }
    }

    /// Advance one bounded selected OS-signal fan-out transition.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn drive_pending_selected_os_signal(&mut self) {
        use crate::io::{
            PendingSelectedOsSignalFanout, PendingSelectedOsSignalState, SelectedOsSignalMessage,
        };

        if self.io.pending_selected_os_signal.is_none() {
            let signal_server = self
                .env
                .atom_table
                .by_name("erl_signal_server")
                .and_then(|name| self.kernel.services.whereis_name(&name))
                .and_then(|registered| match registered {
                    dreamvm_process::RegName::Pid(pid) => Some(pid),
                    dreamvm_process::RegName::Port(_) => None,
                });
            let claim = match self
                .env
                .vm_registries
                .os_signal_inbox
                .claim_front(signal_server)
            {
                Ok(Some(claim)) => claim,
                Ok(None) | Err(_) => return,
            };
            self.io.pending_selected_os_signal = Some(PendingSelectedOsSignalFanout {
                claim: Some(claim),
                state: None,
            });
        }

        let mut pending = self
            .io
            .pending_selected_os_signal
            .take()
            .expect("one selected OS-signal holder was observed");
        let Some(state) = pending.state.take() else {
            let delivery = pending
                .claim
                .as_ref()
                .expect("one selected OS-signal holder retains its front claim")
                .current();
            let Some(delivery) = delivery else {
                pending
                    .claim
                    .take()
                    .expect("one empty selected OS-signal fan-out retains its claim")
                    .commit();
                return;
            };
            let signal = match self.env.atom_table.by_name(delivery.signal_name()) {
                Some(signal) => signal,
                None => match self.env.atom_table.intern(delivery.signal_name()) {
                    Ok(signal) => signal,
                    Err(_) => {
                        self.io.pending_selected_os_signal = Some(pending);
                        return;
                    }
                },
            };
            pending.state = Some(PendingSelectedOsSignalState::Source {
                delivery,
                source: SelectedOsSignalMessage {
                    signal: signal.atom().clone(),
                },
            });
            self.io.pending_selected_os_signal = Some(pending);
            return;
        };

        match state {
            PendingSelectedOsSignalState::Source { delivery, source } => {
                let route = match self
                    .kernel
                    .state()
                    .prepare_resident_delivery_route(delivery.recipient().target())
                {
                    Ok(Some(route)) => route,
                    Ok(None) => {
                        self.settle_selected_os_signal_recipient(pending, delivery, true);
                        return;
                    }
                    Err(()) => {
                        pending.state =
                            Some(PendingSelectedOsSignalState::Source { delivery, source });
                        self.io.pending_selected_os_signal = Some(pending);
                        return;
                    }
                };
                match dreamvm_nif::SelectedEncodeRecipe::try_from_owned(source) {
                    Ok(recipe) => {
                        let (owned, plan) = recipe.into_parts();
                        pending.state = Some(PendingSelectedOsSignalState::Build {
                            delivery,
                            route,
                            owned,
                            plan,
                        });
                    }
                    Err(failure) => {
                        let dreamvm_nif::SelectedEncodeFailure {
                            source,
                            owned_roles,
                            rejection: _,
                        } = failure;
                        drop(owned_roles);
                        pending.state =
                            Some(PendingSelectedOsSignalState::Source { delivery, source });
                    }
                }
                self.io.pending_selected_os_signal = Some(pending);
            }
            PendingSelectedOsSignalState::Build {
                delivery,
                route,
                owned,
                plan,
            } => match dreamvm_gc::ProcessHeap::build_off_vm_owned_plan_recoverable(
                self.kernel.state().term_domain_lease(),
                owned,
                plan,
                |atom: erly_symbols::Atom| self.kernel.state().atom_table().intern(atom.as_str()),
            ) {
                Ok((message, retirement_incident)) => {
                    if retirement_incident {
                        tracing::error!(
                            target: "dreamvm_sched::os_signal",
                            "selected OS-signal build contained a retirement panic"
                        );
                    }
                    pending.state = Some(PendingSelectedOsSignalState::Owned {
                        delivery,
                        route,
                        message,
                    });
                    self.io.pending_selected_os_signal = Some(pending);
                }
                Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Retry { owned, plan }) => {
                    pending.state = Some(PendingSelectedOsSignalState::Build {
                        delivery,
                        route,
                        owned,
                        plan,
                    });
                    self.io.pending_selected_os_signal = Some(pending);
                }
                Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Fatal {
                    retirement_incident,
                }) => {
                    if retirement_incident {
                        tracing::error!(
                            target: "dreamvm_sched::os_signal",
                            "selected OS-signal materialization failed after owner commit"
                        );
                    }
                    self.settle_selected_os_signal_recipient(pending, delivery, false);
                }
            },
            PendingSelectedOsSignalState::Owned {
                delivery,
                route,
                message,
            } => match dreamvm_process::ResidentStagedMessage::try_from_selected_system_payload(
                message,
            ) {
                Ok(message) => {
                    pending.state = Some(PendingSelectedOsSignalState::Staged {
                        delivery,
                        route,
                        message,
                    });
                    self.io.pending_selected_os_signal = Some(pending);
                }
                Err(message) => {
                    pending.state = Some(PendingSelectedOsSignalState::Owned {
                        delivery,
                        route,
                        message,
                    });
                    self.io.pending_selected_os_signal = Some(pending);
                }
            },
            PendingSelectedOsSignalState::Staged {
                delivery,
                route,
                message,
            } => match route.prepare_user_message_recover(message) {
                Ok(publication) => {
                    pending.state = Some(PendingSelectedOsSignalState::Prepared {
                        delivery,
                        publication,
                    });
                    self.io.pending_selected_os_signal = Some(pending);
                }
                Err((route, message)) => {
                    pending.state = Some(PendingSelectedOsSignalState::Staged {
                        delivery,
                        route,
                        message,
                    });
                    self.io.pending_selected_os_signal = Some(pending);
                }
            },
            PendingSelectedOsSignalState::Prepared {
                delivery,
                publication,
            } => {
                let outcome = self.kernel.with_resident_owner(|owner| {
                    dreamvm_process::commit_prepared_resident_signal_delivery(owner, publication)
                });
                match outcome {
                    Ok(true) => self.settle_selected_os_signal_recipient(pending, delivery, false),
                    Ok(false) => self.settle_selected_os_signal_recipient(pending, delivery, true),
                    Err(incident) => {
                        // Message and routed wake commit before the only
                        // fallible callback. Do not replay an accepted signal.
                        crate::host_attachment::retire_panic_contained(incident);
                        self.settle_selected_os_signal_recipient(pending, delivery, false);
                    }
                }
            }
        }
    }

    pub(crate) fn deliver_async_io_messages(&mut self) {
        #[cfg(feature = "term-heap-kernel-migration")]
        self.deliver_selected_pg_notifications();

        // Multi-scheduler correctness: the socket-delivery registry and the
        // inet_async inbox are per-VM (shared across the N scheduler threads),
        // but every socket-owning / accept-awaiting process lives in exactly
        // one scheduler's Store. Both drains are destructive, so a scheduler
        // that consumed a delivery for a process it does not own would drop the
        // message (owner absent from its local Store) and the data would be
        // lost forever. The connection would hang and never reach the app.
        //
        // Each scheduler therefore takes only the deliveries whose owner is
        // present in its own Store, leaving the rest queued for the
        // owning scheduler's next slot. We filter on resident membership
        // (actual residency) rather than `home_is_local` because a process is
        // created on the scheduler running the spawning code, which need not be
        // the home the modulo resolver names. Residency is the authoritative
        // truth; the resolver is only a routing hint that can disagree with it
        // for a locally spawned child. In a single-scheduler VM, every local pid
        // resides in the one Store, so the filter keeps every delivery.
        //
        // The table borrow lives only for the duration of each `drain_where`
        // call (it returns an owned Vec), so the loop bodies below are free to
        // re-borrow `self` mutably for mailbox delivery.

        // Socket deliveries.
        let kernel = &self.kernel;
        #[cfg(feature = "term-heap-kernel-migration")]
        let mut socket_deliveries = match self.io.pending_selected_socket_deliveries.take() {
            Some(pending) => pending,
            None => crate::io::PendingSelectedSocketDeliveries::from_drained(
                self.env.socket_delivery_registry.drain_where(|owner| {
                    owner
                        .local_parts(kernel.state().identity_domain())
                        .is_some()
                        && kernel.contains_resident(owner)
                }),
            ),
        };
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let mut socket_deliveries = self
            .env
            .socket_delivery_registry
            .drain_where(|owner| {
                owner
                    .local_parts(kernel.state().identity_domain())
                    .is_some()
                    && kernel.contains_resident(owner)
            })
            .into_iter();
        loop {
            let Some(delivery) = socket_deliveries.next() else {
                break;
            };
            let owner = delivery.owner.clone();
            // Task D (active-mode owner-check): if the controlling process has
            // already exited, drop the delivery. The socket itself was closed by
            // `close_owned_sockets_for_owner` on the owner's exit path; the
            // dangling delivery is a race between the reader task queuing a
            // message and the scheduler's drain running after the exit sweep.
            // OTP drops messages to dead pids silently (matching the port loop
            // below). We do NOT attempt to close the socket here again --
            // the exit path already did it; `close_owned_sockets_for_owner` is
            // idempotent but the extra O(n) scan on every dead-owner delivery
            // is not worth it.
            //
            // OTP reference: `inet_drv.c` -- the driver's output callback
            // checks that the port's connected process is alive before sending.
            if self.kernel.with_resident(&owner, |_| ()).is_none() {
                continue;
            }

            #[cfg(feature = "term-heap-kernel-migration")]
            if matches!(&delivery.message, socket_delivery::SocketMessage::Passive) {
                let should_wake = self
                    .kernel
                    .with_resident(&owner, dreamvm_process::Process::wake_eligible)
                    .unwrap_or(false);
                let builder =
                    match socket_delivery::SelectedDeferredSocketPassiveBuilder::try_from_delivery(
                        &delivery,
                    ) {
                        Ok(builder) => builder,
                        Err(()) => {
                            socket_deliveries.restore_front(delivery);
                            self.io.pending_selected_socket_deliveries = Some(socket_deliveries);
                            break;
                        }
                    };
                match self
                    .kernel
                    .install_selected_socket_passive_delivery(&owner, builder)
                {
                    crate::process_kernel::SelectedSocketDataAdmission::Installed => {
                        if should_wake && let Some(owner) = self.kernel.resident_pid(&owner) {
                            let _ = self.kernel.nominate_pending_resident_service(
                                &owner,
                                0,
                                dreamvm_timer::now_ms(),
                            );
                        }
                    }
                    crate::process_kernel::SelectedSocketDataAdmission::Absent => {}
                    crate::process_kernel::SelectedSocketDataAdmission::Retry => {
                        socket_deliveries.restore_front(delivery);
                        self.io.pending_selected_socket_deliveries = Some(socket_deliveries);
                        break;
                    }
                }
                continue;
            }

            #[cfg(feature = "term-heap-kernel-migration")]
            if matches!(&delivery.message, socket_delivery::SocketMessage::Data(_)) {
                let should_wake = self
                    .kernel
                    .with_resident(&owner, dreamvm_process::Process::wake_eligible)
                    .unwrap_or(false);
                let builder =
                    match socket_delivery::SelectedDeferredSocketDataBuilder::try_from_delivery(
                        &delivery,
                    ) {
                        Ok(builder) => builder,
                        Err(()) => {
                            socket_deliveries.restore_front(delivery);
                            self.io.pending_selected_socket_deliveries = Some(socket_deliveries);
                            break;
                        }
                    };
                match self
                    .kernel
                    .install_selected_socket_data_delivery(&owner, builder)
                {
                    crate::process_kernel::SelectedSocketDataAdmission::Installed => {
                        if should_wake && let Some(owner) = self.kernel.resident_pid(&owner) {
                            let _ = self.kernel.nominate_pending_resident_service(
                                &owner,
                                0,
                                dreamvm_timer::now_ms(),
                            );
                        }
                    }
                    crate::process_kernel::SelectedSocketDataAdmission::Absent => {}
                    crate::process_kernel::SelectedSocketDataAdmission::Retry => {
                        socket_deliveries.restore_front(delivery);
                        self.io.pending_selected_socket_deliveries = Some(socket_deliveries);
                        break;
                    }
                }
                continue;
            }

            #[cfg(feature = "term-heap-kernel-migration")]
            if matches!(
                &delivery.message,
                socket_delivery::SocketMessage::Datagram { .. }
            ) {
                let should_wake = self
                    .kernel
                    .with_resident(&owner, dreamvm_process::Process::wake_eligible)
                    .unwrap_or(false);
                let builder =
                    match socket_delivery::SelectedDeferredSocketDatagramBuilder::try_from_delivery(
                        &delivery,
                    ) {
                        Ok(builder) => builder,
                        Err(()) => {
                            socket_deliveries.restore_front(delivery);
                            self.io.pending_selected_socket_deliveries = Some(socket_deliveries);
                            break;
                        }
                    };
                match self
                    .kernel
                    .install_selected_socket_datagram_delivery(&owner, builder)
                {
                    crate::process_kernel::SelectedSocketDataAdmission::Installed => {
                        if should_wake && let Some(owner) = self.kernel.resident_pid(&owner) {
                            let _ = self.kernel.nominate_pending_resident_service(
                                &owner,
                                0,
                                dreamvm_timer::now_ms(),
                            );
                        }
                    }
                    crate::process_kernel::SelectedSocketDataAdmission::Absent => {}
                    crate::process_kernel::SelectedSocketDataAdmission::Retry => {
                        socket_deliveries.restore_front(delivery);
                        self.io.pending_selected_socket_deliveries = Some(socket_deliveries);
                        break;
                    }
                }
                continue;
            }

            #[cfg(feature = "term-heap-kernel-migration")]
            if matches!(
                &delivery.message,
                socket_delivery::SocketMessage::Sctp { .. }
            ) {
                let should_wake = self
                    .kernel
                    .with_resident(&owner, dreamvm_process::Process::wake_eligible)
                    .unwrap_or(false);
                let builder =
                    match socket_delivery::SelectedDeferredSocketSctpBuilder::try_from_delivery(
                        &delivery,
                    ) {
                        Ok(builder) => builder,
                        Err(()) => {
                            socket_deliveries.restore_front(delivery);
                            self.io.pending_selected_socket_deliveries = Some(socket_deliveries);
                            break;
                        }
                    };
                match self
                    .kernel
                    .install_selected_socket_sctp_delivery(&owner, builder)
                {
                    crate::process_kernel::SelectedSocketDataAdmission::Installed => {
                        if should_wake && let Some(owner) = self.kernel.resident_pid(&owner) {
                            let _ = self.kernel.nominate_pending_resident_service(
                                &owner,
                                0,
                                dreamvm_timer::now_ms(),
                            );
                        }
                    }
                    crate::process_kernel::SelectedSocketDataAdmission::Absent => {}
                    crate::process_kernel::SelectedSocketDataAdmission::Retry => {
                        socket_deliveries.restore_front(delivery);
                        self.io.pending_selected_socket_deliveries = Some(socket_deliveries);
                        break;
                    }
                }
                continue;
            }

            #[cfg(feature = "term-heap-kernel-migration")]
            if matches!(
                &delivery.message,
                socket_delivery::SocketMessage::PortData { .. }
            ) {
                let should_wake = self
                    .kernel
                    .with_resident(&owner, dreamvm_process::Process::wake_eligible)
                    .unwrap_or(false);
                let builder =
                    match socket_delivery::SelectedDeferredSocketPortDataBuilder::try_from_delivery(
                        &delivery,
                    ) {
                        Ok(builder) => builder,
                        Err(()) => {
                            socket_deliveries.restore_front(delivery);
                            self.io.pending_selected_socket_deliveries = Some(socket_deliveries);
                            break;
                        }
                    };
                match self
                    .kernel
                    .install_selected_socket_port_data_delivery(&owner, builder)
                {
                    crate::process_kernel::SelectedSocketDataAdmission::Installed => {
                        if should_wake && let Some(owner) = self.kernel.resident_pid(&owner) {
                            let _ = self.kernel.nominate_pending_resident_service(
                                &owner,
                                0,
                                dreamvm_timer::now_ms(),
                            );
                        }
                    }
                    crate::process_kernel::SelectedSocketDataAdmission::Absent => {}
                    crate::process_kernel::SelectedSocketDataAdmission::Retry => {
                        socket_deliveries.restore_front(delivery);
                        self.io.pending_selected_socket_deliveries = Some(socket_deliveries);
                        break;
                    }
                }
                continue;
            }

            #[cfg(feature = "term-heap-kernel-migration")]
            if matches!(
                &delivery.message,
                socket_delivery::SocketMessage::Framed { .. }
            ) {
                let should_wake = self
                    .kernel
                    .with_resident(&owner, dreamvm_process::Process::wake_eligible)
                    .unwrap_or(false);
                let builder =
                    match socket_delivery::SelectedDeferredSocketFramedBuilder::try_from_delivery(
                        &delivery,
                    ) {
                        Ok(builder) => builder,
                        Err(()) => {
                            socket_deliveries.restore_front(delivery);
                            self.io.pending_selected_socket_deliveries = Some(socket_deliveries);
                            break;
                        }
                    };
                match self
                    .kernel
                    .install_selected_socket_framed_delivery(&owner, builder)
                {
                    crate::process_kernel::SelectedSocketDataAdmission::Installed => {
                        if should_wake && let Some(owner) = self.kernel.resident_pid(&owner) {
                            let _ = self.kernel.nominate_pending_resident_service(
                                &owner,
                                0,
                                dreamvm_timer::now_ms(),
                            );
                        }
                    }
                    crate::process_kernel::SelectedSocketDataAdmission::Absent => {}
                    crate::process_kernel::SelectedSocketDataAdmission::Retry => {
                        socket_deliveries.restore_front(delivery);
                        self.io.pending_selected_socket_deliveries = Some(socket_deliveries);
                        break;
                    }
                }
                continue;
            }

            #[cfg(feature = "term-heap-kernel-migration")]
            if matches!(
                &delivery.message,
                socket_delivery::SocketMessage::FramedList(_)
            ) {
                let should_wake = self
                    .kernel
                    .with_resident(&owner, dreamvm_process::Process::wake_eligible)
                    .unwrap_or(false);
                let builder =
                    match socket_delivery::SelectedDeferredSocketListBuilder::try_from_delivery(
                        &delivery,
                    ) {
                        Ok(builder) => builder,
                        Err(()) => {
                            socket_deliveries.restore_front(delivery);
                            self.io.pending_selected_socket_deliveries = Some(socket_deliveries);
                            break;
                        }
                    };
                match self
                    .kernel
                    .install_selected_socket_list_delivery(&owner, builder)
                {
                    crate::process_kernel::SelectedSocketDataAdmission::Installed => {
                        if should_wake && let Some(owner) = self.kernel.resident_pid(&owner) {
                            let _ = self.kernel.nominate_pending_resident_service(
                                &owner,
                                0,
                                dreamvm_timer::now_ms(),
                            );
                        }
                    }
                    crate::process_kernel::SelectedSocketDataAdmission::Absent => {}
                    crate::process_kernel::SelectedSocketDataAdmission::Retry => {
                        socket_deliveries.restore_front(delivery);
                        self.io.pending_selected_socket_deliveries = Some(socket_deliveries);
                        break;
                    }
                }
                continue;
            }

            // `{packet,http}` list-mode fields may be arbitrarily large. Keep
            // their parsed bytes off-heap and reserve this delivery's exact
            // inbox position; the owner builds at most one bounded charlist
            // slice each time it is scheduled. `http_bin` remains the direct
            // binary path below.
            #[cfg(feature = "term-heap-kernel-migration")]
            if let socket_delivery::SocketMessage::FramedHttp {
                parsed,
                binary: false,
            } = &delivery.message
            {
                let should_wake = self
                    .kernel
                    .with_resident(&owner, dreamvm_process::Process::wake_eligible)
                    .unwrap_or(false);
                match self.kernel.install_selected_http_delivery(
                    &owner,
                    parsed.clone(),
                    delivery.socket.clone(),
                    delivery.kind,
                    delivery.emit_passive,
                ) {
                    crate::process_kernel::SelectedSocketDataAdmission::Installed => {
                        if should_wake {
                            // The same Service authority advances BEAM,
                            // taskless, and RustHost owners. The
                            // arrival-positioned placeholder is already
                            // visible before this wake becomes observable.
                            if let Some(owner) = self.kernel.resident_pid(&owner) {
                                let _ = self.kernel.nominate_pending_resident_service(
                                    &owner,
                                    0,
                                    dreamvm_timer::now_ms(),
                                );
                            }
                        }
                    }
                    crate::process_kernel::SelectedSocketDataAdmission::Absent => {}
                    crate::process_kernel::SelectedSocketDataAdmission::Retry => {
                        socket_deliveries.restore_front(delivery);
                        self.io.pending_selected_socket_deliveries = Some(socket_deliveries);
                        break;
                    }
                }
                continue;
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            if let socket_delivery::SocketMessage::FramedHttp {
                parsed,
                binary: true,
            } = &delivery.message
            {
                // `http_bin` has no unbounded cons spine, but it still enters
                // through the same destination-owned selected publication as
                // every other resident mailbox value. Prepare the optional
                // passive notification before the data becomes visible, then
                // defer the wake until the final adjacent publication.
                let data =
                    dreamvm_resources::http_delivery::prepare_selected_http_bin_message_plan(
                        parsed,
                        &delivery.socket,
                        delivery.kind,
                    )
                    .expect("active http_bin data plan is allocation-complete");
                let passive = delivery
                    .emit_passive
                    .then(|| {
                        dreamvm_resources::http_delivery::prepare_selected_http_passive_plan(
                            &delivery.socket,
                            delivery.kind,
                        )
                    })
                    .transpose()
                    .expect("active http_bin passive plan is allocation-complete");
                self.kernel
                    .publish_selected_message_build_plan(&owner, data, passive.is_none())
                    .expect("active http_bin data publishes under its destination owner");
                if let Some(passive) = passive {
                    self.kernel
                        .publish_selected_message_build_plan(&owner, passive, true)
                        .expect(
                            "active http_bin passive notice follows its destination-owned data",
                        );
                }
                continue;
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            if matches!(
                &delivery.message,
                socket_delivery::SocketMessage::Closed | socket_delivery::SocketMessage::Error(_)
            ) {
                let plan = socket_delivery::prepare_selected_socket_terminal_plan(
                    &delivery.message,
                    &delivery.socket,
                    delivery.kind,
                )
                .expect("selected socket terminal plan is allocation-complete")
                .expect("closed and error are selected socket terminal variants");
                self.kernel
                    .publish_selected_message_build_plan(&owner, plan, true)
                    .expect("selected socket terminal publishes under its destination owner");
                continue;
            }
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            if let socket_delivery::SocketMessage::FramedHttp {
                parsed,
                binary: false,
            } = &delivery.message
            {
                let (should_wake, off_heap) = self
                    .kernel
                    .with_resident(&owner, |process| {
                        (
                            process.wake_eligible(),
                            process.deferred_message_stored_off_heap(),
                        )
                    })
                    .unwrap_or((false, false));
                self.kernel.with_resident_mut(&owner, |process| {
                    process.push_deferred_message_builder(Box::new(
                        dreamvm_resources::http_delivery::DeferredHttpMessageBuilder::new(
                            parsed.clone(),
                            delivery.socket_term,
                            delivery.kind,
                            delivery.emit_passive,
                            off_heap,
                        ),
                    ));
                });
                if should_wake {
                    // Route through the unified wake drain: ordinary BEAM
                    // owners become runnable, while a mailbox-aware fiber gets
                    // bounded native construction without scheduling its
                    // synthetic bytecode tail.
                    if let Some(owner) = self.kernel.resident_pid(&owner) {
                        self.kernel.queue_wakeup(owner);
                    }
                }
                continue;
            }
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            {
                // #47: build the active-delivery term on the OWNER's young
                // `Region` so a `{mode, list}` charlist (a `FramedList` frame or
                // a `Datagram` list datagram, both consed inside `message_term`)
                // is GC-reclaimable instead of off-slot immortal `Box`-RAII.
                // The owner is not running (we hold its table), so the bump is
                // race-free; cleared right after the build.
                // `deliver_to_mailbox` -> `copy_message_home` then re-homes the
                // message into the same region, a bounded, reclaimable transient
                // exactly as the trap-resume path does.
                #[cfg(feature = "unsafe-arena")]
                #[allow(unsafe_code)]
                let arena_guard = self.kernel.with_resident_mut(&owner, |process| {
                    // SAFETY: the parked owner remains owner-held through this
                    // message build and the guard drops before delivery can exit
                    // it.
                    unsafe { process.heap.install_arena() }
                });
                let msg = socket_delivery::message_term(&delivery, |name| self.intern_atom(name));
                #[cfg(feature = "unsafe-arena")]
                drop(arena_guard);
                self.deliver_to_mailbox(&owner, msg);
                if delivery.emit_passive {
                    let passive =
                        socket_delivery::passive_term(&delivery, |name| self.intern_atom(name));
                    self.deliver_to_mailbox(&owner, passive);
                }
            }
        }

        // `prim_inet:async_accept/2` completions.
        //
        // Each `PidMessage` carries a fully-formed
        // `{inet_async, ListenSocket, Ref, Result}` term and the destination
        // pid. Deliver it the same way as active-mode socket messages: push
        // into the mailbox and wake a parked owner. Dead-pid delivery is
        // silently skipped (same policy as sockets and ports).
        //
        // OTP shape: `inet_drv.c` `async_reply` ->
        // `{inet_async, ListenSocket, Ref, {ok, AcceptedSocket} | {error, Reason}}`.
        let kernel = &self.kernel;
        let completions = self.env.native_message_inbox.drain_where(|to| {
            to.local_parts(kernel.state().identity_domain()).is_some()
                && kernel.contains_resident(to)
        });
        for completion in completions {
            let owner = completion.to;
            if self.kernel.with_resident(&owner, |_| ()).is_none() {
                continue; // owner exited before completion; drop silently
            }
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            self.deliver_to_mailbox(&owner, completion.msg.into_term());
            #[cfg(feature = "term-heap-kernel-migration")]
            self.kernel
                .publish_selected_message_envelope(&owner, completion.message, true)
                .expect("a selected native message publishes under its destination owner");
        }

        // Emulator-service messages addressed to a local registered name.
        //
        // The producer cannot read scheduler-owned process state, so name
        // resolution happens here. Each sibling scheduler takes only messages
        // whose current registered pid it owns; this preserves per-VM and
        // multi-scheduler isolation while giving native BIFs the equivalent of
        // `enif_send` to a system process. The modern socket host uses the
        // exact OTP registry protocol (`{'$socket', add|del, Socket}`).
        let kernel = &self.kernel;
        let services = &self.kernel.services;
        let registered = self
            .env
            .native_message_inbox
            .drain_registered_where(|name| {
                matches!(
                    services.whereis_name(&AtomIndex::pack(name.clone(), 0, 0)),
                    Some(RegName::Pid(pid)) if kernel.contains_resident(&pid)
                )
            });
        for message in registered {
            let name = AtomIndex::pack(message.to, 0, 0);
            let Some(RegName::Pid(owner)) = self.kernel.services.whereis_name(&name) else {
                continue;
            };
            if self.kernel.with_resident(&owner, |_| ()).is_some() {
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                self.deliver_to_mailbox(&owner, message.msg.into_term());
                #[cfg(feature = "term-heap-kernel-migration")]
                self.kernel
                    .publish_selected_message_envelope(&owner, message.message, true)
                    .expect("a selected registered message publishes under its destination owner");
            }
        }

        // Port deliveries.
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        if self.io.port_table.has_pending_messages() {
            let port_msgs = self.io.port_table.drain_port_messages();
            for (port, owner_pid, msg) in port_msgs {
                if owner_pid
                    .local_parts(self.kernel.services.identity_domain())
                    .is_none()
                {
                    continue;
                }
                let owner = owner_pid;
                // Skip if the owner has already exited.
                if self.kernel.with_resident(&owner, |_| ()).is_none() {
                    // The port may still be lingering after a natural EOF whose
                    // owner has since died; drop its table entry so it does not
                    // leak. (`close_ports_for_owner` already ran on owner exit for
                    // ports that were still open then, but an EOF event can arrive
                    // a slot later.)
                    if matches!(msg, PortMessage::Exit) {
                        let _ = self.kernel.services.unregister_port(&port);
                        let _ = self.io.port_table.remove_port(&port);
                    }
                    continue;
                }
                match msg {
                    // Natural child EOF without the `eof` option: the port
                    // terminates and the owner receives a port-exit *signal*, not a
                    // mailbox tuple. OTP: `erts_deliver_port_exit(prt,
                    // prt->common.id, am_normal, 0, 0)` (`io.c`).
                    PortMessage::Exit => {
                        // Over a link that is still there, and nowhere else.
                        // `erts_deliver_port_exit` propagates a port's death by
                        // walking `ERTS_P_LINKS(prt)`, and `erlang:unlink(Port)`
                        // empties that tree -- so an owner that unlinked hears
                        // nothing when the child later reaches EOF.
                        if self.io.port_table.owner_linked(&port).unwrap_or(true) {
                            self.deliver_port_exit_signal(&port, &owner, ExitReason::Normal);
                        }
                        // The terminated port leaves the table (OTP `terminate_port`).
                        let _ = self.kernel.services.unregister_port(&port);
                        let _ = self.io.port_table.remove_port(&port);
                    }
                    other => {
                        let binary_mode = self
                            .io
                            .port_table
                            .get(&port)
                            .ok()
                            .flatten()
                            .map(|p| p.binary_mode)
                            .or_else(|| {
                                self.io
                                    .port_table
                                    .ram_file_binary_mode(&port)
                                    .ok()
                                    .flatten()
                            })
                            .unwrap_or(false);
                        let port_term = Term::port(port.clone());
                        // #47/#53: build the port message term on the OWNER's
                        // young `Region` so a `{mode, list}` `{Port, {data,
                        // Charlist}}` (or a `ram_file` list reply) conses
                        // GC-reclaimable instead of off-slot immortal `Box`-RAII,
                        // mirroring the active-socket owner-region install above.
                        // The owner is parked (we hold its table), so the bump is
                        // race-free; cleared right after the build.
                        #[cfg(feature = "unsafe-arena")]
                        #[allow(unsafe_code)]
                        let arena_guard = self.kernel.with_resident_mut(&owner, |process| {
                            // SAFETY: the parked owner remains owner-held
                            // through this message build.
                            unsafe { process.heap.install_arena() }
                        });
                        let msg_term = self.port_message_term(&port_term, &other, binary_mode);
                        #[cfg(feature = "unsafe-arena")]
                        drop(arena_guard);
                        self.deliver_to_mailbox(&owner, msg_term);
                    }
                }
            }
        }
        #[cfg(feature = "term-heap-kernel-migration")]
        if self.io.port_table.has_pending_messages() {
            let mut deliveries = match self.io.port_table.guard_port_deliveries() {
                Ok(deliveries) => deliveries,
                Err(_) => return,
            };
            loop {
                let Some(front) = deliveries.front() else {
                    break;
                };
                let (port, owner, binary_mode, _owner_linked, message) = front.parts();
                if matches!(message, PortMessage::Exit) {
                    let port_identity = port.clone();
                    let route = match self.kernel.prepare_selected_natural_port_exit(
                        owner,
                        &port_identity,
                        _owner_linked,
                    ) {
                        Ok(route) => route,
                        Err(()) => break,
                    };
                    let (delivery, removal) = match deliveries.commit_natural_exit_front() {
                        Ok(Some(committed)) => committed,
                        Ok(None) | Err(_) => break,
                    };
                    let (removed, port_data) = removal.into_parts();
                    if removed {
                        let _ = self.kernel.services.unregister_port(&port_identity);
                    }
                    if let Some(route) = route
                        && let Err(incident) = self.kernel.commit_selected_natural_port_exit(route)
                    {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                    if let Err(incident) =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(port_data)))
                    {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                    if let Err(incident) = delivery.retire() {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                    continue;
                }
                let plan = match dreamvm_port::prepare_selected_port_message_plan(
                    port,
                    message,
                    binary_mode,
                ) {
                    Ok(plan) => plan,
                    Err(_) => break,
                };
                let owner = owner.clone();
                let publication = match self
                    .kernel
                    .publish_selected_message_build_plan(&owner, plan, true)
                {
                    Ok(publication) => publication,
                    Err(_) => break,
                };
                let delivery = deliveries
                    .commit_front()
                    .expect("one prepared selected port delivery remains at the front");
                if publication
                    .as_ref()
                    .is_some_and(|outcome| outcome.retirement_incident)
                {
                    tracing::error!(
                        target: "dreamvm_sched::port_delivery",
                        "port mailbox publication contained a destination retirement panic"
                    );
                }
                if let Err(incident) = delivery.retire() {
                    crate::host_attachment::retire_panic_contained(incident);
                }
            }
        }

        // --- OS signals (os:set_signal/2 with handle) ---
        //
        // Tokio watcher tasks (spawned by the `os:set_signal/2` BIF) push the
        // signal atom name into `os_signal_inbox` whenever the OS delivers the
        // signal. Here we drain the inbox and forward each event as
        // `{notify, SignalAtom}` to the `erl_signal_server` named process.
        //
        // OTP shape: `erts/emulator/sys/unix/sys.c::signal_notify_requested`
        // sends `{notify, type}` to `erl_signal_server`. `gen_event:handle_event`
        // then fans the event out to registered handlers (e.g. `prim_tty_sighandler`).
        //
        // If `erl_signal_server` is not yet registered (early boot or no kernel
        // app), the messages are silently dropped -- matching OTP's own guard
        // in `signal_notify_requested` (`erts_whereis_name_to_id` check).
        // Arm any OS-signal watchers requested by native `Env::trap_signal`
        // subscriptions. The scheduler owns the tokio `Handle`; the
        // interpreter slot that ran the verb does not, so the verb recorded the
        // request and we arm the same `os:set_signal` producer here. Idempotent
        // per VM and signal. The pending list is empty on the overwhelming
        // common slot (a cheap `mem::take`).
        for sig_name in self.kernel.state_mut().take_pending_signal_arms() {
            dreamvm_bif_erlang::arm_signal_watcher(&sig_name, Arc::clone(&self.env.vm_registries));
        }
        #[cfg(feature = "term-heap-kernel-migration")]
        self.drive_pending_selected_os_signal();
        #[cfg(feature = "term-heap-kernel-migration")]
        self.drive_selected_trace_delivered();
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        if self.env.vm_registries.os_signal_inbox.has_pending() {
            for event in self.env.vm_registries.os_signal_inbox.drain() {
                // Intern the signal atom name (e.g. "sigwinch") into the VM atom table.
                let signal_atom_idx = match self.env.atom_table.by_name(&event.signal_name) {
                    Some(idx) => idx,
                    None => {
                        let Ok(idx) = self.env.atom_table.intern(&event.signal_name) else {
                            continue; // atom table full; drop silently
                        };
                        idx
                    }
                };
                // `erl_signal_server` (BEAM-compat, UNCHANGED): `{notify, type}`
                // to the registered process, silently dropped if not yet up
                // (early boot / no kernel app) -- OTP's own
                // `erts_whereis_name_to_id` guard.
                if self
                    .env
                    .vm_registries
                    .os_signal_inbox
                    .server_delivery_enabled(&event.signal_name)
                    && let Some(server_name_idx) = self.env.atom_table.by_name("erl_signal_server")
                    && let Some(dreamvm_process::RegName::Pid(server_pid)) =
                        self.kernel.services.whereis_name(&server_name_idx)
                {
                    let msg = Term::tuple(vec![
                        self.intern_atom("notify"),
                        Term::atom_indexed(signal_atom_idx.clone()),
                    ]);
                    self.deliver_to_mailbox(&server_pid, msg);
                }
                // Native `Env::trap_signal` subscribers receive the same
                // `{notify, SigAtom}` term the classifier maps to
                // `Delivery::Signal`. A subscriber no longer in the table is a
                // dead subscriber and is pruned (P3).
                for sub in self
                    .kernel
                    .state()
                    .signal_subscribers_for(&event.signal_name)
                {
                    let msg = Term::tuple(vec![
                        self.intern_atom("notify"),
                        Term::atom_indexed(signal_atom_idx.clone()),
                    ]);
                    if !self
                        .kernel
                        .with_resident_ops(|residents| residents.deliver_routed(&sub, msg))
                    {
                        self.kernel
                            .state_mut()
                            .prune_signal_subscriber(&event.signal_name, &sub);
                    }
                }
            }
        }

        // --- IP-tracer ports (observability O9) ---
        //
        // The trace-emit sites (`dreamvm-bif-erlang`) route a trace term to an
        // IP-tracer *port* by queueing `(port_id, term)` in a thread-local
        // (`drain_pending_ip_traces`) rather than delivering to a process
        // mailbox, because the live `IpTracerPort` -- its framing engine and
        // socket -- lives here in the scheduler's `PortTable`. Drain those
        // queued terms into the port table (`route_trace_to_ip_tracer` frames +
        // enqueues each) and flush every IP tracer's queue to its socket so the
        // remote `dbg:trace_client(ip, ...)` receives the stream this slot.
        //
        // OTP: the emulator hands a port-kind tracer's term straight to the
        // driver's `outputv`; DREAM defers the driver write to the slot boundary
        // because the driver state is scheduler-owned.
        //
        // Gate the thread-local checks on `has_ip_tracers`: when no IP tracer
        // port exists, the pending queue can never be non-empty, so the
        // thread-local access is pure waste (~1% of ring's cycles).
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        if self.io.port_table.has_ip_tracers() {
            if dreamvm_bif_erlang::trace::has_pending_ip_traces() {
                let pending_ip_traces = dreamvm_bif_erlang::trace::drain_pending_ip_traces();
                for (port_id, term) in pending_ip_traces {
                    let port = self
                        .io
                        .port_table
                        .port_ids()
                        .find(|port| port.id() == port_id);
                    if let Some(port) = port {
                        let _ = self.io.port_table.route_trace_to_ip_tracer(&port, &term);
                    }
                }
            }
            self.io.port_table.flush_ip_tracers();
        }

        // --- Custom `erl_tracer` module tracers ---
        //
        // The trace-emit sites queue a decomposed `ModuleTraceIntent` for every
        // event on a tracee whose tracer is a MODULE (installed via
        // `erlang:trace(Pid, true, [{tracer, Module, State}])`). Running the
        // module's `enabled/3` + `trace/5` callbacks means applying loaded
        // bytecode on a scheduled process -- the native-callback-into-BEAM
        // transient applier (`docs/design/native/native-callback-into-beam.md`). Spawn
        // the `enabled/3` stage here; its outcome (via the `ModuleTraceEnabled`
        // route) spawns the follow-on `trace/5` stage or honors `remove`.
        //
        // Gate on `has_module_tracers`: when no module tracer is registered,
        // the thread-local check is pure waste (~2% of ring's cycles).
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        if dreamvm_bif_erlang::trace::has_module_tracers()
            && dreamvm_bif_erlang::trace::has_pending_module_traces()
        {
            for intent in dreamvm_bif_erlang::trace::drain_pending_module_traces() {
                self.spawn_module_trace_enabled(intent);
            }
        }
    }

    /// Stage classic-inet reader barriers before the old-owner delivery drain.
    ///
    /// Receiving the completion establishes that every earlier provider write
    /// is already visible to the shared delivery registry. Retaining the owned
    /// completion batch across the immediately following generic drain creates
    /// the required happens-before barrier without pausing that registry yet.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn stage_selected_inet_control_quiescence(&mut self) {
        if self.io.pending_inet_control_quiescence.is_some() {
            return;
        }
        let staged = self.io.inet_control_rx.drain_owned();
        if !staged.is_empty() {
            self.io.pending_inet_control_quiescence =
                Some(crate::io::PendingSelectedInetControlQuiescence {
                    completions: staged,
                    delivery_barrier: Default::default(),
                });
        }
    }

    /// Mark the ordinary delivery pass as the required post-quiescence drain.
    ///
    /// A retained suffix predating the barrier must finish first. Only a pass
    /// that starts with no retained suffix performs a fresh destructive drain
    /// of the live registry and therefore closes the reader cutoff.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn begin_selected_inet_control_delivery_barrier(&mut self) {
        let Some(staged) = self.io.pending_inet_control_quiescence.as_mut() else {
            return;
        };
        staged
            .delivery_barrier
            .begin_ordinary_pass(self.io.pending_selected_socket_deliveries.is_some());
    }

    /// Start the fresh registry drain after an older retained suffix clears.
    ///
    /// This second pass is necessary when the ordinary pass entered with a
    /// pre-barrier retry cursor. It cannot be folded into settlement: the
    /// quiescence completion remains owned until every delivery from this
    /// fresh drain is admitted under the old owner.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn finish_selected_inet_control_delivery_barrier(&mut self) {
        let needs_fresh_drain = self
            .io
            .pending_inet_control_quiescence
            .as_ref()
            .is_some_and(|staged| {
                staged
                    .delivery_barrier
                    .needs_followup_pass(self.io.pending_selected_socket_deliveries.is_some())
            });
        if !needs_fresh_drain {
            return;
        }
        self.io
            .pending_inet_control_quiescence
            .as_mut()
            .expect("checked staged inet quiescence")
            .delivery_barrier
            .begin_followup_pass();
        self.deliver_async_io_messages();
    }

    /// Pause and admit barriers after the post-quiescence delivery drain.
    ///
    /// A retained socket-delivery suffix means the generic drain stopped on
    /// allocation refusal, so the staged completion stays untouched. Once the
    /// suffix is empty, the quiesced reader cannot add a later write and every
    /// earlier write has materialized under the old owner. Only then may the
    /// provider registry pause and the mailbox-forwarding holder become live.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn settle_selected_inet_control_quiescence(&mut self) {
        let retained_suffix = self.io.pending_selected_socket_deliveries.is_some();
        if self
            .io
            .pending_inet_control_quiescence
            .as_ref()
            .is_some_and(|staged| !staged.delivery_barrier.allows_settlement(retained_suffix))
        {
            return;
        }
        let Some(mut staged) = self.io.pending_inet_control_quiescence.take() else {
            return;
        };
        for completion in staged.completions.by_ref() {
            let _ = self
                .kernel
                .accept_selected_inet_control_quiesced(completion);
        }
        debug_assert!(staged.completions.is_empty());
    }

    /// Publish one bounded FIFO slice of installed process-group events.
    ///
    /// A failed recipe preparation or destination transaction restores the
    /// exact notification to the service head. Dead subscribers consume their
    /// event, matching ordinary send-to-dead-pid semantics.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn deliver_selected_pg_notifications(&mut self) {
        const PG_NOTIFICATION_PASS_BOUND: usize = 64;

        let services = Arc::clone(&self.env.vm_registries.services);
        for _ in 0..PG_NOTIFICATION_PASS_BOUND {
            let Some(notification) = services.take_pg_notification() else {
                break;
            };
            let plan = match notification.payload.prepare_plan() {
                Ok(plan) => plan,
                Err(_) => {
                    services.restore_pg_notification(notification);
                    break;
                }
            };
            if self
                .kernel
                .publish_selected_message_build_plan(&notification.subscriber, plan, true)
                .is_err()
            {
                services.restore_pg_notification(notification);
                break;
            }
        }
    }

    /// Resume processes whose blocking-I/O BIF trap has completed.
    ///
    /// When a process calls a blocking I/O BIF (`gen_tcp:accept/recv/send`,
    /// `ssl:*`, `pg:*`), the BIF returns `NativeOutcome::Trap(future)` and the
    /// interpreter installs the future on `Process.pending_trap`, then parks
    /// the caller in `TrapWaiting`. This function polls every published future
    /// once per scheduler slot with a noop waker. A trap constructor must
    /// therefore expose completion through repeated direct polls; it cannot
    /// depend on its waker being scheduled or on Tokio replenishing a
    /// cooperative task budget. The usual shape is spawned work plus a direct
    /// completion-slot probe. A Tokio leaf future must be wrapped in
    /// `tokio::task::unconstrained` before it enters this manual poll path.
    ///
    /// For each ready future:
    /// - `Poll::Ready(Ok(result))` -- write `result` into `X[0]` and re-enqueue.
    /// - `Poll::Ready(Err(exc))` -- write `exc` into `task.interp.exception` and
    ///   re-enqueue (the dispatch loop consumes `pending_exception` at slot entry).
    ///
    /// OTP analogue: a trapped BIF's continuation is scheduled when its async
    /// dependency is ready (`erts_resume` / the I/O readiness path), placing the
    /// result in the process's argument registers before it runs again.
    #[cfg_attr(feature = "unsafe-arena", allow(unsafe_code))]
    pub(super) fn resume_completed_traps(
        &mut self,
        #[cfg(feature = "term-heap-kernel-migration")] retry_exclusions: &mut Vec<DreamPid>,
    ) {
        let noop_waker = futures_util::task::noop_waker_ref();
        let mut noop_cx = std::task::Context::from_waker(noop_waker);

        for pid in self.kernel.pids_with_pending_traps() {
            #[cfg(feature = "term-heap-kernel-migration")]
            if retry_exclusions.iter().any(|excluded| excluded == &pid) {
                // Inbound work between polls may cancel the retained future
                // or retire the process. Re-publish only the exact still-
                // parked owner; every other candidate continues through this
                // pass normally.
                let retry_still_parked = self
                    .kernel
                    .with_resident(&pid, |process| {
                        process.status == ProcessStatus::TrapWaiting
                            && process.pending_trap.is_some()
                    })
                    .unwrap_or(false);
                if retry_still_parked {
                    assert!(
                        self.kernel.publish_pending_trap(&pid),
                        "a live retained trap retry has allocation-complete publication storage"
                    );
                }
                continue;
            }

            // A fiber trap resumes through a dedicated branch: it
            // re-polls its `FiberFuture` under the ambient channel, gated by
            // `fiber_park`, and applies its next park desire to `Process`
            // state. `is_fiber` is set only on fiber processes, so this one
            // flag read routes it and the plain I/O trap path below is
            // untouched (zero overhead on the non-fiber path).
            if self.kernel.with_resident(&pid, |p| p.flags.is_fiber) == Some(true) {
                self.poll_fiber_trap(&pid);
                continue;
            }

            // Install the resuming process's young `Region` as the current
            // arena for the poll. A trap future whose outer body builds
            // its result term during this poll then allocates into that region
            // (GC-reclaimable) instead of the off-slot `Box`-RAII immortal form a
            // tokio-worker build strands (the leak). Cleared right after the
            // poll. The process is parked (`TrapWaiting`), so this scheduler
            // thread holds the only `&mut` to its `ProcessHeap` (`Send + !Sync`);
            // the bump is race-free, exactly as `copy_message_home` bumps a
            // parked receiver's region. `young_region_ptr` addresses the move-
            // stable `Region` struct (not a slab), so it stays valid across a
            // mid-poll slab growth. Read before borrowing `pending_trap`.
            //
            // The whole poll runs inside one scoped resident visit: the future
            // never touches the owner, and the effects it staged are applied
            // after the visit returns.
            let polled = self.kernel.with_resident_mut(&pid, |proc| {
                #[cfg(feature = "unsafe-arena")]
                // SAFETY: the parked process remains exclusively owner-held
                // through this poll; the guard drops before lifecycle changes.
                let arena_guard = unsafe { proc.heap.install_arena() };
                let fut = proc.pending_trap.as_mut()?;
                // `TrapFuture = Pin<Box<dyn Future>>`. `as_mut()` gives
                // `Pin<&mut dyn Future>`, which implements `Future::poll`.
                let polled = dreamvm_resources::native_trap::collect_resume_effects(|| {
                    fut.as_mut().poll(&mut noop_cx)
                });
                #[cfg(feature = "unsafe-arena")]
                drop(arena_guard);
                Some(polled)
            });
            #[cfg(feature = "term-heap-kernel-migration")]
            let Some(Some(poll_result)) = polled else {
                continue;
            };
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            let Some(Some((poll_result, result_residency))) = polled else {
                continue;
            };
            match poll_result {
                std::task::Poll::Pending => {
                    self.kernel
                        .with_resident_ops(|residents| residents.publish_pending_trap(&pid));
                    continue;
                }
                std::task::Poll::Ready(outcome) => {
                    #[cfg(feature = "term-heap-kernel-migration")]
                    {
                        // A Ready future is removed before any destination
                        // mutation. Pending reinstalls the exact future above;
                        // Ready consumes it into one terminal and never stores
                        // recipe-owned state on the process again.
                        let can_take = self
                            .kernel
                            .with_resident_mut(&pid, |process| {
                                process.status == ProcessStatus::TrapWaiting
                                    && process.pending_trap.is_some()
                            })
                            .unwrap_or(false);
                        if !can_take || !self.take_pending_trap_for_terminal(&pid) {
                            continue;
                        }
                        if self.resolve_ready_trap_completion(&pid, outcome)
                            == SelectedTrapCompletionSettlement::RetryParked
                        {
                            retry_exclusions.push(pid.clone());
                        }
                        continue;
                    }
                    #[cfg(not(feature = "term-heap-kernel-migration"))]
                    self.resolve_ready_trap(&pid, outcome, result_residency);
                }
            }
        }
    }

    /// Resume a fiber trap through the fiber-aware branch of
    /// [`Self::resume_completed_traps`].
    ///
    /// A fiber is a `Process` whose whole execution is one `FiberFuture` in
    /// `pending_trap`. Unlike an I/O trap it does not resolve off a side
    /// channel; the scheduler owns resolution here. Before resuming the
    /// coroutine we check whether the fiber's recorded [`FiberPark`] is
    /// satisfied ([`Self::resolve_fiber_wake`]); if not, we keep the trap
    /// published and return without polling (the coroutine stays suspended at
    /// its yield -- resuming it every slot would hand it a stale payload). When
    /// it is satisfied, or on the first poll, we install the ambient
    /// channel with the resolved [`Resume`], poll the future (running the
    /// body), and either apply its next park desire to `Process` state
    /// (`Pending`) or resolve the completed body through the shared trap tail
    /// (`Ready`), exactly as an I/O trap would.
    #[cfg_attr(feature = "unsafe-arena", allow(unsafe_code))]
    fn poll_fiber_trap(&mut self, pid: &DreamPid) {
        #[cfg(feature = "term-heap-kernel-migration")]
        if self
            .kernel
            .with_resident(pid, |process| {
                matches!(
                    process.fiber_park(),
                    Some(
                        FiberPark::RecvAny { .. } | FiberPark::RecvRefs | FiberPark::GenCall { .. }
                    )
                )
            })
            .unwrap_or(false)
            && !self
                .kernel
                .resident_has_pending_receive_removal_service(pid)
        {
            self.nominate_selected_receive_removal_service(pid, 0);
        }
        #[cfg(feature = "term-heap-kernel-migration")]
        let prepared_resume = match self
            .kernel
            .drive_selected_fiber_receive_for(pid, dreamvm_timer::now_ms())
        {
            crate::process_kernel::SelectedFiberReceiveDrive::Absent => None,
            crate::process_kernel::SelectedFiberReceiveDrive::Ready { resume } => {
                let parked = self
                    .kernel
                    .with_resident_mut(pid, dreamvm_process::Process::take_fiber_park)
                    .flatten();
                if !matches!(
                    parked,
                    Some(
                        FiberPark::RecvAny { .. } | FiberPark::RecvRefs | FiberPark::GenCall { .. }
                    )
                ) {
                    if let Err(incident) =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(resume)))
                    {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                    if self.take_pending_trap_for_terminal(pid) {
                        self.finish_consumed_trap_terminal(pid, ResumeContextTerminal::Failed);
                    }
                    return;
                }
                Some(resume.into_inner())
            }
            crate::process_kernel::SelectedFiberReceiveDrive::Parked => return,
            crate::process_kernel::SelectedFiberReceiveDrive::Retry { attempt } => {
                self.nominate_selected_receive_removal_service(pid, attempt);
                return;
            }
            crate::process_kernel::SelectedFiberReceiveDrive::Installed => {
                self.kernel.publish_pending_trap(pid);
                return;
            }
            crate::process_kernel::SelectedFiberReceiveDrive::Fatal { incident } => {
                if let Some(incident) = incident {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                if self.take_pending_trap_for_terminal(pid) {
                    self.finish_consumed_trap_terminal(pid, ResumeContextTerminal::Failed);
                }
                return;
            }
        };

        #[cfg(feature = "term-heap-kernel-migration")]
        let resume = match prepared_resume {
            Some(resume) => resume,
            None => match self.resolve_fiber_wake(pid) {
                Some(resume) => resume,
                None => return,
            },
        };
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let resume = match self.resolve_fiber_wake(pid) {
            Some(resume) => resume,
            None => {
                // Not ready (or the process vanished). A mailbox or timer
                // event republishes a live fiber trap when its condition may
                // have changed; leaving it unpublished here is what lets an
                // otherwise-idle scheduler park instead of scanning the fiber
                // on every pass.
                return;
            }
        };

        let reply_scope = self.kernel.reply_scope();
        let polled = self.kernel.with_resident_mut(pid, |proc| {
            // Same #47 arena discipline as the I/O trap path: a body that
            // builds its result term during THIS poll cons-allocates into the
            // resuming process's young region, not off-slot.
            #[cfg(feature = "unsafe-arena")]
            // SAFETY: the parked process remains exclusively owner-held
            // through this poll.
            let arena_guard = unsafe { proc.heap.install_arena() };
            let fut = proc.pending_trap.as_mut()?;
            // The poller installs the ambient per-poll channel (the sibling of
            // the #47 arena mechanism): the resume payload travels IN, the
            // fiber's next park DESIRE travels OUT. The future never touches
            // the `Process`.
            dreamvm_fiber::channel::install_scoped(resume, reply_scope);
            let noop_waker = futures_util::task::noop_waker_ref();
            let mut noop_cx = std::task::Context::from_waker(noop_waker);
            let poll_result = fut.as_mut().poll(&mut noop_cx);
            #[cfg(feature = "unsafe-arena")]
            drop(arena_guard);
            // Tear the channel down in a matched pair with `install`.
            // `FiberFuture::poll` catches body panics (returning `Ready(Err)`),
            // so the poll always returns normally and this always runs.
            let desire = dreamvm_fiber::channel::take_down();
            Some((poll_result, desire))
        });
        let Some(Some((poll_result, desire))) = polled else {
            return;
        };

        match poll_result {
            std::task::Poll::Pending => {
                if let Some(desire) = desire {
                    let startup_terminal = matches!(&desire, Desire::StartupTerminal);
                    let publish_trap = self.apply_fiber_desire(pid, desire);
                    if !startup_terminal && publish_trap {
                        self.kernel
                            .with_resident_ops(|residents| residents.publish_pending_trap(pid));
                    }
                } else {
                    // Production fibers suspend only through `Fiber` verbs,
                    // which record their park desire before yielding. The
                    // doc-hidden raw test coroutine can violate that protocol;
                    // contain the malformed body as a native-process fault
                    // instead of unwinding the scheduler thread.
                    #[cfg(not(feature = "term-heap-kernel-migration"))]
                    let reason = dreamvm_resources::rust_panic_reason(
                        "fiber yielded without recording a park desire",
                    );
                    #[cfg(not(feature = "term-heap-kernel-migration"))]
                    self.resolve_ready_trap(
                        pid,
                        Err(Exception::exit(reason)),
                        dreamvm_resources::native_trap::TrapResultResidency::NeedsHomeCopy,
                    );
                    #[cfg(feature = "term-heap-kernel-migration")]
                    if self.take_pending_trap_for_terminal(pid) {
                        self.finish_consumed_trap_terminal(pid, ResumeContextTerminal::Failed);
                    }
                }
            }
            std::task::Poll::Ready(outcome) => {
                // The body returned (a result term, or a caught panic -> the
                // {rust_panic, Msg} exit): `resolve_ready_trap` injects
                // `X[0]`/the exception, the ip is the synthetic `Return`, and
                // the process exits through the existing normal/abnormal paths.
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                self.resolve_ready_trap(
                    pid,
                    outcome,
                    dreamvm_resources::native_trap::TrapResultResidency::NeedsHomeCopy,
                );
                #[cfg(feature = "term-heap-kernel-migration")]
                if self.take_pending_trap_for_terminal(pid) {
                    let _ = self.resolve_ready_trap_completion(pid, outcome);
                }
            }
        }
    }

    /// Resolve whether a parked fiber's wake condition is satisfied: `Some`
    /// with the [`Resume`] payload to hand the coroutine, or `None` to keep it
    /// parked (its mailbox or timer event republishes it later). On the FIRST
    /// poll (no `fiber_park` yet) returns `Resume::Start`. `None` also covers a
    /// vanished process.
    #[cfg_attr(feature = "unsafe-arena", allow(unsafe_code))]
    fn resolve_fiber_wake(&mut self, pid: &DreamPid) -> Option<Resume> {
        let dream_pid = self.kernel.resident_pid(pid)?;
        let park = match self
            .kernel
            .with_resident_mut(pid, dreamvm_process::Process::take_fiber_park)?
        {
            None => return Some(Resume::Start),
            Some(park) => park,
        };
        let now = dreamvm_timer::now_ms();
        match park {
            FiberPark::StartupWaiting => {
                self.kernel.with_resident_mut(pid, |proc| {
                    proc.set_fiber_park(FiberPark::StartupWaiting);
                })?;
                None
            }
            FiberPark::StartupReleased => Some(Resume::StartupReleased),
            FiberPark::Sleep { deadline_ms } => {
                let fired = self.kernel.with_resident_mut(pid, |proc| {
                    if now >= deadline_ms {
                        return true;
                    }
                    proc.set_fiber_park(FiberPark::Sleep { deadline_ms });
                    false
                })?;
                fired.then_some(Resume::TimerFired)
            }
            FiberPark::RecvAny { deadline_ms } => {
                #[cfg(feature = "term-heap-kernel-migration")]
                {
                    self.kernel.with_resident_mut(pid, |process| {
                        process.set_fiber_park(FiberPark::RecvAny { deadline_ms });
                    })?;
                    None
                }
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                {
                    // Default receive-any owns the mailbox term through the
                    // legacy native-message semantic operation.
                    let message = self.kernel.with_resident_ops(|residents| {
                        dreamvm_rust_process::take_native_message_with_residents(
                            residents, &dream_pid,
                        )
                    });
                    match message {
                        Some(term) => {
                            self.kernel.clear_fiber_wake(pid);
                            self.kernel.with_resident_mut(pid, |proc| {
                                proc.trap_wants_mailbox = false;
                            });
                            Some(Resume::Message(term))
                        }
                        None => {
                            if deadline_ms.is_some_and(|d| now >= d) {
                                self.kernel.clear_fiber_wake(pid);
                                self.kernel.with_resident_mut(pid, |proc| {
                                    proc.trap_wants_mailbox = false;
                                });
                                Some(Resume::TimedOut)
                            } else {
                                self.kernel.with_resident_mut(pid, |proc| {
                                    proc.set_fiber_park(FiberPark::RecvAny { deadline_ms });
                                })?;
                                None
                            }
                        }
                    }
                }
            }
            FiberPark::RecvRefs => {
                #[cfg(feature = "term-heap-kernel-migration")]
                {
                    self.kernel.with_resident_mut(pid, |process| {
                        process.set_fiber_park(FiberPark::RecvRefs);
                    })?;
                    None
                }
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                {
                    // Reuse the mailbox-await machinery: its scan state lives on
                    // `mailbox_await`. The `{ok, Msg}` resolution wrapper is
                    // unwrapped here so the fiber's `recv_refs` verb delivers the
                    // bare reply its contract names.
                    let resolution = self.kernel.with_resident_mut(pid, |proc| {
                        #[cfg(feature = "unsafe-arena")]
                        // SAFETY: the parked process remains owner-held while its
                        // mailbox-await state is resolved.
                        let arena_guard = unsafe { proc.heap.install_arena() };
                        let resolution = proc.resolve_mailbox_await();
                        #[cfg(feature = "unsafe-arena")]
                        drop(arena_guard);
                        resolution
                    })?;
                    match resolution {
                        Some(MailboxAwaitResolution::Matched {
                            reply,
                            message,
                            token,
                            ..
                        }) => {
                            self.kernel.with_resident_ops(|residents| {
                                dreamvm_bif_erlang::seq_trace::apply_native_receive_semantics(
                                    residents, &dream_pid, &message, token,
                                );
                            });
                            Some(Resume::Message(unwrap_ok_reply(reply)))
                        }
                        Some(MailboxAwaitResolution::TimedOut { .. }) => Some(Resume::TimedOut),
                        // StillWaiting (state re-installed by resolve) or a
                        // self-healed empty state: re-park.
                        _ => {
                            self.kernel.with_resident_mut(pid, |proc| {
                                proc.set_fiber_park(FiberPark::RecvRefs);
                            })?;
                            None
                        }
                    }
                }
            }
            FiberPark::GenCall { reply_ref, server } => {
                #[cfg(feature = "term-heap-kernel-migration")]
                {
                    self.kernel.with_resident_mut(pid, |process| {
                        process.set_fiber_park(FiberPark::GenCall { reply_ref, server });
                    })?;
                    None
                }
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                {
                    // Same selective reference wait as RecvRefs, but the matched
                    // term is a gen_call reply or a monitor DOWN (the poller armed
                    // the await on the single correlation ref at wire-out).
                    // Interpret it into a typed call outcome rather than delivering
                    // it bare.
                    let resolution = self.kernel.with_resident_mut(pid, |proc| {
                        #[cfg(feature = "unsafe-arena")]
                        // SAFETY: the parked process remains owner-held while its
                        // mailbox-await state is resolved.
                        let arena_guard = unsafe { proc.heap.install_arena() };
                        let resolution = proc.resolve_mailbox_await();
                        #[cfg(feature = "unsafe-arena")]
                        drop(arena_guard);
                        resolution
                    })?;
                    match resolution {
                        Some(MailboxAwaitResolution::Matched {
                            reply,
                            message,
                            token,
                            ..
                        }) => {
                            self.kernel.with_resident_ops(|residents| {
                                dreamvm_bif_erlang::seq_trace::apply_native_receive_semantics(
                                    residents, &dream_pid, &message, token,
                                );
                            });
                            // OTP `gen:call` demonitors (with flush) once the reply
                            // lands, so a long-lived calling fiber leaks no monitors
                            // (and a racing DOWN is scrubbed). A `DOWN` match already
                            // consumed the monitor, so the flush is a harmless no-op
                            // there.
                            let reply = unwrap_ok_reply(reply);
                            let monitor_fired = is_gen_call_down(&reply);
                            self.cleanup_fiber_gen_call_monitor(
                                pid,
                                &server,
                                reply_ref,
                                true,
                                !monitor_fired,
                            );
                            Some(gen_call_reply_outcome(reply))
                        }
                        Some(MailboxAwaitResolution::TimedOut { .. }) => {
                            self.cleanup_fiber_gen_call_monitor(
                                pid, &server, reply_ref, true, true,
                            );
                            Some(Resume::TimedOut)
                        }
                        // Still waiting: re-park unchanged.
                        _ => {
                            self.kernel.with_resident_mut(pid, |proc| {
                                proc.set_fiber_park(FiberPark::GenCall { reply_ref, server });
                            })?;
                            None
                        }
                    }
                }
            }
            FiberPark::ResolverPending { runner } => {
                self.kernel.with_resident_mut(pid, |proc| {
                    proc.set_fiber_park(FiberPark::ResolverPending { runner });
                })?;
                None
            }
            FiberPark::EvalPending {
                runner,
                deadline_ms,
            } if now >= deadline_ms => {
                self.kernel.clear_fiber_wake(pid);
                if let Some(runner) = runner {
                    if let Some(key) = self.apply_result_route_key(&runner) {
                        self.io.apply_result_routes.remove(&key);
                    }
                    self.terminate_process_immediately(&runner, ExitReason::Kill);
                }
                Some(Resume::EvalTimedOut)
            }
            FiberPark::EvalPending {
                runner,
                deadline_ms,
            } => {
                self.kernel.with_resident_mut(pid, |proc| {
                    proc.set_fiber_park(FiberPark::EvalPending {
                        runner,
                        deadline_ms,
                    });
                })?;
                None
            }
            FiberPark::Deliver(deliver) => Some(match deliver {
                // A non-await effect resolved scheduler-side while the fiber
                // parked one slot: resume with its outcome.
                FiberDeliver::EffectDone => Resume::EffectDone,
                FiberDeliver::EffectUnroutable => Resume::EffectUnroutable,
                FiberDeliver::EffectNoProcess => Resume::EffectNoProcess,
                FiberDeliver::EffectRemoteUnsupported => Resume::EffectRemoteUnsupported,
                FiberDeliver::Demonitored(active) => Resume::Demonitored(active),
                FiberDeliver::TimerArmed(timer_ref) => Resume::TimerArmed(timer_ref),
                FiberDeliver::TimerAccess(remaining) => Resume::TimerAccess(remaining),
                FiberDeliver::NodeSnapshot(nodes) => Resume::NodeSnapshot(nodes),
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                FiberDeliver::EvalReturn(term) => Resume::EvalReturn(term.into_term()),
                #[cfg(feature = "term-heap-kernel-migration")]
                FiberDeliver::EvalReturn(term) => Resume::EvalReturn(term),
                FiberDeliver::EvalRaised {
                    class,
                    reason,
                    stacktrace,
                } => Resume::EvalRaised {
                    class,
                    #[cfg(not(feature = "term-heap-kernel-migration"))]
                    reason: reason.into_term(),
                    #[cfg(feature = "term-heap-kernel-migration")]
                    reason,
                    #[cfg(not(feature = "term-heap-kernel-migration"))]
                    stacktrace: stacktrace.into_term(),
                    #[cfg(feature = "term-heap-kernel-migration")]
                    stacktrace,
                },
                FiberDeliver::EvalTimedOut => Resume::EvalTimedOut,
                FiberDeliver::EvalUnavailable => Resume::EvalUnavailable,
                FiberDeliver::SelfPid(pid) => Resume::SelfPid(pid),
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                FiberDeliver::CallNoProc => Resume::CallFailed(Term::atom(
                    erly_symbols::Atom::from_utf8(b"noproc").expect("static ascii atom"),
                )),
                #[cfg(feature = "term-heap-kernel-migration")]
                FiberDeliver::CallNoProc => Resume::CallFailed(
                    dreamvm_term::OwnedTerm::portable_atom(erly_symbols::Atom::known("noproc")),
                ),
                FiberDeliver::CallUnroutable => Resume::CallUnroutable,
            }),
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            FiberPark::MultiCall {
                servers,
                mut pending,
                mut replies,
                mut server_down,
                unroutable,
                mut timed_out,
                deadline_abs,
            } => {
                // Shared-deadline check, per poll (like RecvAny -- no wheel timer):
                // every still-pending server fails.
                if deadline_abs.is_some_and(|d| now >= d) {
                    for (index, mref, server) in pending.drain(..) {
                        self.cleanup_fiber_gen_call_monitor(
                            pid,
                            &FiberCallTarget::Pid(server),
                            mref,
                            true,
                            true,
                        );
                        timed_out.push(index);
                    }
                }
                if pending.is_empty() {
                    self.kernel.clear_fiber_wake(pid);
                    return Some(build_multi_call_done(
                        servers,
                        replies,
                        server_down,
                        unroutable,
                        timed_out,
                    ));
                }
                // Drain the next matched reply / DOWN off the shared await.
                let resolution = self.kernel.with_resident_mut(pid, |proc| {
                    #[cfg(feature = "unsafe-arena")]
                    // SAFETY: the parked process remains owner-held while its
                    // mailbox-await state is resolved.
                    let arena_guard = unsafe { proc.heap.install_arena() };
                    let resolution = proc.resolve_mailbox_await();
                    #[cfg(feature = "unsafe-arena")]
                    drop(arena_guard);
                    resolution
                })?;
                let mut consumed_match = false;
                if let Some(MailboxAwaitResolution::Matched {
                    reply,
                    message,
                    token,
                    ..
                }) = resolution
                {
                    consumed_match = true;
                    self.kernel.with_resident_ops(|residents| {
                        dreamvm_bif_erlang::seq_trace::apply_native_receive_semantics(
                            residents, &dream_pid, &message, token,
                        );
                    });
                    if let Some((mref, matched)) = split_gen_call_match(&unwrap_ok_reply(reply))
                        && let Some(pos) = pending.iter().position(|(_, r, _)| r == &mref)
                    {
                        let (index, mref, server) = pending.remove(pos);
                        match matched {
                            // A DOWN already consumed the monitor.
                            MultiMatch::Down(reason) => server_down
                                .push((index, dreamvm_term::OffHeapTerm::detach(&reason))),
                            MultiMatch::Reply(body) => {
                                self.cleanup_fiber_gen_call_monitor(
                                    pid,
                                    &FiberCallTarget::Pid(server),
                                    mref,
                                    true,
                                    true,
                                );
                                replies.push((index, dreamvm_term::OffHeapTerm::detach(&body)));
                            }
                        }
                    }
                }
                if pending.is_empty() {
                    self.kernel.clear_fiber_wake(pid);
                    Some(build_multi_call_done(
                        servers,
                        replies,
                        server_down,
                        unroutable,
                        timed_out,
                    ))
                } else {
                    // Re-arm the scan on the shrunk ref set (Matched cleared it) +
                    // re-park; the deadline stays the same absolute instant.
                    let refs = pending.iter().map(|(_, r, _)| r.clone()).collect();
                    self.install_fiber_ref_await(pid, refs);
                    self.kernel.with_resident_mut(pid, |proc| {
                        proc.set_fiber_park(FiberPark::MultiCall {
                            servers,
                            pending,
                            replies,
                            server_down,
                            unroutable,
                            timed_out,
                            deadline_abs,
                        });
                    })?;
                    // More than one reply may already be queued. A consumed
                    // match changes the watched-ref set, so schedule one
                    // immediate rescan before going event-idle. If no queued
                    // message matches the smaller set, that rescan leaves the
                    // trap unpublished until the next arrival or deadline.
                    if consumed_match {
                        self.kernel
                            .with_resident_ops(|residents| residents.publish_pending_trap(pid));
                    }
                    None
                }
            }
        }
    }

    /// Apply the park [`Desire`] a fiber body just yielded to `Process` state:
    /// record the matching [`FiberPark`], and for `MailboxRefs` install the
    /// `mailbox_await` state (arming its deadline timer) it resolves through.
    fn apply_fiber_desire(&mut self, pid: &DreamPid, desire: Desire) -> bool {
        let now = dreamvm_timer::now_ms();
        let Some(dream_pid) = self.kernel.resident_pid(pid) else {
            return true;
        };
        match desire {
            Desire::StartupTerminal => {
                self.kernel.with_resident_mut(pid, |proc| {
                    proc.set_fiber_park(FiberPark::StartupWaiting);
                });
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            Desire::DecodeYield => {
                // The bounded decoder and its sole OwnedTerm remain on the
                // suspended coroutine stack. Arm only the source-free
                // acknowledgement and let the ordinary trap publication below
                // schedule one later poll.
                self.kernel.with_resident_mut(pid, |process| {
                    process.set_fiber_park(FiberPark::Deliver(FiberDeliver::EffectDone));
                });
            }
            Desire::SleepMs(ms) => {
                let deadline_ms = now.saturating_add(ms);
                let _ = self.kernel.arm_fiber_wake(pid, deadline_ms);
                self.schedule_timer_wake(ms);
                self.kernel.with_resident_mut(pid, |proc| {
                    proc.set_fiber_park(FiberPark::Sleep { deadline_ms });
                });
            }
            Desire::MailboxAny { deadline_ms } => {
                #[cfg(feature = "term-heap-kernel-migration")]
                {
                    let deadline = super::absolute_deadline(now, deadline_ms);
                    if let Some(deadline) = deadline {
                        let _ = self.kernel.arm_fiber_wake(pid, deadline);
                    }
                    if let Some(ms) = deadline_ms {
                        self.schedule_timer_wake(ms);
                    }
                    if !self
                        .kernel
                        .install_selected_fiber_receive_any_wait(pid, deadline)
                    {
                        self.kernel.clear_fiber_wake(pid);
                        return false;
                    }
                    self.nominate_selected_receive_removal_service(pid, 0);
                }
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                {
                    let deadline = deadline_ms.map(|ms| now.saturating_add(ms));
                    if let Some(deadline) = deadline {
                        let _ = self.kernel.arm_fiber_wake(pid, deadline);
                    }
                    if let Some(ms) = deadline_ms {
                        self.schedule_timer_wake(ms);
                    }
                    self.kernel.with_resident_mut(pid, |proc| {
                        proc.trap_wants_mailbox = true;
                        proc.set_fiber_park(FiberPark::RecvAny {
                            deadline_ms: deadline,
                        });
                    });
                }
            }
            Desire::MailboxRefs { refs, deadline_ms } => {
                #[cfg(feature = "term-heap-kernel-migration")]
                {
                    let deadline = super::absolute_deadline(now, deadline_ms);
                    if let Some(deadline) = deadline {
                        let _ = self.kernel.arm_fiber_wake(pid, deadline);
                    }
                    if let Some(ms) = deadline_ms {
                        self.schedule_timer_wake(ms);
                    }
                    if !self
                        .kernel
                        .install_selected_fiber_receive_wait(pid, refs, deadline)
                    {
                        self.kernel.clear_fiber_wake(pid);
                        return false;
                    }
                    self.nominate_selected_receive_removal_service(pid, 0);
                }
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                {
                    // Arm the deadline timer (borrows the table) before the state
                    // write. On fire, `expire_timers` sets the state's `timed_out`
                    // flag, which `resolve_mailbox_await` reads on the next poll.
                    let deadline = super::absolute_deadline(now, deadline_ms);
                    let timeout_ref = deadline.and_then(|d| self.kernel.arm_await_timeout(pid, d));
                    if let Some(ms) = deadline_ms {
                        self.schedule_timer_wake(ms);
                    }
                    self.kernel.with_resident_mut(pid, |proc| {
                        let removals_snapshot = proc.inbox.removals();
                        proc.mailbox_await = Some(Box::new(MailboxAwaitState {
                            spec: MailboxAwait::new(refs, deadline_ms),
                            watermark: 0,
                            removals_snapshot,
                            timed_out: false,
                            timeout_ref,
                        }));
                        proc.trap_wants_mailbox = true;
                        proc.set_fiber_park(FiberPark::RecvRefs);
                    });
                }
            }
            Desire::SelfPid => {
                self.kernel.with_resident_mut(pid, |proc| {
                    proc.set_fiber_park(FiberPark::Deliver(FiberDeliver::SelfPid(
                        dream_pid.clone(),
                    )));
                });
            }
            Desire::ArmPgMask => {
                // Arm the PG kernel-mask bit so this fiber's later
                // `{Ref, join|leave, Group, Pids}` sends classify as PgJoin/PgLeave
                // used by `monitor_nodes` and `trap_signal`.
                self.kernel.with_resident_mut(pid, |proc| {
                    proc.flags.arm_kernel(dreamvm_process::KernelMask::PG);
                    proc.set_fiber_park(FiberPark::Deliver(FiberDeliver::EffectDone));
                });
            }
            Desire::MonitorNodes => {
                self.kernel.with_resident_mut(pid, |proc| {
                    proc.flags
                        .monitor_nodes_subscribe(dreamvm_process::MonitorNodesOpts::NATIVE_FULL);
                    proc.flags.arm_kernel(dreamvm_process::KernelMask::NODES);
                });
                let nodes = dreamvm_bif_erlang::lifecycle::connected_node_names()
                    .iter()
                    .filter_map(|name| erly_symbols::NodeName::parse(name).ok())
                    .collect();
                self.kernel.with_resident_mut(pid, |proc| {
                    proc.set_fiber_park(FiberPark::Deliver(FiberDeliver::NodeSnapshot(nodes)));
                });
            }
            Desire::TrapSignal { signal } => {
                if self
                    .kernel
                    .with_resident_mut(pid, |proc| {
                        proc.flags.arm_kernel(dreamvm_process::KernelMask::SIGNALS);
                    })
                    .is_some()
                {
                    self.kernel
                        .state_mut()
                        .subscribe_signal(dream_pid.clone(), signal.atom_name());
                    self.kernel.with_resident_mut(pid, |proc| {
                        proc.set_fiber_park(FiberPark::Deliver(FiberDeliver::EffectDone));
                    });
                }
            }
            Desire::Eval {
                module,
                function,
                args,
                deadline_ms,
            } => {
                #[cfg(feature = "term-heap-kernel-migration")]
                {
                    let deadline_ms = now.saturating_add(deadline_ms);
                    let pending = match crate::task::PendingResidentFiberEval::new(
                        module,
                        function,
                        deadline_ms,
                        args,
                    ) {
                        Ok(pending) => pending,
                        Err(args) => {
                            drop(args);
                            self.kernel.with_resident_mut(pid, |process| {
                                process.set_fiber_park(FiberPark::Deliver(
                                    FiberDeliver::EvalUnavailable,
                                ));
                            });
                            return true;
                        }
                    };
                    let installed = self.kernel.with_beam_task_mut(pid, |task| {
                        assert!(
                            task.pending_resident_materialization.is_none(),
                            "one parked fiber retains at most one Eval transaction"
                        );
                        task.pending_resident_materialization = Some(
                            crate::task::PendingResidentMaterialization::FiberEval(pending),
                        );
                    });
                    if installed.is_none() {
                        self.kernel.with_resident_mut(pid, |process| {
                            process
                                .set_fiber_park(FiberPark::Deliver(FiberDeliver::EvalUnavailable));
                        });
                        return true;
                    }
                    let _ = self.kernel.arm_fiber_wake(pid, deadline_ms);
                    self.schedule_timer_wake(deadline_ms.saturating_sub(now));
                    self.kernel.with_rescheduled_resident_mut(pid, |process| {
                        process.set_fiber_park(FiberPark::EvalPending {
                            runner: None,
                            deadline_ms,
                        });
                        process.status = ProcessStatus::Runnable;
                    });
                    return false;
                }
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                {
                    let deadline_ms = now.saturating_add(deadline_ms);
                    let _ = self.kernel.arm_fiber_wake(pid, deadline_ms);
                    self.schedule_timer_wake(deadline_ms.saturating_sub(now));
                    if self
                        .kernel
                        .with_resident_mut(pid, |process| {
                            process.set_fiber_park(FiberPark::EvalPending {
                                runner: None,
                                deadline_ms,
                            });
                        })
                        .is_none()
                    {
                        return true;
                    }
                    let runner = self.spawn_apply_trampoline(
                        module,
                        function,
                        args.into_iter().map(|arg| arg.into_term()).collect(),
                        crate::io::ApplyResultRoute::FiberEval {
                            fiber: dream_pid.clone(),
                        },
                    );
                    if let Some(runner) = runner {
                        self.kernel.with_resident_mut(pid, |process| {
                            if matches!(process.fiber_park(), Some(FiberPark::EvalPending { .. })) {
                                process.set_fiber_park(FiberPark::EvalPending {
                                    runner: Some(runner),
                                    deadline_ms,
                                });
                            }
                        });
                    }
                }
            }
            Desire::Send { dest, msg } => {
                #[cfg(feature = "term-heap-kernel-migration")]
                {
                    let pending = match dest {
                        dreamvm_messaging::Dest::Pid(target) => {
                            crate::task::PendingResidentSend::native(
                                dreamvm_messaging::runtime::ReplyTarget::Pid(target),
                                msg,
                            )
                        }
                        dreamvm_messaging::Dest::Alias(alias) => {
                            crate::task::PendingResidentSend::native(
                                dreamvm_messaging::runtime::ReplyTarget::Alias(alias),
                                msg,
                            )
                        }
                        dreamvm_messaging::Dest::Name(name) => {
                            let registered = AtomIndex::pack(name.clone(), 0, 0);
                            match self.kernel.services.whereis_name(&registered) {
                                Some(RegName::Pid(target)) => {
                                    crate::task::PendingResidentSend::native_registered(
                                        name, target, msg,
                                    )
                                }
                                _ => {
                                    if let Err(incident) = std::panic::catch_unwind(
                                        std::panic::AssertUnwindSafe(|| drop(msg)),
                                    ) {
                                        crate::host_attachment::retire_panic_contained(incident);
                                    }
                                    self.kernel.with_resident_mut(pid, |proc| {
                                        proc.set_fiber_park(FiberPark::Deliver(
                                            FiberDeliver::EffectUnroutable,
                                        ));
                                    });
                                    return true;
                                }
                            }
                        }
                        dreamvm_messaging::Dest::NameOnNode(name, node)
                            if self.kernel.services.is_local_node(node.as_atom()) =>
                        {
                            let registered = AtomIndex::pack(name.clone(), 0, 0);
                            match self.kernel.services.whereis_name(&registered) {
                                Some(RegName::Pid(target)) => {
                                    crate::task::PendingResidentSend::native_registered(
                                        name, target, msg,
                                    )
                                }
                                _ => {
                                    if let Err(incident) = std::panic::catch_unwind(
                                        std::panic::AssertUnwindSafe(|| drop(msg)),
                                    ) {
                                        crate::host_attachment::retire_panic_contained(incident);
                                    }
                                    self.kernel.with_resident_mut(pid, |proc| {
                                        proc.set_fiber_park(FiberPark::Deliver(
                                            FiberDeliver::EffectUnroutable,
                                        ));
                                    });
                                    return true;
                                }
                            }
                        }
                        dreamvm_messaging::Dest::NameOnNode(name, node)
                            if self.kernel.state().has_distribution_identity() =>
                        {
                            crate::task::PendingResidentSend::native_remote_registered(
                                name, node, msg,
                            )
                        }
                        rejected => {
                            if let Err(incident) =
                                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                    drop((rejected, msg))
                                }))
                            {
                                crate::host_attachment::retire_panic_contained(incident);
                            }
                            self.kernel.with_resident_mut(pid, |proc| {
                                proc.set_fiber_park(FiberPark::Deliver(
                                    FiberDeliver::EffectUnroutable,
                                ));
                            });
                            return true;
                        }
                    };
                    let installed = self.kernel.with_beam_task_mut(pid, |task| {
                        assert!(
                            task.pending_resident_materialization.is_none(),
                            "one parked fiber retains at most one send transaction"
                        );
                        task.pending_resident_materialization =
                            Some(crate::task::PendingResidentMaterialization::Send(pending));
                    });
                    if installed.is_none() {
                        self.kernel.with_resident_mut(pid, |proc| {
                            proc.set_fiber_park(FiberPark::Deliver(FiberDeliver::EffectUnroutable));
                        });
                        return true;
                    }
                    self.kernel.with_rescheduled_resident_mut(pid, |proc| {
                        proc.status = dreamvm_process::ProcessStatus::Runnable;
                    });
                    return false;
                }
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                {
                    // Use the ordinary process send primitive so local routing,
                    // remote distribution, wakeups, and seq-trace token handling
                    // stay identical to a BEAM process executing `!`.
                    self.emit_native_send_trace(&dream_pid, dest.clone(), msg.clone());
                    let _ = self.kernel.with_resident_ops(|residents| {
                        residents.deliver_send(pid, &dest, &msg, true)
                    });
                    self.kernel.with_resident_mut(pid, |proc| {
                        proc.set_fiber_park(FiberPark::Deliver(FiberDeliver::EffectDone));
                    });
                }
            }
            Desire::ResolveSend { module, name, msg } => {
                #[cfg(feature = "term-heap-kernel-migration")]
                {
                    let pending =
                        crate::task::PendingResidentFiberResolver::send(module, name, msg);
                    let installed = self.kernel.with_beam_task_mut(pid, |task| {
                        assert!(
                            task.pending_resident_materialization
                                .replace(
                                    crate::task::PendingResidentMaterialization::FiberResolver(
                                        pending,
                                    ),
                                )
                                .is_none(),
                            "one parked fiber retains at most one resolver transaction"
                        );
                    });
                    if installed.is_none() {
                        return true;
                    }
                    self.kernel.with_rescheduled_resident_mut(pid, |process| {
                        process.set_fiber_park(FiberPark::ResolverPending { runner: None });
                        process.status = ProcessStatus::Runnable;
                    });
                    return false;
                }
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                self.start_fiber_resolver(
                    pid,
                    module,
                    name,
                    crate::io::FiberResolvedOperation::Send { msg },
                );
            }
            Desire::Link { target } => {
                #[cfg(feature = "term-heap-kernel-migration")]
                {
                    let installed = self.kernel.with_beam_task_mut(pid, |task| {
                        assert!(
                            task.pending_resident_materialization.is_none(),
                            "one parked fiber retains at most one term transaction"
                        );
                        assert!(
                            task.pending_fiber_relationship.is_none(),
                            "one parked fiber retains at most one relationship transaction"
                        );
                        task.pending_fiber_relationship =
                            Some(crate::task::PendingResidentFiberRelationship::Link { target });
                    });
                    if installed.is_none() {
                        return true;
                    }
                    self.kernel.with_rescheduled_resident_mut(pid, |process| {
                        process.status = ProcessStatus::Runnable;
                    });
                    return false;
                }
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                {
                    let outcome = match self.apply_process_link(&dream_pid, &target) {
                        Ok(ProcessEffectOutcome::Done) => FiberDeliver::EffectDone,
                        Err(ProcessEffectError::NoProcess) => FiberDeliver::EffectNoProcess,
                        Err(ProcessEffectError::RemoteUnsupported) => {
                            FiberDeliver::EffectRemoteUnsupported
                        }
                        other => unreachable!("fiber link returned {other:?}"),
                    };
                    self.kernel.with_resident_mut(pid, |proc| {
                        proc.set_fiber_park(FiberPark::Deliver(outcome));
                    });
                }
            }
            Desire::Unlink { target } => {
                #[cfg(feature = "term-heap-kernel-migration")]
                {
                    let installed = self.kernel.with_beam_task_mut(pid, |task| {
                        assert!(
                            task.pending_resident_materialization.is_none(),
                            "one parked fiber retains at most one term transaction"
                        );
                        assert!(
                            task.pending_fiber_relationship.is_none(),
                            "one parked fiber retains at most one relationship transaction"
                        );
                        task.pending_fiber_relationship =
                            Some(crate::task::PendingResidentFiberRelationship::Unlink {
                                target,
                                id: None,
                            });
                    });
                    if installed.is_none() {
                        return true;
                    }
                    self.kernel.with_rescheduled_resident_mut(pid, |process| {
                        process.status = ProcessStatus::Runnable;
                    });
                    return false;
                }
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                {
                    let outcome = match self.apply_process_unlink(&dream_pid, &target) {
                        Ok(ProcessEffectOutcome::Done) => FiberDeliver::EffectDone,
                        Err(ProcessEffectError::RemoteUnsupported) => {
                            FiberDeliver::EffectRemoteUnsupported
                        }
                        other => unreachable!("fiber unlink returned {other:?}"),
                    };
                    self.kernel.with_resident_mut(pid, |proc| {
                        proc.set_fiber_park(FiberPark::Deliver(outcome));
                    });
                }
            }
            Desire::Exit { target, reason } => {
                #[cfg(feature = "term-heap-kernel-migration")]
                {
                    let pending = crate::task::PendingResidentFiberExit::new(target, reason);
                    let installed = self.kernel.with_beam_task_mut(pid, |task| {
                        assert!(
                            task.pending_resident_materialization.is_none(),
                            "one parked fiber retains at most one exit transaction"
                        );
                        task.pending_resident_materialization = Some(
                            crate::task::PendingResidentMaterialization::FiberExit(pending),
                        );
                    });
                    if installed.is_none() {
                        return true;
                    }
                    self.kernel.with_rescheduled_resident_mut(pid, |process| {
                        process.status = ProcessStatus::Runnable;
                    });
                    return false;
                }
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                {
                    let outcome = match self.apply_process_exit(
                        &dream_pid,
                        &target,
                        dreamvm_term::OffHeapTerm::detach(&reason),
                        true,
                    ) {
                        Ok(ProcessEffectOutcome::Done) => FiberDeliver::EffectDone,
                        Err(ProcessEffectError::RemoteUnsupported) => {
                            FiberDeliver::EffectRemoteUnsupported
                        }
                        Err(ProcessEffectError::ProcessGone) => return true,
                        other => unreachable!("fiber exit returned {other:?}"),
                    };
                    self.kernel.with_resident_mut(pid, |proc| {
                        proc.set_fiber_park(FiberPark::Deliver(outcome));
                    });
                }
            }
            Desire::Monitor { target, ref_ } => {
                #[cfg(feature = "term-heap-kernel-migration")]
                {
                    let installed = self.kernel.with_beam_task_mut(pid, |task| {
                        assert!(
                            task.pending_resident_materialization.is_none(),
                            "one parked fiber retains at most one term transaction"
                        );
                        assert!(
                            task.pending_fiber_relationship.is_none(),
                            "one parked fiber retains at most one relationship transaction"
                        );
                        task.pending_fiber_relationship =
                            Some(crate::task::PendingResidentFiberRelationship::Monitor {
                                target,
                                reference: ref_,
                            });
                    });
                    if installed.is_none() {
                        return true;
                    }
                    self.kernel.with_rescheduled_resident_mut(pid, |process| {
                        process.status = ProcessStatus::Runnable;
                    });
                    return false;
                }
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                {
                    let outcome = match self.apply_process_monitor(&dream_pid, &target, ref_) {
                        Ok(ProcessEffectOutcome::Done) => FiberDeliver::EffectDone,
                        Err(ProcessEffectError::RemoteUnsupported) => {
                            FiberDeliver::EffectRemoteUnsupported
                        }
                        other => unreachable!("fiber monitor returned {other:?}"),
                    };
                    self.kernel.with_resident_mut(pid, |proc| {
                        proc.set_fiber_park(FiberPark::Deliver(outcome));
                    });
                }
            }
            Desire::Demonitor { ref_ } => {
                #[cfg(feature = "term-heap-kernel-migration")]
                {
                    let installed = self.kernel.with_beam_task_mut(pid, |task| {
                        assert!(
                            task.pending_resident_materialization.is_none(),
                            "one parked fiber retains at most one term transaction"
                        );
                        assert!(
                            task.pending_fiber_relationship.is_none(),
                            "one parked fiber retains at most one relationship transaction"
                        );
                        task.pending_fiber_relationship =
                            Some(crate::task::PendingResidentFiberRelationship::Demonitor {
                                reference: ref_,
                            });
                    });
                    if installed.is_none() {
                        return true;
                    }
                    self.kernel.with_rescheduled_resident_mut(pid, |process| {
                        process.status = ProcessStatus::Runnable;
                    });
                    return false;
                }
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                {
                    let active = self.apply_process_demonitor(&dream_pid, ref_);
                    self.kernel.with_resident_mut(pid, |proc| {
                        proc.set_fiber_park(FiberPark::Deliver(FiberDeliver::Demonitored(active)));
                    });
                }
            }
            Desire::ArmTimer {
                dest,
                when,
                msg,
                wrapped,
            } => {
                #[cfg(feature = "term-heap-kernel-migration")]
                self.apply_selected_fiber_timer(pid, dest, when, msg, wrapped);
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                {
                    let outcome = match self.kernel.state().normalize_fiber_timer_dest(&dest) {
                        Ok(dest) => {
                            // The wheel mints the ref so it carries this scheduler's
                            // arming-home stamp; a cross-scheduler `cancel_timer` on
                            // the returned ref then routes back here.
                            let (timer_ref, wake_in_ms) = match when {
                                TimerDeadline::After(delay_ms) => (
                                    self.kernel
                                        .state_mut()
                                        .arm_native_timer(&dest, delay_ms, msg, wrapped)
                                        .expect("normalized fiber timer destination is local"),
                                    delay_ms,
                                ),
                                TimerDeadline::At(deadline_ms) => (
                                    self.kernel
                                        .state_mut()
                                        .arm_native_timer_abs(&dest, deadline_ms, msg, wrapped)
                                        .expect("normalized fiber timer destination is local"),
                                    deadline_ms.saturating_sub(dreamvm_timer::now_ms()),
                                ),
                            };
                            self.schedule_timer_wake(wake_in_ms);
                            FiberDeliver::TimerArmed(timer_ref)
                        }
                        Err(_) => FiberDeliver::EffectRemoteUnsupported,
                    };
                    self.kernel.with_resident_mut(pid, |proc| {
                        proc.set_fiber_park(FiberPark::Deliver(outcome));
                    });
                }
            }
            Desire::AccessTimer { ref_, cancel } => {
                let remaining = self.kernel.state_mut().access_native_timer(&ref_, cancel);
                self.kernel.with_resident_mut(pid, |proc| {
                    proc.set_fiber_park(FiberPark::Deliver(FiberDeliver::TimerAccess(remaining)));
                });
            }
            Desire::GenCall {
                server,
                req,
                deadline_ms,
            } => {
                #[cfg(feature = "term-heap-kernel-migration")]
                self.apply_selected_fiber_gen_call(pid, server, req, deadline_ms);
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                self.apply_fiber_gen_call(pid, server, req, deadline_ms);
            }
            Desire::ResolveGenCall {
                module,
                name,
                req,
                deadline_ms,
            } => {
                #[cfg(feature = "term-heap-kernel-migration")]
                {
                    let pending = crate::task::PendingResidentFiberResolver::call(
                        module,
                        name,
                        req,
                        deadline_ms,
                    );
                    let installed = self.kernel.with_beam_task_mut(pid, |task| {
                        assert!(
                            task.pending_resident_materialization
                                .replace(
                                    crate::task::PendingResidentMaterialization::FiberResolver(
                                        pending,
                                    ),
                                )
                                .is_none(),
                            "one parked fiber retains at most one resolver transaction"
                        );
                    });
                    if installed.is_none() {
                        return true;
                    }
                    self.kernel.with_rescheduled_resident_mut(pid, |process| {
                        process.set_fiber_park(FiberPark::ResolverPending { runner: None });
                        process.status = ProcessStatus::Runnable;
                    });
                    return false;
                }
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                self.start_fiber_resolver(
                    pid,
                    module,
                    name,
                    crate::io::FiberResolvedOperation::Call { req, deadline_ms },
                );
            }
            Desire::MultiCall {
                servers,
                req,
                deadline_ms,
            } => {
                #[cfg(feature = "term-heap-kernel-migration")]
                self.apply_selected_fiber_multi_call(pid, servers, req, deadline_ms);
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                self.apply_fiber_multi_call(pid, servers, req, deadline_ms);
            }
        }
        true
    }

    /// Run a `global` or `via` destination's `whereis_name/1` callback in a
    /// transient BEAM process. The fiber's trap becomes event-idle until the
    /// apply-result route continues the retained send or call.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn start_fiber_resolver(
        &mut self,
        fiber: &DreamPid,
        module: erly_symbols::Atom,
        name: dreamvm_term::OffHeapTerm,
        operation: crate::io::FiberResolvedOperation,
    ) {
        let Some(fiber_pid) = self.kernel.resident_pid(fiber) else {
            return;
        };
        if self
            .kernel
            .with_resident_mut(fiber, |process| {
                process.set_fiber_park(FiberPark::ResolverPending { runner: None });
            })
            .is_none()
        {
            return;
        }
        let argument = name.as_term().clone();
        let runner = self.spawn_apply_trampoline(
            module,
            erly_symbols::Atom::known("whereis_name"),
            vec![argument],
            crate::io::ApplyResultRoute::FiberResolver(Box::new(crate::io::FiberResolverPayload {
                fiber: fiber_pid,
                operation,
            })),
        );
        if let Some(runner) = runner {
            self.kernel.with_resident_mut(fiber, |process| {
                if matches!(
                    process.fiber_park(),
                    Some(FiberPark::ResolverPending { .. })
                ) {
                    process.set_fiber_park(FiberPark::ResolverPending {
                        runner: Some(runner),
                    });
                }
            });
        }
    }

    /// Emit the ordinary sender-side `erlang:trace/3` event for a send that
    /// originates outside the bytecode interpreter.
    ///
    /// Fiber and host-process effects still act on behalf of a real process.
    /// Reading that process's trace state here keeps their sends observable at
    /// the same pre-delivery point as the interpreter's `send` opcode.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn emit_native_send_trace(&mut self, sender: &DreamPid, to: Term, msg: Term) {
        use dreamvm_bif_erlang::trace::{emit_send_event, process_trace_pair};
        use dreamvm_trace::flags::TRACE_SEND;

        self.kernel.with_resident_ops(|residents| {
            let (flags, tracer) = process_trace_pair(residents, sender);
            if flags & TRACE_SEND != 0
                && let Some(tracer) = tracer
            {
                emit_send_event(residents, sender, &tracer, msg, to);
            }
        });
    }

    /// The gen_call wire-out for a fiber `call` or `multi_call`, implemented
    /// through Store-backed resident operations as
    /// `dreamvm_messaging::gen_call_send` would against an `Env` (the poller has
    /// no `Env`, but it holds `&mut Scheduler`): mint the correlation ref,
    /// monitor `server_pid`, and send OTP's local-infinity plain-ref
    /// `{'$gen_call', {caller, Mref}, Req}` envelope. Remote destinations use
    /// the same distribution monitor/send queues as BEAM `monitor/2` and `!`.
    /// Returns the correlation ref (the reply tag / `DOWN` ref), or `None` if a
    /// local server is not monitorable (nothing to await).
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn wire_out_gen_call(
        &mut self,
        caller: &DreamPid,
        server: &FiberCallTarget,
        req: Term,
    ) -> Option<DreamRef> {
        let caller_pid = self.kernel.resident_pid(caller)?;
        let counter = dreamvm_term::next_ref_counter();
        let words = dreamvm_term::ref_counter_words(counter);
        let mref_term = self
            .kernel
            .state()
            .identity_domain()
            .mint_ref(words)
            .expect("a fresh fiber monitor ref belongs to the scheduler VM");
        let remote = match server {
            FiberCallTarget::Pid(pid) => pid
                .local_parts(self.kernel.state().identity_domain())
                .is_none(),
            FiberCallTarget::RemoteName { .. } => true,
        };
        match server {
            FiberCallTarget::Pid(server_pid) if remote => {
                self.kernel.with_resident_mut(caller, |caller_proc| {
                    caller_proc.rare_mut().monitors_out.insert(
                        mref_term.clone(),
                        OutgoingMonitorTarget::Pid(server_pid.clone()),
                    );
                })?;
                self.kernel
                    .state_mut()
                    .pending_dist_monitors
                    .push(PendingDistMonitor {
                        watcher: caller_pid.clone(),
                        target: DistMonitorTarget::Pid(server_pid.clone()),
                        ref_: mref_term.clone(),
                    });
                dreamvm_bif_erlang::lifecycle::enqueue_auto_connect(
                    server_pid.node_atom().as_str(),
                );
            }
            FiberCallTarget::Pid(server_pid) => {
                self.apply_process_monitor(caller, server_pid, mref_term.clone())
                    .ok()?;
            }
            FiberCallTarget::RemoteName { name, node } => {
                self.kernel
                    .with_resident_ops(|residents| {
                        dreamvm_bif_erlang::process::setup_remote_name_monitor(
                            residents,
                            &caller_pid,
                            name,
                            node,
                            &mref_term,
                        )
                    })
                    .ok()?;
            }
        }
        // {'$gen_call', {self(), Mref}, Req}
        let caller_term = caller_pid;
        let from = Term::tuple2(Term::pid(caller_term), Term::reference(mref_term.clone()));
        let gen_call = Term::atom(erly_symbols::Atom::known("$gen_call"));
        let envelope = Term::tuple3(gen_call, from, req);
        match server {
            FiberCallTarget::Pid(server_pid) if remote => {
                let target = Term::pid(server_pid.clone());
                let _ = self.kernel.with_resident_ops(|residents| {
                    residents.deliver_send(caller, &target, &envelope, true)
                });
            }
            FiberCallTarget::Pid(server_pid) => {
                let target = Term::pid(server_pid.clone());
                self.kernel
                    .with_resident_ops(|residents| {
                        residents.deliver_send(caller, &target, &envelope, true)
                    })
                    .ok()?;
            }
            FiberCallTarget::RemoteName { name, node } => {
                let target = Term::tuple2(
                    Term::atom_indexed(name.clone()),
                    Term::atom_indexed(node.clone()),
                );
                let _ = self.kernel.with_resident_ops(|residents| {
                    residents.deliver_send(caller, &target, &envelope, true)
                });
            }
        }
        Some(mref_term)
    }

    /// Tear down one fiber call monitor. A live remote monitor needs an
    /// outbound `DEMONITOR_P`; a matched remote `DOWN` is already one-shot and
    /// only needs observer-side cleanup. Local calls stay on the ordinary table
    /// demonitor path.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn cleanup_fiber_gen_call_monitor(
        &mut self,
        caller: &DreamPid,
        server: &FiberCallTarget,
        mref: DreamRef,
        flush: bool,
        notify_remote: bool,
    ) {
        let remote = !self.kernel.state().is_local_node(&server.node());
        if !remote {
            let _ = self.apply_process_demonitor(caller, mref.clone());
            if flush {
                self.kernel
                    .with_resident_ops(|residents| residents.flush_down(caller, &mref));
            }
            return;
        }
        let cancelled_before_flush = remote
            && self.kernel.resident_pid(caller).is_some_and(|caller| {
                self.kernel
                    .cancel_pending_dist_gen_call(&caller, server, &mref)
            });
        if notify_remote
            && remote
            && !cancelled_before_flush
            && NodeName::parse(server.node().as_str()).is_ok()
        {
            let watcher = self
                .kernel
                .resident_pid(caller)
                .expect("fiber caller is resident");
            self.kernel
                .state_mut()
                .pending_dist_demonitors
                .push(PendingDistDemonitor {
                    watcher,
                    target: match server {
                        FiberCallTarget::Pid(pid) => DistMonitorTarget::Pid(pid.clone()),
                        FiberCallTarget::RemoteName { name, node } => DistMonitorTarget::Name {
                            node: {
                                #[cfg(feature = "term-heap-kernel-migration")]
                                {
                                    node.as_atom().clone()
                                }
                                #[cfg(not(feature = "term-heap-kernel-migration"))]
                                {
                                    node.atom().clone()
                                }
                            },
                            name: name.atom().clone(),
                        },
                    },
                    ref_: mref.clone(),
                });
        }
        self.kernel.with_resident_ops(|residents| {
            residents.demonitor(caller, &server.monitor_pid(), &MonitorRef(mref), flush)
        });
    }

    /// Install the `mailbox_await` scan for `pid` watching exactly `refs` (no
    /// wheel timeout -- the fiber deadline arms are checked per poll in
    /// [`Self::resolve_fiber_wake`], mirroring the `RecvAny` deadline).
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn install_fiber_ref_await(&mut self, pid: &DreamPid, refs: Vec<DreamRef>) {
        self.kernel.with_resident_mut(pid, |proc| {
            let removals_snapshot = proc.inbox.removals();
            proc.mailbox_await = Some(Box::new(MailboxAwaitState {
                spec: MailboxAwait::new(refs, None),
                watermark: 0,
                removals_snapshot,
                timed_out: false,
                timeout_ref: None,
            }));
            proc.trap_wants_mailbox = true;
        });
    }

    /// The single-server `call` wire-out + park (see [`Self::wire_out_gen_call`]).
    /// A server that cannot be monitored parks [`FiberDeliver::CallNoProc`]
    /// (resumes `CallFailed(noproc)`), never a hang. The reply / `DOWN` / deadline
    /// resolve through [`Self::resolve_fiber_wake`]'s `GenCall` arm.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn apply_fiber_gen_call(
        &mut self,
        pid: &DreamPid,
        server: Term,
        req: Term,
        deadline_ms: Option<u64>,
    ) {
        let park = |kernel: &mut crate::ProcessKernel, deliver| {
            kernel.with_resident_mut(pid, |proc| {
                proc.set_fiber_park(FiberPark::Deliver(deliver));
            });
        };
        let server = match self.resolve_fiber_dest(&server) {
            Ok(server) => server,
            Err(deliver) => {
                park(&mut self.kernel, deliver);
                return;
            }
        };
        let Some(mref) = self.wire_out_gen_call(pid, &server, req) else {
            let failure = match server {
                FiberCallTarget::RemoteName { .. } => FiberDeliver::CallUnroutable,
                FiberCallTarget::Pid(_) => FiberDeliver::CallNoProc,
            };
            park(&mut self.kernel, failure);
            return;
        };
        // Arm the deadline and selective reference wait, then park.
        let now = dreamvm_timer::now_ms();
        let deadline = super::absolute_deadline(now, deadline_ms);
        let timeout_ref = deadline.and_then(|d| self.kernel.arm_await_timeout(pid, d));
        if let Some(ms) = deadline_ms {
            self.schedule_timer_wake(ms);
        }
        self.kernel.with_resident_mut(pid, |proc| {
            let removals_snapshot = proc.inbox.removals();
            proc.mailbox_await = Some(Box::new(MailboxAwaitState {
                spec: MailboxAwait::new(vec![mref.clone()], deadline_ms),
                watermark: 0,
                removals_snapshot,
                timed_out: false,
                timeout_ref,
            }));
            proc.trap_wants_mailbox = true;
            proc.set_fiber_park(FiberPark::GenCall {
                reply_ref: mref,
                server,
            });
        });
    }

    /// Admit one selected timer arm without exposing a resident word or legacy
    /// term holder outside the active BEAM-fiber transaction.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn apply_selected_fiber_timer(
        &mut self,
        pid: &DreamPid,
        destination: dreamvm_messaging::Dest,
        when: TimerDeadline,
        message: dreamvm_nif::SelectedEncodeRecipe,
        wrapped: bool,
    ) {
        use crate::task::{PendingResidentFiberTimerArm, PendingResidentMaterialization};

        fn retire_rejected(
            destination: dreamvm_messaging::Dest,
            message: dreamvm_nif::SelectedEncodeRecipe,
        ) {
            fn retire_one<T>(source: T) {
                if let Err(incident) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(source)))
                {
                    crate::host_attachment::retire_panic_contained(incident);
                }
            }
            retire_one(message);
            retire_one(destination);
        }

        let destination = match destination {
            dreamvm_messaging::Dest::Pid(target)
                if target
                    .local_parts(self.kernel.state().identity_domain())
                    .is_some() =>
            {
                dreamvm_timer::SelectedTimerDestination::Pid(target)
            }
            dreamvm_messaging::Dest::Name(name) => {
                dreamvm_timer::SelectedTimerDestination::Name(name)
            }
            dreamvm_messaging::Dest::NameOnNode(name, node)
                if self.kernel.services.is_local_node(node.as_atom()) =>
            {
                dreamvm_timer::SelectedTimerDestination::Name(name)
            }
            rejected => {
                retire_rejected(rejected, message);
                self.kernel.with_resident_mut(pid, |process| {
                    process
                        .set_fiber_park(FiberPark::Deliver(FiberDeliver::EffectRemoteUnsupported));
                });
                return;
            }
        };
        let now = dreamvm_timer::now_ms();
        let (deadline, wake_in_ms) = match when {
            TimerDeadline::After(delay) => (now.saturating_add(delay), delay),
            TimerDeadline::At(deadline) => (deadline, deadline.saturating_sub(now)),
        };
        let timer_ref = self.kernel.state().reserve_selected_timer_ref();
        let kind = if wrapped {
            dreamvm_timer::DeliveryKind::Wrapped
        } else {
            dreamvm_timer::DeliveryKind::Bare
        };
        let pending =
            PendingResidentFiberTimerArm::new(destination, deadline, timer_ref, kind, message);
        let installed = self.kernel.with_beam_task_mut(pid, |task| {
            assert!(
                task.pending_resident_materialization.is_none(),
                "one parked fiber retains at most one timer arm transaction"
            );
            task.pending_resident_materialization =
                Some(PendingResidentMaterialization::FiberTimerArm(pending));
        });
        if installed.is_none() {
            return;
        }
        self.schedule_timer_wake(wake_in_ms);
        self.kernel.with_rescheduled_resident_mut(pid, |process| {
            process.status = ProcessStatus::Runnable;
        });
        let fiber = self
            .kernel
            .resident_pid(pid)
            .expect("an admitted selected timer arm retains its fiber resident");
    }

    /// Admit one selected gen-call without exposing a mailbox or term
    /// authority outside the active BEAM-fiber transaction.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn apply_selected_fiber_gen_call(
        &mut self,
        pid: &DreamPid,
        server: dreamvm_messaging::Dest,
        req: dreamvm_nif::SelectedEncodeRecipe,
        deadline_ms: Option<u64>,
    ) {
        use crate::task::{
            PendingResidentFiberGenCall, PendingResidentFiberGenCallTarget,
            PendingResidentMaterialization,
        };

        let target = match server {
            dreamvm_messaging::Dest::Pid(target) => {
                if target
                    .local_parts(self.kernel.state().identity_domain())
                    .is_none()
                {
                    PendingResidentFiberGenCallTarget::Unsupported
                } else if self.kernel.resident_is_alive(&target) {
                    PendingResidentFiberGenCallTarget::Pid(target)
                } else if self.kernel.resident_is_alive_observed(&target) {
                    PendingResidentFiberGenCallTarget::Pid(target)
                } else {
                    PendingResidentFiberGenCallTarget::Missing
                }
            }
            dreamvm_messaging::Dest::Name(name) => {
                match self
                    .kernel
                    .services
                    .whereis_name(&AtomIndex::pack(name, 0, 0))
                {
                    Some(RegName::Pid(target)) if self.kernel.resident_is_alive(&target) => {
                        PendingResidentFiberGenCallTarget::Pid(target)
                    }
                    Some(RegName::Pid(target))
                        if self.kernel.resident_is_alive_observed(&target) =>
                    {
                        PendingResidentFiberGenCallTarget::Pid(target)
                    }
                    _ => PendingResidentFiberGenCallTarget::Missing,
                }
            }
            dreamvm_messaging::Dest::NameOnNode(name, node)
                if self.kernel.services.is_local_node(node.as_atom()) =>
            {
                match self
                    .kernel
                    .services
                    .whereis_name(&AtomIndex::pack(name, 0, 0))
                {
                    Some(RegName::Pid(target)) if self.kernel.resident_is_alive(&target) => {
                        PendingResidentFiberGenCallTarget::Pid(target)
                    }
                    Some(RegName::Pid(target))
                        if self.kernel.resident_is_alive_observed(&target) =>
                    {
                        PendingResidentFiberGenCallTarget::Pid(target)
                    }
                    _ => PendingResidentFiberGenCallTarget::Missing,
                }
            }
            dreamvm_messaging::Dest::NameOnNode(name, node) => {
                PendingResidentFiberGenCallTarget::RemoteName { name, node }
            }
            dreamvm_messaging::Dest::Alias(_)
            | dreamvm_messaging::Dest::Global(_)
            | dreamvm_messaging::Dest::Via(_, _) => PendingResidentFiberGenCallTarget::Unsupported,
        };
        let reply_ref = self.kernel.state().mint_ref();
        let deadline_abs = super::absolute_deadline(dreamvm_timer::now_ms(), deadline_ms);
        if let Some(delay_ms) = deadline_ms {
            self.schedule_timer_wake(delay_ms);
        }
        let pending = PendingResidentFiberGenCall::new(target, req, reply_ref, deadline_abs);
        let installed = self.kernel.with_beam_task_mut(pid, |task| {
            assert!(
                task.pending_resident_materialization.is_none(),
                "one parked fiber retains at most one gen-call transaction"
            );
            task.pending_resident_materialization =
                Some(PendingResidentMaterialization::FiberGenCall(pending));
        });
        if installed.is_none() {
            return;
        }
        self.kernel.with_rescheduled_resident_mut(pid, |process| {
            process.status = ProcessStatus::Runnable;
        });
        let fiber = self
            .kernel
            .resident_pid(pid)
            .expect("an admitted selected gen-call retains its fiber resident");
    }

    /// The `multi_call` scatter: one gen_call wire-out per server, all watched
    /// by a single selective reference wait and gathered across polls by
    /// [`Self::resolve_fiber_wake`]'s `MultiCall` arm under one shared deadline.
    /// Servers that cannot be monitored fail up front.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn apply_selected_fiber_multi_call(
        &mut self,
        pid: &DreamPid,
        servers: Vec<dreamvm_messaging::Dest>,
        req: dreamvm_nif::SelectedEncodeRecipe,
        deadline_ms: Option<u64>,
    ) {
        let deadline_abs = super::absolute_deadline(dreamvm_timer::now_ms(), deadline_ms);
        let pending = crate::task::PendingResidentFiberMultiCall::new(servers, req, deadline_abs);
        let installed = self.kernel.with_beam_task_mut(pid, |task| {
            assert!(
                task.pending_resident_materialization.is_none(),
                "one parked fiber retains at most one multi-call transaction"
            );
            task.pending_resident_materialization = Some(
                crate::task::PendingResidentMaterialization::FiberMultiCall(pending),
            );
        });
        if installed.is_none() {
            return;
        }
        self.kernel.with_rescheduled_resident_mut(pid, |process| {
            process.status = ProcessStatus::Runnable;
        });
        let fiber = self
            .kernel
            .resident_pid(pid)
            .expect("an admitted selected multi-call retains its fiber resident");
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn apply_fiber_multi_call(
        &mut self,
        pid: &DreamPid,
        servers: Vec<Term>,
        req: Term,
        deadline_ms: Option<u64>,
    ) {
        let mut input_servers = Vec::with_capacity(servers.len());
        let mut pending: Vec<(usize, DreamRef, DreamPid)> = Vec::with_capacity(servers.len());
        let mut server_down = Vec::new();
        let mut unroutable = Vec::new();
        for server in servers {
            // `multi_call` addresses servers by pid, so resolution never needs
            // whereis -- an unresolvable term is skipped defensively.
            let Ok(FiberCallTarget::Pid(server_pid)) = self.resolve_fiber_dest(&server) else {
                continue;
            };
            let index = input_servers.len();
            input_servers.push(server_pid.clone());
            match self.wire_out_gen_call(
                pid,
                &FiberCallTarget::Pid(server_pid.clone()),
                req.clone(),
            ) {
                Some(mref) => pending.push((index, mref, server_pid)),
                None if server_pid
                    .local_parts(self.kernel.state().identity_domain())
                    .is_some() =>
                {
                    let reason = Term::atom(
                        erly_symbols::Atom::from_utf8(b"noproc").expect("static ascii atom"),
                    );
                    server_down.push((index, dreamvm_term::OffHeapTerm::detach(&reason)));
                }
                None => unroutable.push(index),
            }
        }
        let deadline_abs = deadline_ms.map(|ms| dreamvm_timer::now_ms().saturating_add(ms));
        let refs: Vec<DreamRef> = pending.iter().map(|(_, r, _)| r.clone()).collect();
        if !refs.is_empty() {
            self.install_fiber_ref_await(pid, refs);
        }
        if !pending.is_empty()
            && let Some(deadline) = deadline_abs
        {
            let _ = self.kernel.arm_fiber_wake(pid, deadline);
            self.schedule_timer_wake(deadline.saturating_sub(dreamvm_timer::now_ms()));
        }
        self.kernel.with_resident_mut(pid, |proc| {
            proc.set_fiber_park(FiberPark::MultiCall {
                servers: input_servers,
                pending,
                replies: Vec::new(),
                server_down,
                unroutable,
                timed_out: Vec::new(),
                deadline_abs,
            });
        });
    }

    /// Resolve a fiber call destination without losing remote registered names.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn resolve_fiber_dest(&self, dest: &Term) -> Result<FiberCallTarget, FiberDeliver> {
        match dest.view() {
            ReprView::Pid(p) => Ok(FiberCallTarget::Pid(p.clone())),
            ReprView::Atom(a) => {
                let idx = AtomIndex::pack(a.atom().clone(), 0, 0);
                match self.kernel.services.whereis_name(&idx) {
                    Some(RegName::Pid(p)) => Ok(FiberCallTarget::Pid(p)),
                    _ => Err(FiberDeliver::CallNoProc),
                }
            }
            ReprView::Tuple(fields) if fields.len() == 2 => {
                let (ReprView::Atom(name), ReprView::Atom(node)) =
                    (fields[0].view(), fields[1].view())
                else {
                    return Err(FiberDeliver::CallNoProc);
                };
                let node_atom = {
                    #[cfg(feature = "term-heap-kernel-migration")]
                    {
                        node.as_atom()
                    }
                    #[cfg(not(feature = "term-heap-kernel-migration"))]
                    {
                        node.atom()
                    }
                };
                if !self.kernel.services.is_local_node(node_atom) {
                    return Ok(FiberCallTarget::RemoteName {
                        name: name.clone(),
                        node: node.clone(),
                    });
                }
                match self.kernel.services.whereis_name(name) {
                    Some(RegName::Pid(pid)) => Ok(FiberCallTarget::Pid(pid)),
                    _ => Err(FiberDeliver::CallNoProc),
                }
            }
            _ => Err(FiberDeliver::CallNoProc),
        }
    }

    /// Publish the terminal for a trap whose future and recipe are consumed.
    ///
    /// A vanished resident is already terminal. A still-live resident must
    /// settle; restoring TrapWaiting would strand it without the future that
    /// justified that state, so rejection is an invariant failure.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn finish_consumed_trap_terminal(&mut self, pid: &DreamPid, terminal: ResumeContextTerminal) {
        if self.kernel.finish_parked_trap_resume(pid, terminal) {
            return;
        }
        assert!(
            self.kernel.resident_pid(pid).is_none(),
            "a live resident cannot retain TrapWaiting after its trap owner is consumed"
        );
    }

    /// Remove and retire the exact pending future before a typed terminal.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn take_pending_trap_for_terminal(&mut self, pid: &DreamPid) -> bool {
        let pending = self
            .kernel
            .with_resident_mut(pid, |process| process.pending_trap.take())
            .flatten();
        let Some(pending) = pending else {
            return false;
        };
        if retire_native_resume_owner(pending) {
            tracing::error!(
                target: "dreamvm_sched::trap_resume",
                "pending trap future retirement panicked"
            );
        }
        true
    }

    /// Consume one typed Ready completion through the exact parked resident.
    ///
    /// The pending future has already been removed. Arbitrary recipe code runs
    /// behind a one-shot ResumeContext and may return an error or unwind after
    /// committing. The context latch is the publication truth in every case;
    /// the scheduler inspects it after the guarded call and then settles the
    /// resident exactly once.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn resolve_ready_trap_completion(
        &mut self,
        pid: &DreamPid,
        completion: TrapCompletion,
    ) -> SelectedTrapCompletionSettlement {
        let extra_reductions = dreamvm_error::extra_reductions::take_extra_reductions();
        if extra_reductions != 0 {
            let scaled = extra_reductions
                .saturating_mul(LatencyPolicy::COST_MULTIPLIER_NUMERATOR)
                .checked_div(LatencyPolicy::COST_MULTIPLIER_DENOMINATOR)
                .unwrap_or(0) as u64;
            self.env
                .vm_registries
                .runtime_metrics
                .add_reductions(scaled);
            self.kernel.with_resident_mut(pid, |process| {
                process.reductions = process.reductions.saturating_add(scaled);
            });
        }

        let module_activation_wake = self
            .kernel
            .with_beam_task(pid, |task| {
                task.interp.has_pending_module_activation_retry()
            })
            .unwrap_or(false);
        let TrapCompletion::Resume(recipe) = completion;
        let mut destination = ParkedTrapResumeDestination {
            kernel: &mut self.kernel,
            pid,
            port_table: &self.io.port_table,
        };
        let mut context = ResumeContext::new(&mut destination);
        let outcome =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| recipe.resume(&mut context)));
        let terminal = context.into_terminal();
        let mut retry = None;

        match outcome {
            Ok(Ok(disposition)) => {
                let consistent = match terminal {
                    ResumeContextTerminal::Returned => disposition.returned(),
                    ResumeContextTerminal::Raised => disposition.raised(),
                    ResumeContextTerminal::Unattempted => disposition.retrying(),
                    ResumeContextTerminal::Failed => false,
                };
                if !consistent {
                    tracing::error!(
                        target: "dreamvm_sched::trap_resume",
                        ?terminal,
                        "native resume returned a disposition inconsistent with its terminal latch"
                    );
                }
                if consistent && terminal == ResumeContextTerminal::Unattempted {
                    retry = disposition.into_retry();
                }
            }
            Ok(Err(failure)) => {
                tracing::warn!(
                    target: "dreamvm_sched::trap_resume",
                    kind = ?failure.kind(),
                    retirement_incident = failure.retirement_incident(),
                    ?terminal,
                    "native resume recipe reached a typed failure terminal"
                );
            }
            Err(panic_payload) => {
                // Contain both the recipe panic and a hostile panic-payload
                // destructor. The context latch still records whether a
                // destination commit happened before the unwind.
                let retirement_incident = retire_native_resume_owner(panic_payload);
                tracing::error!(
                    target: "dreamvm_sched::trap_resume",
                    ?terminal,
                    retirement_incident,
                    "native resume recipe panicked"
                );
            }
        }

        if let Some(recipe) = retry {
            let future: dreamvm_process::TrapFuture =
                Box::pin(async move { TrapCompletion::Resume(recipe) });
            match self.kernel.restore_pending_trap_retry(pid, future) {
                Ok(()) => return SelectedTrapCompletionSettlement::RetryParked,
                Err(future) => {
                    if retire_native_resume_owner(future) {
                        tracing::error!(
                            target: "dreamvm_sched::trap_resume",
                            "list_dir retry future retirement panicked"
                        );
                    }
                }
            }
        }

        if module_activation_wake_requires_cancel(module_activation_wake, terminal) {
            let _ = self.kernel.with_beam_task_mut(pid, |task| {
                task.interp.cancel_module_activation_retry();
            });
        }
        self.finish_consumed_trap_terminal(pid, terminal);
        SelectedTrapCompletionSettlement::Terminal
    }

    /// Consume a completed trap poll for `pid`,
    /// clearing the trap, homing the result (or detaching the exception), and
    /// re-enqueuing the process.
    ///
    /// Both [`Self::resume_completed_traps`] and
    /// [`Self::interrupt_trap_with_exit_signal`] use this path. The latter
    /// polls once during an exit interrupt and delivers an already-completed operation's real
    /// outcome instead of clobbering it with `{error, closed}`).
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[cfg_attr(feature = "unsafe-arena", allow(unsafe_code))]
    fn resolve_ready_trap(
        &mut self,
        pid: &DreamPid,
        outcome: Result<Term, Exception>,
        result_residency: dreamvm_resources::native_trap::TrapResultResidency,
    ) {
        let Some(pid_term) = self.kernel.resident_pid(pid) else {
            return;
        };
        let extra_reductions = dreamvm_error::extra_reductions::take_extra_reductions();
        if extra_reductions != 0 {
            let scaled = extra_reductions
                .saturating_mul(LatencyPolicy::COST_MULTIPLIER_NUMERATOR)
                .checked_div(LatencyPolicy::COST_MULTIPLIER_DENOMINATOR)
                .unwrap_or(0) as u64;
            self.env
                .vm_registries
                .runtime_metrics
                .add_reductions(scaled);
            self.kernel.with_resident_mut(pid, |process| {
                process.reductions = process.reductions.saturating_add(scaled);
            });
        }
        if self
            .kernel
            .with_rescheduled_resident_mut(pid, |proc| {
                proc.pending_trap = None;
                proc.status = ProcessStatus::Runnable;
            })
            .is_none()
        {
            return;
        }
        match outcome {
            Ok(result) => {
                // A process-local completion builder ran under this parked
                // process's installed arena, so its certified result can move
                // directly into X0. Every unmarked result keeps the ordinary
                // ownership boundary: cross-process trap replies such as
                // `io:get_line` and `process_info` may point into the OWNER's
                // region and must be copied into the requester.
                let result = match result_residency {
                    dreamvm_resources::native_trap::TrapResultResidency::BuiltInResumingYoung => {
                        #[cfg(feature = "test-observability")]
                        self.trap_result_observation
                            .record_certified_local_adoption();
                        result
                    }
                    dreamvm_resources::native_trap::TrapResultResidency::NeedsHomeCopy => {
                        let (result, copied) = self
                            .kernel
                            .with_resident_mut(pid, |proc| {
                                // The young-length delta is measured
                                // unconditionally: it is one field read, and
                                // making it conditional would leave `proc`
                                // unused in the build that neither installs an
                                // arena nor observes the copy.
                                let young_before = proc.heap.young_len();
                                let result = {
                                    #[cfg(feature = "unsafe-arena")]
                                    // SAFETY: the copied result is installed in x0 of this
                                    // same parked process before it can run or collect. The
                                    // intervening socket-mode check cannot schedule a
                                    // collection, and the register bank is part of this
                                    // heap's GC root set.
                                    let mut dest = unsafe { proc.heap.young_arena() };
                                    #[cfg(not(feature = "unsafe-arena"))]
                                    let mut dest = dreamvm_term::Arena::off_heap();
                                    result.copy_into(&mut dest)
                                };
                                let copied = proc.heap.young_len().saturating_sub(young_before);
                                (result, copied)
                            })
                            .expect("a resuming trap retains its resident process");
                        let _ = copied;
                        #[cfg(feature = "test-observability")]
                        self.trap_result_observation.record_home_copy(copied);
                        result
                    }
                };
                // A `gen_tcp:connect` socket defaults to `{active, true}`
                // (OTP `connect_options/2`). The connect trap future runs on
                // a tokio worker thread where the per-VM socket-delivery
                // registry is not installed, so it parks the active mode on
                // the socket instead of arming. Arm it here, on the slot
                // thread (the registry was installed around this drain), so
                // the connecting process receives `{tcp, S, _}` without any
                // `setopts`/`controlling_process` hop. A `{ok, Socket}` whose
                // Socket carries no parked mode (a passive connect, accept,
                // recv/send/etc.) is a cheap no-op.
                arm_connect_active_if_pending(&result);
                let _ = self.kernel.with_beam_task_mut(&pid_term, |task| {
                    task.interp.x_regs[0] = result;
                });
                tracing::trace!(
                    target: "dreamvm_sched::trap_resume",
                    "pending_trap_wake_ok",
                );
            }
            Err(exc) => {
                // Detach the exception's terms off-heap (as for the Ok arm).
                // `detach_from_arena` is `unsafe-arena`-gated (a no-op-shaped
                // deep copy otherwise), so the detach is feature-gated; the
                // non-arena build keeps the exception as-is.
                #[cfg(feature = "unsafe-arena")]
                let exc = {
                    let mut exc = exc;
                    exc.detach_from_arena();
                    exc
                };
                let _ = self.kernel.with_beam_task_mut(&pid_term, |task| {
                    task.interp.exception = Some(exc);
                });
                tracing::trace!(
                    target: "dreamvm_sched::trap_resume",
                    "pending_trap_wake_err",
                );
            }
        }
    }

    /// Interrupt a trap-parked process for a fatal or direct exit signal:
    /// poll its pending trap ONCE, then either deliver the completed op's real
    /// outcome or abandon the still-pending op with `{error, closed}`.
    ///
    /// A `TrapWaiting` process blocked inside an async-I/O BIF (`gen_tcp:accept`,
    /// `recv`, ...) has no Erlang-level receive boundary to absorb a signal, and
    /// its trap future may never resolve. When an exit signal lands in its queue
    /// (the supervisor-shutdown `exit(Pid, shutdown)` to a child) the only way it
    /// can ever be observed is to resume the process.
    ///
    /// Polling once distinguishes an operation that already completed from one
    /// that still needs to be abandoned. A completed operation delivers its
    /// real result or exception through the shared
    /// [`Self::resolve_ready_trap`] tail -- matching OTP, where a completed
    /// dirty NIF's result reaches a `trap_exit` survivor (`erl_nif.c`
    /// `erts_call_dirty_nif`: the result is scheduled unless the process is
    /// exiting) and a yielding BIF continuation resumes after the signal
    /// converts to a message (signals are handled at schedule-in,
    /// `erl_process.c` `erts_proc_sig_handle_incoming`). Only a STILL-PENDING
    /// op is abandoned: its future is dropped (dropping the tokio JoinHandle
    /// cancels the spawned I/O task -- the same cleanup the kill arm of
    /// `deliver_exit_signal` performs) and the BIF returns `{error, closed}`
    /// (the shape a real socket close yields), so user code on its
    /// `{error, _}` clause handles it without a special case.
    ///
    /// The abandon arm for a non-fatal DIRECT `exit/2` is a deliberate,
    /// caller-visible deviation from OTP: OTP either delivers the real result
    /// later (dirty NIFs, yielding BIFs) or never interrupts the blocking op at
    /// all (message-driven I/O like `prim_inet` accept, where a survivor's
    /// `{'EXIT',..}` sits unmatched in the mailbox while accept keeps blocking).
    /// DREAM chooses promptness: a supervisor `exit(Pid, shutdown)` must reach
    /// a process blocked in
    /// `gen_tcp:accept infinity`. Excluded from the differential suites.
    ///
    /// Either way the process re-enters its loop, hits its next `receive`, and
    /// drains the exit signal there -- where the up-to-date `trap_exit` flag
    /// decides terminate-vs-message (A.15). `Term::tuple`/`Term::atom` build
    /// heap-independent `Box`-RAII terms, so the abandon result is safe to hand
    /// to the resuming process without an arena copy.
    #[cfg_attr(feature = "unsafe-arena", allow(unsafe_code))]
    pub(crate) fn interrupt_trap_with_exit_signal(&mut self, pid: &DreamPid) {
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let Some(pid_term) = self.kernel.resident_pid(pid) else {
            return;
        };
        #[cfg(feature = "term-heap-kernel-migration")]
        if self.kernel.resident_pid(pid).is_none() {
            return;
        }
        // OTP's `erts_code_purger` owns purge progress independently of the
        // process that made the request. DREAM retains both soft-scan waits and
        // hard-purge victim progress on the trapped caller, so a trappable exit
        // must not cancel either trap and strand the body-once continuation.
        // A fatal exit ordinarily takes the terminal path below. The one exact
        // exception is a hard scan that authorizes a retained
        // `code:load_binary/3` candidate: the code service already owns that
        // candidate independently, so the caller must keep its trap until the
        // scan decision and final publication result are both delivered. Leave
        // the signal queued in either barrier phase; the interpreter drains it
        // before any post-load BEAM instruction can run.
        let surviving_purge_in_flight = self
            .kernel
            .with_resident(pid, |process| {
                let Some(scan) = process
                    .rare_opt()
                    .and_then(|rare| rare.pending_purge_scan.as_ref())
                else {
                    return false;
                };
                !process.has_pending_fatal_exit()
                    || (scan.is_hard
                        && scan.purpose == dreamvm_process::PendingPurgePurpose::ResumeLoadBinary)
            })
            .unwrap_or(false);
        let surviving_load_binary_final = self
            .kernel
            .with_beam_task(pid, |task| {
                task.interp.has_retained_load_binary_signal_barrier()
            })
            .unwrap_or(false);
        if surviving_purge_in_flight || surviving_load_binary_final {
            self.kernel
                .with_resident_ops(|residents| residents.publish_pending_trap(pid));
            return;
        }

        // A fatal signal, such as a direct
        // `exit(Pid, kill)` (unconditional, untrappable) or an abnormal exit to
        // a non-trapping process, terminates the target with no further user
        // code. It must not take the poll-once-and-resume path below: resuming
        // hands the abandoned trap's `{error, closed}` back as the BIF's return
        // value, and the process then runs its continuation (the code after the
        // call) before finally dying at its next receive. OTP runs nothing.
        //
        // So: drop the trap and let the signal drain kill the process. The
        // poll-once resume below is for a TRAPPABLE DIRECT exit, where the
        // process legitimately survives to see an `{'EXIT', ..}` message and
        // the promptness deviation (substrate 1.5 / ADR 0030) applies. Trapped
        // linked exits never call this function; they stay queued behind I/O.
        //
        // Found by the E5 acceptance demo: a `kill` mid-dirty-BIF resumed the
        // victim, which then `send`-ed to a LiveView from beyond the grave.
        if self
            .kernel
            .with_resident(pid, |p| p.has_pending_fatal_exit())
            .unwrap_or(false)
        {
            // Drop the parked op: the process is dying and a result has no one
            // left to receive it. Do not resume it: that would re-enter the
            // interpreter after the trapping call and run the continuation.
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            self.kernel.with_resident_mut(pid, |proc| {
                proc.pending_trap = None;
                proc.mailbox_await = None;
                proc.trap_wants_mailbox = false;
            });
            #[cfg(feature = "term-heap-kernel-migration")]
            {
                let _ = self.take_pending_trap_for_terminal(pid);
            }
            // Apply the queued signals HERE, from the signals themselves, so no
            // bytecode can execute between the fatal one and the death. The
            // arrival-ordered PREFIX ahead of it is applied, not discarded:
            // OTP's `erts_proc_sig_handle_incoming` folds every signal it
            // reaches normally and only hands the REMAINDER to
            // `erts_proc_sig_handle_exit`. A queued `Monitor` or `Link` in that
            // prefix therefore becomes a real relationship whose observer sees
            // the dying process's own reason, and one behind the fatal signal
            // is answered `noproc` by
            // `ResidentOwner::clean_up_exit_relationship_signals`. Popping the
            // prefix here and inspecting only `Signal::Exit` destroyed both
            // halves: the observer was never answered at all, and a queued
            // `PortExit` -- fatal to a non-trapping owner per
            // `erl_proc_sig_queue.c::handle_exit_signal` -- was dropped
            // entirely, leaving the process alive with its parked op abandoned.
            //
            // This is the same fold `Self::service_suspended_process_signals`
            // runs for a suspended resident, so a signal means the same thing
            // whether its owner is parked under `suspend` or parked on I/O.
            match self.fold_parked_signals(pid) {
                ParkedFoldOutcome::Terminated => {
                    tracing::trace!(
                        target: "dreamvm_sched::trap_resume",
                        "fatal_exit_killed_trap_parked_process_without_resuming",
                    );
                    return;
                }
                // A bounded deferred-message slice ran and published its own
                // continuation turn. The fatal signal is still queued behind
                // the placeholder, so re-entering this path is what advances
                // it; resuming would run the continuation this arm exists to
                // prevent.
                ParkedFoldOutcome::Yielded => return,
                ParkedFoldOutcome::Drained => {
                    #[cfg(feature = "term-heap-kernel-migration")]
                    {
                        let _ = self.resolve_ready_trap_completion(
                            pid,
                            TrapCompletion::Resume(Box::new(InterruptedTrapClosed)),
                        );
                        return;
                    }
                }
            }
            // Unreachable in practice (`has_pending_fatal_exit` just said one is
            // queued), but if the queue changed under us, fall through to the
            // ordinary resume path rather than stranding the process.
        }

        // An activation reservation is an internal replay barrier, not an I/O
        // operation whose cancellation is observable as `{error, closed}`.
        // A trappable direct exit leaves that signal queued and republishes
        // the exact wait. Closing the server or completing the activation
        // claim wakes the same receiver; the process then restores X0 and
        // replays before it can observe the queued exit.
        let module_activation_wait = self
            .kernel
            .with_beam_task(pid, |task| {
                task.interp.has_pending_module_activation_retry()
            })
            .unwrap_or(false);
        if module_activation_wait {
            self.kernel.publish_pending_trap(pid);
            return;
        }

        // A fiber has no interpreter loop to turn a trapped exit signal into an
        // `{'EXIT', ...}` mailbox message. Fold its native signals first, then
        // resume through the ordinary fiber poller so the per-poll channel is
        // installed and the waiting receive gets the lifecycle delivery.
        if self
            .kernel
            .with_resident(pid, |process| process.flags.is_fiber)
            .unwrap_or(false)
        {
            self.drain_native_process_signals(pid);
            // Link EXIT delivery can pre-flip a mailbox-waiting fiber to
            // `Runnable` and install lane membership. The body is still a
            // parked trap: settle that transition before polling. The same
            // exit walk may already have queued both EXIT and DOWN under one
            // nomination; a Pending poll republishes the trap so the next
            // slot can consume the second arrival in order.
            self.kernel.with_rescheduled_resident_mut(pid, |process| {
                process.status = ProcessStatus::TrapWaiting;
            });
            if self
                .kernel
                .with_resident(pid, dreamvm_process::Process::has_deferred_message_builders)
                .unwrap_or(false)
            {
                // The bounded signal fold published the builder continuation.
                // Polling now would let the fiber inspect past its
                // arrival-positioned placeholder.
                return;
            }
            self.poll_fiber_trap(pid);
            return;
        }

        let noop_waker = futures_util::task::noop_waker_ref();
        let mut noop_cx = std::task::Context::from_waker(noop_waker);

        // A mailbox-awaiting process (`TrapWaiting` plus `mailbox_await`,
        // no `pending_trap`) interrupted by an exit signal. Poll-once analog of
        // the trap path: scan the inbox once. A queued match delivers
        // `{ok, Msg}` (and a concurrently-fired deadline delivers `timeout`);
        // an unresolved await is abandoned with `X[0] = interrupted` (the
        // internal cancellation shape). Either way the process
        // resumes, hits its next receive, and drains the exit signal there.
        // A resolvable await delivers its real
        // result; only an unresolved one is abandoned for signal promptness.
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let Some(mailbox_resolution) = self.kernel.with_resident_mut(pid, |proc| {
            proc.mailbox_await.as_ref()?;
            #[cfg(feature = "unsafe-arena")]
            // SAFETY: the parked process remains owner-held while its
            // mailbox-await state is resolved.
            let arena_guard = unsafe { proc.heap.install_arena() };
            let resolution = proc.resolve_mailbox_await();
            #[cfg(feature = "unsafe-arena")]
            drop(arena_guard);
            resolution
        }) else {
            return;
        };
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let mailbox_result = mailbox_resolution.map(|resolution| {
            let atom =
                |s: &[u8]| Term::atom(erly_symbols::Atom::from_utf8(s).expect("static atom fits"));
            let result = match resolution {
                dreamvm_process::MailboxAwaitResolution::Matched {
                    reply,
                    message,
                    token,
                    spec,
                } => {
                    self.kernel.with_resident_ops(|residents| {
                        dreamvm_bif_erlang::seq_trace::apply_native_receive_semantics(
                            residents, pid, &message, token,
                        );
                        dreamvm_bif_erlang::process::cleanup_mailbox_await(pid, &spec, residents);
                    });
                    reply
                }
                dreamvm_process::MailboxAwaitResolution::TimedOut { reply, spec } => {
                    self.kernel.with_resident_ops(|residents| {
                        dreamvm_bif_erlang::process::cleanup_mailbox_await(pid, &spec, residents);
                    });
                    reply
                }
                // StillWaiting (or a self-healed empty state): force-abandon.
                // `resolve_mailbox_await` left the state installed on
                // StillWaiting, so clear it here.
                dreamvm_process::MailboxAwaitResolution::StillWaiting => {
                    let spec = self
                        .kernel
                        .with_resident_mut(pid, |proc| {
                            let state = proc.mailbox_await.take();
                            proc.trap_wants_mailbox = false;
                            state.map(|state| state.spec)
                        })
                        .flatten();
                    let interrupted = atom(b"interrupted");
                    if let Some(spec) = spec {
                        self.kernel.with_resident_ops(|residents| {
                            dreamvm_bif_erlang::process::cleanup_mailbox_await(
                                pid, &spec, residents,
                            );
                        });
                    }
                    interrupted
                }
            };
            self.kernel.with_rescheduled_resident_mut(pid, |proc| {
                proc.status = ProcessStatus::Runnable;
            });
            result
        });
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        if let Some(result) = mailbox_result {
            let _ = self.kernel.with_beam_task_mut(&pid_term, |task| {
                task.interp.x_regs[0] = result;
            });
            tracing::trace!(
                target: "dreamvm_sched::trap_resume",
                "mailbox_await_interrupted_by_exit_signal",
            );
            return;
        }

        // Poll once under the same arena discipline as
        // `resume_completed_traps` (#47): a completed future's outer body
        // builds its result term during this poll, so it must allocate
        // into the resuming process's young region, not off-slot.
        let Some(polled) = self.kernel.with_resident_mut(pid, |proc| {
            #[cfg(feature = "unsafe-arena")]
            // SAFETY: the parked process remains exclusively owner-held
            // through this poll; the guard drops before lifecycle changes.
            let arena_guard = unsafe { proc.heap.install_arena() };
            let polled = dreamvm_resources::native_trap::collect_resume_effects(|| {
                if let Some(fut) = proc.pending_trap.as_mut() {
                    fut.as_mut().poll(&mut noop_cx)
                } else {
                    // No trap installed (a `TrapWaiting` park owned by the
                    // apply_fun seam): nothing to poll; take the abandon arm
                    // below, which resumes the process through the normal
                    // abandon path.
                    std::task::Poll::Pending
                }
            });
            #[cfg(feature = "unsafe-arena")]
            drop(arena_guard);
            polled
        }) else {
            return;
        };
        #[cfg(feature = "term-heap-kernel-migration")]
        let poll_result = polled;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let (poll_result, result_residency) = polled;

        if let std::task::Poll::Ready(outcome) = poll_result {
            tracing::trace!(
                target: "dreamvm_sched::trap_resume",
                "trap_exit_interrupt_delivers_completed_result",
            );
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            self.resolve_ready_trap(pid, outcome, result_residency);
            #[cfg(feature = "term-heap-kernel-migration")]
            {
                if self.take_pending_trap_for_terminal(pid) {
                    let _ = self.resolve_ready_trap_completion(pid, outcome);
                }
            }
            return;
        }

        // Still pending: abandon the op and resume with `{error, closed}`.
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        if self
            .kernel
            .with_rescheduled_resident_mut(pid, |proc| {
                proc.pending_trap = None;
                proc.status = ProcessStatus::Runnable;
            })
            .is_none()
        {
            return;
        }

        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let atom =
            |s: &[u8]| Term::atom(erly_symbols::Atom::from_utf8(s).expect("static atom fits"));
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let result = Term::tuple(vec![atom(b"error"), atom(b"closed")]);
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let _ = self.kernel.with_beam_task_mut(&pid_term, |task| {
            task.interp.x_regs[0] = result;
        });
        #[cfg(feature = "term-heap-kernel-migration")]
        {
            if self.take_pending_trap_for_terminal(pid) {
                let _ = self.resolve_ready_trap_completion(
                    pid,
                    TrapCompletion::Resume(Box::new(InterruptedTrapClosed)),
                );
            }
        }
        tracing::trace!(
            target: "dreamvm_sched::trap_resume",
            "trap_interrupted_by_exit_signal",
        );
    }

    /// Append `msg` to `pid`'s mailbox (if it is live) and wake it when parked.
    ///
    /// A no-op if `pid` is not in the table (already exited): OTP silently drops
    /// a message sent to a dead process.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub(super) fn deliver_to_mailbox(&mut self, pid: &DreamPid, msg: Term) {
        if !self
            .kernel
            .with_resident_ops(|residents| residents.send(pid, msg))
        {
            return; // dead/unknown target: message dropped (OTP semantics).
        }
        // Wake a parked owner by making it runnable and re-enqueuing it.
        if self
            .kernel
            .with_resident(pid, |p| p.wake_eligible())
            .unwrap_or(false)
        {
            self.kernel.with_rescheduled_resident_mut(pid, |proc| {
                proc.status = ProcessStatus::Runnable;
            });
        }
    }

    /// Intern an atom name into an atom `Term`. Helper for building delivery
    /// message tuples.
    fn intern_atom(&self, name: &str) -> Term {
        Term::atom_indexed(
            self.env
                .atom_table
                .intern(name)
                .expect("atom table cap exceeded"),
        )
    }

    /// Convert a [`PortMessage`] into its BEAM mailbox term.
    ///
    /// OTP shapes (`erts/emulator/beam/io.c` `deliver_read_message`):
    /// - `Data`       -> `{Port, {data, Data}}`
    /// - `LineData`   -> `{Port, {data, {eol | noeol, Line}}}` (line mode)
    /// - `Eof`        -> `{Port, eof}`
    /// - `ExitStatus` -> `{Port, {exit_status, N}}`
    /// - `Closed`     -> `{Port, closed}`
    /// - `Connected`  -> `{Port, connected}`
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn port_message_term(&self, port_term: &Term, msg: &PortMessage, binary_mode: bool) -> Term {
        match msg {
            PortMessage::Data(bytes) => Term::tuple(vec![
                port_term.clone(),
                Term::tuple(vec![
                    self.intern_atom("data"),
                    dreamvm_port::ops::port_data_payload(bytes.clone(), binary_mode),
                ]),
            ]),
            // Line mode: the data payload is wrapped in `{eol | noeol, Line}`.
            // OTP: `erts/emulator/beam/io.c` `deliver_read_message` line-buffer
            // path: `{Port, {data, {eol | noeol, Line}}}`.
            PortMessage::LineData { bytes, eol } => Term::tuple(vec![
                port_term.clone(),
                Term::tuple(vec![
                    self.intern_atom("data"),
                    Term::tuple(vec![
                        self.intern_atom(if *eol { "eol" } else { "noeol" }),
                        dreamvm_port::ops::port_data_payload(bytes.clone(), binary_mode),
                    ]),
                ]),
            ]),
            // ram_file_drv reply: `{Port, {data, Reply}}`. The reply head is
            // always a list of integers; in binary mode the data tail is the
            // binary improper-list tail (`[h0, .. | <<tail>>]`), in list mode
            // the tail bytes are appended as list elements. OTP:
            // `ram_file.erl` `get_response/1` matches `[Response | Rest]`.
            PortMessage::RamReply(reply) => Term::tuple(vec![
                port_term.clone(),
                Term::tuple(vec![
                    self.intern_atom("data"),
                    ram_reply_payload(reply, binary_mode),
                ]),
            ]),
            PortMessage::Eof => Term::tuple(vec![port_term.clone(), self.intern_atom("eof")]),
            PortMessage::ExitStatus(code) => Term::tuple(vec![
                port_term.clone(),
                Term::tuple(vec![
                    self.intern_atom("exit_status"),
                    Term::from(*code as i64),
                ]),
            ]),
            PortMessage::Closed => Term::tuple(vec![port_term.clone(), self.intern_atom("closed")]),
            PortMessage::Connected => {
                Term::tuple(vec![port_term.clone(), self.intern_atom("connected")])
            }
            // `Exit` is a port-exit signal, not a mailbox tuple. The drain loop
            // routes it to `deliver_port_exit_signal` before reaching here.
            PortMessage::Exit => {
                unreachable!("PortMessage::Exit is handled as a signal, not a mailbox term")
            }
        }
    }

    /// Deliver a port-exit signal to the port's owner on natural child EOF.
    ///
    /// OTP routes this through `erts_deliver_port_exit(prt, prt->common.id,
    /// reason, ...)` (`erts/emulator/beam/io.c`), which is the port analogue of
    /// a link-propagated process exit. The owner's `trap_exit` flag decides the
    /// outcome, exactly as for a process exit signal
    /// (`erl_proc_sig_queue.c::handle_exit_signal`):
    ///
    /// - **Trapping owner**: the signal becomes an `{'EXIT', Port, Reason}`
    ///   message in the mailbox. Note `From` is the *Port*, not a Pid.
    /// - **Non-trapping owner, reason `normal`**: silently consumed -- the
    ///   owner does not die and receives no message (the port link is simply
    ///   removed). This is the common case for a clean child EOF.
    /// - **Non-trapping owner, abnormal reason**: the owner exits with that
    ///   reason. (Natural EOF only ever produces `normal`; the abnormal arm is
    ///   here to cover the general port-exit contract, e.g. a future
    ///   `driver_failure_atom` path.)
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub(crate) fn deliver_port_exit_signal(
        &mut self,
        port: &dreamvm_term::Port,
        owner_pid: &DreamPid,
        reason: ExitReason,
    ) {
        if owner_pid
            .local_parts(self.kernel.state().identity_domain())
            .is_none()
        {
            return;
        }
        let trapping = self
            .kernel
            .with_resident(owner_pid, |p| p.flags.trap_exit)
            .unwrap_or(false);

        if trapping {
            let exit_atom = self.intern_atom("EXIT");
            let port_term = Term::port(port.clone());
            let reason_term = reason.into_term(&self.env.atom_table);
            let msg = Term::tuple(vec![exit_atom, port_term, reason_term]);
            self.deliver_to_mailbox(owner_pid, msg);
        } else if !reason.is_normal() {
            // Non-trapping owner, abnormal reason: the owner dies with it.
            self.terminate_process_immediately(owner_pid, reason);
        }
        // Non-trapping owner + `normal`: silently consumed (owner survives).
    }

    /// Drain selected move-only spawn intents through their stopped child heap.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(super) fn drain_spawn_intents(&mut self) {
        use crate::process_kernel::{SelectedPendingBeamActivation, SelectedPendingBeamExit};
        use crate::resident_store::PendingBeamIntentHeader;

        while let Some((pid, header)) = self.kernel.pending_beam_intent_front() {
            let PendingBeamIntentHeader::Mfa {
                module: intent_module,
                function: intent_function,
                arity,
            } = &header
            else {
                let plan = match selected_spawn_terminal_plan(&header) {
                    Ok(plan) => plan,
                    Err(()) => return,
                };
                match self
                    .kernel
                    .build_selected_pending_beam_exit(&pid, &header, plan)
                {
                    SelectedPendingBeamExit::Ready {
                        reason,
                        retirement_incident,
                    } => {
                        if retirement_incident {
                            tracing::error!(
                                target: "dreamvm_sched::spawn",
                                "selected spawn terminal import contained an owner panic"
                            );
                        }
                        self.terminate_process_immediately(&pid, reason);
                    }
                    SelectedPendingBeamExit::Fatal => {
                        self.terminate_process_immediately(&pid, ExitReason::SystemLimit);
                    }
                    SelectedPendingBeamExit::Retry | SelectedPendingBeamExit::Stale => return,
                }
                continue;
            };
            let arity_u32 = match u32::try_from(*arity) {
                Ok(arity) => arity,
                Err(_) => {
                    self.terminate_process_immediately(&pid, ExitReason::SystemLimit);
                    continue;
                }
            };
            let native_entry =
                self.env
                    .native_entry(intent_module.atom(), intent_function.atom(), arity_u32);
            let intent_key = pid
                .local_parts(self.kernel.state().identity_domain())
                .expect("a pending spawn belongs to this VM");
            let awaiting_autoload = self.io.spawn_module_load_intents.contains_key(&intent_key);
            let needs_autoload = native_entry.is_none()
                && self.env.boot_mode.get() != dreamvm_config::BootMode::Embedded
                && (awaiting_autoload || !self.env.modules.contains(intent_module));
            let mut autoload_failed = false;
            if needs_autoload {
                match self.poll_spawn_intent_autoload(&pid, intent_module) {
                    super::module_load::SpawnIntentAutoload::Parked => {
                        if !self.kernel.defer_pending_beam_intent_front(&pid) {
                            return;
                        }
                        continue;
                    }
                    super::module_load::SpawnIntentAutoload::Ready => {}
                    super::module_load::SpawnIntentAutoload::Failed => {
                        autoload_failed = true;
                    }
                }
            }
            let resolved = if autoload_failed {
                None
            } else if let Some((module, entry_ip)) = native_entry {
                Some((module, entry_ip))
            } else {
                self.acquire_current_dispatch_module(intent_module)
                    .and_then(|module| {
                        let entry_ip = module
                            .module()
                            .functions
                            .iter()
                            .find(|entry| {
                                module.module().atom(entry.name).is_some_and(|name| {
                                    name == intent_function.atom() && entry.arity == arity_u32
                                })
                            })
                            .and_then(|entry| {
                                module.module().label_offsets.get(&entry.entry).copied()
                            })?;
                        Some((module, entry_ip))
                    })
            };
            let Some((module, entry_ip)) = resolved else {
                let plan = match selected_spawn_terminal_plan(&header) {
                    Ok(plan) => plan,
                    Err(()) => return,
                };
                match self
                    .kernel
                    .build_selected_pending_beam_exit(&pid, &header, plan)
                {
                    SelectedPendingBeamExit::Ready {
                        reason,
                        retirement_incident,
                    } => {
                        if retirement_incident {
                            tracing::error!(
                                target: "dreamvm_sched::spawn",
                                "selected undef import contained an owner panic"
                            );
                        }
                        self.terminate_process_immediately(&pid, reason);
                    }
                    SelectedPendingBeamExit::Fatal => {
                        self.terminate_process_immediately(&pid, ExitReason::SystemLimit);
                    }
                    SelectedPendingBeamExit::Retry | SelectedPendingBeamExit::Stale => return,
                }
                continue;
            };
            let plan = match selected_spawn_argument_plan(*arity) {
                Ok(plan) => plan,
                Err(()) => return,
            };

            let static_placement = self
                .kernel
                .state()
                .cross_sched_home()
                .filter(|home| self.kernel.state().resolve_home(&pid) != Some(*home));
            let pid_directory = self.kernel.state().pid_directory_handle();
            let Some(generation) = pid_directory.directory_generation(&pid) else {
                return;
            };
            let directory_activation =
                match pid_directory.prepare_pending_spawn_activation(&pid, generation) {
                    Ok(activation) => activation,
                    Err(_) => return,
                };
            let placement_directory = Arc::clone(&self.env.migration_override);
            let placement = if let Some(home) = static_placement {
                #[cfg(test)]
                let prepared = if pending_placement_capacity_failure_is_forced() {
                    Err(dreamvm_resources::cross_sched::MigrationOverrideReservationError::Capacity)
                } else {
                    placement_directory.prepare_fresh_set(&pid, home)
                };
                #[cfg(not(test))]
                let prepared = placement_directory.prepare_fresh_set(&pid, home);
                match prepared {
                    Ok(placement) => Some(placement),
                    Err(
                        dreamvm_resources::cross_sched::MigrationOverrideReservationError::Capacity,
                    ) => return,
                    Err(
                        dreamvm_resources::cross_sched::MigrationOverrideReservationError::ForeignPid
                        | dreamvm_resources::cross_sched::MigrationOverrideReservationError::AlreadyPresent,
                    ) => {
                        self.terminate_process_immediately(&pid, ExitReason::SystemLimit);
                        continue;
                    }
                }
            } else {
                None
            };
            match self.kernel.activate_selected_pending_beam(
                &pid,
                intent_module,
                intent_function,
                *arity,
                module,
                entry_ip,
                plan,
                directory_activation,
                |directory_activation, _status| {
                    #[cfg(test)]
                    pending_spawn_activation_failpoint(
                        PendingSpawnActivationFailpoint::AfterPrivateSeat,
                        &pid,
                        _status.clone(),
                    );
                    if let Some(placement) = placement {
                        placement.publish();
                    }
                    directory_activation.publish();
                    #[cfg(test)]
                    pending_spawn_activation_failpoint(
                        PendingSpawnActivationFailpoint::AfterDirectoryActivation,
                        &pid,
                        _status.clone(),
                    );
                },
            ) {
                SelectedPendingBeamActivation::Activated {
                    retirement_incident,
                } => {
                    if retirement_incident {
                        tracing::error!(
                            target: "dreamvm_sched::spawn",
                            "selected spawn argument import contained an owner panic"
                        );
                    }
                }
                SelectedPendingBeamActivation::Fatal => {
                    self.terminate_process_immediately(&pid, ExitReason::SystemLimit);
                }
                SelectedPendingBeamActivation::Retry | SelectedPendingBeamActivation::Stale => {
                    return;
                }
            }
        }
        self.drain_resident_signal_wakeups();
    }

    /// Drain spawn intents from ProcessState and install BEAM Tasks in the Store.
    ///
    /// Consumes mutation-indexed processes whose pending execution payload is
    /// a `spawn_intent`. A successful intent seats a `Task<P>` with the
    /// process's exact priority. `Created` and pre-activation `Runnable`
    /// children publish one runnable token; `Suspended` children retain their
    /// hold and seat the Task without a token. Terminal intents and unresolved
    /// entries close the child through the ordinary process-exit path.
    ///
    /// Called after each `run_one` slot and on `Drained` to ensure no orphaned
    /// spawn intents remain.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub(super) fn drain_spawn_intents(&mut self) {
        // Published candidates with pending spawn intents. The index is
        // mutation-driven, so the empty slot path does not scan every process.
        let pids_with_intents: Vec<DreamPid> = self.kernel.pids_with_spawn_intents();

        for pid in pids_with_intents {
            let Some(_pid_identity) = self.kernel.resident_pid(&pid) else {
                continue;
            };
            if self.has_task(&pid) {
                continue;
            }

            // Clone the exact Store-owned plan for preparation. The retained
            // plan remains the rollback payload until activation atomically
            // replaces it with the Task.
            let intent = match self.kernel.pending_beam_intent(&pid) {
                Some(intent) => intent,
                None => continue,
            };

            match intent {
                dreamvm_process::SpawnIntent::Mfa {
                    module: intent_module,
                    function: intent_function,
                    args: intent_args,
                } => {
                    let intent_args: Vec<Term> = intent_args
                        .into_iter()
                        .map(dreamvm_term::OffHeapTerm::into_term)
                        .collect();
                    // The shared module table is authoritative. Same-slot loads
                    // enter it before this drain.
                    let arity = intent_args.len() as u32;

                    // Native targets enter through the immutable hidden catalog.
                    // OTP's spawn_init applies the MFA rather than entering its
                    // loaded module's `nif_error` stub. The catalog module keeps
                    // that call in the interpreter and gives higher-order BIFs
                    // the caller frame their callback continuation resumes into.
                    let native_entry =
                        self.env
                            .native_entry(intent_module.atom(), intent_function.atom(), arity);

                    // Autoload the target module from the code path if it is not
                    // yet in the dispatch table. OTP runs the child through
                    // `erts_internal:spawn_init({M,F,A})` -> `apply(M, F, A)`; an
                    // unloaded `M` triggers `error_handler:undefined_function/3`
                    // -> `code:ensure_loaded(M)`, loading it before the call. DREAM
                    // resolves the entry IP eagerly here, so without this autoload
                    // `spawn(M, F, A)` of a not-yet-loaded but code-path-present
                    // module fails `undef` (the child is created then dies) -- the
                    // common shell / `-eval` case, where the spawned module was
                    // never referenced and so never lazily loaded. Embedded mode
                    // keeps the no-autoload semantics (caller must pre-load),
                    // mirroring `code:ensure_loaded/1` returning `{error, embedded}`
                    // (same gate as the `ModuleNotLoaded` dispatch handler).
                    let intent_key = pid
                        .local_parts(self.kernel.state().identity_domain())
                        .expect("a pending spawn belongs to this VM");
                    let awaiting_autoload =
                        self.io.spawn_module_load_intents.contains_key(&intent_key);
                    if native_entry.is_none()
                        && self.env.boot_mode.get() != dreamvm_config::BootMode::Embedded
                        && (awaiting_autoload || !self.env.modules.contains(&intent_module))
                        && matches!(
                            self.poll_spawn_intent_autoload(&pid, &intent_module),
                            super::module_load::SpawnIntentAutoload::Parked
                        )
                    {
                        continue;
                    }
                    let (module, native_entry_ip) = if let Some((module, entry_ip)) = native_entry {
                        (module, Some(entry_ip))
                    } else if let Some(module) =
                        self.acquire_current_dispatch_module(&intent_module)
                    {
                        (module, None)
                    } else {
                        let undef_reason =
                            self.build_undef_reason(&intent_module, &intent_function, &intent_args);
                        self.terminate_process_immediately(
                            &pid,
                            ExitReason::Abnormal(undef_reason),
                        );
                        continue;
                    };

                    // Resolve the entry IP by function name + arity.
                    let entry_ip = if let Some(entry_ip) = native_entry_ip {
                        Some(entry_ip)
                    } else {
                        module
                            .module()
                            .functions
                            .iter()
                            .find(|f| {
                                module.module().atom(f.name).is_some_and(|name| {
                                    name == intent_function.atom() && f.arity == arity
                                })
                            })
                            .and_then(|f| module.module().label_offsets.get(&f.entry).copied())
                    };

                    let entry_ip = match entry_ip {
                        Some(ip) => ip,
                        None => {
                            // MFA not found: the child process WAS created (it
                            // holds a pid), then crashes `undef` -- it is NOT a
                            // `noproc` (noproc means the pid never existed). OTP
                            // runs the child through
                            // `erts_internal:spawn_init({M,F,A})` (preloaded
                            // `erts_internal.erl:1011`), which does
                            // `apply(M, F, A)`; an absent `M:F/arity` raises
                            // `undef` with the stacktrace `[{M, F, Args, []}]`
                            // (the `error_handler` undefined-function path /
                            // `EXC_UNDEF` in `beam_common.c`). The third element
                            // is the ARGUMENT LIST (the terms passed), not the
                            // arity; the trailing `[]` is the location slot.
                            // Verified live against OTP 29.0.5: `spawn_monitor`,
                            // `spawn(M,F,A)`, and `spawn_request` all crash the
                            // child with `{undef, [{M, F, Args, []}]}`.
                            //
                            // The scheduler teardown seam walks the child's `monitors_in`
                            // (the monitor recorded by `spawn_monitor` /
                            // `spawn_request [monitor]`) and enqueues the DOWN,
                            // pushing a parked observer onto `pending_wakeups`;
                            // the flush at the end of this drain re-enqueues the
                            // parent so it observes the DOWN (see below).
                            let undef_reason = self.build_undef_reason(
                                &intent_module,
                                &intent_function,
                                &intent_args,
                            );
                            self.terminate_process_immediately(
                                &pid,
                                ExitReason::Abnormal(undef_reason),
                            );
                            continue;
                        }
                    };

                    // Build the pid term from the resident Store.
                    let pid_term = self
                        .kernel
                        .resident_pid(&pid)
                        .expect("a consumed spawn intent retains its resident process");

                    // Build the ProcessImpl for the spawned process.
                    let mut interp = ProcessImpl::<LatencyPolicy>::new(pid_term.clone());
                    interp.set_args(&intent_args);
                    interp.ip = entry_ip;

                    // Clone the MFA atoms for initial_call BEFORE moving into Task.
                    let initial_call_mfa = (intent_module.clone(), intent_function.clone(), arity);

                    // Determine the effective priority for this child.
                    // OTP: `erl_create_process` uses the spawn-opts priority
                    // when `SPO_USE_ARGS` is set, otherwise `PRIORITY_NORMAL`.
                    // ProcessState carries `proc.flags.priority` (set by
                    // `spawn_opt` / `process_flag` before this drain runs).
                    // Build the Task and queue the resident at the process's priority.
                    // Arc::clone is a cheap refcount bump; all processes running
                    // the same module share one instruction stream.
                    let task = Task::new(pid_term.clone(), interp, Arc::clone(&module));

                    let static_placement = self
                        .kernel
                        .state()
                        .cross_sched_home()
                        .filter(|home| self.kernel.state().resolve_home(&pid) != Some(*home));
                    // Resolve caller-supplied placement policy before retaining
                    // either publication write guard. A custom home resolver is
                    // allowed to inspect the PID directory, so invoking it while
                    // the exact activation shard is write-locked would permit a
                    // same-thread reentrant deadlock.
                    //
                    // Bind activation only after every callback-driven lookup.
                    // The token then pins the exact generation while placement
                    // capacity is retained and execution state is seated
                    // privately. No PID-only/idempotent activation can
                    // accidentally bless a later or already-active record.
                    let pid_directory = self.kernel.state().pid_directory_handle();
                    let generation = pid_directory
                        .directory_generation(&pid)
                        .expect("a pending spawn retains its directory generation");
                    let placement_directory = Arc::clone(&self.env.migration_override);
                    let placement = if let Some(home) = static_placement {
                        #[cfg(test)]
                        let prepared = if pending_placement_capacity_failure_is_forced() {
                            Err(dreamvm_resources::cross_sched::MigrationOverrideReservationError::Capacity)
                        } else {
                            placement_directory.prepare_fresh_set(&pid, home)
                        };
                        #[cfg(not(test))]
                        let prepared = placement_directory.prepare_fresh_set(&pid, home);
                        match prepared {
                            Ok(placement) => Some(placement),
                            Err(
                                dreamvm_resources::cross_sched::MigrationOverrideReservationError::Capacity,
                            ) => {
                                self.terminate_process_immediately(
                                    &pid,
                                    ExitReason::Abnormal(Term::atom(Atom::known("system_limit"))),
                                );
                                continue;
                            }
                            Err(
                                dreamvm_resources::cross_sched::MigrationOverrideReservationError::ForeignPid,
                            ) => {
                                panic!("a pending child must belong to the placement VM domain")
                            }
                            Err(
                                dreamvm_resources::cross_sched::MigrationOverrideReservationError::AlreadyPresent,
                            ) => {
                                panic!("a pending child cannot have stale placement metadata")
                            }
                        }
                    } else {
                        None
                    };

                    // Persist the spawn MFA as `initial_call` for
                    // `process_info(Pid, initial_call)`. OTP records
                    // this in `rp->u.initial` at spawn time
                    // (`erts/emulator/beam/erl_bif_info.c`
                    // `ERTS_PI_IX_INITIAL_CALL`).
                    //
                    // A fun spawn (`spawn/1`, `spawn_opt(F, _)`,
                    // `spawn_monitor/1`) pre-seeds `initial_call` to
                    // `{erlang, apply, 2}` at the BIF site -- OTP lowers
                    // those to `spawn(erlang, apply, [F, []])` and records
                    // `{erlang, apply, 2}`, NOT the closure's own
                    // `{Mod, '-fun-name-', 0}`. The direct-dispatch
                    // SpawnIntent::Mfa here carries the closure MFA so the
                    // child lands on the fun body, so only adopt the
                    // dispatch MFA when no OTP-visible initial_call was
                    // pre-seeded.
                    self.kernel
                        .with_resident_mut(&pid, |proc| {
                            if proc.initial_call.is_none() {
                                proc.initial_call = Some(initial_call_mfa);
                            }
                        })
                        .expect("a prepared pending-spawn activation retains its resident process");
                    // Seat the Task privately while the exact directory cell is
                    // still PendingSpawn. The process status is already
                    // observable in this window: a live suspend hold must stay
                    // Suspended and publish no queue token, while Created or a
                    // pre-activation resume publishes Runnable at the front of
                    // the priority lane. No observer can remove the child before
                    // Active.
                    //
                    // The child runs before any process that was already runnable
                    // when the spawn intent was drained.
                    //
                    // OTP semantics: `gen:register_name` (inside
                    // `gen_server:init_it/6`) is called before
                    // `proc_lib:init_ack`, so the parent's `start_link`
                    // return is guaranteed to observe the child's registration.
                    // On C BEAM this is satisfied naturally because the child
                    // runs on its scheduler thread concurrently.  On DREAM's
                    // single-threaded scheduler, a process already in the run
                    // queue can dequeue and call `whereis(Name)` BEFORE the
                    // child's first slot if it is enqueued at the back.
                    // Front-insertion closes that window: the child's first
                    // slot runs before any process that was already queued at
                    // the same priority, matching the effective OTP ordering.
                    //
                    // Regression pinned by:
                    // `spawn_intent_child_precedes_existing_runnable_process`.
                    //
                    let activated = self.kernel.activate_pending_beam(&pid, task, |_status| {
                        let directory_activation = pid_directory
                            .prepare_pending_spawn_activation(&pid, generation)
                            .expect("a pending spawn activates only its exact pending cell");
                        #[cfg(test)]
                        pending_spawn_activation_failpoint(
                            PendingSpawnActivationFailpoint::AfterPrivateSeat,
                            &pid,
                            _status.clone(),
                        );
                        if let Some(placement) = placement {
                            placement.publish();
                        }
                        directory_activation.publish();
                        #[cfg(test)]
                        pending_spawn_activation_failpoint(
                            PendingSpawnActivationFailpoint::AfterDirectoryActivation,
                            &pid,
                            _status.clone(),
                        );
                    });
                    assert!(
                        activated,
                        "a prepared pending-spawn activation retains its exact resident plan"
                    );
                }
                dreamvm_process::SpawnIntent::BadArityFun { closure } => {
                    // `spawn_opt(Fun, _)` with mismatched arity: exit the
                    // child with `{badarity, {Fun, []}}` here, on its first
                    // scheduling slot. Parent has already observed the pid
                    // synchronously; observers receive EXIT / DOWN through
                    // the regular propagation path. Observable behaviour
                    // matches OTP's `spawn_opt(F, O) -> spawn_opt(erlang,
                    // apply, [F, []], O)` lowering. We decompose the closure
                    // at the BIF layer (see `bif_spawn_1`, `bif_spawn_opt_2`)
                    // rather than routing through `erlang:apply/2`; that path
                    // exists only as an interpreter-internal intercept
                    // (`try_intercept_apply2`) and is intentionally not
                    // exposed to the scheduler's MFA-based spawn-target
                    // resolution.
                    let badarity_atom = dreamvm_term::Term::atom(
                        erly_symbols::Atom::from_utf8(b"badarity")
                            .expect("badarity is a valid atom"),
                    );
                    let inner = dreamvm_term::Term::tuple(vec![
                        closure.into_term(),
                        dreamvm_term::Term::nil(),
                    ]);
                    let reason = dreamvm_term::Term::tuple(vec![badarity_atom, inner]);
                    self.terminate_process_immediately(&pid, ExitReason::Abnormal(reason));
                }
                dreamvm_process::SpawnIntent::BadFunTuple { tuple } => {
                    // Legacy two-tuple `spawn({M, F})` / `spawn_opt({M, F}, _)`:
                    // OTP lowers it to `erlang:spawn(erlang, apply, [{M,F}, []])`
                    // (`erts/preloaded/src/erlang.erl`), so the child runs
                    // `erlang:apply({M,F}, [])`. A 2-tuple is not a fun, so
                    // `apply/2` raises `error:{badfun, {M,F}}`. Exit the child
                    // here, on its first scheduling slot, with the OTP-exact
                    // reason `{{badfun, {M,F}}, [{erlang, apply, 2, []}]}` (the
                    // `{Reason, Stacktrace}` shape of an uncaught `error`).
                    // Verified live against OTP 29.0.5.
                    //
                    // The parent has already observed a real pid synchronously;
                    // observers receive EXIT / DOWN through the regular
                    // propagation path. Building the exit here -- rather than
                    // dispatching `{M, F}` as a direct `M:F/0` MFA call --
                    // is the resilience fix: the old direct-dispatch path could
                    // route the child into the interpreter's `try_case`
                    // invariant and PANIC the host on user bytecode.
                    let badfun_atom = dreamvm_term::Term::atom(
                        erly_symbols::Atom::from_utf8(b"badfun").expect("badfun is a valid atom"),
                    );
                    let inner = dreamvm_term::Term::tuple(vec![badfun_atom, tuple.into_term()]);

                    // Stacktrace `[{erlang, apply, 2, []}]`: the single frame OTP
                    // attaches to the `apply/2` badfun raise.
                    let erlang_atom = dreamvm_term::Term::atom(
                        erly_symbols::Atom::from_utf8(b"erlang").expect("erlang is a valid atom"),
                    );
                    let apply_atom = dreamvm_term::Term::atom(
                        erly_symbols::Atom::from_utf8(b"apply").expect("apply is a valid atom"),
                    );
                    let frame = dreamvm_term::Term::tuple(vec![
                        erlang_atom,
                        apply_atom,
                        dreamvm_term::Term::int(2),
                        dreamvm_term::Term::nil(),
                    ]);
                    let stacktrace = dreamvm_term::Term::cons(frame, dreamvm_term::Term::nil());
                    let reason = dreamvm_term::Term::tuple(vec![inner, stacktrace]);
                    self.terminate_process_immediately(&pid, ExitReason::Abnormal(reason));
                }
            }
        }

        // Wake observers of early-exit children. An MFA-not-found child (above)
        // and a `BadArityFun` child both crash on this drain via
        // `exit_process`, which enqueues the DOWN / EXIT signal into a
        // monitoring / linked parent and pushes that parent onto
        // `pending_wakeups` IFF it is parked (`Waiting`). The per-slot
        // `drain_resident_signal_wakeups` already ran at the TOP of this `run_one`
        // (mod.rs), so without an explicit flush here the parent's wakeup sits
        // un-drained: in the idle branch (`run_one` dequeues nothing -> drains
        // intents -> returns `Drained`) the scheduler then parks with the DOWN
        // undelivered and the parent hangs (a lost-message resilience bug).
        // Flushing here routes those wakeups onto the run queue before
        // `drain_spawn_intents` returns -- the same observer-wake the normal
        // child-exit path uses (`erts_proc_notify_new_sig`). Idempotent: a no-op
        // when no early-exit child enqueued a wakeup (the common case), so the
        // freshly-spawned children -- enqueued directly via `enqueue_front`, not
        // through `pending_wakeups` -- are unaffected.
        self.drain_resident_signal_wakeups();
    }

    /// Build the OTP `undef` exit reason for an MFA-not-found spawn child:
    /// `{undef, [{M, F, Args, []}]}`.
    ///
    /// The child runs `erts_internal:spawn_init({M,F,A})` -> `apply(M, F, A)`;
    /// an absent `M:F/arity` raises `undef` whose single stacktrace frame is
    /// `{M, F, Args, []}` -- the actual argument list (not the arity) in the
    /// third slot and the location info `[]` in the fourth. Verified live
    /// against OTP 29.0.5 for `spawn_monitor`, `spawn(M,F,A)`, and
    /// `spawn_request`; OTP source `beam_common.c` `EXC_UNDEF` /
    /// `erts_internal.erl:1011`.
    fn build_undef_reason(
        &self,
        module: &AtomIndex,
        function: &AtomIndex,
        args: &[dreamvm_term::Term],
    ) -> dreamvm_term::Term {
        let (reason, stacktrace) = self.build_undef_exception(module, function, args);
        dreamvm_term::Term::tuple(vec![reason, stacktrace])
    }

    /// Build the raw reason and stacktrace of `error:undef` separately. Eval's
    /// typed wire preserves this split; process exit reasons join them through
    /// [`Self::build_undef_reason`].
    fn build_undef_exception(
        &self,
        module: &AtomIndex,
        function: &AtomIndex,
        args: &[dreamvm_term::Term],
    ) -> (dreamvm_term::Term, dreamvm_term::Term) {
        // Proper list of the argument terms (right fold over cons, nil tail).
        let args_list = args
            .iter()
            .rev()
            .cloned()
            .fold(dreamvm_term::Term::nil(), |tail, head| {
                dreamvm_term::Term::cons(head, tail)
            });
        // The stacktrace frame {M, F, Args, []}.
        let frame = dreamvm_term::Term::tuple(vec![
            dreamvm_term::Term::atom_indexed(module.clone()),
            dreamvm_term::Term::atom_indexed(function.clone()),
            args_list,
            dreamvm_term::Term::nil(),
        ]);
        // The stacktrace [{M, F, Args, []}].
        let stacktrace = dreamvm_term::Term::cons(frame, dreamvm_term::Term::nil());
        let undef = dreamvm_term::Term::atom_indexed(
            self.env
                .atom_table
                .intern("undef")
                .expect("atom table cap exceeded"),
        );
        (undef, stacktrace)
    }
}

/// Unwrap a mailbox-await `{ok, Msg}` result to the bare `Msg`.
///
/// `resolve_mailbox_await` returns `Matched({ok, Msg})` (the internal
/// shape a bytecode `receive` consumes); a fiber's `recv_refs` verb delivers
/// the reply itself, so the poll wrap unwraps it here. Anything not a 2-tuple
/// passes through unchanged (defensive -- resolve always builds `{ok, Msg}`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn unwrap_ok_reply(reply: Term) -> Term {
    match reply.view() {
        ReprView::Tuple(elems) if elems.len() == 2 => elems[1].clone(),
        _ => reply,
    }
}

/// Interpret a fiber `call`'s matched mailbox message (with the `{ok, _}` wrapper
/// already stripped) into the typed resume the `call` verb decodes: a gen_call
/// reply `{Mref, Reply}` -> [`Resume::Message`] carrying the bare `Reply`; a
/// monitor `{'DOWN', Mref, process, Server, Reason}` -> [`Resume::CallFailed`]
/// carrying `Reason` (the server died mid-call). The correlation ref already
/// gated the match, so position -- not ref equality -- distinguishes the two.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn gen_call_reply_outcome(msg: Term) -> Resume {
    if let ReprView::Tuple(elems) = msg.view() {
        // {'DOWN', Ref, process, Server, Reason}
        if elems.len() == 5
            && matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "DOWN")
        {
            return Resume::CallFailed(elems[4].clone());
        }
        // {Mref, Reply}
        if elems.len() == 2 {
            return Resume::Message(elems[1].clone());
        }
    }
    // Defensive: a ref-matched message of an unexpected shape -- hand it back as
    // the reply body rather than dropping it.
    Resume::Message(msg)
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn is_gen_call_down(msg: &Term) -> bool {
    matches!(
        msg.view(),
        ReprView::Tuple(elems)
            if elems.len() == 5
                && matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "DOWN")
    )
}

/// A `multi_call` gather match: which correlation ref answered, and how.
#[cfg(not(feature = "term-heap-kernel-migration"))]
enum MultiMatch {
    /// A gen_call reply `{Mref, Reply}` -- the bare `Reply` body.
    Reply(Term),
    /// A monitor `{'DOWN', Mref, ..}` -- the server died mid-call.
    Down(Term),
}

/// Split a `multi_call` gather match after stripping the `{ok, _}` wrapper
/// into its correlation ref + [`MultiMatch`], so the gather can route it to the
/// pending server. `None` for an unexpected shape (defensively ignored).
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn split_gen_call_match(msg: &Term) -> Option<(DreamRef, MultiMatch)> {
    let ReprView::Tuple(elems) = msg.view() else {
        return None;
    };
    // {'DOWN', Ref, process, Server, Reason} -- ref at element 1.
    if elems.len() == 5
        && matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "DOWN")
        && let ReprView::Ref(r) = elems[1].view()
    {
        return Some((r.clone(), MultiMatch::Down(elems[4].clone())));
    }
    // {Mref, Reply} -- ref at element 0.
    if elems.len() == 2
        && let ReprView::Ref(r) = elems[0].view()
    {
        return Some((r.clone(), MultiMatch::Reply(elems[1].clone())));
    }
    None
}

/// Build the `multi_call` completion resume: map the detached replies + failures
/// to their term-level pids (the replies stay [`dreamvm_term::OffHeapTerm`] so
/// their backing survives the resume hand-off into the verb).
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn build_multi_call_done(
    servers: Vec<DreamPid>,
    replies: Vec<(usize, dreamvm_term::OffHeapTerm)>,
    server_down: Vec<(usize, dreamvm_term::OffHeapTerm)>,
    unroutable: Vec<usize>,
    timed_out: Vec<usize>,
) -> Resume {
    use dreamvm_fiber::channel::MultiCallCompletion;

    let mut completions: Vec<Option<MultiCallCompletion>> = std::iter::repeat_with(|| None)
        .take(servers.len())
        .collect();
    for (index, reply) in replies {
        completions[index] = Some(MultiCallCompletion::Reply(reply));
    }
    for (index, reason) in server_down {
        completions[index] = Some(MultiCallCompletion::ServerDown(reason));
    }
    for index in unroutable {
        completions[index] = Some(MultiCallCompletion::Unroutable);
    }
    for index in timed_out {
        completions[index] = Some(MultiCallCompletion::Timeout);
    }
    Resume::MultiCallDone {
        outcomes: servers
            .into_iter()
            .zip(completions)
            .map(|(pid, completion)| {
                (
                    pid,
                    completion.expect("every fiber multi-call slot must complete"),
                )
            })
            .collect(),
    }
}

/// Arm a freshly connected socket's parked active-mode reader when `result` is
/// `{ok, Socket}`.
///
/// `gen_tcp:connect` defaults to `{active, true}`, but the connect trap runs on
/// a Tokio worker without the VM's socket-delivery registry installed. It parks
/// the requested mode on the socket instead. Trap resolution calls this helper
/// on the scheduler thread, where the registry is installed, so the appropriate
/// TCP or TLS reader can be armed. Other result shapes are harmless no-ops.
fn arm_connect_active_if_pending(result: &Term) {
    // Match `{ok, Socket}`; the Socket is the connected-socket resource term.
    let ReprView::Tuple(elems) = result.view() else {
        return;
    };
    if elems.len() != 2 {
        return;
    }
    let ReprView::Atom(tag) = elems[0].view() else {
        return;
    };
    if tag.atom().as_str() != "ok" {
        return;
    }
    // Both arms are safe to call: each looks the socket up in its own resource
    // table and no-ops on a foreign resource term (a gen_tcp socket is not in the
    // TLS table and vice-versa), so a `{ok, Socket}` from either connect path
    // arms exactly one reader.
    dreamvm_bif_inet::arm_pending_connect_active(&elems[1]);
    dreamvm_bif_ssl::arm_pending_connect_active(&elems[1]);
}

/// Build the `Reply` term for a `ram_file_drv` `{Port, {data, Reply}}` message.
///
/// The reply head bytes are always list elements (`ram_file.erl`'s
/// `get_response/1` matches `[Response | Rest]`). When the port is in binary
/// mode and the reply carries a data tail, that tail is delivered as the binary
/// improper-list tail (`[h0, h1, .. | <<tail>>]`), matching OTP's
/// `driver_output_binary` on a binary-mode port (probed: `[2,0,0,0,4 |
/// <<"abcd">>]`). In list mode the tail bytes are appended as ordinary list
/// integers, yielding a proper list.
fn ram_reply_payload(reply: &dreamvm_port::RamReply, binary_mode: bool) -> Term {
    // The improper tail: a binary in binary mode, the byte list in list mode,
    // or nil when there is no data tail.
    let tail = match &reply.binary_tail {
        Some(bytes) if binary_mode => Term::binary(bytes.clone()),
        Some(bytes) => bytes
            .iter()
            .rev()
            .fold(Term::nil(), |acc, &b| Term::cons(Term::from(b as i64), acc)),
        None => Term::nil(),
    };
    // Prepend the head bytes (always list integers) onto the tail.
    reply
        .head
        .iter()
        .rev()
        .fold(tail, |acc, &b| Term::cons(Term::from(b as i64), acc))
}

#[cfg(all(test, feature = "term-heap-kernel-migration"))]
mod selected_apply_route_fail_close_tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    struct DropEncode(Arc<AtomicUsize>);

    impl dreamvm_nif::Encode for DropEncode {
        fn encode_selected<'build>(
            &self,
            context: &mut dreamvm_nif::SelectedEncodeContext<'build, '_>,
        ) -> Result<dreamvm_term::BuiltTerm<'build>, RegionSetTermBuildRejection> {
            context.signed(17)
        }
    }

    impl Drop for DropEncode {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn scheduler() -> Scheduler {
        Scheduler::new(
            dreamvm_atom_table::AtomTable::default(),
            dreamvm_bif_erlang::BifTable::new(),
        )
    }

    fn register_route(
        scheduler: &mut Scheduler,
        transient: &DreamPid,
        route: crate::io::ApplyResultRoute,
    ) {
        let key = scheduler
            .apply_result_route_key(transient)
            .expect("the transient belongs to the selected scheduler");
        assert!(
            scheduler
                .io
                .apply_result_routes
                .insert(key, route)
                .is_none()
        );
    }

    fn native_reply(
        scheduler: &mut Scheduler,
    ) -> (
        dreamvm_node_substrate::NativeCallbackSender,
        dreamvm_node_substrate::NativeCallbackReceiver,
    ) {
        let receiver = scheduler
            .native_callback_handle()
            .request(Atom::known("unused"), Atom::known("unused"), Vec::new())
            .expect("the fixture deposits one native reply");
        let sender = scheduler
            .io
            .native_apply_pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .drain()
            .next()
            .expect("one fixture reply remains pending")
            .1;
        (sender, receiver)
    }

    #[test]
    fn selected_mfa_capacity_retry_preserves_order_without_replay() {
        let mut scheduler = scheduler();
        let source = dreamvm_node_substrate::SelectedApplyMfaSource::from_etf(
            Atom::known("sample"),
            Atom::known("run"),
            &[
                erly_etf::Term::Atom(Atom::known("first")),
                erly_etf::Term::Atom(Atom::known("second")),
            ],
            scheduler.vm_identity_domain(),
        )
        .expect("the selected MFA fixture remains rootless");
        scheduler.io.pending_selected_apply_mfa = Some(crate::io::PendingSelectedApplyMfa {
            state: crate::io::PendingSelectedApplyMfaState::Source(source),
            route: crate::io::ApplyResultRoute::Discard,
        });

        scheduler.io.selected_apply_mfa_capacity_fault = true;
        scheduler.drive_pending_selected_apply_mfa();
        assert!(matches!(
            scheduler
                .io
                .pending_selected_apply_mfa
                .as_ref()
                .map(|pending| &pending.state),
            Some(crate::io::PendingSelectedApplyMfaState::Source(source))
                if source.value_count() == 2
        ));

        scheduler.drive_pending_selected_apply_mfa();
        let Some(crate::io::PendingSelectedApplyMfa {
            state:
                crate::io::PendingSelectedApplyMfaState::Build {
                    remaining,
                    arguments,
                    ..
                },
            ..
        }) = scheduler.io.pending_selected_apply_mfa.as_ref()
        else {
            panic!("a successful source admission advances to Build")
        };
        assert_eq!(remaining.len(), 2);
        assert!(arguments.is_empty());

        scheduler.drive_pending_selected_apply_mfa();
        scheduler.drive_pending_selected_apply_mfa();
        let Some(crate::io::PendingSelectedApplyMfa {
            state:
                crate::io::PendingSelectedApplyMfaState::Build {
                    remaining,
                    arguments,
                    ..
                },
            ..
        }) = scheduler.io.pending_selected_apply_mfa.as_ref()
        else {
            panic!("two bounded builds retain the exact argument cohort")
        };
        assert!(remaining.is_empty());
        assert_eq!(arguments.len(), 2);
        assert_eq!(
            arguments[0]
                .as_portable_atom()
                .map(erly_symbols::Atom::as_str),
            Some("first")
        );
        assert_eq!(
            arguments[1]
                .as_portable_atom()
                .map(erly_symbols::Atom::as_str),
            Some("second")
        );

        scheduler.drive_pending_selected_apply_mfa();
        assert!(matches!(
            scheduler
                .io
                .pending_selected_apply_mfa
                .as_ref()
                .map(|pending| &pending.state),
            Some(crate::io::PendingSelectedApplyMfaState::Ready { arguments, .. })
                if arguments.len() == 2
        ));
        scheduler.drive_pending_selected_apply_mfa();
        assert!(matches!(
            scheduler
                .io
                .pending_selected_apply_mfa
                .as_ref()
                .map(|pending| &pending.state),
            Some(crate::io::PendingSelectedApplyMfaState::Spawn(request))
                if request.arguments.len() == 2
        ));
    }

    fn assert_device_apply_message(message: &Term, token: u64, result_atom: &str, raised: bool) {
        let ReprView::Tuple(fields) = message.view() else {
            panic!("device apply-result publication must be one tuple")
        };
        assert_eq!(fields.len(), 3);
        assert!(matches!(
            fields[0].view(),
            ReprView::Atom(atom) if atom.atom().as_str() == "$file_io_apply_result"
        ));
        assert_eq!(fields[1], Term::int(token as i64));
        let result = if raised {
            let ReprView::Tuple(exit) = fields[2].view() else {
                panic!("a raised tokenizer result must retain the catch tuple")
            };
            assert_eq!(exit.len(), 2);
            assert!(matches!(
                exit[0].view(),
                ReprView::Atom(atom) if atom.atom().as_str() == "EXIT"
            ));
            &exit[1]
        } else {
            &fields[2]
        };
        assert!(matches!(
            result.view(),
            ReprView::Atom(atom) if atom.atom().as_str() == result_atom
        ));
    }

    #[test]
    fn selected_device_route_publishes_exact_return_and_raise_once() {
        for raised in [false, true] {
            let mut scheduler = scheduler();
            let device = scheduler.test_admit_resident(SpawnOpts::default());
            let transient = scheduler.test_admit_resident(SpawnOpts::default());
            let key = scheduler
                .apply_result_route_key(&transient)
                .expect("the transient belongs to the selected scheduler");
            register_route(
                &mut scheduler,
                &transient,
                crate::io::ApplyResultRoute::Device {
                    device_pid: device.clone(),
                    token: 73,
                    pending: None,
                    pending_next: None,
                },
            );

            if raised {
                assert!(scheduler.route_transient_apply_exception(
                    &transient,
                    ExceptionClass::Error,
                    OwnedTerm::portable_atom(Atom::known("ordinary_reason")),
                    OwnedTerm::portable_nil(),
                    OwnedTerm::portable_atom(Atom::known("caught_reason")),
                ));
            } else {
                scheduler.route_transient_apply_result(
                    &transient,
                    OwnedTerm::portable_atom(Atom::known("tokenizer_result")),
                );
            }

            assert!(
                !scheduler.io.apply_result_routes.contains_key(&key),
                "a published device result consumes its retained route once"
            );
            let messages = scheduler
                .test_with_resident(&device, |process| process.inbox.peek_all())
                .expect("the file device remains resident");
            assert_eq!(messages.len(), 1);
            assert_device_apply_message(
                &messages[0],
                73,
                if raised {
                    "caught_reason"
                } else {
                    "tokenizer_result"
                },
                raised,
            );

            if raised {
                assert!(!scheduler.route_transient_apply_exception(
                    &transient,
                    ExceptionClass::Error,
                    OwnedTerm::portable_nil(),
                    OwnedTerm::portable_nil(),
                    OwnedTerm::portable_nil(),
                ));
            } else {
                scheduler.route_transient_apply_result(&transient, OwnedTerm::portable_nil());
            }
            assert_eq!(
                scheduler
                    .test_with_resident(&device, |process| process.inbox.message_len())
                    .expect("the file device remains resident"),
                1,
                "a duplicate completion cannot publish a second result"
            );
        }
    }

    #[test]
    fn selected_device_unavailable_callback_replies_after_publication_retry() {
        let mut scheduler = scheduler();
        let device = scheduler.test_admit_resident(SpawnOpts::default());
        let key = scheduler
            .apply_result_route_key(&device)
            .expect("the device belongs to this scheduler");
        scheduler.io.selected_device_apply_publication_fault =
            Some(crate::io::SelectedDeviceApplyPublicationFault::RootScratch);

        scheduler.fail_selected_apply_result_route(crate::io::ApplyResultRoute::Device {
            device_pid: device.clone(),
            token: 77,
            pending: None,
            pending_next: None,
        });
        assert_eq!(scheduler.io.pending_selected_device_apply_head, Some(key));
        assert_eq!(
            scheduler
                .test_with_resident(&device, |process| process.inbox.message_len())
                .expect("device remains resident"),
            0,
            "a refused terminal cannot wake the file device"
        );

        assert!(matches!(
            scheduler.drive_one_pending_selected_device_apply_result(),
            Some(SelectedDeviceApplySettlement::Settled)
        ));
        assert!(scheduler.io.pending_selected_device_apply_head.is_none());
        let messages = scheduler
            .test_with_resident(&device, |process| process.inbox.peek_all())
            .expect("device remains resident");
        assert_eq!(messages.len(), 1);
        assert_device_apply_message(&messages[0], 77, "undef", true);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn selected_device_lower_scratch_retry_drains_fifo_before_later_cutoff() {
        let mut scheduler = scheduler();
        let device = scheduler.test_admit_resident(SpawnOpts::default());
        let first = scheduler.test_admit_resident(SpawnOpts::default());
        let second = scheduler.test_admit_resident(SpawnOpts::default());
        let first_key = scheduler
            .apply_result_route_key(&first)
            .expect("the first transient belongs to the selected scheduler");
        let second_key = scheduler
            .apply_result_route_key(&second)
            .expect("the second transient belongs to the selected scheduler");
        register_route(
            &mut scheduler,
            &first,
            crate::io::ApplyResultRoute::Device {
                device_pid: device.clone(),
                token: 91,
                pending: None,
                pending_next: None,
            },
        );
        register_route(
            &mut scheduler,
            &second,
            crate::io::ApplyResultRoute::Device {
                device_pid: device.clone(),
                token: 92,
                pending: None,
                pending_next: None,
            },
        );

        scheduler.io.selected_device_apply_publication_fault =
            Some(crate::io::SelectedDeviceApplyPublicationFault::RootScratch);
        scheduler.route_transient_apply_result(
            &first,
            OwnedTerm::portable_atom(Atom::known("first_retained")),
        );
        assert_eq!(
            scheduler.io.pending_selected_device_apply_head,
            Some(first_key)
        );
        assert_eq!(
            scheduler.io.pending_selected_device_apply_tail,
            Some(first_key)
        );
        let Some(crate::io::ApplyResultRoute::Device {
            pending: Some(first_pending),
            pending_next: None,
            ..
        }) = scheduler.io.apply_result_routes.get(&first_key)
        else {
            panic!("the refused first result remains the exact FIFO head")
        };
        assert_eq!(
            first_pending
                .result()
                .as_portable_atom()
                .map(|atom| atom.as_str()),
            Some("first_retained")
        );

        scheduler.route_transient_apply_result(
            &second,
            OwnedTerm::portable_atom(Atom::known("second_ready")),
        );
        assert_eq!(
            scheduler.io.pending_selected_device_apply_head,
            Some(first_key)
        );
        assert_eq!(
            scheduler.io.pending_selected_device_apply_tail,
            Some(second_key)
        );
        let Some(crate::io::ApplyResultRoute::Device {
            pending_next: Some(link),
            ..
        }) = scheduler.io.apply_result_routes.get(&first_key)
        else {
            panic!("the first route links to the later completion")
        };
        assert_eq!(*link, second_key);
        assert_eq!(
            scheduler
                .test_with_resident(&device, |process| process.inbox.message_len())
                .expect("the file device remains resident"),
            0,
            "a later completion cannot overtake a refused FIFO head"
        );
        let native_cutoff = dreamvm_node_substrate::SelectedNativeApplyFunSource::from_etf(
            &erly_etf::Term::Atom(Atom::known("not_a_fun")),
            &[],
            scheduler.vm_identity_domain(),
        )
        .expect("a scalar invalid fun remains a rootless cutoff fixture");
        scheduler.io.pending_selected_native_apply_fun =
            Some(crate::io::PendingSelectedNativeApplyFun {
                state: crate::io::PendingSelectedNativeApplyFunState::Source(native_cutoff),
                route: crate::io::ApplyResultRoute::Discard,
            });
        tokio::time::timeout(
            std::time::Duration::from_millis(100),
            scheduler.io.sched_inbox_notify.notified(),
        )
        .await
        .expect("the refused head schedules a bounded retry wake");

        scheduler.io.selected_device_apply_publication_fault =
            Some(crate::io::SelectedDeviceApplyPublicationFault::RootScratch);
        scheduler.drain_host_ops();
        assert_eq!(
            scheduler.io.pending_selected_device_apply_head,
            Some(first_key)
        );
        assert_eq!(
            scheduler.io.pending_selected_device_apply_tail,
            Some(second_key)
        );
        let Some(crate::io::ApplyResultRoute::Device {
            pending: Some(first_pending),
            pending_next: Some(link),
            ..
        }) = scheduler.io.apply_result_routes.get(&first_key)
        else {
            panic!("the lower retry restores the exact linked FIFO head")
        };
        assert_eq!(*link, second_key);
        assert_eq!(
            first_pending
                .result()
                .as_portable_atom()
                .map(|atom| atom.as_str()),
            Some("first_retained")
        );
        assert_eq!(
            scheduler
                .test_with_resident(&device, |process| process.inbox.message_len())
                .expect("the file device remains resident"),
            0,
            "the lower retry publishes neither the head nor its suffix"
        );
        assert!(matches!(
            scheduler
                .io
                .pending_selected_native_apply_fun
                .as_ref()
                .map(|pending| &pending.state),
            Some(crate::io::PendingSelectedNativeApplyFunState::Source(_))
        ));
        tokio::time::timeout(
            std::time::Duration::from_millis(100),
            scheduler.io.sched_inbox_notify.notified(),
        )
        .await
        .expect("the drain-level refusal schedules a fresh bounded retry wake");

        scheduler.drain_host_ops();
        assert_eq!(scheduler.io.pending_selected_device_apply_head, None);
        assert_eq!(scheduler.io.pending_selected_device_apply_tail, None);
        assert!(matches!(
            scheduler
                .io
                .pending_selected_native_apply_fun
                .as_ref()
                .map(|pending| &pending.state),
            Some(crate::io::PendingSelectedNativeApplyFunState::Build { .. })
        ));
        assert!(
            scheduler
                .drive_one_pending_selected_device_apply_result()
                .is_none()
        );
        assert!(!scheduler.io.apply_result_routes.contains_key(&first_key));
        assert!(!scheduler.io.apply_result_routes.contains_key(&second_key));
        let messages = scheduler
            .test_with_resident(&device, |process| process.inbox.peek_all())
            .expect("the file device remains resident");
        assert_eq!(messages.len(), 2);
        assert_device_apply_message(&messages[0], 91, "first_retained", false);
        assert_device_apply_message(&messages[1], 92, "second_ready", false);
    }

    #[test]
    fn selected_device_structural_failure_settles_without_retry() {
        let mut scheduler = scheduler();
        let device = scheduler.test_admit_resident(SpawnOpts::default());
        let transient = scheduler.test_admit_resident(SpawnOpts::default());
        let key = scheduler
            .apply_result_route_key(&transient)
            .expect("the transient belongs to the selected scheduler");
        register_route(
            &mut scheduler,
            &transient,
            crate::io::ApplyResultRoute::Device {
                device_pid: device.clone(),
                token: 93,
                pending: None,
                pending_next: None,
            },
        );
        scheduler.io.selected_device_apply_publication_fault =
            Some(crate::io::SelectedDeviceApplyPublicationFault::Structural);

        scheduler.route_transient_apply_result(
            &transient,
            OwnedTerm::portable_atom(Atom::known("structural_result")),
        );

        assert!(!scheduler.io.apply_result_routes.contains_key(&key));
        assert_eq!(scheduler.io.pending_selected_device_apply_head, None);
        assert_eq!(scheduler.io.pending_selected_device_apply_tail, None);
        assert_eq!(
            scheduler
                .test_with_resident(&device, |process| process.inbox.message_len())
                .expect("the file device remains resident"),
            0
        );
    }

    #[test]
    fn selected_device_absence_consumes_the_route_once() {
        let mut scheduler = scheduler();
        let transient = scheduler.test_admit_resident(SpawnOpts::default());
        let absent = scheduler
            .vm_identity_domain()
            .mint_pid(999_999, 0)
            .expect("the absent Device pid belongs to this VM");
        let key = scheduler
            .apply_result_route_key(&transient)
            .expect("the transient belongs to the selected scheduler");
        register_route(
            &mut scheduler,
            &transient,
            crate::io::ApplyResultRoute::Device {
                device_pid: absent,
                token: 94,
                pending: None,
                pending_next: None,
            },
        );

        scheduler.route_transient_apply_result(
            &transient,
            OwnedTerm::portable_atom(Atom::known("absent_result")),
        );

        assert!(!scheduler.io.apply_result_routes.contains_key(&key));
        assert_eq!(scheduler.io.pending_selected_device_apply_head, None);
        assert_eq!(scheduler.io.pending_selected_device_apply_tail, None);
        scheduler.route_transient_apply_result(&transient, OwnedTerm::portable_nil());
        assert!(scheduler.io.apply_result_routes.is_empty());
    }

    #[test]
    fn selected_device_postcommit_incident_never_replays_publication() {
        let mut scheduler = scheduler();
        let device = scheduler.test_admit_resident(SpawnOpts::default());
        let transient = scheduler.test_admit_resident(SpawnOpts::default());
        let key = scheduler
            .apply_result_route_key(&transient)
            .expect("the transient belongs to the selected scheduler");
        register_route(
            &mut scheduler,
            &transient,
            crate::io::ApplyResultRoute::Device {
                device_pid: device.clone(),
                token: 95,
                pending: None,
                pending_next: None,
            },
        );
        scheduler.io.selected_device_apply_publication_fault =
            Some(crate::io::SelectedDeviceApplyPublicationFault::Postcommit);

        scheduler.route_transient_apply_result(
            &transient,
            OwnedTerm::portable_atom(Atom::known("committed_result")),
        );

        assert!(!scheduler.io.apply_result_routes.contains_key(&key));
        assert_eq!(scheduler.io.pending_selected_device_apply_head, None);
        assert_eq!(scheduler.io.pending_selected_device_apply_tail, None);
        assert!(
            scheduler
                .drive_one_pending_selected_device_apply_result()
                .is_none()
        );
        let messages = scheduler
            .test_with_resident(&device, |process| process.inbox.peek_all())
            .expect("the file device remains resident");
        assert_eq!(messages.len(), 1);
        assert_device_apply_message(&messages[0], 95, "committed_result", false);
    }

    #[test]
    fn routed_port_down_retry_moves_the_exact_owner_then_publishes_once() {
        let mut scheduler = scheduler();
        let observer = scheduler.test_admit_resident(SpawnOpts::default());
        let mref = scheduler
            .vm_identity_domain()
            .mint_ref([91, 0, 0])
            .expect("fixture monitor identity");
        let port = scheduler
            .vm_identity_domain()
            .mint_port(92)
            .expect("fixture port identity");
        let reason_atom = Atom::known("routed_port_reason");
        let signal = restore_routed_port_monitor_down(dreamvm_port::PortMonitorDown {
            observer: observer.clone(),
            mref: mref.clone(),
            object: dreamvm_port::PortDownObject::Handle(port.clone()),
            reason: OwnedTerm::portable_atom(reason_atom.clone()),
        });

        let CrossSchedSignal::PortMonitorDown(carrier) = signal else {
            panic!("retry restoration must preserve the typed port-DOWN carrier")
        };
        let (target, restored_ref, object, reason) = carrier.into_parts();
        assert_eq!(target, observer);
        assert_eq!(restored_ref, mref);
        assert_eq!(
            object,
            dreamvm_resources::CrossSchedPortMonitorObject::Handle(port.clone())
        );
        assert_eq!(reason.as_portable_atom(), Some(&reason_atom));

        let signal = CrossSchedSignal::PortMonitorDown(
            dreamvm_resources::CrossSchedPortMonitorDown::new(target, restored_ref, object, reason),
        );
        assert!(
            scheduler
                .apply_selected_cross_sched_delivery(signal)
                .expect("the live destination accepts the restored source")
                .is_none()
        );
        let messages = scheduler
            .test_with_resident(&observer, |process| process.inbox.peek_all())
            .expect("the observer remains resident");
        assert_eq!(messages.len(), 1);
        let ReprView::Tuple(fields) = messages[0].view() else {
            panic!("port DOWN publication must produce one tuple")
        };
        assert_eq!(fields.len(), 5);
        assert!(matches!(fields[0].view(), ReprView::Atom(atom) if atom.atom().as_str() == "DOWN"));
        assert_eq!(fields[1], Term::reference(mref));
        assert!(matches!(fields[2].view(), ReprView::Atom(atom) if atom.atom().as_str() == "port"));
        assert_eq!(fields[3], Term::port(port));
        assert!(matches!(fields[4].view(), ReprView::Atom(atom) if atom.atom() == &reason_atom));
    }

    #[test]
    fn native_route_encodes_selected_return_and_caught_exception_once() {
        for exceptional in [false, true] {
            let mut scheduler = scheduler();
            let transient = scheduler.test_admit_resident(SpawnOpts::default());
            let mut receiver = scheduler
                .native_callback_handle()
                .request(Atom::known("unused"), Atom::known("unused"), Vec::new())
                .expect("the fixture deposits one native reply");
            let reply = scheduler
                .io
                .native_apply_pending
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&0)
                .expect("the fixture owns the first native reply token");
            register_route(
                &mut scheduler,
                &transient,
                crate::io::ApplyResultRoute::Native {
                    pending: crate::io::SelectedNativeApplyResult::awaiting(reply),
                },
            );

            if exceptional {
                assert!(scheduler.route_transient_apply_exception(
                    &transient,
                    ExceptionClass::Error,
                    OwnedTerm::portable_nil(),
                    OwnedTerm::portable_nil(),
                    OwnedTerm::portable_nil(),
                ));
            } else {
                scheduler.route_transient_apply_result(&transient, OwnedTerm::portable_nil());
            }

            for _ in 0..8 {
                if scheduler
                    .drive_one_pending_selected_native_apply_result()
                    .is_none()
                {
                    break;
                }
            }
            let result = receiver
                .try_recv()
                .expect("the selected result publishes once");
            if exceptional {
                assert_eq!(
                    result,
                    erly_etf::Term::Tuple(vec![
                        erly_etf::Term::Atom(Atom::known("EXIT")),
                        erly_etf::Term::Nil,
                    ])
                );
            } else {
                assert_eq!(result, erly_etf::Term::Nil);
            }
            assert!(!scheduler.route_transient_apply_exception(
                &transient,
                ExceptionClass::Error,
                OwnedTerm::portable_nil(),
                OwnedTerm::portable_nil(),
                OwnedTerm::portable_nil(),
            ));
        }
    }

    #[test]
    fn duplicate_and_awaiting_failure_preserve_the_native_fifo_suffix() {
        let mut scheduler = scheduler();
        let first = scheduler.test_admit_resident(SpawnOpts::default());
        let second = scheduler.test_admit_resident(SpawnOpts::default());
        let failed = scheduler.test_admit_resident(SpawnOpts::default());
        let first_key = scheduler
            .apply_result_route_key(&first)
            .expect("the first transient belongs to this scheduler");
        let second_key = scheduler
            .apply_result_route_key(&second)
            .expect("the second transient belongs to this scheduler");
        let failed_key = scheduler
            .apply_result_route_key(&failed)
            .expect("the failed transient belongs to this scheduler");
        let (first_reply, mut first_receiver) = native_reply(&mut scheduler);
        let (second_reply, mut second_receiver) = native_reply(&mut scheduler);
        let (failed_reply, mut failed_receiver) = native_reply(&mut scheduler);
        register_route(
            &mut scheduler,
            &first,
            crate::io::ApplyResultRoute::Native {
                pending: crate::io::SelectedNativeApplyResult::awaiting(first_reply),
            },
        );
        register_route(
            &mut scheduler,
            &second,
            crate::io::ApplyResultRoute::Native {
                pending: crate::io::SelectedNativeApplyResult::awaiting(second_reply),
            },
        );
        register_route(
            &mut scheduler,
            &failed,
            crate::io::ApplyResultRoute::Native {
                pending: crate::io::SelectedNativeApplyResult::awaiting(failed_reply),
            },
        );

        scheduler.route_transient_apply_result(
            &first,
            OwnedTerm::portable_atom(Atom::known("first_result")),
        );
        scheduler.route_transient_apply_result(
            &second,
            OwnedTerm::portable_atom(Atom::known("second_result")),
        );
        scheduler.route_transient_apply_result(
            &first,
            OwnedTerm::portable_atom(Atom::known("duplicate_return")),
        );
        assert!(scheduler.route_transient_apply_exception(
            &second,
            ExceptionClass::Error,
            OwnedTerm::portable_nil(),
            OwnedTerm::portable_nil(),
            OwnedTerm::portable_atom(Atom::known("duplicate_exception")),
        ));
        let failed_route = scheduler
            .io
            .apply_result_routes
            .remove(&failed_key)
            .expect("the unlinked awaiting failure route remains installed");
        scheduler.fail_selected_apply_result_route(failed_route);

        assert_eq!(
            scheduler.io.pending_selected_native_apply_result_head,
            Some(first_key)
        );
        assert_eq!(
            scheduler.io.pending_selected_native_apply_result_tail,
            Some(second_key)
        );
        let Some(crate::io::ApplyResultRoute::Native { pending }) =
            scheduler.io.apply_result_routes.get(&first_key)
        else {
            panic!("the first encoding route remains installed")
        };
        assert_eq!(pending.pending_next, Some(second_key));
        assert!(scheduler.io.apply_result_routes.contains_key(&second_key));
        assert!(matches!(
            failed_receiver.try_recv(),
            Err(dreamvm_node_substrate::NativeCallbackTryRecvError::Closed)
        ));

        for _ in 0..16 {
            if scheduler
                .drive_one_pending_selected_native_apply_result()
                .is_none()
            {
                break;
            }
        }
        assert_eq!(
            first_receiver
                .try_recv()
                .expect("the first result publishes"),
            erly_etf::Term::Atom(Atom::known("first_result"))
        );
        assert_eq!(
            second_receiver
                .try_recv()
                .expect("the FIFO suffix publishes"),
            erly_etf::Term::Atom(Atom::known("second_result"))
        );
        assert_eq!(scheduler.io.pending_selected_native_apply_result_head, None);
        assert_eq!(scheduler.io.pending_selected_native_apply_result_tail, None);
    }

    #[test]
    fn selected_native_capacity_failure_settles_head_and_drains_fifo_suffix() {
        let mut scheduler = scheduler();
        let first = scheduler.test_admit_resident(SpawnOpts::default());
        let second = scheduler.test_admit_resident(SpawnOpts::default());
        let first_key = scheduler
            .apply_result_route_key(&first)
            .expect("the first transient belongs to this scheduler");
        let second_key = scheduler
            .apply_result_route_key(&second)
            .expect("the second transient belongs to this scheduler");
        let (first_reply, mut first_receiver) = native_reply(&mut scheduler);
        let (second_reply, mut second_receiver) = native_reply(&mut scheduler);
        register_route(
            &mut scheduler,
            &first,
            crate::io::ApplyResultRoute::Native {
                pending: crate::io::SelectedNativeApplyResult::awaiting(first_reply),
            },
        );
        register_route(
            &mut scheduler,
            &second,
            crate::io::ApplyResultRoute::Native {
                pending: crate::io::SelectedNativeApplyResult::awaiting(second_reply),
            },
        );
        scheduler.route_transient_apply_result(
            &first,
            OwnedTerm::portable_atom(Atom::known("capacity_head")),
        );
        scheduler.route_transient_apply_result(
            &second,
            OwnedTerm::portable_atom(Atom::known("live_suffix")),
        );

        scheduler.io.selected_native_apply_capacity_fault = true;
        assert!(matches!(
            scheduler.drive_one_pending_selected_native_apply_result(),
            Some(SelectedNativeApplySettlement::Settled)
        ));
        assert!(matches!(
            first_receiver.try_recv(),
            Err(
                dreamvm_node_substrate::NativeCallbackTryRecvError::Projection(
                    dreamvm_node_substrate::NativeCallbackProjectionError::EncodingCapacity(
                        dreamvm_term::OwnedTermVisitCursorCapacityRejection::Storage
                    )
                )
            )
        ));
        assert_eq!(
            scheduler.io.pending_selected_native_apply_result_head,
            Some(second_key)
        );
        assert_eq!(
            scheduler.io.pending_selected_native_apply_result_tail,
            Some(second_key)
        );
        assert!(!scheduler.io.apply_result_routes.contains_key(&first_key));

        for _ in 0..4 {
            if scheduler
                .drive_one_pending_selected_native_apply_result()
                .is_none()
            {
                break;
            }
        }
        assert_eq!(
            second_receiver
                .try_recv()
                .expect("the suffix remains live after terminal head capacity failure"),
            erly_etf::Term::Atom(Atom::known("live_suffix"))
        );
        assert_eq!(scheduler.io.pending_selected_native_apply_result_head, None);
        assert_eq!(scheduler.io.pending_selected_native_apply_result_tail, None);
    }

    #[test]
    fn selected_fiber_eval_clears_wake_and_delivers_owned_return_once() {
        let mut scheduler = scheduler();
        let fiber = scheduler.test_admit_resident(SpawnOpts::default());
        let transient = scheduler.test_admit_resident(SpawnOpts::default());
        let wake = scheduler
            .vm_identity_domain()
            .mint_ref([41, 0, 0])
            .expect("the selected VM mints one wake reference");
        scheduler
            .test_with_resident_mut_preserving_membership(&fiber, |process| {
                process.set_fiber_park(FiberPark::EvalPending {
                    runner: Some(transient.clone()),
                    deadline_ms: u64::MAX,
                });
                process.set_fiber_wake_timer(wake);
            })
            .expect("the selected fiber remains resident");
        register_route(
            &mut scheduler,
            &transient,
            crate::io::ApplyResultRoute::FiberEval {
                fiber: fiber.clone(),
            },
        );

        scheduler.route_transient_apply_result(&transient, OwnedTerm::portable_nil());
        scheduler.route_transient_apply_result(&transient, OwnedTerm::portable_nil());

        scheduler
            .test_with_resident(&fiber, |process| {
                assert!(matches!(
                    process.fiber_park(),
                    Some(FiberPark::Deliver(FiberDeliver::EvalReturn(_)))
                ));
                assert!(process.fiber_wake_timer().is_none());
            })
            .expect("the selected fiber remains resident");
    }

    #[test]
    fn selected_fiber_eval_delivers_owned_exception_once() {
        let mut scheduler = scheduler();
        let fiber = scheduler.test_admit_resident(SpawnOpts::default());
        let transient = scheduler.test_admit_resident(SpawnOpts::default());
        scheduler
            .test_with_resident_mut_preserving_membership(&fiber, |process| {
                process.set_fiber_park(FiberPark::EvalPending {
                    runner: Some(transient.clone()),
                    deadline_ms: u64::MAX,
                });
            })
            .expect("the selected fiber remains resident");
        register_route(
            &mut scheduler,
            &transient,
            crate::io::ApplyResultRoute::FiberEval {
                fiber: fiber.clone(),
            },
        );

        assert!(scheduler.route_transient_apply_exception(
            &transient,
            ExceptionClass::Error,
            OwnedTerm::portable_atom(erly_symbols::Atom::known("byebye")),
            OwnedTerm::portable_nil(),
            OwnedTerm::portable_nil(),
        ));
        assert!(!scheduler.route_transient_apply_exception(
            &transient,
            ExceptionClass::Error,
            OwnedTerm::portable_nil(),
            OwnedTerm::portable_nil(),
            OwnedTerm::portable_nil(),
        ));
        scheduler
            .test_with_resident(&fiber, |process| {
                assert!(matches!(
                    process.fiber_park(),
                    Some(FiberPark::Deliver(FiberDeliver::EvalRaised {
                        class: ExceptionClass::Error,
                        ..
                    }))
                ));
            })
            .expect("the selected fiber remains resident");
    }

    #[test]
    fn selected_fiber_eval_unavailable_reaches_the_public_resume_once() {
        let mut scheduler = scheduler();
        let fiber = scheduler.test_admit_resident(SpawnOpts::default());
        let wake = scheduler
            .vm_identity_domain()
            .mint_ref([42, 0, 0])
            .expect("the selected VM mints one wake reference");
        scheduler
            .test_with_resident_mut_preserving_membership(&fiber, |process| {
                process.set_fiber_park(FiberPark::EvalPending {
                    runner: None,
                    deadline_ms: u64::MAX,
                });
                process.set_fiber_wake_timer(wake);
            })
            .expect("the selected fiber remains resident");

        scheduler.fail_selected_fiber_eval(fiber.clone());

        assert!(matches!(
            scheduler.resolve_fiber_wake(&fiber),
            Some(Resume::EvalUnavailable)
        ));
        assert!(matches!(
            scheduler.resolve_fiber_wake(&fiber),
            Some(Resume::Start)
        ));
        scheduler
            .test_with_resident(&fiber, |process| {
                assert!(process.fiber_wake_timer().is_none());
            })
            .expect("the selected fiber remains resident");
    }

    #[test]
    fn selected_fiber_resolver_reports_each_unroutable_operation() {
        let cases = [
            (
                crate::io::FiberResolvedOperation::Send {
                    msg: OwnedTerm::portable_nil(),
                },
                false,
            ),
            (
                crate::io::FiberResolvedOperation::Call {
                    req: OwnedTerm::portable_nil(),
                    deadline_ms: Some(100),
                },
                true,
            ),
        ];
        for (operation, is_call) in cases {
            let mut scheduler = scheduler();
            let fiber = scheduler.test_admit_resident(SpawnOpts::default());
            let transient = scheduler.test_admit_resident(SpawnOpts::default());
            scheduler
                .test_with_resident_mut_preserving_membership(&fiber, |process| {
                    process.set_fiber_park(FiberPark::ResolverPending {
                        runner: Some(transient.clone()),
                    });
                })
                .expect("the selected fiber remains resident");
            register_route(
                &mut scheduler,
                &transient,
                crate::io::ApplyResultRoute::FiberResolver(Box::new(
                    crate::io::FiberResolverPayload {
                        fiber: fiber.clone(),
                        operation,
                    },
                )),
            );

            scheduler.route_transient_apply_result(&transient, OwnedTerm::portable_nil());

            scheduler
                .test_with_resident(&fiber, |process| match process.fiber_park() {
                    Some(FiberPark::Deliver(FiberDeliver::CallUnroutable)) if is_call => {}
                    Some(FiberPark::Deliver(FiberDeliver::EffectUnroutable)) if !is_call => {}
                    other => panic!("unexpected resolver terminal: {other:?}"),
                })
                .expect("the selected fiber remains resident");
        }
    }

    #[test]
    fn selected_eval_alias_publishes_each_typed_terminal_once() {
        for terminal in ["return", "raise", "system_limit"] {
            let mut scheduler = scheduler();
            let transient = scheduler.test_admit_resident(SpawnOpts::default());
            let alias = scheduler
                .vm_identity_domain()
                .mint_ref([42, 0, 0])
                .expect("the selected VM mints one eval alias");
            let alias_key = scheduler
                .local_ref_registry_key(&alias)
                .expect("the eval alias belongs to the selected VM");
            let (completion_tx, completion_rx) = std::sync::mpsc::channel();
            assert!(scheduler.kernel.state_mut().insert_channel_alias(
                alias.clone(),
                dreamvm_process::CompletionSender::new_eval(move |completion| {
                    let _ = completion_tx.send(completion);
                }),
            ));
            assert!(
                scheduler
                    .io
                    .eval_runners
                    .insert(alias_key.clone(), transient.clone())
                    .is_none()
            );
            register_route(
                &mut scheduler,
                &transient,
                crate::io::ApplyResultRoute::EvalAlias {
                    alias: alias.clone(),
                },
            );

            match terminal {
                "return" => {
                    scheduler.route_transient_apply_result(&transient, OwnedTerm::portable_nil())
                }
                "raise" => assert!(scheduler.route_transient_apply_exception(
                    &transient,
                    ExceptionClass::Error,
                    OwnedTerm::portable_atom(Atom::known("badarg")),
                    OwnedTerm::portable_nil(),
                    OwnedTerm::portable_nil(),
                )),
                "system_limit" => {
                    let key = scheduler
                        .apply_result_route_key(&transient)
                        .expect("the transient remains local");
                    let route = scheduler
                        .io
                        .apply_result_routes
                        .remove(&key)
                        .expect("the terminal route is live");
                    scheduler.fail_selected_apply_result_route(route);
                }
                _ => unreachable!(),
            }

            let completion = completion_rx
                .try_recv()
                .expect("one typed completion is published");
            assert!(matches!(
                (terminal, completion),
                ("return", dreamvm_process::SelectedEvalCompletion::Return(_))
                    | (
                        "raise",
                        dreamvm_process::SelectedEvalCompletion::Raise {
                            class: ExceptionClass::Error,
                            ..
                        }
                    )
                    | (
                        "system_limit",
                        dreamvm_process::SelectedEvalCompletion::SystemLimit
                    )
            ));
            assert!(!scheduler.io.eval_runners.contains_key(&alias_key));
            assert!(
                scheduler
                    .kernel
                    .state_mut()
                    .take_channel_alias(&alias)
                    .is_none()
            );
        }
    }

    #[test]
    fn selected_eval_predrain_cancel_retires_the_exact_unsealed_source() {
        let mut scheduler = scheduler();
        let alias = scheduler
            .vm_identity_domain()
            .mint_ref([43, 0, 0])
            .expect("the selected VM mints one eval alias");
        let (completion_tx, _completion_rx) = std::sync::mpsc::channel();
        scheduler.kernel.restore_pending_eval(
            alias.clone(),
            dreamvm_process::CompletionSender::new_eval(move |completion| {
                let _ = completion_tx.send(completion);
            }),
        );
        let drops = Arc::new(AtomicUsize::new(0));
        scheduler.kernel.accept_selected_off_vm_eval(
            alias.clone(),
            Atom::known("erlang"),
            Atom::known("identity"),
            vec![dreamvm_nif::SelectedEncodeSource::from_owned(DropEncode(
                Arc::clone(&drops),
            ))],
        );
        scheduler.kernel.cancel_pending_eval(&alias);

        assert!(scheduler.kernel.drive_selected_off_vm_eval().is_none());
        assert!(!scheduler.kernel.selected_off_vm_eval_pending());
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn selected_eval_admission_rejection_restores_sender_and_built_arguments() {
        let mut scheduler = scheduler();
        let alias = scheduler
            .vm_identity_domain()
            .mint_ref([44, 0, 0])
            .expect("the selected VM mints one eval alias");
        let (completion_tx, _completion_rx) = std::sync::mpsc::channel();
        assert!(scheduler.kernel.state_mut().insert_channel_alias(
            alias.clone(),
            dreamvm_process::CompletionSender::new_eval(move |completion| {
                let _ = completion_tx.send(completion);
            }),
        ));
        scheduler.restore_selected_off_vm_eval_after_admission(
            crate::process_kernel::PreparedSelectedOffVmEval {
                alias: alias.clone(),
                module: Atom::known("erlang"),
                function: Atom::known("identity"),
                arguments: vec![OwnedTerm::portable_small(17).expect("portable argument")],
                undef_stacktrace: None,
            },
        );

        assert!(
            scheduler
                .kernel
                .state_mut()
                .take_channel_alias(&alias)
                .is_none()
        );
        assert_eq!(scheduler.kernel.off_vm_eval_pending_count(), 1);
        assert!(scheduler.kernel.selected_off_vm_eval_pending());
        let restored = scheduler
            .kernel
            .drive_selected_off_vm_eval()
            .expect("the restored built request returns without re-encoding");
        assert_eq!(restored.alias, alias);
        assert_eq!(restored.arguments.len(), 1);
        assert!(restored.undef_stacktrace.is_none());
    }
}

#[cfg(test)]
mod resident_locality_tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use super::*;
    use crate::io::ModuleTracePayload;

    fn dream_pid(domain: &VmIdentityDomain, id: u32) -> DreamPid {
        domain
            .mint_pid(id, 0)
            .expect("active test domain mints a valid pid")
    }

    fn dream_reference(domain: &VmIdentityDomain, id: u32) -> DreamRef {
        domain
            .mint_ref([id, 0, 0])
            .expect("active test domain mints a valid ref")
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[test]
    fn caught_activation_wake_failure_cancels_only_nonreturned_sidecars() {
        assert!(!module_activation_wake_requires_cancel(
            true,
            ResumeContextTerminal::Returned,
        ));
        for terminal in [
            ResumeContextTerminal::Unattempted,
            ResumeContextTerminal::Failed,
            ResumeContextTerminal::Raised,
        ] {
            assert!(module_activation_wake_requires_cancel(true, terminal));
        }
        assert!(!module_activation_wake_requires_cancel(
            false,
            ResumeContextTerminal::Failed,
        ));
    }

    #[test]
    fn beam_scheduler_rejects_stale_generation_resident_effects() {
        let mut scheduler = Scheduler::new(
            dreamvm_atom_table::AtomTable::default(),
            dreamvm_bif_erlang::BifTable::new(),
        );
        let retired = scheduler.test_admit_resident(SpawnOpts::default());
        let retired_generation = scheduler
            .test_resident_generation(&retired)
            .expect("the retired resident has one current generation");
        scheduler.terminate_process(&retired, ExitReason::Kill);
        let replacement = scheduler.test_admit_resident(SpawnOpts::default());
        let replacement_generation = scheduler
            .test_resident_generation(&replacement)
            .expect("the replacement has one current generation");
        assert_ne!(retired_generation, replacement_generation);
        let peer = scheduler.test_admit_resident(SpawnOpts::default());
        let (link_ack, link_result) = ProcessEffectAck::channel();

        for op in [
            ResidentHostOp::TerminateSelf { reason: None },
            ResidentHostOp::Send {
                dest: SendDest::LocalPid(peer.clone()),
                msg: OffHeapTerm::detach(&Term::atom(Atom::known("stale_send"))),
            },
            ResidentHostOp::Link {
                to: peer.clone(),
                deferred: false,
                ack: Some(link_ack),
            },
        ] {
            scheduler.apply_host_op(HostOp::Resident {
                subject: replacement.clone(),
                generation: retired_generation,
                op,
            });
        }

        assert!(scheduler.test_with_resident_ops(|residents| { residents.is_alive(&replacement) }));
        assert!(
            scheduler
                .test_with_resident(&peer, |process| process.inbox.message_is_empty())
                .unwrap_or(false),
            "a stale send cannot reach the replacement generation"
        );
        assert_eq!(
            link_result.blocking_recv().expect("stale link completes"),
            Err(ProcessEffectError::ProcessGone)
        );
        assert!(
            scheduler
                .test_with_resident(&replacement, |process| {
                    process
                        .rare_opt()
                        .is_none_or(|rare| !rare.links.contains(&peer))
                })
                .unwrap_or(false)
        );
    }

    #[test]
    fn spawn_intent_drain_reaches_both_private_publication_failpoints_before_queueing() {
        let mut scheduler = Scheduler::new(
            dreamvm_atom_table::AtomTable::default(),
            dreamvm_bif_erlang::BifTable::new(),
        );
        scheduler
            .kernel
            .claim_resident_home()
            .expect("the direct pending-spawn drain runs on its Store home");
        let module = scheduler.atom_table().intern("erlang").unwrap();
        let function = scheduler.atom_table().intern("node").unwrap();
        let child = scheduler
            .test_admit_pending_beam(
                SpawnOpts {
                    priority: Some(dreamvm_process::ProcessPriority::Max),
                    ..SpawnOpts::default()
                },
                dreamvm_process::SpawnIntent::Mfa {
                    module,
                    function,
                    args: Vec::new(),
                },
            )
            .expect("pending child admission");
        let observations = Rc::new(RefCell::new(Vec::new()));
        let captured = Rc::clone(&observations);
        let expected = child.clone();
        let probe = arm_pending_spawn_activation_probe(move |point, pid, status| {
            assert_eq!(pid, &expected);
            captured.borrow_mut().push((point, status));
        });

        scheduler.drain_spawn_intents();
        drop(probe);

        assert_eq!(
            observations.borrow().as_slice(),
            &[
                (
                    PendingSpawnActivationFailpoint::AfterPrivateSeat,
                    ProcessStatus::Runnable,
                ),
                (
                    PendingSpawnActivationFailpoint::AfterDirectoryActivation,
                    ProcessStatus::Runnable,
                ),
            ]
        );
        assert!(scheduler.has_task(&child));
        assert_eq!(
            scheduler.test_with_resident(&child, |process| {
                process.status == ProcessStatus::Runnable
            }),
            Some(true)
        );
    }

    #[test]
    fn pending_child_placement_capacity_failure_precedes_activation() {
        let primary = Scheduler::new(
            dreamvm_atom_table::AtomTable::default(),
            dreamvm_bif_erlang::BifTable::new(),
        );
        let mut schedulers = crate::SchedulerSet::build(primary, 2).into_schedulers();
        let mut scheduler = schedulers.remove(1);
        scheduler
            .kernel
            .claim_resident_home()
            .expect("the direct placement-failure drain runs on its Store home");
        let module = scheduler.atom_table().intern("erlang").unwrap();
        let function = scheduler.atom_table().intern("node").unwrap();
        let child = loop {
            let child = scheduler
                .test_admit_pending_beam(
                    SpawnOpts::default(),
                    dreamvm_process::SpawnIntent::Mfa {
                        module: module.clone(),
                        function: function.clone(),
                        args: Vec::new(),
                    },
                )
                .expect("pending child admission");
            if crate::home_index(&child, scheduler.vm_identity_domain(), 2) != Some(1) {
                break child;
            }
            scheduler.terminate_process(&child, ExitReason::Kill);
        };
        let failure = force_pending_placement_capacity_failure();

        scheduler.drain_spawn_intents();
        drop(failure);

        #[cfg(not(feature = "term-heap-kernel-migration"))]
        {
            assert!(!scheduler.test_contains_resident(&child));
            assert!(!scheduler.has_task(&child));
            assert_eq!(scheduler.migration_override().get(&child), None);
            assert_eq!(
                scheduler.test_resolve_resident_route(&child).unwrap_err(),
                dreamvm_process::PidMigrationError::NotLive
            );
        }
        #[cfg(feature = "term-heap-kernel-migration")]
        {
            assert!(scheduler.test_contains_resident(&child));
            assert!(!scheduler.has_task(&child));
            assert_eq!(scheduler.migration_override().get(&child), None);
            assert!(matches!(
                scheduler
                    .test_resolve_resident_route(&child)
                    .map(|route| route.state()),
                Ok(dreamvm_process::ResolvedPidRouteState::PendingSpawn { .. })
            ));
            assert_eq!(
                scheduler
                    .kernel
                    .pending_beam_intent_front()
                    .map(|(pid, _)| pid),
                Some(child.clone())
            );

            scheduler.drain_spawn_intents();
            assert!(scheduler.has_task(&child));
            assert!(matches!(
                scheduler
                    .test_resolve_resident_route(&child)
                    .map(|route| route.state()),
                Ok(dreamvm_process::ResolvedPidRouteState::Active { .. })
            ));
        }
    }

    /// A published BEAM child remains pending-spawn work until its
    /// `SpawnIntent` becomes a task. A wake that arrives in that window must
    /// not classify the child as a lifecycle-only taskless process and answer
    /// frame introspection with the taskless fallback.
    #[test]
    fn created_spawn_intent_child_waits_for_task_before_introspection() {
        use dreamvm_resources::cross_sched::{IntrospectItems, IntrospectReply};

        let mut scheduler = Scheduler::new(
            dreamvm_atom_table::AtomTable::default(),
            dreamvm_bif_erlang::BifTable::new(),
        );
        let module = scheduler.atom_table().intern("erlang").unwrap();
        let function = scheduler.atom_table().intern("node").unwrap();

        // The BEAM admission API publishes a lifecycle record and exact
        // pending execution before a Task exists.
        let child = scheduler
            .test_admit_pending_beam(
                SpawnOpts::default(),
                dreamvm_process::SpawnIntent::Mfa {
                    module,
                    function,
                    args: Vec::new(),
                },
            )
            .expect("pending BEAM child admission");
        assert_eq!(
            scheduler.test_with_resident(&child, |process| {
                process.status == ProcessStatus::Created
            }),
            Some(true)
        );
        assert!(
            !scheduler.has_task(&child),
            "the Created child must remain pending before task installation"
        );

        let reply = IntrospectReply::new();
        let req_ref = scheduler
            .vm_identity_domain()
            .mint_ref([9_001, 0, 0])
            .expect("valid pending-spawn introspection ref");
        assert!(scheduler.test_with_resident_ops(|residents| {
            residents.push_pending_introspect(
                &child,
                dreamvm_process::PendingIntrospect {
                    requester: child.clone(),
                    req_ref,
                    items: IntrospectItems::CurrentFunction,
                    reply: reply.clone(),
                },
            )
        }));
        scheduler.wake_for_signal(child.clone());

        scheduler.drain_resident_signal_wakeups();

        assert!(
            reply.take().is_none(),
            "Created/PendingSpawn introspection must wait for execution state"
        );
        assert!(
            !scheduler
                .test_with_resident(&child, |process| process.pending_introspect_is_empty())
                .unwrap_or(true),
            "the pending request remains owned by the child"
        );
        assert!(!scheduler.has_task(&child));

        scheduler.drain_spawn_intents();

        assert_eq!(
            scheduler.test_with_resident(&child, |process| {
                process.status == ProcessStatus::Runnable
            }),
            Some(true)
        );
        assert!(scheduler.has_task(&child));
        let result = scheduler.run_one();
        assert!(
            matches!(result, crate::RunResult::Exited(ref pid, ExitReason::Normal, _) if pid == &child),
            "the installed child must run normally; got {result:?}"
        );
        let result = reply
            .take()
            .expect("the task-backed child serves pending introspection");
        assert!(
            !matches!(
                result.view(),
                ReprView::Tuple(items)
                    if matches!(items.get(1).map(Term::view), Some(ReprView::Atom(atom)) if atom.atom().as_str() == "undefined")
            ),
            "task-backed current_function must not use the frameless fallback: {result:?}"
        );
    }

    #[test]
    fn failed_spawn_intents_close_once_and_release_admission() {
        let mut scheduler = Scheduler::new(
            dreamvm_atom_table::AtomTable::default(),
            dreamvm_bif_erlang::BifTable::new(),
        );
        scheduler.set_boot_mode(dreamvm_config::BootMode::Embedded);
        // Scheduler construction owns one taskless runtime helper. Leave one
        // additional slot and require every failed child to return that slot.
        scheduler.set_max_processes(2);

        let module = scheduler
            .atom_table()
            .intern("missing_spawn_module")
            .unwrap();
        let function = scheduler
            .atom_table()
            .intern("missing_spawn_function")
            .unwrap();
        let closure = Term::fun(dreamvm_term::FunClosure {
            module: module.clone(),
            function: function.clone(),
            arity: 1,
            fun_label: 1,
            env: Vec::new(),
            index: 0,
            old_index: 0,
            old_uniq: 0,
            new_uniq: None,
            kind: dreamvm_term::FunKind::Local,
            creator: None,
        });
        let badfun = Term::tuple(vec![
            Term::atom(Atom::known("missing_spawn_module")),
            Term::atom(Atom::known("missing_spawn_function")),
        ]);
        let intents = [
            dreamvm_process::SpawnIntent::mfa(module, function, Vec::new()),
            dreamvm_process::SpawnIntent::bad_arity_fun(&closure),
            dreamvm_process::SpawnIntent::bad_fun_tuple(&badfun),
        ];

        for intent in intents {
            let child = scheduler
                .test_admit_pending_beam(SpawnOpts::default(), intent)
                .expect("the previous failed child released the sole child slot");

            scheduler.drain_spawn_intents();
            scheduler.drain_spawn_intents();

            assert!(
                !scheduler.test_contains_resident(&child),
                "a failed pending spawn must leave no lifecycle record"
            );
            assert!(!scheduler.has_task(&child));
        }
    }

    #[test]
    fn module_trace_payload_retains_exact_nested_identity_provenance() {
        let domain = VmIdentityDomain::new();
        let reference = dream_reference(&domain, 77);
        let state = Term::tuple(vec![Term::reference(reference.clone())]);
        let payload = ModuleTracePayload {
            module: Atom::known("tracer"),
            tracee: dream_pid(&domain, 40),
            state: OffHeapTerm::detach(&state),
            tag: OffHeapTerm::detach(&Term::atom(Atom::known("send"))),
            term: OffHeapTerm::detach(&Term::nil()),
            opts: OffHeapTerm::detach(&Term::nil()),
        };

        let ReprView::Tuple(elements) = payload.state.as_term().view() else {
            panic!("tracer state must remain a tuple");
        };
        let ReprView::Ref(retained) = elements[0].view() else {
            panic!("tracer state must retain its nested reference");
        };
        assert!(
            retained.local_parts(&domain).is_some(),
            "cross-slot tracer payload must retain exact VM provenance"
        );
    }

    #[test]
    fn unnamed_scheduler_distinguishes_acked_and_ackless_remote_monitors() {
        let mut scheduler = Scheduler::new(
            dreamvm_atom_table::AtomTable::default(),
            dreamvm_bif_erlang::BifTable::new(),
        );
        scheduler
            .kernel
            .claim_resident_home()
            .expect("direct host operations run on their Store home");
        let watcher = scheduler.test_admit_resident(Default::default());
        let remote = DreamPid::external(ErlPid::new(Atom::known("peer@host"), 9, 0, 1));

        let acked_ref = scheduler
            .vm_identity_domain()
            .mint_ref([81, 0, 0])
            .expect("valid local ref");
        let (ack, ack_rx) = ProcessEffectAck::channel();
        scheduler.apply_host_op(HostOp::Monitor {
            from: watcher.clone(),
            target: HostMonitorTarget::Pid(remote.clone()),
            ref_: acked_ref,
            deferred: false,
            ack: Some(ack),
        });
        assert_eq!(
            ack_rx.blocking_recv().expect("monitor acknowledgement"),
            Err(ProcessEffectError::RemoteUnsupported)
        );
        assert!(
            scheduler
                .test_with_resident(&watcher, |process| process.inbox.message_is_empty())
                .unwrap_or(false),
            "the typed acked API reports the error instead of synthesizing DOWN"
        );

        let ackless_ref = scheduler
            .vm_identity_domain()
            .mint_ref([82, 0, 0])
            .expect("valid local ref");
        scheduler.apply_host_op(HostOp::Monitor {
            from: watcher.clone(),
            target: HostMonitorTarget::Pid(remote.clone()),
            ref_: ackless_ref.clone(),
            deferred: false,
            ack: None,
        });
        let messages = scheduler
            .test_with_resident(&watcher, |process| process.inbox.peek_all())
            .expect("the watcher remains resident");
        assert_eq!(messages.len(), 1);
        let ReprView::Tuple(elements) = messages[0].view() else {
            panic!("DOWN must be a tuple, got {:?}", messages[0]);
        };
        assert_eq!(elements.len(), 5);
        assert_eq!(elements[1], Term::reference(ackless_ref));
        assert_eq!(elements[3], Term::pid(remote));
        assert!(
            matches!(elements[4].view(), ReprView::Atom(atom) if atom.atom().as_str() == "noconnection")
        );
    }
}

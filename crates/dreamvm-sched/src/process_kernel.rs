//! The native-only process kernel.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use dreamvm_atom_table::AtomTable;
use dreamvm_error::MailboxAwait;
use dreamvm_fiber::{Desire, FiberFuture, Resume};
use dreamvm_node_substrate::{
    EvalHandle, EvalPending, HostMonitorTarget, HostOp, ProcessEffectError, ProcessEffectOutcome,
    ReplyScope, SendDest, SubstrateQuery,
};
use dreamvm_process::signal_queue::{Signal, down_message_with_object};
use dreamvm_process::{
    ExitReason, MailboxAwaitResolution, MailboxAwaitState, MonitorRef, ProcessStatus, ProcessTable,
    RegName, SignalDispatch, SpawnDefaultsStore, SpawnOpts,
};
use dreamvm_term::{AtomIndex, OffHeapTerm, Pid as DreamPid, Ref as DreamRef, ReprView, Term};
use erly_symbols::{Pid as ErlPid, Ref as ErlRef};
use futures_util::task::noop_waker_ref;

use crate::SpawnChildRequest;

/// Maximum number of externally supplied operations applied in one drive pass.
const EXTERNAL_INGRESS_BOUND: usize = 1024;

/// Recommended stack size for a thread which drives the process kernel.
pub const NATIVE_SCHEDULER_STACK_SIZE: usize = 2 * 1024 * 1024;

/// Work observed during one native process-kernel drive pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunResult {
    /// No immediately runnable work remained.
    Drained,
    /// At least one ingress operation, timer, host, or fiber made progress.
    Progress,
}

struct NativeFiber {
    future: FiberFuture,
    resume: Resume,
    park: NativeFiberPark,
}

enum NativeFiberPark {
    Ready,
    Sleep(u64),
    RecvAny(Option<u64>),
    RecvRefs,
    GenCall {
        reply_ref: ErlRef,
        server: ErlPid,
    },
    MultiCall {
        pending: Vec<(ErlRef, ErlPid)>,
        replies: Vec<(ErlPid, OffHeapTerm)>,
        failed: Vec<ErlPid>,
        deadline: Option<u64>,
    },
}

/// Ownership point for native DREAM process identity and lifecycle semantics.
///
/// A native-only build drives it directly and therefore does not link the
/// interpreter, loader, code server, ETS, ports, distribution, or BIF
/// implementation crates.
pub struct ProcessKernel {
    pub(crate) table: ProcessTable,
    atom_table: Arc<AtomTable>,
    host_op_tx: std::sync::mpsc::Sender<HostOp>,
    host_op_rx: std::sync::mpsc::Receiver<HostOp>,
    bounded_tx: tokio::sync::mpsc::Sender<HostOp>,
    bounded_rx: tokio::sync::mpsc::Receiver<HostOp>,
    external_ingress_active: AtomicBool,
    pending_quiescence_acks: Vec<dreamvm_node_substrate::QuiescenceAck>,
    query_tx: std::sync::mpsc::Sender<SubstrateQuery>,
    query_rx: std::sync::mpsc::Receiver<SubstrateQuery>,
    spawn_child_tx: std::sync::mpsc::Sender<SpawnChildRequest>,
    #[cfg_attr(feature = "beam", allow(dead_code))]
    spawn_child_rx: std::sync::mpsc::Receiver<SpawnChildRequest>,
    rust_hosts: Vec<Box<dyn dreamvm_rust_process::DriveRustProcess>>,
    fibers: HashMap<ErlPid, NativeFiber>,
    eval_pending: EvalPending,
    external_ingress_notify: Arc<tokio::sync::Notify>,
    reply_scope: ReplyScope,
}

// SAFETY: `ProcessKernel` is the native runtime's exclusive ownership
// boundary. `ProcessTable` owns every process Region while the table's process
// records and `NativeFiber::resume` may hold raw `Term`s that point into that
// owned storage. Moving either field separately would therefore be unsound;
// moving the complete kernel preserves the ownership graph. The runtime moves
// the kernel into its scheduler thread before driving it, gives that thread the
// only mutable reference, and can recover it only after joining the thread.
//
// This deliberately does not certify `Sync`. Shared ingress and query handles
// are independently synchronized and carry detached terms; raw terms remain
// under the kernel's single mutable owner. New fields must preserve that rule.
#[allow(unsafe_code)]
unsafe impl Send for ProcessKernel {}

#[allow(dead_code)]
fn assert_process_kernel_is_send() {
    fn assert_send<T: Send>() {}
    assert_send::<ProcessKernel>();
}

impl ProcessKernel {
    /// Construct a native process kernel on the non-distributed local node.
    #[must_use]
    pub fn new() -> Self {
        Self::with_atom_table(AtomTable::default())
    }

    /// Construct a process kernel around an explicit atom table.
    #[must_use]
    pub fn with_atom_table(atom_table: AtomTable) -> Self {
        let atom_table = Arc::new(atom_table);
        let table = ProcessTable::new_with_spawn_defaults(
            Arc::clone(&atom_table),
            Arc::new(SpawnDefaultsStore::new()),
        );
        Self::from_table(atom_table, table)
    }

    pub(crate) fn from_table(atom_table: Arc<AtomTable>, table: ProcessTable) -> Self {
        let (host_op_tx, host_op_rx) = std::sync::mpsc::channel();
        let (bounded_tx, bounded_rx) = tokio::sync::mpsc::channel(EXTERNAL_INGRESS_BOUND);
        let (query_tx, query_rx) = std::sync::mpsc::channel();
        let (spawn_child_tx, spawn_child_rx) = std::sync::mpsc::channel();
        Self {
            table,
            atom_table,
            host_op_tx,
            host_op_rx,
            bounded_tx,
            bounded_rx,
            external_ingress_active: AtomicBool::new(false),
            pending_quiescence_acks: Vec::new(),
            query_tx,
            query_rx,
            spawn_child_tx,
            spawn_child_rx,
            rust_hosts: Vec::new(),
            fibers: HashMap::new(),
            eval_pending: Arc::new(std::sync::Mutex::new(HashMap::new())),
            external_ingress_notify: Arc::new(tokio::sync::Notify::new()),
            reply_scope: ReplyScope::new(),
        }
    }

    /// Borrow the canonical process table.
    #[must_use]
    pub fn process_table(&self) -> &ProcessTable {
        &self.table
    }

    /// Mutably borrow the canonical process table.
    pub fn process_table_mut(&mut self) -> &mut ProcessTable {
        &mut self.table
    }

    /// Borrow the VM atom table.
    #[must_use]
    pub fn atom_table(&self) -> &AtomTable {
        &self.atom_table
    }

    /// Clone the VM atom table handle.
    #[must_use]
    pub fn arc_atom_table(&self) -> Arc<AtomTable> {
        Arc::clone(&self.atom_table)
    }

    /// Clone the VM pid generator.
    #[must_use]
    pub fn arc_pid_gen(&self) -> Arc<dreamvm_process::PidGenerator> {
        self.table.arc_pid_gen()
    }

    /// Clone the trusted native-host effect sender.
    #[must_use]
    pub fn host_op_sender(&self) -> dreamvm_node_substrate::HostOpSender {
        self.external_ingress_active.store(true, Ordering::Relaxed);
        dreamvm_node_substrate::HostOpSender::new(
            self.host_op_tx.clone(),
            Arc::clone(&self.external_ingress_notify),
            self.reply_scope.clone(),
        )
    }

    /// Clone the bounded off-VM ingress sender.
    #[must_use]
    pub fn host_op_bounded_sender(&self) -> tokio::sync::mpsc::Sender<HostOp> {
        self.external_ingress_active.store(true, Ordering::Relaxed);
        self.bounded_tx.clone()
    }

    /// Clone the authoritative process-query sender.
    #[must_use]
    pub fn substrate_query_sender(&self) -> std::sync::mpsc::Sender<SubstrateQuery> {
        self.query_tx.clone()
    }

    /// Clone the scheduler-thread child-spawn sender.
    #[must_use]
    pub fn spawn_child_sender(&self) -> std::sync::mpsc::Sender<SpawnChildRequest> {
        self.spawn_child_tx.clone()
    }

    /// Build the local off-VM handle used for sends and native gen calls.
    #[must_use]
    pub fn eval_handle(&self) -> EvalHandle {
        self.external_ingress_active.store(true, Ordering::Relaxed);
        EvalHandle::new(
            self.bounded_tx.clone(),
            self.host_op_tx.clone(),
            Arc::clone(&self.eval_pending),
            self.table.local_node().clone(),
            self.table.arc_pid_gen().next(),
            Arc::clone(&self.external_ingress_notify),
            self.reply_scope.clone(),
        )
    }

    /// Native-only builds have no transient BEAM eval runners.
    #[doc(hidden)]
    #[must_use]
    pub fn off_vm_eval_runner_count(&self) -> usize {
        0
    }

    /// Number of off-VM reply senders waiting for the process kernel to accept
    /// their call operation.
    #[doc(hidden)]
    #[must_use]
    pub fn off_vm_eval_pending_count(&self) -> usize {
        self.eval_pending
            .lock()
            .expect("eval pending poisoned")
            .len()
    }

    /// Native process homes do not consume Tokio's blocking pool directly.
    pub fn configure_blocking_pool_size(&self, _pool_size: Option<usize>) {}

    /// Add a native host to the kernel's drive set.
    pub fn install_rust_host(
        &mut self,
        host: Box<dyn dreamvm_rust_process::DriveRustProcess>,
        native_type: &'static str,
    ) {
        if let Some(process) = self.table.get_mut(host.pid())
            && process.initial_call.is_none()
        {
            process.initial_call = Some((
                AtomIndex::pack(erly_symbols::Atom::known("dreamvm_native"), 0, 0),
                AtomIndex::pack(erly_symbols::Atom::known(native_type), 0, 0),
                0,
            ));
        }
        self.rust_hosts.push(host);
    }

    #[cfg_attr(feature = "beam", allow(dead_code))]
    fn spawn_fiber(&mut self, future: FiberFuture) -> ErlPid {
        let pid = self.table.spawn(SpawnOpts {
            message_queue_data_off_heap: Some(true),
            ..SpawnOpts::default()
        });
        if let Some(process) = self.table.get_mut(&pid) {
            process.flags.is_fiber = true;
            process.flags.migration_pinned = true;
            process.status = ProcessStatus::TrapWaiting;
        }
        self.fibers.insert(
            pid.clone(),
            NativeFiber {
                future,
                resume: Resume::Start,
                park: NativeFiberPark::Ready,
            },
        );
        pid
    }

    /// Drive one bounded pass of native process work.
    pub fn run_one(&mut self) -> RunResult {
        let mut progressed = self.table.expire_timers(dreamvm_timer::now_ms()) > 0;
        progressed |= self.drain_host_ops();
        progressed |= self.drain_queries();
        progressed |= self.drain_spawn_requests();
        progressed |= self.drain_native_signals();
        progressed |= self.drive_hosts();
        progressed |= self.drive_fibers();
        if progressed {
            RunResult::Progress
        } else {
            RunResult::Drained
        }
    }

    /// Park briefly while waiting for local ingress.
    pub fn park_for_io_public(&mut self, max_wait_ms: u64) {
        if self.external_ingress_active.load(Ordering::Relaxed)
            && let Ok(handle) = tokio::runtime::Handle::try_current()
        {
            let ingress = Arc::clone(&self.external_ingress_notify);
            handle.block_on(async move {
                tokio::select! {
                    () = ingress.notified() => {}
                    () = tokio::time::sleep(Duration::from_millis(max_wait_ms)) => {}
                }
            });
        } else {
            std::thread::sleep(Duration::from_millis(max_wait_ms));
        }
    }

    /// Native shutdown has no OTP application-controller hooks to run.
    pub fn apply_kernel_shutdown_hooks_bounded(
        &mut self,
        _timeout_ms: &mut Option<u64>,
        _started: Instant,
        _fallback_ms: u64,
    ) -> bool {
        true
    }

    /// Begin native shutdown by delivering a normal exit to every installed host.
    pub fn begin_shutdown_drain(&mut self) {
        let pids: Vec<_> = self
            .rust_hosts
            .iter()
            .map(|host| host.pid().clone())
            .collect();
        for pid in pids {
            if let Some(host) = self.rust_hosts.iter_mut().find(|host| host.pid() == &pid) {
                host.exit(Term::from(
                    self.atom_table
                        .intern("normal")
                        .expect("atom table capacity"),
                ));
            }
            self.table.exit_process(&pid, ExitReason::Normal);
        }
        self.rust_hosts.retain(|host| !host.is_closed());
    }

    fn drain_host_ops(&mut self) -> bool {
        let mut ops = Vec::new();
        while let Ok(op) = self.host_op_rx.try_recv() {
            ops.push(op);
        }
        if self.external_ingress_active.load(Ordering::Relaxed) {
            for _ in 0..EXTERNAL_INGRESS_BOUND {
                let Ok(op) = self.bounded_rx.try_recv() else {
                    break;
                };
                ops.push(op);
            }
        }
        let progressed = !ops.is_empty();
        for op in ops {
            self.apply_host_op(op);
        }
        for ack in std::mem::take(&mut self.pending_quiescence_acks) {
            ack.acknowledge();
        }
        progressed
    }

    fn apply_host_op(&mut self, op: HostOp) {
        match op {
            HostOp::Reply { from, to, msg } => {
                self.send(from, SendDest::LocalPid(to), msg.into_term())
            }
            HostOp::Send { from, dest, msg } => self.send(from, dest, msg.into_term()),
            HostOp::Register { name, pid } => {
                let _ = self.table.register_name(AtomIndex::pack(name, 0, 0), pid);
            }
            HostOp::Unregister { name } => {
                self.table.unregister_name(&AtomIndex::pack(name, 0, 0));
            }
            HostOp::TerminateLocal { pid, reason } => {
                self.table.exit_process(
                    &pid,
                    reason.map_or(ExitReason::Normal, |term| {
                        ExitReason::from_exit_term(term.into_term())
                    }),
                );
            }
            HostOp::Monitor {
                from,
                target,
                ref_,
                ack,
            } => {
                let outcome = if !self.table.is_alive(&from) {
                    Err(ProcessEffectError::ProcessGone)
                } else {
                    match target {
                        HostMonitorTarget::Pid(pid) if pid.node() == self.table.local_node() => {
                            if self.table.monitor(&from, &pid, ref_.clone()).is_none() {
                                self.table.deliver_immediate_pid_down(&from, &ref_, &pid);
                            }
                            Ok(ProcessEffectOutcome::Done)
                        }
                        HostMonitorTarget::Name(name) => {
                            let name = AtomIndex::pack(name, 0, 0);
                            if !self.table.monitor_by_name(&from, &name, ref_.clone()) {
                                self.table
                                    .deliver_immediate_named_down(&from, &ref_, &name, "noproc");
                            }
                            Ok(ProcessEffectOutcome::Done)
                        }
                        HostMonitorTarget::Pid(_) => Err(ProcessEffectError::RemoteUnsupported),
                    }
                };
                if let Some(ack) = ack {
                    ack.complete(outcome);
                }
            }
            HostOp::Demonitor { from, ref_, ack } => {
                if !self.table.is_alive(&from) {
                    if let Some(ack) = ack {
                        ack.complete(Err(ProcessEffectError::ProcessGone));
                    }
                    return;
                }
                let target = self
                    .table
                    .get(&from)
                    .and_then(|process| process.rare_opt()?.monitors_out.get(&ref_).cloned());
                let active = target.is_some();
                if let Some(target) = target {
                    self.table
                        .demonitor(&from, &target, &dreamvm_process::MonitorRef(ref_), false);
                }
                if let Some(ack) = ack {
                    ack.complete(Ok(ProcessEffectOutcome::Demonitored(active)));
                }
            }
            HostOp::Link { from, to, ack } => {
                let outcome = if !self.table.is_alive(&from) {
                    Err(ProcessEffectError::ProcessGone)
                } else if to.node() != self.table.local_node() {
                    Err(ProcessEffectError::RemoteUnsupported)
                } else if self.table.link(&from, &to) {
                    Ok(ProcessEffectOutcome::Done)
                } else {
                    Err(ProcessEffectError::NoProcess)
                };
                if let Some(ack) = ack {
                    ack.complete(outcome);
                }
            }
            HostOp::Unlink { from, to, ack } => {
                let outcome = if !self.table.is_alive(&from) {
                    Err(ProcessEffectError::ProcessGone)
                } else if to.node() != self.table.local_node() {
                    Err(ProcessEffectError::RemoteUnsupported)
                } else if self.table.unlink(&from, &to) {
                    Ok(ProcessEffectOutcome::Done)
                } else {
                    Err(ProcessEffectError::NoProcess)
                };
                if let Some(ack) = ack {
                    ack.complete(outcome);
                }
            }
            HostOp::MonitorNodes { subscriber, ack } => {
                if let Some(process) = self.table.get_mut(&subscriber) {
                    process
                        .flags
                        .monitor_nodes_subscribe(dreamvm_process::MonitorNodesOpts::NATIVE_FULL);
                    process.flags.arm_kernel(dreamvm_process::KernelMask::NODES);
                    ack.complete(Ok(ProcessEffectOutcome::NodeSnapshot(Vec::new())));
                } else {
                    ack.complete(Err(ProcessEffectError::ProcessGone));
                }
            }
            HostOp::Exit { from, to, reason } => {
                if let Some(process) = self.table.get_mut(&to) {
                    process.push_signal(Signal::Exit {
                        from: DreamPid::new(from),
                        reason: ExitReason::from_exit_term(reason.into_term()),
                        link_exit: false,
                        normal_kills: false,
                        trace_token: None,
                        priority: false,
                    });
                }
            }
            HostOp::ArmNativeTimer {
                ref_,
                dest,
                after_ms,
                msg,
                wrapped,
                ack,
            } => {
                let outcome = self
                    .table
                    .arm_native_timer_with_ref(ref_, &dest, after_ms, msg.into_term(), wrapped)
                    .map(|()| ProcessEffectOutcome::Done)
                    .map_err(|_| ProcessEffectError::UnroutableDestination);
                if let Some(ack) = ack {
                    ack.complete(outcome);
                }
            }
            HostOp::CancelNativeTimer { ref_, ack } => {
                let remaining = self.table.access_native_timer(&ref_, true);
                if let Some(ack) = ack {
                    ack.complete(Ok(ProcessEffectOutcome::TimerAccess(remaining)));
                }
            }
            HostOp::ReadNativeTimer { ref_, ack } => {
                let remaining = self.table.access_native_timer(&ref_, false);
                ack.complete(Ok(ProcessEffectOutcome::TimerAccess(remaining)));
            }
            HostOp::Call {
                alias,
                from,
                dest,
                envelope,
            } => {
                let sender = self
                    .eval_pending
                    .lock()
                    .expect("eval pending poisoned")
                    .remove(&alias);
                if let Some(sender) = sender {
                    self.table.insert_channel_alias(alias, sender);
                    self.send(from, dest, envelope.into_term());
                }
            }
            HostOp::CancelEval { alias } => {
                self.eval_pending
                    .lock()
                    .expect("eval pending poisoned")
                    .remove(&alias);
                let _ = self.table.take_channel_alias(&alias);
            }
            HostOp::QuiescenceFence { ack } => self.pending_quiescence_acks.push(ack),
            HostOp::Eval { alias, .. } => {
                self.eval_pending
                    .lock()
                    .expect("eval pending poisoned")
                    .remove(&alias);
            }
            HostOp::SpawnReply { .. }
            | HostOp::ApplyMfa { .. }
            | HostOp::ApplyMfaNative { .. }
            | HostOp::ApplyFunNative { .. } => {
                tracing::warn!("ignored BEAM-only host operation in native process kernel");
            }
        }
    }

    fn send(&mut self, from: ErlPid, dest: SendDest, msg: Term) {
        let target = match dest {
            SendDest::LocalPid(pid) => Term::pid(DreamPid::new(pid)),
            SendDest::LocalName(name) => Term::atom(name),
            SendDest::LocalAliasRef { alias_ref } => Term::reference(DreamRef::new(alias_ref)),
            SendDest::RemotePid(_) | SendDest::RemoteName { .. } | SendDest::AliasRef { .. } => {
                tracing::warn!("remote send rejected by native process kernel");
                return;
            }
        };
        let _ = self.table.deliver_send(&from, &target, &msg, true);
    }

    fn drain_queries(&mut self) -> bool {
        let mut progressed = false;
        while let Ok(query) = self.query_rx.try_recv() {
            progressed = true;
            match query {
                SubstrateQuery::IsProcessAlive { pid, reply } => {
                    let _ = reply
                        .send(pid.node() != self.table.local_node() || self.table.is_alive(&pid));
                }
                SubstrateQuery::Whereis { name, reply } => {
                    let pid = match self.table.whereis_name(&AtomIndex::pack(name, 0, 0)) {
                        Some(dreamvm_process::RegName::Pid(pid)) => Some(pid),
                        _ => None,
                    };
                    let _ = reply.send(pid);
                }
                SubstrateQuery::Registered { reply } => {
                    let _ = reply.send(self.table.registered_atoms());
                }
                SubstrateQuery::Nodes { reply } => {
                    let _ = reply.send(Vec::new());
                }
                SubstrateQuery::ProcessSummary { pid, reply } => {
                    let _ = reply.send(self.table.process_summary(&pid));
                }
                SubstrateQuery::Memory { reply } => {
                    let _ = reply.send(self.table.memory_stats());
                }
                SubstrateQuery::KillProcess { pid, reply } => {
                    let alive = self.table.is_alive(&pid);
                    if alive {
                        self.table.exit_process(&pid, ExitReason::Kill);
                    }
                    let _ = reply.send(alive);
                }
                SubstrateQuery::BreakInfo { reply, .. } => {
                    let _ = reply.send("native DREAM process kernel\n".into());
                }
                SubstrateQuery::ProcessKillerList { reply } => {
                    let _ = reply.send(Vec::new());
                }
            }
        }
        progressed
    }

    #[cfg(not(feature = "beam"))]
    fn drain_spawn_requests(&mut self) -> bool {
        let requests: Vec<_> = self.spawn_child_rx.try_iter().collect();
        let progressed = !requests.is_empty();
        let cleanup = self.spawn_child_tx.clone();
        for request in requests {
            let (factory, reply) = match request.into_kind() {
                crate::spawn_child::SpawnChildRequestKind::Spawn { factory, reply } => {
                    (factory, reply)
                }
                crate::spawn_child::SpawnChildRequestKind::Reap { pid } => {
                    let killed = Term::atom(erly_symbols::Atom::known("killed"));
                    for host in self.rust_hosts.iter_mut().filter(|host| host.pid() == &pid) {
                        host.exit(killed.clone());
                    }
                    self.rust_hosts.retain(|host| !host.is_closed());
                    self.fibers.remove(&pid);
                    self.table.exit_process(&pid, ExitReason::Kill);
                    continue;
                }
            };
            let result = {
                let _caught = dreamvm_resources::CaughtDispatch::new();
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| factory(self)))
            }
            .unwrap_or_else(|payload| {
                let message = payload
                    .downcast_ref::<&str>()
                    .map(|s| (*s).to_owned())
                    .or_else(|| payload.downcast_ref::<String>().cloned())
                    .unwrap_or_else(|| "non-string panic payload".to_owned());
                Err(format!("child factory panicked: {message}").into())
            });
            reply.send(result.map(|pid| crate::SpawnChildLease::new(pid, cleanup.clone())));
        }
        progressed
    }

    #[cfg(feature = "beam")]
    fn drain_spawn_requests(&mut self) -> bool {
        false
    }

    fn drain_native_signals(&mut self) -> bool {
        let pids: Vec<_> = self
            .rust_hosts
            .iter()
            .map(|host| host.pid().clone())
            .chain(self.fibers.keys().cloned())
            .collect();
        let mut progressed = false;
        for pid in pids {
            loop {
                let signal = self
                    .table
                    .get_mut(&pid)
                    .and_then(|process| process.next_signal());
                let Some(signal) = signal else { break };
                progressed = true;
                match signal {
                    Signal::Down {
                        ref_id,
                        object,
                        reason,
                    } => {
                        let message = down_message_with_object(
                            &ref_id,
                            object.into_term(),
                            reason,
                            &self.atom_table,
                        );
                        let mut deactivate_alias = false;
                        if let Some(process) = self.table.get_mut(&pid) {
                            process.push_with_token(message, None);
                            let rare = process.rare_mut();
                            rare.monitors_out.remove(&ref_id);
                            rare.name_monitors_out.remove(&ref_id);
                            rare.priority_monitors_out.remove(&ref_id);
                            deactivate_alias = rare.alias_monitors_out.remove(&ref_id);
                        }
                        if deactivate_alias {
                            self.table.remove_alias(&ref_id);
                        }
                    }
                    Signal::Exit {
                        from,
                        reason,
                        link_exit,
                        normal_kills,
                        ..
                    } => {
                        let exit_reason = if reason.is_normal() {
                            ExitReason::Normal
                        } else {
                            ExitReason::Abnormal(reason.term_clone(&self.atom_table))
                        };
                        let died = self.table.get_mut(&pid).is_some_and(|process| {
                            SignalDispatch::deliver_exit_signal(
                                process,
                                &from,
                                reason,
                                link_exit,
                                normal_kills,
                                &self.atom_table,
                            )
                        });
                        if died {
                            self.table.exit_process(&pid, exit_reason);
                        }
                    }
                    Signal::Monitor { ref_id, by } => {
                        if let Some(process) = self.table.get_mut(&pid) {
                            process
                                .rare_mut()
                                .monitors_in
                                .insert(ref_id, by.inner().clone());
                        }
                    }
                    Signal::Link { from } => {
                        if let Some(process) = self.table.get_mut(&pid) {
                            process.rare_mut().links.insert(from.inner().clone());
                        }
                    }
                    _ => {}
                }
            }
        }
        progressed
    }

    fn drive_hosts(&mut self) -> bool {
        let mut progressed = false;
        for host in &mut self.rust_hosts {
            progressed |= host.drive(&mut self.table) > 0;
        }
        self.rust_hosts.retain(|host| !host.is_closed());
        progressed
    }

    fn drive_fibers(&mut self) -> bool {
        let pids: Vec<_> = self.fibers.keys().cloned().collect();
        let mut progressed = false;
        for pid in pids {
            let Some(resume) = self.resolve_fiber_wake(&pid) else {
                continue;
            };
            let fiber = self.fibers.get_mut(&pid).expect("fiber exists");
            if let Some(resume) = resume {
                fiber.resume = resume;
            }
            dreamvm_fiber::channel::install_scoped(
                std::mem::replace(&mut fiber.resume, Resume::Start),
                self.reply_scope.clone(),
            );
            let mut context = Context::from_waker(noop_waker_ref());
            let polled = Pin::new(&mut fiber.future).poll(&mut context);
            let desire = dreamvm_fiber::channel::take_down();
            progressed = true;
            match polled {
                Poll::Ready(Ok(_)) => {
                    self.fibers.remove(&pid);
                    self.table.exit_process(&pid, ExitReason::Normal);
                }
                Poll::Ready(Err(exception)) => {
                    self.fibers.remove(&pid);
                    self.table
                        .exit_process(&pid, ExitReason::from_exit_term(exception.value));
                }
                Poll::Pending => {
                    let now = dreamvm_timer::now_ms();
                    let park = match desire.expect("a pending fiber must record a desire") {
                        Desire::SleepMs(ms) => NativeFiberPark::Sleep(now.saturating_add(ms)),
                        Desire::MailboxAny { deadline_ms } => {
                            NativeFiberPark::RecvAny(deadline_ms.map(|ms| now.saturating_add(ms)))
                        }
                        Desire::MailboxRefs { refs, deadline_ms } => {
                            self.install_fiber_ref_await(&pid, refs, deadline_ms);
                            NativeFiberPark::RecvRefs
                        }
                        Desire::SelfPid => {
                            let fiber = self.fibers.get_mut(&pid).expect("pending fiber exists");
                            fiber.resume = Resume::SelfPid(DreamPid::new(pid.clone()));
                            NativeFiberPark::Ready
                        }
                        Desire::ArmPgMask => {
                            if let Some(process) = self.table.get_mut(&pid) {
                                process.flags.arm_kernel(dreamvm_process::KernelMask::PG);
                            }
                            let fiber = self.fibers.get_mut(&pid).expect("pending fiber exists");
                            fiber.resume = Resume::EffectDone;
                            NativeFiberPark::Ready
                        }
                        Desire::MonitorNodes => {
                            if let Some(process) = self.table.get_mut(&pid) {
                                process.flags.monitor_nodes_subscribe(
                                    dreamvm_process::MonitorNodesOpts::NATIVE_FULL,
                                );
                                process.flags.arm_kernel(dreamvm_process::KernelMask::NODES);
                            }
                            let fiber = self.fibers.get_mut(&pid).expect("pending fiber exists");
                            fiber.resume = Resume::NodeSnapshot(Vec::new());
                            NativeFiberPark::Ready
                        }
                        Desire::Eval { .. } => {
                            let fiber = self.fibers.get_mut(&pid).expect("pending fiber exists");
                            fiber.resume = Resume::EvalUnavailable;
                            NativeFiberPark::Ready
                        }
                        Desire::Send { dest, msg } => {
                            let _ = self.table.deliver_send(&pid, &dest, &msg, true);
                            let fiber = self.fibers.get_mut(&pid).expect("pending fiber exists");
                            fiber.resume = Resume::EffectDone;
                            NativeFiberPark::Ready
                        }
                        Desire::ResolveSend { .. } => {
                            let fiber = self.fibers.get_mut(&pid).expect("pending fiber exists");
                            fiber.resume = Resume::EffectUnroutable;
                            NativeFiberPark::Ready
                        }
                        Desire::Link { target } => {
                            let resume = if target.node() != self.table.local_node() {
                                Resume::EffectRemoteUnsupported
                            } else if self.table.link(&pid, &target) {
                                Resume::EffectDone
                            } else {
                                Resume::EffectNoProcess
                            };
                            self.fibers
                                .get_mut(&pid)
                                .expect("pending fiber exists")
                                .resume = resume;
                            NativeFiberPark::Ready
                        }
                        Desire::Unlink { target } => {
                            let resume = if target.node() != self.table.local_node() {
                                Resume::EffectRemoteUnsupported
                            } else {
                                let _ = self.table.unlink(&pid, &target);
                                Resume::EffectDone
                            };
                            self.fibers
                                .get_mut(&pid)
                                .expect("pending fiber exists")
                                .resume = resume;
                            NativeFiberPark::Ready
                        }
                        Desire::Monitor { target, ref_ } => {
                            let resume = if target.node() != self.table.local_node() {
                                Resume::EffectRemoteUnsupported
                            } else {
                                if self.table.monitor(&pid, &target, ref_.clone()).is_none() {
                                    self.table.deliver_immediate_pid_down(&pid, &ref_, &target);
                                }
                                Resume::EffectDone
                            };
                            self.fibers
                                .get_mut(&pid)
                                .expect("pending fiber exists")
                                .resume = resume;
                            NativeFiberPark::Ready
                        }
                        Desire::Demonitor { ref_ } => {
                            let target = self.table.get(&pid).and_then(|process| {
                                process
                                    .rare_opt()
                                    .and_then(|rare| rare.monitors_out.get(&ref_).cloned())
                            });
                            let active = target.is_some();
                            if let Some(target) = target {
                                self.table
                                    .demonitor(&pid, &target, &MonitorRef(ref_), false);
                            }
                            self.fibers
                                .get_mut(&pid)
                                .expect("pending fiber exists")
                                .resume = Resume::Demonitored(active);
                            NativeFiberPark::Ready
                        }
                        Desire::ArmTimer {
                            ref_,
                            dest,
                            delay_ms,
                            msg,
                            wrapped,
                        } => {
                            self.table
                                .arm_native_timer_with_ref(ref_, &dest, delay_ms, msg, wrapped)
                                .expect("fiber validated its local timer destination");
                            self.fibers
                                .get_mut(&pid)
                                .expect("pending fiber exists")
                                .resume = Resume::EffectDone;
                            NativeFiberPark::Ready
                        }
                        Desire::AccessTimer { ref_, cancel } => {
                            let remaining = self.table.access_native_timer(&ref_, cancel);
                            self.fibers
                                .get_mut(&pid)
                                .expect("pending fiber exists")
                                .resume = Resume::TimerAccess(remaining);
                            NativeFiberPark::Ready
                        }
                        Desire::GenCall {
                            server,
                            req,
                            deadline_ms,
                        } => self.start_fiber_gen_call(&pid, server, req, deadline_ms),
                        Desire::ResolveGenCall { .. } => {
                            let fiber = self.fibers.get_mut(&pid).expect("pending fiber exists");
                            fiber.resume = Resume::CallUnroutable;
                            NativeFiberPark::Ready
                        }
                        Desire::MultiCall {
                            servers,
                            req,
                            deadline_ms,
                        } => self.start_fiber_multi_call(&pid, servers, req, deadline_ms),
                    };
                    self.fibers
                        .get_mut(&pid)
                        .expect("pending fiber exists")
                        .park = park;
                }
            }
        }
        progressed
    }

    fn resolve_fiber_wake(&mut self, pid: &ErlPid) -> Option<Option<Resume>> {
        let park = {
            let fiber = self.fibers.get_mut(pid)?;
            std::mem::replace(&mut fiber.park, NativeFiberPark::Ready)
        };
        let now = dreamvm_timer::now_ms();
        match park {
            NativeFiberPark::Ready => Some(None),
            NativeFiberPark::Sleep(deadline) if now >= deadline => Some(Some(Resume::TimerFired)),
            NativeFiberPark::Sleep(deadline) => {
                self.restore_fiber_park(pid, NativeFiberPark::Sleep(deadline));
                None
            }
            NativeFiberPark::RecvAny(deadline) => {
                if let Some(message) =
                    dreamvm_rust_process::take_native_message(&mut self.table, pid)
                {
                    Some(Some(Resume::Message(message)))
                } else if deadline.is_some_and(|deadline| now >= deadline) {
                    Some(Some(Resume::TimedOut))
                } else {
                    self.restore_fiber_park(pid, NativeFiberPark::RecvAny(deadline));
                    None
                }
            }
            NativeFiberPark::RecvRefs => match self.resolve_fiber_ref_await(pid) {
                Some(resume) => Some(Some(resume)),
                None => {
                    self.restore_fiber_park(pid, NativeFiberPark::RecvRefs);
                    None
                }
            },
            NativeFiberPark::GenCall { reply_ref, server } => {
                match self.resolve_fiber_ref_await(pid) {
                    Some(Resume::Message(message)) => {
                        let monitor_fired = is_gen_call_down(&message);
                        self.table
                            .demonitor(pid, &server, &MonitorRef(reply_ref), !monitor_fired);
                        Some(Some(gen_call_reply_outcome(message)))
                    }
                    Some(Resume::TimedOut) => {
                        self.table
                            .demonitor(pid, &server, &MonitorRef(reply_ref), true);
                        Some(Some(Resume::TimedOut))
                    }
                    Some(other) => Some(Some(other)),
                    None => {
                        self.restore_fiber_park(
                            pid,
                            NativeFiberPark::GenCall { reply_ref, server },
                        );
                        None
                    }
                }
            }
            NativeFiberPark::MultiCall {
                mut pending,
                mut replies,
                mut failed,
                deadline,
            } => {
                if deadline.is_some_and(|deadline| now >= deadline) {
                    for (reply_ref, server) in pending.drain(..) {
                        self.table
                            .demonitor(pid, &server, &MonitorRef(reply_ref), true);
                        failed.push(server);
                    }
                }
                if pending.is_empty() {
                    Some(Some(build_multi_call_done(replies, failed)))
                } else {
                    if let Some(Resume::Message(message)) = self.resolve_fiber_ref_await(pid)
                        && let Some((reply_ref, matched)) = split_gen_call_match(&message)
                        && let Some(position) = pending
                            .iter()
                            .position(|(candidate, _)| candidate == &reply_ref)
                    {
                        let (reply_ref, server) = pending.remove(position);
                        match matched {
                            MultiMatch::Down => failed.push(server),
                            MultiMatch::Reply(reply) => {
                                self.table
                                    .demonitor(pid, &server, &MonitorRef(reply_ref), true);
                                replies.push((server, OffHeapTerm::detach(&reply)));
                            }
                        }
                    }
                    if pending.is_empty() {
                        Some(Some(build_multi_call_done(replies, failed)))
                    } else {
                        self.install_fiber_ref_await(
                            pid,
                            pending
                                .iter()
                                .map(|(reply_ref, _)| DreamRef::new(reply_ref.clone()))
                                .collect(),
                            None,
                        );
                        self.restore_fiber_park(
                            pid,
                            NativeFiberPark::MultiCall {
                                pending,
                                replies,
                                failed,
                                deadline,
                            },
                        );
                        None
                    }
                }
            }
        }
    }

    fn restore_fiber_park(&mut self, pid: &ErlPid, park: NativeFiberPark) {
        if let Some(fiber) = self.fibers.get_mut(pid) {
            fiber.park = park;
        }
    }

    fn install_fiber_ref_await(
        &mut self,
        pid: &ErlPid,
        refs: Vec<DreamRef>,
        deadline_ms: Option<u64>,
    ) {
        let deadline = deadline_ms.map(|ms| dreamvm_timer::now_ms().saturating_add(ms));
        let timeout_ref = deadline.and_then(|deadline| self.table.arm_await_timeout(pid, deadline));
        if let Some(process) = self.table.get_mut(pid) {
            process.mailbox_await = Some(Box::new(MailboxAwaitState {
                spec: MailboxAwait::new(refs, deadline_ms),
                watermark: 0,
                removals_snapshot: process.inbox.removals(),
                timed_out: false,
                timeout_ref,
            }));
        }
    }

    fn resolve_fiber_ref_await(&mut self, pid: &ErlPid) -> Option<Resume> {
        match self.table.get_mut(pid)?.resolve_mailbox_await() {
            Some(MailboxAwaitResolution::Matched { reply, .. }) => {
                Some(Resume::Message(unwrap_ok_reply(reply)))
            }
            Some(MailboxAwaitResolution::TimedOut { .. }) => Some(Resume::TimedOut),
            _ => None,
        }
    }

    fn start_fiber_gen_call(
        &mut self,
        caller: &ErlPid,
        server: Term,
        request: Term,
        deadline_ms: Option<u64>,
    ) -> NativeFiberPark {
        if self.fiber_dest_is_remote(&server) {
            self.fibers.get_mut(caller).expect("fiber exists").resume = Resume::CallUnroutable;
            return NativeFiberPark::Ready;
        }
        let Some(server) = self.resolve_fiber_dest(&server) else {
            self.fibers.get_mut(caller).expect("fiber exists").resume =
                Resume::CallFailed(atom_term("noproc"));
            return NativeFiberPark::Ready;
        };
        let Some(reply_ref) = self.wire_out_gen_call(caller, &server, request) else {
            self.fibers.get_mut(caller).expect("fiber exists").resume =
                Resume::CallFailed(atom_term("noproc"));
            return NativeFiberPark::Ready;
        };
        self.install_fiber_ref_await(caller, vec![DreamRef::new(reply_ref.clone())], deadline_ms);
        NativeFiberPark::GenCall { reply_ref, server }
    }

    fn start_fiber_multi_call(
        &mut self,
        caller: &ErlPid,
        servers: Vec<Term>,
        request: Term,
        deadline_ms: Option<u64>,
    ) -> NativeFiberPark {
        let mut pending = Vec::with_capacity(servers.len());
        let mut failed = Vec::new();
        for server in servers {
            let Some(server) = self.resolve_fiber_dest(&server) else {
                continue;
            };
            match self.wire_out_gen_call(caller, &server, request.clone()) {
                Some(reply_ref) => pending.push((reply_ref, server)),
                None => failed.push(server),
            }
        }
        if !pending.is_empty() {
            self.install_fiber_ref_await(
                caller,
                pending
                    .iter()
                    .map(|(reply_ref, _)| DreamRef::new(reply_ref.clone()))
                    .collect(),
                None,
            );
        }
        NativeFiberPark::MultiCall {
            pending,
            replies: Vec::new(),
            failed,
            deadline: deadline_ms.map(|ms| dreamvm_timer::now_ms().saturating_add(ms)),
        }
    }

    fn resolve_fiber_dest(&self, destination: &Term) -> Option<ErlPid> {
        match destination.view() {
            ReprView::Pid(pid) if pid.inner().node() == self.table.local_node() => {
                Some(pid.inner().clone())
            }
            ReprView::Atom(atom) => {
                match self
                    .table
                    .whereis_name(&AtomIndex::pack(atom.atom().clone(), 0, 0))?
                {
                    RegName::Pid(pid) => Some(pid),
                    _ => None,
                }
            }
            ReprView::Tuple(fields) if fields.len() == 2 => {
                let (ReprView::Atom(name), ReprView::Atom(node)) =
                    (fields[0].view(), fields[1].view())
                else {
                    return None;
                };
                if node.atom() != self.table.local_node() {
                    return None;
                }
                match self.table.whereis_name(name)? {
                    RegName::Pid(pid) => Some(pid),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn fiber_dest_is_remote(&self, destination: &Term) -> bool {
        match destination.view() {
            ReprView::Pid(pid) => pid.inner().node() != self.table.local_node(),
            ReprView::Tuple(fields) if fields.len() == 2 => {
                matches!(fields[1].view(), ReprView::Atom(node) if node.atom() != self.table.local_node())
            }
            _ => false,
        }
    }

    fn wire_out_gen_call(
        &mut self,
        caller: &ErlPid,
        server: &ErlPid,
        request: Term,
    ) -> Option<ErlRef> {
        let counter = dreamvm_term::next_ref_counter();
        let (low, high) = dreamvm_term::ref_counter_words(counter);
        let reply_ref = ErlRef::new(self.table.local_node().clone(), 0, &[low, high, 0])
            .expect("fresh monitor ref uses valid words");
        self.table.monitor(caller, server, reply_ref.clone())?;
        let from = Term::tuple2(
            Term::pid(DreamPid::new(caller.clone())),
            Term::reference(DreamRef::new(reply_ref.clone())),
        );
        let envelope = Term::tuple3(atom_term("$gen_call"), from, request);
        self.table.send(server, envelope);
        Some(reply_ref)
    }
}

fn atom_term(name: &str) -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(name.as_bytes()).expect("static ASCII atom"))
}

fn unwrap_ok_reply(reply: Term) -> Term {
    match reply.view() {
        ReprView::Tuple(elements) if elements.len() == 2 => elements[1].clone(),
        _ => reply,
    }
}

fn gen_call_reply_outcome(message: Term) -> Resume {
    if let ReprView::Tuple(elements) = message.view() {
        if elements.len() == 5
            && matches!(elements[0].view(), ReprView::Atom(atom) if atom.atom().as_str() == "DOWN")
        {
            return Resume::CallFailed(elements[4].clone());
        }
        if elements.len() == 2 {
            return Resume::Message(elements[1].clone());
        }
    }
    Resume::Message(message)
}

fn is_gen_call_down(message: &Term) -> bool {
    matches!(
        message.view(),
        ReprView::Tuple(elements)
            if elements.len() == 5
                && matches!(elements[0].view(), ReprView::Atom(atom) if atom.atom().as_str() == "DOWN")
    )
}

enum MultiMatch {
    Reply(Term),
    Down,
}

fn split_gen_call_match(message: &Term) -> Option<(ErlRef, MultiMatch)> {
    let ReprView::Tuple(elements) = message.view() else {
        return None;
    };
    if elements.len() == 5
        && matches!(elements[0].view(), ReprView::Atom(atom) if atom.atom().as_str() == "DOWN")
        && let ReprView::Ref(reply_ref) = elements[1].view()
    {
        return Some((reply_ref.inner().clone(), MultiMatch::Down));
    }
    if elements.len() == 2
        && let ReprView::Ref(reply_ref) = elements[0].view()
    {
        return Some((
            reply_ref.inner().clone(),
            MultiMatch::Reply(elements[1].clone()),
        ));
    }
    None
}

fn build_multi_call_done(replies: Vec<(ErlPid, OffHeapTerm)>, failed: Vec<ErlPid>) -> Resume {
    Resume::MultiCallDone {
        replies: replies
            .into_iter()
            .map(|(pid, reply)| (DreamPid::new(pid), reply))
            .collect(),
        failed: failed.into_iter().map(DreamPid::new).collect(),
    }
}

impl Default for ProcessKernel {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use dreamvm_node_substrate::ProcessEffectAck;
    use dreamvm_process::SpawnOpts;

    use super::*;

    #[test]
    fn ownership_graph_survives_exclusive_thread_move() {
        let mut kernel = ProcessKernel::new();
        let pid = kernel.table.spawn(SpawnOpts::default());
        assert!(kernel.table.send(
            &pid,
            Term::tuple2(
                Term::atom(erly_symbols::Atom::known("message")),
                Term::int(42)
            ),
        ));

        let (kernel, pid) = std::thread::spawn(move || {
            assert_eq!(
                kernel
                    .table
                    .get(&pid)
                    .expect("process moves with the kernel")
                    .inbox
                    .message_len(),
                1,
            );
            (kernel, pid)
        })
        .join()
        .expect("kernel thread must not panic");

        assert!(kernel.table.get(&pid).is_some());
    }

    #[test]
    fn local_name_on_node_call_resolves_in_the_native_process_kernel() {
        let mut kernel = ProcessKernel::new();
        let pid = kernel.table.spawn(SpawnOpts::default());
        let name = erly_symbols::Atom::known("worker");
        kernel
            .table
            .register_name(AtomIndex::pack(name.clone(), 17, 0), pid.clone())
            .expect("register worker");
        let destination = Term::tuple2(
            Term::atom(name),
            Term::atom(kernel.table.local_node().clone()),
        );

        assert_eq!(kernel.resolve_fiber_dest(&destination), Some(pid));
    }

    #[test]
    fn remote_name_on_node_is_unroutable_in_the_native_process_kernel() {
        let kernel = ProcessKernel::new();
        let destination = Term::tuple2(
            Term::atom(erly_symbols::Atom::known("worker")),
            Term::atom(erly_symbols::Atom::known("peer@host")),
        );

        assert!(kernel.fiber_dest_is_remote(&destination));
        assert_eq!(kernel.resolve_fiber_dest(&destination), None);
    }

    #[test]
    fn native_process_kernel_rejects_remote_lifecycle_effects() {
        let mut kernel = ProcessKernel::new();
        let from = kernel.table.spawn(SpawnOpts::default());
        let remote = ErlPid::new(erly_symbols::Atom::known("peer@host"), 42, 0, 1);

        let (monitor_ack, monitor_rx) = ProcessEffectAck::channel();
        let monitor_ref = ErlRef::new(kernel.table.local_node().clone(), 0, &[1, 0, 0])
            .expect("valid monitor ref");
        kernel.apply_host_op(HostOp::Monitor {
            from: from.clone(),
            target: HostMonitorTarget::Pid(remote.clone()),
            ref_: monitor_ref,
            ack: Some(monitor_ack),
        });
        assert_eq!(
            monitor_rx.blocking_recv().expect("monitor ack"),
            Err(ProcessEffectError::RemoteUnsupported)
        );

        let (link_ack, link_rx) = ProcessEffectAck::channel();
        kernel.apply_host_op(HostOp::Link {
            from,
            to: remote,
            ack: Some(link_ack),
        });
        assert_eq!(
            link_rx.blocking_recv().expect("link ack"),
            Err(ProcessEffectError::RemoteUnsupported)
        );
    }
}

#[cfg(not(feature = "beam"))]
/// The native-only scheduler is the process kernel itself.
pub type Scheduler = ProcessKernel;

#[cfg(not(feature = "beam"))]
/// Fiber integration for the native process kernel.
pub mod fiber {
    use dreamvm_fiber::FiberFuture;
    use erly_symbols::Pid;

    use super::ProcessKernel;

    /// Spawn a fiber directly into the shared process kernel.
    pub fn spawn_fiber(kernel: &mut ProcessKernel, fiber: FiberFuture) -> Pid {
        kernel.spawn_fiber(fiber)
    }
}

//! Scheduler drains for wakeups, distribution, async I/O, traps, host ingress,
//! and process spawning.

use std::sync::Arc;

use dreamvm_error::{Class as ExceptionClass, Exception, MailboxAwait};
use dreamvm_fiber::{Desire, Resume};
use dreamvm_interp::{
    LatencyPolicy, ProcessImpl, SchedulingPolicy, process_code_lookup_reductions,
    scan_process_code,
};
use dreamvm_ir::DreamModule;
use dreamvm_node_substrate::{
    BreakInfoKind, HostMonitorTarget, HostOp, ProcessEffectAck, ProcessEffectError,
    ProcessEffectOutcome, SendDest, SpawnReplyResponse, SubstrateQuery,
};
use dreamvm_port::PortMessage;
use dreamvm_process::signal_queue::{MonitorObject, Signal, SystemTaskKind};
use dreamvm_process::{
    ExitReason, FiberCallTarget, FiberDeliver, FiberPark, MailboxAwaitResolution, MailboxAwaitState,
    MonitorRef, MsgToken, OffVmRemoteAction, OffVmRemoteChannelTarget, PendingDistDemonitor,
    PendingDistLink, PendingDistMonitor, PendingDistRelationshipNoproc, PendingDistSpawnReply,
    PendingDistUnlink, PendingOffVmRemoteChannelMonitor, ProcessStatus, RegName, SeqTraceToken,
    SpawnOpts,
};
use dreamvm_resources::cross_sched::CrossSchedSignal;
use dreamvm_resources::{
    DistEvent, DistMonitorObject, DistMonitorRecipient, socket_delivery,
};
use dreamvm_term::{AtomIndex, Pid as DreamPid, Ref as DreamRef, ReprView, Term};
use erly_symbols::{Atom, Pid as ErlPid, Ref as ErlRef};

use super::helpers::{
    apply_nodedown_to_table, apply_nodeup_to_subscribers, build_busy_port_monitor_msg,
    collect_list_terms, forward_node_event_to_net_kernel, term_to_exit_reason_sched,
};
use crate::{NoprocReply, Priority, Scheduler, Task};

enum SpawnTargetBifDispatch {
    Complete(ExitReason),
    Trapping(dreamvm_process::TrapFuture),
    Yielding(Box<dyn dreamvm_error::YieldingBifContinuation>),
    Awaiting(dreamvm_error::MailboxAwait),
}

/// Whether a scheduler-local apply route binds `pid` to its current owner.
///
/// Every route key is the transient runner whose exit consumes the route. A
/// module-tracer `enabled/3` route additionally retains the tracee: the
/// `remove` verdict updates that process through the same scheduler's table.
fn apply_result_routes_pin_pid(
    routes: &std::collections::HashMap<ErlPid, crate::io::ApplyResultRoute>,
    pid: &ErlPid,
) -> bool {
    routes.contains_key(pid)
        || routes.values().any(|route| {
            matches!(
                route,
                crate::io::ApplyResultRoute::ModuleTraceEnabled(payload)
                    if payload.tracee == *pid
            )
        })
}

impl Scheduler {
    /// Enforce queue backstops for fiber process homes before their poller can
    /// consume a delivery. Fibers do not pass through the ordinary bytecode
    /// slot epilogue or the Rust-host registry, so this is their corresponding
    /// scheduler boundary.
    pub(super) fn enforce_fiber_pending_work_limits(&mut self) {
        let defaults = self.kernel.table.pending_work_defaults().get();
        if defaults.is_empty() && !self.kernel.table.has_pending_work_limited_processes() {
            return;
        }
        let candidates: Vec<_> = if defaults.is_empty() {
            self.kernel.table.pending_work_limited_pids().collect()
        } else {
            self.kernel.table.iter_pids().collect()
        };
        let fibers: Vec<_> = candidates
            .into_iter()
            .filter(|pid| {
                self.kernel
                    .table
                    .get(pid)
                    .is_some_and(|process| process.flags.is_fiber)
            })
            .collect();
        for pid in fibers {
            let overflow = self.kernel.table.get(&pid).and_then(|process| {
                let limits = defaults.tightened_with(process.pending_work_limits());
                let signal_limit = limits.pending_signals();
                let message_limit = limits.pending_messages();
                signal_limit
                    .filter(|limit| process.pending_signal_len() as u64 >= limit.get())
                    .map(|limit| ("signal_queue_overflow", limit))
                    .or_else(|| {
                        message_limit
                            .filter(|limit| process.pending_message_len() as u64 >= limit.get())
                            .map(|limit| ("message_queue_overflow", limit))
                    })
            });
            let Some((reason_name, cap)) = overflow else {
                continue;
            };
            let atom = self
                .env
                .atom_table
                .intern(reason_name)
                .expect("atom table cap");
            let reason = Term::tuple(vec![Term::atom_indexed(atom), Term::int(i64::from(cap))]);
            self.terminate_process_immediately(&pid, ExitReason::Abnormal(reason));
        }
    }

    /// Total wedge-sentinel detections on THIS scheduler (debug builds only).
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
    pub(crate) fn route_fiber_trap_wake(&mut self, pid: &ErlPid) -> bool {
        let (fiber_trap, wake_eligible, runnable, observable_exit) = self
            .kernel.table
            .get(pid)
            .map(|process| {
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
            if let Some(process) = self.kernel.table.get_mut(pid) {
                process.status = ProcessStatus::TrapWaiting;
            }
            if self.kernel.table.get(pid).is_some() {
                self.kernel.table.publish_pending_trap(pid);
            }
        }
        true
    }

    /// Drain pending wakeups from `ProcessTable` into the run pool.
    ///
    /// Drains `ProcessTable::pending_wakeups` and re-enqueues any process that
    /// needs scheduler attention. Called at slot entry from `run_one`, after
    /// `expire_timers` and before `pool.dequeue`.
    ///
    /// # Producer contract (task #55)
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
    /// **Category B -- status NOT pre-flipped (still `Waiting` at push time)**
    /// - `apply_dist_events` (Exit, Link, MonitorP, Unlink, MonitorPExit,
    ///   SetGroupLeader, MonitorPName): pushes signal into process queue then
    ///   pushes pid into `pending_wakeups` without flipping.
    ///   (`dreamvm-sched/src/lib.rs::apply_dist_events`)
    ///
    /// The per-slot `wakeups` and `signal_wakeups` drains in `run_one` are a
    /// DIFFERENT path: producers there leave status `Waiting` and push directly
    /// onto `ctx.wakeups` or `ctx.signal_wakeups` (BIF-slot-local vecs), and
    /// the scheduler drains them immediately after the slot completes, flipping
    /// `Waiting -> Runnable` at that point. Those vecs do NOT go through
    /// `pending_wakeups`.
    ///
    /// The two paths are complementary:
    /// - `pending_wakeups` / `drain_table_signal_wakeups`: for events that fire
    ///   OUTSIDE a slot (timer expiry, dist events at slot entry, exit cascades
    ///   after a slot completes). The scheduler is the authority on the status
    ///   flip for Category B producers; Category A producers pre-flip because
    ///   they need the flip to be atomic with other state changes (e.g. timer
    ///   fires recording the resume IP on the process before pushing).
    /// - `ctx.wakeups` / `ctx.signal_wakeups`: for events fired INSIDE a slot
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
    /// | `TrapWaiting`| yes     | Skip: must NOT wake (K1 contract; only resume_completed_traps exits this) |
    /// | `Created`    | no      | Skip: spawn-intent drain handles this          |
    /// | `Exited`     | n/a     | Skip: already removed from table               |
    ///
    /// OTP: `erts_proc_notify_new_sig` in `erl_proc_sig_queue.c` is the
    /// unified "signal-enqueued, schedule if parked" gate. DREAM splits it
    /// across this drain (for out-of-slot events) and the per-slot
    /// `signal_wakeups` drain (for in-slot BIF calls).
    pub(super) fn drain_table_signal_wakeups(&mut self) {
        // Take the list by value so the loop body can freely re-borrow
        // `self.kernel.table` / `self.pool`. `drain` (not `into_iter`) so the buffer
        // keeps its capacity; hand it back afterwards so steady-state slots
        // reuse one allocation instead of reallocating pending_wakeups from zero.
        let mut pending = self.kernel.table.take_pending_wakeups();
        for pid in pending.drain(..) {
            if self.pool.get_task(&pid).is_none() {
                self.drain_taskless_process_work(&pid);
                let _ = self.route_fiber_trap_wake(&pid);
                continue;
            }
            let (status, wake_eligible) = self
                .kernel.table
                .get(&pid)
                .map(|p| (Some(p.status.clone()), p.wake_eligible()))
                .unwrap_or((None, false));

            // A fiber remains trap-parked while it waits. Message, DOWN, and
            // timer producers use the ordinary wakeup queue, but waking a
            // fiber means publishing its trap for one readiness check, not
            // putting its synthetic bytecode entry back on the run queue.
            // Some delivery paths pre-flip a wake-eligible process to
            // `Runnable`; restore the fiber's authoritative `TrapWaiting`
            // state before publishing it.
            if self.route_fiber_trap_wake(&pid) {
                continue;
            }
            match status {
                // Wake-eligible: a plain `Waiting` (Category B producer) OR a
                // mailbox-aware trap (`TrapWaiting` + `trap_wants_mailbox`). The
                // guard catches the latter BEFORE the `TrapWaiting` arm below so a
                // mailbox-aware trap wakes on message/DOWN like `Waiting` rather
                // than being confined to the EXIT-only trap arm.
                Some(_) if wake_eligible => {
                    // Status not pre-flipped. Flip here so pool.wake sees
                    // Runnable and can enqueue.
                    if let Some(proc) = self.kernel.table.get_mut(&pid) {
                        proc.status = ProcessStatus::Runnable;
                    }
                    // Fault-injection seam (test-only, compiled OUT in the default
                    // build via the `fault-inject` feature): stall between the
                    // Waiting -> Runnable flip and the pool.wake enqueue, so a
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
                    self.resume_after_timeout(&pid);
                    self.sync_task_priority(&pid);
                    self.pool.wake(pid);
                }
                Some(ProcessStatus::Runnable) => {
                    // Category A producer already flipped status. Just enqueue.
                    // resume_after_timeout is still needed: the ReceiveTimeout
                    // arm of expire_timers sets receive_timed_out before pushing.
                    self.resume_after_timeout(&pid);
                    self.sync_task_priority(&pid);
                    self.pool.wake(pid);
                }
                Some(ProcessStatus::Exiting(_)) => {
                    // Exit cascade: the process is dying and needs the scheduler
                    // to drive its exit_process sweep.
                    self.sync_task_priority(&pid);
                    self.pool.wake(pid);
                }
                Some(ProcessStatus::TrapWaiting) => {
                    // K1 contract: a trap-parked process must NOT wake on an
                    // ordinary message/DOWN -- it resumes only when its trap
                    // future resolves (`resume_completed_traps`). Fatal exits
                    // interrupt immediately. DREAM also interrupts a direct
                    // `exit/2` so a supervised accept loop can shut down
                    // promptly. A trapped LINKED exit stays queued until the I/O
                    // completes, matching OTP ordering. This distinction is
                    // load-bearing for `mod_esi`: its callback exits while the
                    // linked parent is sending the last body chunk; abandoning
                    // that send closes the socket before the final HTTP chunk.
                    let interrupt = self
                        .kernel.table
                        .get(&pid)
                        .map(|p| p.has_pending_trap_interrupt_exit())
                        .unwrap_or(false);
                    if interrupt {
                        self.interrupt_trap_with_exit_signal(&pid);
                    }
                    // No interrupting exit: honour the K1 skip. Ordinary signals
                    // and trapped linked exits are observed after I/O resumes.
                }
                // Running: already in a slot -- signal will be drained at its
                //   next LoopRec boundary; no re-enqueue needed.
                // Created: spawn-intent drain handles this.
                // Exited: already removed from table -- wake is a no-op.
                // None (not in table): process exited; drop the wakeup.
                _ => {}
            }
        }
        // `pending` is now empty but retains its capacity; give it back so the
        // next slot's wakeups reuse the allocation. If the loop body enqueued
        // fresh wakeups into the field, those are kept and this buffer dropped.
        self.kernel.table.restore_wakeups_buffer(pending);
    }

    /// Reclaim transient BEAM apply runners whose owning fiber has exited.
    pub(super) fn drain_fiber_apply_cancels(&mut self) {
        for runner in self.kernel.table.take_pending_fiber_apply_cancels() {
            self.io.apply_result_routes.remove(&runner);
            self.terminate_process_immediately(&runner, ExitReason::Kill);
        }
    }

    /// Un-park a just-parked process iff inbox work remains to be examined.
    ///
    /// Called from the `WaitingForMessage` / `WaitingForTimeout` arms right
    /// after `pool.park`. A message or signal can be enqueued while the receiver
    /// is still `Running`, after its last receive scan but before this park
    /// decision. The delivery path cannot wake a `Running` receiver (it only
    /// re-enqueues `Waiting` ones), so without this check the process can sleep
    /// over work that is already in its inbox.
    ///
    /// For messages this consults the selective-receive save pointer, not just
    /// mailbox length. Older messages which this receive already rejected must
    /// remain parked; only an unscanned message can make the receive runnable.
    /// Pending signals always require another dispatch.
    pub(super) fn unpark_if_pending_inbox(&mut self, pid: &ErlPid) -> bool {
        let has_work = self
            .kernel.table
            .get(pid)
            .map(|p| p.inbox.has_unscanned_message() || p.has_pending_signals())
            .unwrap_or(false);
        if !has_work {
            return false;
        }
        if let Some(proc) = self.kernel.table.get_mut(pid) {
            proc.status = ProcessStatus::Runnable;
        }
        self.sync_task_priority(pid);
        self.pool.reenqueue(pid.clone());
        true
    }

    // -----------------------------------------------------------------------
    // check_wedge_invariant -- debug-only sentinel (task #54)
    // -----------------------------------------------------------------------

    /// Scan for the "Runnable but not in run queue" invariant violation.
    ///
    /// The invariant `Runnable ⊆ in_queue` must hold at every slot boundary:
    /// any process whose `ProcessTable` status is `Runnable` MUST also be
    /// present in `Pool::in_queue`. A violation means some producer flipped
    /// a process's status to `Runnable` without calling `pool.wake`, leaving
    /// it permanently unscheduled -- the wakeup-loss class (see commit
    /// "process,interp,bif: fix wakeup loss on signal delivery to parked process").
    ///
    /// This scan is O(n) in the number of tasks. In debug builds the n is
    /// small (test scenarios) and the cost is negligible relative to a full
    /// scheduler slot. It is compiled out in release builds.
    ///
    /// On detection: logs via `tracing::warn!` (structured, not eprintln) and
    /// auto-recovers by pushing the wedged pid onto `pending_wakeups` so
    /// `drain_table_signal_wakeups` will enqueue it. The process is not lost;
    /// the warning surfaces the bug without wedging the daemon.
    ///
    /// OTP analogue: OTP does not have an analogous sentinel because its
    /// scheduler data structures use atomic operations to maintain the
    /// invariant at the call site. DREAM's single-threaded scheduler can
    /// afford an explicit post-hoc check in debug mode.
    #[cfg(debug_assertions)]
    pub(super) fn check_wedge_invariant(&mut self) {
        let wedged: Vec<erly_symbols::Pid> = self
            .pool
            .task_pids()
            .filter(|pid| {
                let is_runnable = self
                    .kernel.table
                    .get(pid)
                    .map(|p| p.status == ProcessStatus::Runnable)
                    .unwrap_or(false);
                is_runnable && !self.pool.is_in_queue(pid)
            })
            .cloned()
            .collect();

        // Record detections so a regression test can assert the invariant held
        // (0 wedges) on a real wake path without scraping `tracing` output. This
        // is the oracle for the wakeup-loss-wedge fix (backlog §7): the
        // second-wakeup-drain in `run_one` must enqueue an inbound-dist-event
        // wakeup BEFORE this sentinel runs, so a correct slot leaves this count
        // unchanged. Per-scheduler (not process-global) so parallel test
        // binaries do not cross-contaminate. Debug-only, like the sentinel.
        self.wedge_detections = self.wedge_detections.saturating_add(wedged.len() as u64);

        for pid in wedged {
            tracing::warn!(
                target: "dreamvm_sched::wedge",
                pid = ?pid,
                "wedge-sentinel: process is Runnable but not in run queue; \
                 producer flipped status without enqueueing -- auto-recovering",
            );
            // Push to pending_wakeups; drain_table_signal_wakeups will see
            // the Runnable status and call pool.wake atomically.
            self.kernel.table.pending_wakeups.push(pid);
        }
        if !self.kernel.table.pending_wakeups.is_empty() {
            // Re-run the drain now so the recovered processes are on the run
            // queue before pool.dequeue() (which runs immediately after this
            // method returns).
            self.drain_table_signal_wakeups();
        }
    }

    // -----------------------------------------------------------------------
    // drain_dist_inbox / apply_dist_events -- dist inbox drain (task #5 chunk 3)
    // -----------------------------------------------------------------------

    /// Drain the persistent [`DistInbox`] and apply every queued event.
    ///
    /// Called at slot entry from [`Self::run_one`], after
    /// `resume_completed_traps` and before `pool.dequeue`. The drain is
    /// non-blocking: `DistInboxReceiver::drain` acquires the lock for a
    /// single `std::mem::take` and returns an empty `Vec` if nothing is
    /// queued.
    ///
    /// # Chunk 3 wiring note
    ///
    /// Chunk 3 wires the inbox drain at slot entry. The dist coordinator
    /// still calls `apply_events_to_table` directly (via the legacy
    /// `&mut ProcessTable` path) in the same tick; the inbox may be empty
    /// at first if nothing pushes onto the shared sender yet. Chunk 4
    /// removes the `&mut ProcessTable` path and routes all events through
    /// the inbox exclusively.
    ///
    /// # Scheduler never blocks
    ///
    /// The inbox uses `Arc<Mutex<Vec>>` -- the lock is only contested
    /// during the single-call `Vec::push` on the dist side. The scheduler
    /// holds the lock for one `std::mem::take`, so contention is
    /// negligible.
    pub(super) fn drain_dist_inbox(&mut self) {
        // chunk 3 wires the inbox drain at slot entry; scheduler never blocks
        // on the inbox -- drain() is a single lock + std::mem::take.
        let events = self.io.dist_inbox_rx.drain();
        if !events.is_empty() {
            self.apply_dist_events(events);
        }
    }

    // -----------------------------------------------------------------------
    // drain_scheduler_inbox -- cross-scheduler signal drain (multi-sched R2)
    // -----------------------------------------------------------------------

    /// Drain the cross-scheduler signal inbox and apply every queued
    /// [`CrossSchedSignal`] under the scheduler's `&mut ProcessTable`.
    ///
    /// This is the consumer half of the H4 keystone (ADR 0014 /
    /// `docs/design/multi-scheduler-runtime.md`). A sibling scheduler whose
    /// process sends/signals a pid *this* scheduler owns enqueues a
    /// `CrossSchedSignal` onto `SchedulerIo::sched_inbox_tx`
    /// (`ProcessTable::try_route_cross_sched`); this drain applies it here, on
    /// the owning scheduler's thread, where the `&mut` is available.
    ///
    /// Called at slot entry from [`Self::run_one`], ordered alongside
    /// [`Self::drain_dist_inbox`] / [`Self::drain_host_ops`] and before
    /// `pool.dequeue` -- so a signal that unparks a target this slot is on the
    /// run queue before the `Drained` check (the same slot-boundary contract).
    /// Non-blocking: `drain` is a single lock + `std::mem::take`.
    ///
    /// # N=1 byte-identical
    ///
    /// At N=1 the VM installs no cross-scheduler outbox, so no
    /// `CrossSchedSignal` is ever enqueued (every send is self-owned and takes
    /// the local fast path). The inbox is always empty and this drain is a
    /// no-op. It becomes live only at N>1 (R6) or in the R2 routing unit test.
    ///
    /// # The signal -> primitive mapping
    ///
    /// Each variant maps onto the same `ProcessTable` primitive its in-scheduler
    /// `Signal` / `DistEvent` analogue uses (mirroring [`Self::apply_dist_events`]):
    ///
    /// - [`CrossSchedSignal::Send`] -> `send` + `pending_wakeups` (deliver into
    ///   the mailbox, wake a parked target).
    /// - [`CrossSchedSignal::Link`] / [`CrossSchedSignal::Unlink`] ->
    ///   `Signal::Link` / `Signal::Unlink` into the target's queue + wakeup
    ///   (the receiver records the reverse link / acks at its signal drain),
    ///   matching `DistEvent::Link` / `DistEvent::Unlink`.
    /// - [`CrossSchedSignal::Monitor`] / [`CrossSchedSignal::Demonitor`] ->
    ///   `Signal::Monitor` into the target's queue + wakeup / `monitors_in`
    ///   removal, matching `DistEvent::MonitorP` / `DistEvent::DemonitorP`.
    /// - [`CrossSchedSignal::MonitorDown`] -> `Signal::Down` into the watcher's
    ///   queue + wakeup, matching `DistEvent::MonitorPExit`.
    /// - [`CrossSchedSignal::Exit`] -> `Signal::Exit` into the target's queue +
    ///   wakeup, matching `DistEvent::Exit` (the detached reason is materialized
    ///   and converted to `ExitReason` here via `term_to_exit_reason_sched`,
    ///   exactly as the dist Exit path does).
    /// - [`CrossSchedSignal::GroupLeader`] -> `Signal::SetGroupLeader` into the
    ///   target's queue + wakeup, matching `DistEvent::SetGroupLeader`.
    pub(super) fn drain_scheduler_inbox(&mut self) {
        let signals = self.io.sched_inbox_rx.drain();
        for signal in signals {
            self.apply_cross_sched_signal(signal);
        }
    }

    /// Reap parked introspection requests on a task-less process by delivering
    /// the frame-less fallback (observability O4 / runtime_tools + observer
    /// backend sweep).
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
    /// instance). Delivering these here lets the trapped requester (or the O4d
    /// purge orchestrator) resolve instead of hanging.
    ///
    /// Called from `run_one` when a dequeued pid turns out to be a ghost (no
    /// task). Every parked request is served and removed; none is left inert.
    pub(super) fn reap_taskless_introspect(&mut self, pid: &ErlPid) {
        let Some(proc) = self.kernel.table.get_mut(pid) else {
            return;
        };
        if proc.pending_introspect_is_empty() {
            return;
        }
        let parked = proc.drain_pending_introspect();
        for req in parked {
            // K-A 5f: the frame-less fallback is built from constant atoms /
            // empties (heap-independent), so it is safe to route cross-scheduler.
            // Local requester -> the poll-cell; sibling requester -> its home.
            let result = Self::frameless_introspect_reply(&req.items);
            self.kernel.table.route_or_deliver_introspect_reply(
                &req.requester,
                &req.req_ref,
                result,
                &req.reply,
            );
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
    pub(crate) fn drain_taskless_process_work(&mut self, pid: &ErlPid) {
        if let Some(limit) = self.taskless_queue_limit_reached(
            pid,
            dreamvm_process::PendingWorkKind::PendingSignals,
        ) {
            let reason = Term::tuple2(
                Term::atom(erly_symbols::Atom::known("signal_queue_overflow")),
                Term::int(i64::from(limit)),
            );
            self.terminate_process_immediately(pid, ExitReason::Abnormal(reason));
            return;
        }
        self.drain_native_process_signals(pid);
        if let Some(limit) = self.taskless_queue_limit_reached(
            pid,
            dreamvm_process::PendingWorkKind::PendingMessages,
        ) {
            let reason = Term::tuple2(
                Term::atom(erly_symbols::Atom::known("message_queue_overflow")),
                Term::int(i64::from(limit)),
            );
            self.terminate_process_immediately(pid, ExitReason::Abnormal(reason));
            return;
        }
        if self.kernel.table.get(pid).is_some() {
            self.reap_taskless_introspect(pid);
        }
    }

    fn taskless_queue_limit_reached(
        &self,
        pid: &ErlPid,
        kind: dreamvm_process::PendingWorkKind,
    ) -> Option<dreamvm_process::PendingWorkLimit> {
        let limit = self.kernel.table.effective_pending_work_limit(pid, kind)?;
        let process = self.kernel.table.get(pid)?;
        let pending = match kind {
            dreamvm_process::PendingWorkKind::PendingMessages => process.pending_message_len(),
            dreamvm_process::PendingWorkKind::PendingSignals => process.pending_signal_len(),
        };
        (pending as u64 >= limit.get()).then_some(limit)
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
                        // K-A 5f: pre-resolved before parking, so unreachable here;
                        // emit `{Key, []}` defensively rather than panic.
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

    /// Resolve the `KeyListItem::OwnerResolve` LAYER-6 entries of a routed
    /// `KeyList` against THIS scheduler's table, while the target is still parked
    /// (K-A 5f). Layer-7 `Snapshot` entries and already-`Resolved` entries pass
    /// through untouched.
    ///
    /// The cross-scheduler requester carries a sibling-owned target's layer-6 keys
    /// as `OwnerResolve` because its own table lacks that target's `Process`
    /// record. This runs in the `IntrospectRequest` drain arm -- under the owner's
    /// `&mut table`, BEFORE the target is woken -- so the read sees the PARKED
    /// scheduling state (OTP's request-for-other correction,
    /// `erl_bif_info.c:1665-1685`). After this pass the parked `PendingIntrospect`
    /// holds only `Snapshot`/`Resolved` items, exactly what the local list path
    /// produces, so the existing serve points handle it unchanged.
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
                    let resolved = match process_info_single_key(
                        requester,
                        target_pid_term.clone(),
                        key.as_term().clone(),
                        &mut self.kernel.table,
                    ) {
                        Ok(v) => v,
                        Err(_) => {
                            Term::tuple(vec![key.as_term().clone(), Term::nil()])
                        }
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

    /// Resolve a single LAYER-6 `process_info` key (`OwnerLayer6`) against THIS
    /// scheduler's table while the target is parked, returning the BARE single-key
    /// value (no ALWAYS_WRAP -- matching the single-key `process_info/2` shape).
    /// A miss / dead-target maps to `undefined` (OTP's absent-value shape). Used by
    /// the `IntrospectRequest` drain arm to answer a layer-6-only request
    /// IMMEDIATELY (no target wake needed -- the value lives in the Process record).
    fn resolve_owner_layer6_single(
        &mut self,
        requester: &dreamvm_term::Pid,
        target_pid_term: Term,
        key: Term,
    ) -> Term {
        use dreamvm_bif_erlang::process_info_single_key;
        let value = process_info_single_key(requester, target_pid_term, key, &mut self.kernel.table)
            .unwrap_or_else(|_| {
                Term::atom(erly_symbols::Atom::from_utf8(b"undefined").expect("ASCII atom"))
            });
        #[cfg(feature = "unsafe-arena")]
        let value = value.copy_into(&mut dreamvm_term::Arena::off_heap());
        value
    }

    /// Route a fully-built introspection reply back to a (cross-scheduler)
    /// requester from the owner side (K-A 5f), used by the `IntrospectRequest`
    /// drain arm for the answers it computes IMMEDIATELY (a dead target's
    /// `undefined`, a layer-6-only single key) -- the ones with no parked
    /// `PendingIntrospect` / poll-cell.
    ///
    /// The requester routed the request here, so it is sibling-owned: route a
    /// `CrossSchedSignal::IntrospectReply` to its home inbox, filling its
    /// `introspect_reply_waiters` slot at that scheduler's drain. If routing fails
    /// (no outbox -- impossible on this path -- or the requester just exited) the
    /// reply is harmlessly dropped: an exited requester is no longer trapped.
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
        if self.kernel.table.try_route_cross_sched(signal) {
            return;
        }
        // Self-owned requester (a co-homed edge): fill its reply slot locally so
        // the trap resumes without an inbox round-trip.
        if let Some(proc) = self.kernel.table.get_mut(requester.inner())
            && let Some(slot) = proc
                .rare_opt_mut()
                .and_then(|r| r.introspect_reply_waiters.remove(req_ref.inner()))
            && let Ok(mut guard) = slot.lock()
        {
            *guard = Some(dreamvm_term::OffHeapTerm::detach(&result));
            self.kernel.table.pending_wakeups.push(requester.inner().clone());
        }
    }

    /// Serve parked introspection requests from scheduler-owned task state,
    /// for requests a target's own dispatch slot will never reach.
    ///
    /// Two classes of parked request are served here rather than at the
    /// target's slot:
    ///
    /// 1. **`CheckProcessCode` (any status).** A process blocked in a trapping
    ///    BIF cannot run the normal interpreter serve point until that trap
    ///    completes. Purge fan-out still needs its frame scan, because the
    ///    blocked task may hold continuations into an old module. The scheduler
    ///    owns the parked [`Task`] and reads its saved [`ProcessImpl`] at the
    ///    slot boundary. Served for ANY parked target (a plain `Waiting` target
    ///    can serve at its own slot, but the purge orchestrator wakes it; the
    ///    frame scan is status-independent, so answering here is also correct
    ///    and avoids a wakeup round-trip).
    ///
    /// 2. **`process_info` snapshot / list keys for an OFF-SLOT target.** A
    ///    `process_info(Pid, current_function | current_stacktrace | status |
    ///    message_queue_len | ...)` (and the list form) on a target parked in
    ///    `TrapWaiting` / `Hibernated` / `Suspended` would WEDGE the caller: the
    ///    request is parked onto the target and the target woken, but none of
    ///    those statuses ever reaches a dispatch slot (`TrapWaiting` is K1-pinned
    ///    until its trap resolves -- which may be never, e.g. `gen_tcp:accept` at
    ///    `infinity`; `Hibernated` / `Suspended` sit off the run queue), so the
    ///    target never serves and the caller traps forever. The scheduler builds
    ///    the snapshot from the saved task state via
    ///    [`serve_parked_introspect_from_saved_state`] and serves it here.
    ///
    ///    A plain `Waiting` / `Runnable` / `Running` target is LEFT for the
    ///    normal slot path: it reaches its slot and serves its own live state
    ///    (the request was woken at park time). Only off-slot statuses are
    ///    drained here, so the byte-for-byte normal path is unchanged for them.
    ///
    /// [`serve_parked_introspect_from_saved_state`]:
    ///     dreamvm_interp::serve_parked_introspect_from_saved_state
    pub(super) fn serve_parked_check_process_code_requests(&mut self) {
        use dreamvm_resources::cross_sched::IntrospectItems;

        for pid in self.kernel.table.pids_with_pending_introspect() {
            // Read the target's status to decide which non-CPC introspect
            // requests are served off-slot here vs. left for its own slot. Only
            // the off-slot statuses (which never reach a dispatch slot) are
            // served from saved state; `Waiting` / `Runnable` / `Running` keep
            // the normal target-slot path.
            let off_slot = matches!(
                self.kernel.table.get(&pid).map(|p| &p.status),
                Some(
                    ProcessStatus::TrapWaiting
                        | ProcessStatus::Hibernated
                        | ProcessStatus::Suspended
                )
            );

            let parked = {
                let Some(proc) = self.kernel.table.get_mut(&pid) else {
                    continue;
                };
                if proc.pending_introspect_is_empty() {
                    continue;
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
            };

            for req in parked {
                let (result, reductions) = match &req.items {
                    IntrospectItems::CheckProcessCode(module) => {
                        self.check_process_code_from_task(&pid, module)
                    }
                    // Off-slot snapshot / list form: build the reply from the
                    // saved task state without running the target.
                    items => (self.serve_introspect_from_task(&pid, items), 0),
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
                    if let Some(process) = self.kernel.table.get_mut(&pid) {
                        process.reductions = process.reductions.saturating_add(reductions);
                    }
                }
                // K-A 5f: deliver to the requester's local poll-cell (self-owned /
                // N=1) OR route the reply back to a sibling-owned requester's home
                // so its trapped BIF resumes. (The off-slot serve term is built
                // from the SAVED task state, already heap-independent, so it is
                // safe to ship cross-scheduler.)
                self.kernel.table.route_or_deliver_introspect_reply(
                    &req.requester,
                    &req.req_ref,
                    result,
                    &req.reply,
                );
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
    fn serve_introspect_from_task(
        &self,
        pid: &ErlPid,
        items: &dreamvm_resources::cross_sched::IntrospectItems,
    ) -> Term {
        // DREAM parks `erlang:hibernate/3` as `Waiting`, not as a distinct
        // status, so a hibernated target is woken and serves at its OWN slot --
        // it does NOT reach this off-slot drain. The marker lives on the saved
        // interpreter state (`interp.hibernating`); read it here too so the
        // contract holds for any future path that routes a hibernated target
        // through this serve (a `Suspended`-while-hibernated edge, say).
        let hibernated = self
            .pool
            .get_task(pid)
            .map(|t| t.interp.hibernating)
            .unwrap_or(false);
        let (gc_info, live_reductions) = match self.kernel.table.get(pid) {
            Some(p) => {
                let gc = p.gc_info_snapshot();
                // Live reductions: cumulative folded counter + in-flight spend
                // of the current slot (`SLOT_BUDGET - fcalls`, clamped), the
                // OTP-faithful `erts_current_reductions`. The fcalls come from
                // the saved task; a task-less target has no in-flight spend.
                let in_flight = self
                    .pool
                    .get_task(pid)
                    .map(|t| {
                        (<LatencyPolicy as SchedulingPolicy>::SLOT_BUDGET as i64
                            - t.interp.fcalls as i64)
                            .max(0) as u64
                    })
                    .unwrap_or(0);
                (Some(gc), Some(p.reductions.saturating_add(in_flight)))
            }
            None => (None, None),
        };

        match self.pool.get_task(pid) {
            Some(task) => dreamvm_interp::serve_parked_introspect_from_saved_state(
                &task.interp,
                &task.module,
                items,
                gc_info.as_ref(),
                live_reductions,
                hibernated,
            ),
            // No saved task: frame-less fallback (same as the task-less reaper).
            None => Self::frameless_introspect_reply(items),
        }
    }

    fn check_process_code_from_task(&self, pid: &ErlPid, module: &Term) -> (Term, u32) {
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
            let guard = self.env.code_server.lock().expect("code_server lock");
            guard.entry(name_idx.atom()).and_then(|e| e.old.clone())
        };
        let Some(old) = old else {
            return (false_atom(), process_code_lookup_reductions());
        };
        let Some(task) = self.pool.get_task(pid) else {
            return (false_atom(), 0);
        };
        let cur_module = task
            .interp
            .dispatch_module
            .as_ref()
            .or(task.interp.module.as_ref())
            .unwrap_or(&task.module);
        let scan = scan_process_code(&task.interp, cur_module, &old);
        if scan.has_live_frame {
            (true_atom(), scan.reductions)
        } else {
            (false_atom(), scan.reductions)
        }
    }

    /// Apply a single [`CrossSchedSignal`] under `&mut ProcessTable`.
    ///
    /// Split out of [`Self::drain_scheduler_inbox`] so the per-variant mapping
    /// reads as a flat `match`. Every arm is a thin adapter onto an existing
    /// primitive -- the same primitives [`Self::apply_dist_events`] uses for the
    /// analogous cross-*node* event. A signal whose target has already exited is
    /// a silent no-op (OTP drops a signal to a dead process).
    pub(crate) fn apply_cross_sched_signal(&mut self, signal: CrossSchedSignal) {
        // Forward-on-miss (multi-scheduler M1): a deliverable signal that arrives
        // for a pid this table no longer owns -- because the pid migrated to a
        // sibling between the sender routing it and this drain -- is re-routed one
        // hop to the pid's new home rather than dropped. The override directory
        // (published by the victim when it packed the process) makes
        // `home_is_local` report `false` for a just-migrated pid; that is the
        // signal to forward. This is the migration analogue of OTP's proxy-process
        // forward (`erl_process.c:6460`) without a standing proxy object, and it
        // preserves FIFO (the forward enqueues onto the new home's inbox in
        // arrival order). The `Migrate` / `MigrateRequest` arms are NOT
        // forwardable -- they are migration control, not process-targeted
        // delivery -- so they are excluded.
        //
        // At N=1 (or for any un-migrated pid) the override is empty, so
        // `home_is_local` is the pure node check and this guard never forwards --
        // byte-identical.
        if Self::is_forwardable_cross_sched(&signal) {
            let target = signal.target().inner().clone();
            if !self.kernel.table.home_is_local(&target) {
                // The pid is no longer owned here. If a sibling now owns it (the
                // override published a new home -> `try_route_cross_sched` enqueues
                // onto that sibling's inbox and returns `true`), the signal is
                // forwarded one hop. If `try_route_cross_sched` returns `false` the
                // pid is genuinely gone (a remote-node or dead pid, not a migration
                // miss) and the signal is dropped -- OTP's "signal to a dead
                // process" no-op.
                if self.kernel.table.try_route_cross_sched(signal) {
                    self.notify_cross_sched_home(&target);
                }
                return;
            }
            // Migration mailbox-strand (K-A chunk 5d): the target's home IS this
            // scheduler (the override names us, or the pure resolver does), but the
            // records are NOT yet resident -- a `Migrate` handoff is in flight TO
            // us and lost the inbox race to this deliverable signal. The victim
            // publishes the override (`pid -> us`) BEFORE routing the `Migrate`, so
            // a replier could resolve us and enqueue its reply ahead of the records'
            // arrival. Applying it now would `send` against an absent pid and DROP
            // it (the caller then waits out the gen_server:call timeout). Instead,
            // BUFFER it: `install_migration` flushes the buffer (in arrival order)
            // the instant the records seat, so the reply lands in the freshly
            // installed mailbox. The discriminator is precise: a buffered signal is
            // one whose target the override homes HERE but is absent -- which only
            // happens during an inbound migration (the override is scrubbed at exit,
            // so a genuinely-dead pid has no override -> it takes the pure resolver
            // and, if that names us, falls through below to the OTP dead-pid no-op).
            if self.is_inbound_migration_target(&target) {
                self.pending_migration_arrivals
                    .entry(target)
                    .or_default()
                    .push(signal);
                return;
            }
        }
        self.apply_local_cross_sched_signal(signal);
    }

    /// Whether a cross-scheduler signal targets a *process* (and so can be
    /// forwarded one hop if that process just migrated) vs. a signal that acts on
    /// THIS scheduler regardless of any pid's residency -- migration control
    /// (`Migrate` / `MigrateRequest`) and `AccessTimer` (routed by the arming
    /// scheduler's home to consult ITS wheel, so its `requester` pid must NOT be
    /// forwarded), which are never forwarded.
    fn is_forwardable_cross_sched(signal: &CrossSchedSignal) -> bool {
        !matches!(
            signal,
            CrossSchedSignal::Migrate(_)
                | CrossSchedSignal::MigrateRequest { .. }
                | CrossSchedSignal::AccessTimer { .. }
        )
    }

    /// Whether `target` is a process mid-migration TO this scheduler whose
    /// `Migrate` handoff has not yet installed the records (multi-scheduler K-A
    /// chunk 5d -- the migration mailbox-strand discriminator).
    ///
    /// True iff the migration override homes `target` on THIS scheduler yet the
    /// records are not (yet) resident in this table. The override is published by
    /// the victim ONLY when it actually routes a `Migrate` handoff toward us, and
    /// scrubbed at process exit -- so an override entry naming this home for an
    /// absent pid is exactly "a `Migrate` for this pid is in flight to us." A
    /// genuinely-dead pid has no override entry (exit scrubbed it), so it is NOT an
    /// inbound-migration target and the deliverable signal for it takes OTP's
    /// dead-process no-op instead of being buffered. The caller has already
    /// confirmed `home_is_local(target)` is true (the home check that gates the
    /// buffer), so this only adds the residency + override-direction refinement.
    fn is_inbound_migration_target(&self, target: &ErlPid) -> bool {
        // Residency-first: a resident target is delivered locally (never buffered).
        if self.kernel.table.owns(target) {
            return false;
        }
        // Absent + the override homes it here -> an inbound `Migrate` is pending.
        self.env.migration_override.get(target) == self.kernel.table.cross_sched_home()
            && self.kernel.table.cross_sched_home().is_some()
    }

    /// Wake the scheduler that now owns `target` after a forward-on-miss re-route,
    /// so a parked new-home sibling drains the forwarded signal. The notify is the
    /// scheduler-layer concern (the L5 transport stays sans-IO); the outbox holds
    /// no `Notify`, so the daemon's routing closure owns the per-sibling notifies.
    /// At N=1 there is no sibling and this is never reached.
    fn notify_cross_sched_home(&self, _target: &ErlPid) {
        // The per-sibling `Notify`s live in `SchedulerSet`/the daemon routing
        // closure, not on the table; a forwarded signal is on the new home's inbox
        // and will be drained at that sibling's next slot boundary regardless. An
        // explicit wake is a latency optimisation (the same posture R2 takes for
        // the routed-send notify), wired with the steal trigger (M2) where the
        // daemon's routing context is in scope.
    }

    /// Apply a cross-scheduler signal whose target is owned by *this* table
    /// (multi-scheduler R2 + M1). The forward-on-miss guard in
    /// [`Self::apply_cross_sched_signal`] has already re-routed any signal for a
    /// just-migrated pid, so every arm here either delivers locally or no-ops on a
    /// genuinely dead pid.
    fn apply_local_cross_sched_signal(&mut self, signal: CrossSchedSignal) {
        match signal {
            CrossSchedSignal::Send {
                target,
                msg,
                token,
                priority,
            } => {
                let key = target.into_inner();
                // Route through `send_msg_token_prio` (NOT the bare `send`): it runs
                // the `{io_reply, Ref, _}` intercept that fills a pending
                // `io_reply_waiters` trap slot and short-circuits the mailbox push.
                // The bare `send` skips that intercept, so a cross-scheduler
                // io_reply (a producer stolen onto a sibling, its `user` /
                // `standard_error` io-server replying from the primary) would land
                // in the mailbox and NEVER resolve the producer's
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
                if self.kernel.table.send_msg_token_prio(
                    &key,
                    &msg,
                    MsgToken::from_staged(token),
                    priority,
                ) {
                    self.kernel.table.pending_wakeups.push(key);
                }
            }

            CrossSchedSignal::Link { target, from } => {
                let key = target.into_inner();
                if let Some(proc) = self.kernel.table.get_mut(&key) {
                    proc.push_signal(Signal::Link { from });
                    self.kernel.table.pending_wakeups.push(key);
                }
            }

            CrossSchedSignal::Unlink { target, from, id } => {
                let key = target.into_inner();
                if let Some(proc) = self.kernel.table.get_mut(&key) {
                    // Carry the initiator's real unlink-id (NOT 0): the target
                    // echoes it in its `UnlinkAck`, and the initiator matches it
                    // against its `links_unlinking[from]` entry to clear its own
                    // link half. A zeroed id never matches the initiator's real
                    // id, so the cross-scheduler unlink would never complete.
                    proc.push_signal(Signal::Unlink { from, id });
                    self.kernel.table.pending_wakeups.push(key);
                }
            }

            // The async-unlink-id ack routed back to the initiator's home
            // scheduler (multi-scheduler K-A 5b). The initiator clears its own
            // link half iff the id matches its in-flight `links_unlinking` entry
            // (a stale id is discarded). Mirrors the interp `Signal::UnlinkAck`
            // drain, but delivered across schedulers as a signal so the wakeup
            // fires.
            CrossSchedSignal::UnlinkAck { target, from, id } => {
                let key = target.into_inner();
                if let Some(proc) = self.kernel.table.get_mut(&key) {
                    proc.push_signal(Signal::UnlinkAck { from, id });
                    self.kernel.table.pending_wakeups.push(key);
                }
            }

            CrossSchedSignal::Monitor { target, from, mref } => {
                let key = target.inner().clone();
                if let Some(proc) = self.kernel.table.get_mut(&key) {
                    proc.push_signal(Signal::Monitor {
                        ref_id: mref.into_inner(),
                        by: from,
                    });
                    self.kernel.table.pending_wakeups.push(key);
                } else {
                    // The monitored pid is DEAD: it is absent from its own home
                    // scheduler's table. OTP delivers an immediate `noproc` DOWN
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
                    // The watcher's `monitors_out[mref]` (and any OTP 24+
                    // `{tag, T}` custom DOWN tag) was recorded on the WATCHER's
                    // home table by `monitor_setup`, so route the DOWN there: the
                    // watcher's interp signal-drain materialises the `{'DOWN',
                    // Ref, process, Pid, noproc}` message (consuming the tag from
                    // its own table, gating on the still-live monitor). Mirrors
                    // the live-exit `MonitorDown` cross-scheduler path. `noproc`
                    // is an immediate atom (no process-local heap), so it crosses
                    // the inbox without detaching.
                    let noproc = Term::atom_indexed(
                        self.kernel.table
                            .atom_table()
                            .intern("noproc")
                            .expect("atom table cap exceeded"),
                    );
                    let routed = self
                        .kernel.table
                        .try_route_cross_sched(CrossSchedSignal::MonitorDown {
                            target: from.clone(),
                            mref: mref.clone(),
                            watched: target.clone(),
                            reason: dreamvm_term::OffHeapTerm::detach(&noproc),
                        });
                    if !routed {
                        // The watcher is owned by THIS scheduler: deliver the
                        // `Signal::Down` directly (the local fallback the routed
                        // `MonitorDown` arm resolves to).
                        let wkey = from.into_inner();
                        if let Some(proc) = self.kernel.table.get_mut(&wkey) {
                            proc.push_signal(Signal::Down {
                                ref_id: mref.into_inner(),
                                object: MonitorObject::Pid(target),
                                reason: noproc,
                            });
                            self.kernel.table.pending_wakeups.push(wkey);
                        }
                    }
                }
            }

            CrossSchedSignal::Demonitor { target, mref } => {
                let key = target.into_inner();
                if let Some(proc) = self.kernel.table.get_mut(&key) {
                    proc.push_signal(Signal::Demonitor {
                        ref_id: mref.into_inner(),
                    });
                    self.kernel.table.pending_wakeups.push(key);
                }
            }

            CrossSchedSignal::MonitorDown {
                target,
                mref,
                watched,
                reason,
            } => {
                let key = target.into_inner();
                if let Some(proc) = self.kernel.table.get_mut(&key) {
                    proc.push_signal(Signal::Down {
                        ref_id: mref.into_inner(),
                        object: MonitorObject::Pid(watched),
                        reason: reason.into_term(),
                    });
                    self.kernel.table.pending_wakeups.push(key);
                }
            }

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
                let key = target.into_inner();
                if let Some(proc) = self.kernel.table.get_mut(&key) {
                    proc.push_signal(Signal::Exit {
                        from,
                        reason: exit_reason,
                        link_exit,
                        normal_kills: false,
                        trace_token: None,
                        // Rides the cross-scheduler envelope: `true` only for a
                        // `[priority]` exit through an active priority alias whose
                        // owner is homed on a sibling scheduler.
                        priority,
                    });
                    self.kernel.table.pending_wakeups.push(key);
                }
            }

            CrossSchedSignal::GroupLeader {
                target,
                group_leader,
            } => {
                let key = target.into_inner();
                if let Some(proc) = self.kernel.table.get_mut(&key) {
                    proc.push_signal(Signal::SetGroupLeader {
                        new_leader: group_leader,
                    });
                    self.kernel.table.pending_wakeups.push(key);
                }
            }

            CrossSchedSignal::SystemTask {
                target,
                requester,
                request_id,
                task,
            } => {
                let key = target.inner().clone();
                let kind = match task {
                    dreamvm_resources::CrossSchedSystemTask::GarbageCollect { major } => {
                        SystemTaskKind::GarbageCollect {
                            mode: if major {
                                dreamvm_process::GcRequest::Major
                            } else {
                                dreamvm_process::GcRequest::Minor
                            },
                        }
                    }
                    dreamvm_resources::CrossSchedSystemTask::CheckProcessCode { module } => {
                        SystemTaskKind::CheckProcessCode { module }
                    }
                };
                if let Some(proc) = self.kernel.table.get_mut(&key) {
                    proc.push_signal(Signal::SystemTask {
                        request_id: request_id.into_term(),
                        requester,
                        kind,
                    });
                    self.kernel.table.pending_wakeups.push(key);
                } else {
                    let tag = match kind {
                        SystemTaskKind::GarbageCollect { .. } => "garbage_collect",
                        SystemTaskKind::CheckProcessCode { .. } => "check_process_code",
                    };
                    let reply = Term::tuple(vec![
                        Term::atom(
                            erly_symbols::Atom::from_utf8(tag.as_bytes()).expect("static atom"),
                        ),
                        request_id.into_term(),
                        Term::atom(
                            erly_symbols::Atom::from_utf8(b"false").expect("static atom"),
                        ),
                    ]);
                    let _ = self.kernel.table.deliver_send(
                        &key,
                        &Term::pid(requester),
                        &reply,
                        true,
                    );
                }
            }

            // The wakeup half of ADR-0022 decoupled delivery. Entries were staged
            // DIRECTLY into `target`'s migration-stable producer by the sender;
            // this hint says "ingest and schedule it." `ingest` folds the staged
            // messages/signals into the inbox in arrival order and runs the
            // io_reply intercept; then `target` is marked runnable. Idempotent and
            // order-free: a redundant or stale `Wake` just re-ingests an (empty)
            // producer, so it can never reorder the delivered stream. The
            // forward-on-miss guard above already re-routed a `Wake` whose target
            // migrated away, so here the target is resident (or a genuinely dead
            // pid, for which `ingest` is a no-op and the wakeup harmlessly finds
            // no process).
            CrossSchedSignal::Wake { target } => {
                let key = target.into_inner();
                // Fault-injection seam (test-only, compiled OUT in the default build
                // via the `fault-inject` feature): stall between draining the wake
                // hint and folding the producer, so a stage / migration can land in
                // the gap.
                #[cfg(feature = "fault-inject")]
                dreamvm_resources::fault_inject::point(
                    dreamvm_resources::fault_inject::Point::BeforeWakeIngest,
                );
                self.kernel.table.ingest(&key);
                // Default build: the wakeup enqueue is unconditional (hook-free hot
                // path). Under `fault-inject` the negative-control swallow can drop it
                // (keeping the ingest) to re-create the lost-wakeup orphan and prove
                // the real-thread rig's teeth.
                #[cfg(not(feature = "fault-inject"))]
                self.kernel.table.pending_wakeups.push(key);
                #[cfg(feature = "fault-inject")]
                if !dreamvm_resources::fault_inject::swallow_migration_wakes() {
                    self.kernel.table.pending_wakeups.push(key);
                }
            }

            // Observability O4a (ADR 0016): a cross-process introspection
            // request. The drain does NOT answer it -- the snapshot values
            // (call_stack / pdict / ip) live in the layer-7 `ProcessImpl`,
            // materialised only when the interpreter runs the target's slot.
            // Park it onto the target `Process`'s `pending_introspect` field and
            // wake the target; the interpreter drains it at its next slot,
            // snapshots its own state, and delivers the reply through the
            // request's reply cell. This is a *two-phase deferred signal*, the
            // one variant that parks-not-applies (mirroring how OTP queues the
            // process-info request signal for the target to self-serve).
            //
            // # N=1 note
            //
            // At N=1 this arm is dormant: the interpreter elides the inbox hop
            // and parks the request onto the local target directly (the routing
            // function returns FIRST for every pid). This arm becomes live at
            // N>1 (R6), where it carries the request across schedulers. The
            // reply at N>1 routes back via a mailbox `{req_ref, Result}` message
            // (the R6 pickup); the per-request `IntrospectReply` cell is created
            // fresh here so the serve point has a uniform delivery target. The
            // requester-side trap that consumes a cross-scheduler reply is wired
            // with the R6 outbox install.
            CrossSchedSignal::IntrospectRequest {
                target,
                requester,
                req_ref,
                items,
            } => {
                use dreamvm_resources::cross_sched::IntrospectItems;
                let target_pid_term = Term::pid(target.clone());
                let key = target.into_inner();

                // A dead/absent target: route the protocol's dead-target answer
                // straight back (no live record to read, no slot to park). An
                // `Exiting` record remains present while cleanup unwinds but
                // cannot serve new work, so presence alone is not an acceptance
                // check.
                if !self.kernel.table.is_alive(&key) {
                    let result = if matches!(&items, IntrospectItems::CheckProcessCode(_)) {
                        Term::atom(
                            erly_symbols::Atom::from_utf8(b"false").expect("ASCII atom"),
                        )
                    } else {
                        Term::atom(
                            erly_symbols::Atom::from_utf8(b"undefined").expect("ASCII atom"),
                        )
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
                    // against THIS table NOW (target still parked -> correct
                    // scheduling state), leaving the layer-7 `Snapshot` entries for
                    // the target's own serve slot. Then park as the local list path
                    // does.
                    IntrospectItems::KeyList(list_items) => {
                        let resolved = self.resolve_owner_layer6_keylist(
                            &requester,
                            &target_pid_term,
                            list_items,
                        );
                        if self.kernel.table.push_pending_introspect(
                            &key,
                            dreamvm_process::PendingIntrospect {
                                requester: requester.clone(),
                                req_ref: req_ref.clone(),
                                items: IntrospectItems::KeyList(resolved),
                                reply: dreamvm_resources::cross_sched::IntrospectReply::new(),
                            },
                        ) {
                            self.kernel.table.pending_wakeups.push(key);
                        } else {
                            let undefined = Term::atom(
                                erly_symbols::Atom::from_utf8(b"undefined")
                                    .expect("ASCII atom"),
                            );
                            self.route_introspect_reply_back(&requester, &req_ref, undefined);
                        }
                    }
                    // Pure layer-7 snapshot key (single form): park for the target's
                    // serve slot, exactly as the local fast path does.
                    items => {
                        let dead_result = if matches!(
                            &items,
                            IntrospectItems::CheckProcessCode(_)
                        ) {
                            Term::atom(
                                erly_symbols::Atom::from_utf8(b"false").expect("ASCII atom"),
                            )
                        } else {
                            Term::atom(
                                erly_symbols::Atom::from_utf8(b"undefined")
                                    .expect("ASCII atom"),
                            )
                        };
                        if self.kernel.table.push_pending_introspect(
                            &key,
                            dreamvm_process::PendingIntrospect {
                                requester: requester.clone(),
                                req_ref: req_ref.clone(),
                                items,
                                reply: dreamvm_resources::cross_sched::IntrospectReply::new(),
                            },
                        ) {
                            self.kernel.table.pending_wakeups.push(key);
                        } else {
                            self.route_introspect_reply_back(
                                &requester,
                                &req_ref,
                                dead_result,
                            );
                        }
                    }
                }
            }

            // K-A 5f: the cross-scheduler introspection REPLY leg. The target's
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
                let key = target.into_inner();
                if let Some(proc) = self.kernel.table.get_mut(&key)
                    && let Some(slot) = proc
                        .rare_opt_mut()
                        .and_then(|r| r.introspect_reply_waiters.remove(req_ref.inner()))
                    && let Ok(mut guard) = slot.lock()
                {
                    *guard = Some(result);
                    // Wake the requester so `resume_completed_traps` polls its
                    // now-resolvable trap promptly (the requester is `TrapWaiting`).
                    self.kernel.table.pending_wakeups.push(key);
                }
            }

            // Observability O4d (ADR 0016): a cross-process `check_process_code`
            // live-frame request (`soft_purge` / `purge`). Same park-not-apply
            // shape as `IntrospectRequest` -- the per-process op is a frame scan
            // that needs the layer-7 `ProcessImpl`, served at the target's next
            // slot. The carried `module` becomes a `CheckProcessCode` introspect
            // item; the boolean verdict rides the same reply cell.
            //
            // Dormant at N=1 (the purge orchestrator parks onto the local target
            // directly); live at N>1 (R6) under the purge quiesce barrier.
            CrossSchedSignal::CheckProcessCode {
                target,
                requester,
                req_ref,
                module,
            } => {
                let key = target.into_inner();
                if self.kernel.table.push_pending_introspect(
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
                ) {
                    self.kernel.table.pending_wakeups.push(key);
                } else {
                    // The request raced target exit before admission. A dead
                    // process cannot retain an executable old-code frame.
                    let result = Term::atom(
                        erly_symbols::Atom::from_utf8(b"false").expect("ASCII atom"),
                    );
                    self.route_introspect_reply_back(&requester, &req_ref, result);
                }
            }

            // Cross-scheduler `suspend_process` (K-A 5f): a suspender on another
            // scheduler routed a suspend of `target`, which we own. The
            // per-suspender suspend count lives on our `Process` record, so we
            // apply it here under our `&mut` -- exactly the mutation the local
            // suspend BIF does against its own table -- and ack the boolean result
            // to the trapped requester via the shared `IntrospectReply` reply leg.
            //
            // `unless_suspending` is resolved HERE (the count it consults is our
            // state): ack `false` without incrementing when the requester already
            // suspends the target. A dead / raced-away target acks `badarg` (the
            // sync default's noproc; an async caller has already returned `true`
            // on its own scheduler, and its missing reply slot drops the ack
            // harmlessly).
            CrossSchedSignal::SuspendProcess {
                target,
                requester,
                req_ref,
                unless_suspending,
            } => {
                let atom =
                    |s: &[u8]| Term::atom(erly_symbols::Atom::from_utf8(s).expect("ASCII atom"));
                let key = target.into_inner();
                let result = if !self.kernel.table.is_alive(&key) {
                    atom(b"badarg")
                } else if unless_suspending
                    && self
                        .kernel.table
                        .get(&key)
                        .map(|p| p.is_suspended_by(requester.inner()))
                        .unwrap_or(false)
                {
                    atom(b"false")
                } else {
                    // Increment the requester's nested count on the target; the
                    // table flips it to `Suspended` on the 0 -> 1 total edge. The
                    // origin half (`requester.suspending`) is a no-op here -- the
                    // requester is not resident on this scheduler -- which is
                    // correct: its home tracks the origin side.
                    self.kernel.table.suspend_target(requester.inner(), &key);
                    atom(b"true")
                };
                self.route_introspect_reply_back(&requester, &req_ref, result);
            }

            // Cross-scheduler `resume_process` (K-A 5f): the mirror of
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
                let atom =
                    |s: &[u8]| Term::atom(erly_symbols::Atom::from_utf8(s).expect("ASCII atom"));
                let key = target.into_inner();
                let result = match self.kernel.table.resume_target(requester.inner(), &key) {
                    Some(_) => atom(b"true"),
                    None => atom(b"badarg"),
                };
                self.route_introspect_reply_back(&requester, &req_ref, result);
            }

            // Cross-scheduler on-exit suspend release (#138): a suspender that
            // held a suspend on `target` (which we own) has EXITED on another
            // scheduler; its exit path routed this fire-and-forget release. Drop
            // the dead suspender's whole nested count on `target` under our `&mut`
            // -- the SAME `release_suspend_of` the local exit path uses -- resuming
            // `target` if its total thereby reaches zero. No ack (the suspender is
            // gone); idempotent (a target that no longer carries the suspender is a
            // no-op). This is OTP's suspend-monitor DOWN auto-resume for a target
            // on a sibling scheduler.
            CrossSchedSignal::ReleaseSuspend { target, suspender } => {
                self.kernel.table
                    .release_suspend_of(suspender.inner(), target.inner());
            }

            // Cross-scheduler `cancel_timer` / `read_timer` (#126): the caller's
            // process migrated away from the scheduler that armed the timer, so it
            // routed the access to us (the arming home, resolved from the ref's
            // third id word). Consult OUR wheel under our `&mut` -- the SAME
            // `TimerWheel::cancel` / `read` the local BIF path uses -- and reply.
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
                let key = timer_ref.inner();
                // `cancel` removes the entry; `read` peeks it. `None` = already
                // fired / cancelled / never here (OTP `time_left < 0 -> false`).
                let remaining = if cancel {
                    self.kernel.table.timers_mut().cancel(key, now)
                } else {
                    self.kernel.table.timers_mut().read(key, now)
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
                        self.kernel.table.deliver_routed(requester.inner(), msg);
                    }
                } else {
                    // Sync: reply through the shared introspect-reply leg so the
                    // trapped caller resumes. `!info -> ok`, else the remaining ms /
                    // `false` (OTP `access_sched_local_btm` with `return_res`).
                    let result = if info { remaining_term } else { atom(b"ok") };
                    self.route_introspect_reply_back(&requester, &req_ref, result);
                }
            }

            // Multi-scheduler M1: a migration REQUEST. The thief asked this
            // (victim) scheduler to hand off `pid`. We are at a slot boundary
            // under our own `&mut`, so this is the lawful point to remove the
            // records. Grant iff the process is still local, eligible
            // (`is_migratable` + not port-pinned), and has a live task; otherwise
            // silently decline (the thief re-probes -- M2). On grant we pack BOTH
            // records, publish the override (`pid -> thief_home`) BEFORE releasing
            // the `&mut` so a racing send forwards correctly, and route the
            // `Migrate` handoff onto the thief's inbox.
            CrossSchedSignal::MigrateRequest {
                pid,
                requester_home,
            } => {
                self.grant_migration(pid, requester_home);
            }

            // Multi-scheduler M1: a migration HANDOFF. This (thief) scheduler
            // receives the packed records and installs them under its own `&mut`.
            // The opaque payload is downcast back to the concrete
            // `MigratableProcess`; the `Process` goes into our table, the `Task`
            // into our pool (enqueued iff it was runnable). The override already
            // names us as the new home (the victim published it when packing), so
            // subsequent sends route here directly.
            CrossSchedSignal::Migrate(payload) => {
                self.install_migration(payload);
            }
        }
    }

    /// Steal-on-idle trigger (multi-scheduler M2): probe siblings for backlog and
    /// issue `MigrateRequest`s for the selected candidates.
    ///
    /// Called from the `None`-from-dequeue arm of [`Self::run_one`], before the
    /// scheduler parks. Probes siblings round-robin (the bounded probe budget +
    /// randomised start live in [`StealState::probe_for_victim`]); on a hit, routes
    /// one `MigrateRequest` per candidate to the victim's inbox (the victim grants
    /// each under its `&mut` next slot via [`Self::grant_migration`], applying the
    /// eligibility + cooldown + port-pin guards, and routes the `Migrate` handoff
    /// back to us). Pokes the victim's inbox notify so a parked victim wakes and
    /// services the requests promptly.
    ///
    /// The records are NOT acquired this slot: the handoff is a slot-boundary
    /// exchange (request now, grant next slot, install the slot after). For an idle
    /// scheduler about to park, that two-slot latency is negligible and far cheaper
    /// than a synchronous cross-thread lock dance. At N=1 `self.steal` is `None`,
    /// so this is a no-op and the suite stays byte-identical.
    ///
    /// [`StealState::probe_for_victim`]: crate::migration::StealState::probe_for_victim
    pub(crate) fn try_steal_on_idle(&mut self) {
        // Steal can be paused (e.g. a deterministic settle-to-fixpoint that must
        // not introduce new migration churn, or the daemon's shim->serve handoff).
        // When paused the idle arm just parks. Shared `Arc<AtomicBool>`, so a flip
        // from another thread is observed here.
        if !self
            .steal_enabled
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return;
        }
        // N=1 (or un-wired): no steal state, no sibling -- inert.
        let Some(steal) = self.steal.as_mut() else {
            return;
        };
        // This scheduler's own home (for the requester_home on each request).
        let Some(my_home) = self.kernel.table.cross_sched_home() else {
            return;
        };
        let Some((victim_home, candidates)) = steal.probe_for_victim() else {
            return; // no sibling has stealable backlog -- park.
        };
        // Issue one MigrateRequest per candidate onto the victim's inbox. The
        // victim grants the eligible ones next slot (each under its &mut) and
        // routes the Migrate handoff back to us. `route_migration_to` addresses the
        // victim's inbox by home index directly (the request targets the victim,
        // the pid's current owner).
        for pid in candidates {
            let request = CrossSchedSignal::MigrateRequest {
                pid: DreamPid::new(pid),
                requester_home: my_home,
            };
            self.kernel.table.route_migration_to(victim_home, request);
        }
        // Poke the victim so it wakes and services the requests within one loop
        // trip rather than the full park interval (the M2 wakeup poke).
        if let Some(steal) = &self.steal {
            steal.notify_home(victim_home);
        }
    }

    /// Periodic push-rebalance trigger (multi-scheduler M5): an over-full
    /// scheduler proactively pushes its tail toward the shortest sibling.
    ///
    /// This is the PUSH complement to [`Self::try_steal_on_idle`]'s pull. Steal
    /// fires only from the idle arm, so a scheduler whose siblings NEVER idle
    /// (a fast consumer always fed by a co-located producer) never has its backlog
    /// pulled away (the M4 `fairness_producer_consumer` starvation trigger). This
    /// trigger, fired on the [`REBALANCE_INTERVAL_SLOTS`] cadence from `run_one`'s
    /// epilogue, drains that backlog: when this scheduler's run queue is over-full
    /// relative to its shortest sibling (by more than [`PUSH_IMBALANCE_WATERMARK`]),
    /// it sheds a bounded batch of its lower-priority tail toward that sibling.
    ///
    /// Unlike steal -- where the thief asks the victim to pack via a
    /// `MigrateRequest` round-trip (only the victim can lawfully remove the records
    /// from ITS `&mut` tables) -- the push initiator is the over-full scheduler
    /// itself, which OWNS the records. So it packs DIRECTLY under its own `&mut` and
    /// routes one `Migrate` handoff per candidate via
    /// [`Self::pack_and_route_migration`]. The same
    /// record-move as steal, one fewer hop.
    ///
    /// The steal-cooldown recency pin (shared with M2) is honoured here so a
    /// just-arrived process is not immediately pushed back out -- the
    /// `pack_and_route_migration` callee does not check it (the pull path checks it
    /// in `grant_migration` before calling through), so this trigger checks it per
    /// candidate before packing and re-enqueues a cooled-down one. At N=1
    /// `self.steal` is `None`, so this is a no-op and the suite stays byte-identical.
    ///
    /// [`REBALANCE_INTERVAL_SLOTS`]: crate::migration::REBALANCE_INTERVAL_SLOTS
    /// [`PUSH_IMBALANCE_WATERMARK`]: crate::migration::PUSH_IMBALANCE_WATERMARK
    pub(crate) fn try_push_rebalance(&mut self) {
        // Same pause gate as steal: a deterministic settle-to-fixpoint must not
        // introduce fresh migration churn.
        if !self
            .steal_enabled
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return;
        }
        // N=1 (or un-wired): no steal state, no sibling -- inert.
        if self.steal.is_none() {
            return;
        }
        let Some(_my_home) = self.kernel.table.cross_sched_home() else {
            return;
        };
        let push = self
            .steal
            .as_mut()
            .and_then(|steal| steal.probe_for_push_target());
        let Some((target_home, candidates)) = push else {
            return; // not over-full, or no shorter sibling -- nothing to push.
        };
        for pid in candidates {
            let key = pid.clone();
            // Scheduler-local ownership pin: the pull/grant path enforces the
            // same predicate, but push packs directly and must check it here.
            // Re-enqueue the popped token (same repair as the cooldown skip).
            if self.holds_scheduler_local_state(&key) {
                self.requeue_declined_steal(&key);
                continue;
            }
            // Steal-cooldown guard (shared with M2 anti-thrash 2): do not push a
            // process that arrived here within STEAL_COOLDOWN_SLOTS -- it is
            // pinned-by-recency so the push cannot ping-pong it straight back out.
            // The push probe's `Stealer::steal` already popped its run-queue token,
            // so a skipped candidate must be re-enqueued to restore it (the same
            // token-repair the pull-decline path uses).
            if let Some(t) = self.pool.get_task(&key)
                && let Some(migrated_at) = t.migrated_at_slot
                && self.slot_clock.saturating_sub(migrated_at)
                    < crate::migration::STEAL_COOLDOWN_SLOTS
            {
                self.requeue_declined_steal(&key);
                continue;
            }
            // Pack and route the handoff to the target sibling. Publishing the
            // override makes subsequent sends resolve the new owner.
            self.pack_and_route_migration(DreamPid::new(key), target_home);
        }
        // Poke the target so a parked sibling wakes and drains the handoffs within
        // one loop trip (the same wakeup poke the steal/grant paths use).
        if let Some(steal) = &self.steal {
            steal.notify_home(target_home);
        }
    }

    /// Evacuate this scheduler's movable resident processes onto online
    /// schedulers when it has gone OFFLINE (`schedulers_online` reduced below
    /// this scheduler's id) -- the substrate half of
    /// `system_flag(schedulers_online, M)`.
    ///
    /// OTP's `erts_set_schedulers_online` suspends a surplus scheduler and
    /// *evacuates* its run queue onto an online run queue so no process is
    /// stranded on the inactive scheduler (`erl_process.c`, `evacuate_run_queue`
    /// then `check_balance`). DREAM's run-queue entry is only a pid -- the
    /// `Process` and `Task` records live in this scheduler's tables. Waiting
    /// processes therefore remain ingress authorities even though they have no
    /// run-queue entry: delivery wakes and pid-scoped queries continue to route
    /// to their table. A coherent evacuation must move every eligible resident's
    /// records, which is exactly the
    /// [`pack_and_route_migration`](Self::pack_and_route_migration) handoff the
    /// steal / push paths already use. This reuses it: every movable resident
    /// with an execution task is packed and routed to an online scheduler,
    /// round-robin across the online homes `0..online`, publishing the migration
    /// override so subsequent delivery and queries find the moved process. A
    /// process that cannot migrate (system process, port owner, fiber, or
    /// mid-trap/introspection process -- OTP's `ERTS_RUNQ_BOUND_FLAG` analogue)
    /// stays this scheduler's responsibility; the caller keeps servicing any
    /// runnable pinned residue (see [`run_one_gated`](Scheduler::run_one_gated))
    /// rather than parking on top of it, so it is never stranded.
    ///
    /// `online` is the current online count (`>= 1`, always at least the
    /// primary). Inert at `N == 1` / un-wired (no cross-scheduler outbox: a
    /// process cannot be routed anywhere), where a scheduler is never offline.
    /// Unlike the steal / push paths this is NOT gated on `steal_enabled`: an
    /// offline scheduler must shed its work regardless of whether opportunistic
    /// stealing is enabled for the run (serving disables steal but still honours
    /// `schedulers_online`).
    pub(crate) fn evacuate_offline_to_online(&mut self, online: usize) {
        debug_assert!(online >= 1, "at least the primary is always online");
        // Un-wired (N=1): no sibling to route to. A scheduler is never offline
        // here, so this is defensive -- nothing to evacuate.
        if self.kernel.table.cross_sched_home().is_none() {
            return;
        }
        // Snapshot every movable resident BEFORE mutating (packing removes
        // records). Task-less native/system placeholders cannot execute BEAM on
        // another scheduler and are deliberately retained. Filtering here also
        // avoids removing and reinstalling a declined task-less record on every
        // offline control turn.
        let residents: Vec<_> = self
            .kernel
            .table
            .iter_pids()
            .filter(|pid| self.pool.get_task(pid).is_some())
            .filter(|pid| {
                self.kernel
                    .table
                    .get(pid)
                    .is_some_and(dreamvm_process::Process::is_migratable)
            })
            .filter(|pid| !self.holds_scheduler_local_state(pid))
            .collect();
        // Round-robin the online homes `0..online`. This scheduler's own home is
        // `id - 1 >= online` (it is offline), so a round-robin over `0..online`
        // never targets self.
        for (i, pid) in residents.into_iter().enumerate() {
            let dest_home = i % online;
            // The pid moves off its previous home, so sends must follow it to
            // `dest_home`. Pinned or ineligible
            // processes are re-enqueued locally by this call (declined), so they
            // remain runnable here for the caller to service.
            self.pack_and_route_migration(DreamPid::new(pid), dest_home);
        }
    }

    /// Grant a migration request under the victim's `&mut` (multi-scheduler M1).
    ///
    /// Packs the process + task, publishes the override, and routes the handoff
    /// to the thief. A no-op (silent decline) when the pid is not local, not
    /// eligible (`Process::is_migratable` is false, or the process owns a port --
    /// the scheduler-level port pin), or has no live task. The override publish
    /// and the record removal happen in this one `&mut` window, so a send that
    /// races the migration either sees the old home (and forward-on-miss recovers)
    /// or the new home (direct delivery) -- never a torn state where the pid is in
    /// neither table with no override.
    /// Whether `pid` owns state that is bound to THIS scheduler and therefore
    /// must not migrate -- OTP's `ERTS_RUNQ_BOUND_FLAG` analogue.
    ///
    /// Port owners stay with their per-scheduler `PortTable`. A transient apply
    /// runner stays with its `apply_result_routes` entry: completion consumes
    /// that scheduler-local route, and moving only the process would strand the
    /// caller. While a module tracer's `enabled/3` callback is live, its tracee
    /// also stays local because a `remove` verdict clears process trace flags
    /// through this scheduler's `ProcessTable`.
    ///
    /// **Sockets are NOT pinned here** (R6 serving scaler, 2026-07-01 -- the
    /// inet/UDP/TLS arms were removed). The earlier socket pin was an
    /// over-conservative v0.6 mitigation: it assumed a socket's reader task and
    /// `prim_inet:async_accept/2` completion routing were bound to the origin
    /// scheduler. They are not. There is ONE shared multi-thread tokio runtime
    /// (`daemon_cmd.rs`); scheduler threads only `Handle::enter()` it, so no
    /// scheduler owns an I/O driver, and every reader/accept/recv future is
    /// `handle.spawn`ed onto that shared runtime independent of any scheduler.
    /// Active-mode delivery (`socket_delivery_registry`) and async-accept
    /// completion are drained per-scheduler FILTERED on actual residency
    /// (`drain_where(|owner| table.contains(owner.inner()))`), so they FOLLOW the
    /// process across a re-home -- no delivery is lost. The one genuinely
    /// scheduler-bound case, an in-flight trap on a `TrapWaiting` process, is
    /// already pinned by [`Process::is_migratable`] (status `!= TrapWaiting`),
    /// which `grant_migration` ANDs in. So connection handlers now redistribute
    /// across schedulers -- the mechanism that lets per-connection serving work
    /// scale off the acceptor scheduler. Validated by the `cluster` +
    /// `liveview_deep_wire` serving acceptance (no lost delivery under real
    /// cross-scheduler migration). See `docs/perf/experiments/scheduler-socket-pin.md`.
    fn holds_scheduler_local_state(&self, pid: &ErlPid) -> bool {
        self.io.port_table.any_owned_by(pid)
            || apply_result_routes_pin_pid(&self.io.apply_result_routes, pid)
    }

    fn grant_migration(&mut self, pid: DreamPid, requester_home: usize) {
        let key = pid.inner().clone();
        // A declined MigrateRequest must NOT strand the process. The thief's steal
        // probe used `Stealer::steal()` to *select* this candidate, which pops the
        // pid's token off this scheduler's run-queue deque. If we then decline (pin
        // / cooldown / ineligible), the records are still in our tables but the
        // run-queue token is gone -- the process would never be scheduled again.
        // So every "stays local" decline path re-enqueues the pid (idempotent via
        // the pool's in_queue set) to restore the token. The records were never
        // removed on these paths (or are re-installed first), so this is a safe
        // run-queue repair, not a double-enqueue.
        //
        // Scheduler-local resources and completion routes are the direct
        // analogue of OTP's ERTS_RUNQ_BOUND_FLAG. Socket work uses the shared
        // runtime and is not pinned here; a process suspended in an I/O trap is
        // already rejected by `Process::is_migratable`.
        if self.holds_scheduler_local_state(&key) {
            self.requeue_declined_steal(&key);
            return;
        }
        // Steal-cooldown guard (multi-scheduler M2 anti-thrash 2): a task that
        // migrated here within STEAL_COOLDOWN_SLOTS is pinned-by-recency -- refuse
        // to hand it straight back, breaking the steal-back ping-pong. Checked
        // BEFORE packing the lifecycle record (the process never leaves the table
        // on this path) and re-enqueued so the stolen token is restored.
        if let Some(t) = self.pool.get_task(&key)
            && let Some(migrated_at) = t.migrated_at_slot
            && self.slot_clock.saturating_sub(migrated_at) < crate::migration::STEAL_COOLDOWN_SLOTS
        {
            self.requeue_declined_steal(&key);
            return;
        }
        // Pack and route the handoff to the thief. The override directory is
        // published before the handoff so sends can find the new owner.
        self.pack_and_route_migration(pid, requester_home);
    }

    /// Pack a process's two records and route the migration handoff to
    /// `dest_home`.
    ///
    /// Lifts the `Process` (lifecycle) + `Task` (execution) out of this
    /// scheduler's tables under its `&mut`, packs them into a
    /// [`MigratableProcess`](crate::MigratableProcess), and routes a
    /// `CrossSchedSignal::Migrate` onto `dest_home`'s inbox (poking its notify).
    /// A declined pack (ineligible / no task) restores the run-queue token so the
    /// process is not stranded.
    ///
    /// The override is published before routing, so a concurrent send observes
    /// either the old home and forwards on miss or the new home directly.
    fn pack_and_route_migration(&mut self, pid: DreamPid, dest_home: usize) {
        let key = pid.inner().clone();
        // CPU continuations may retain process-arena terms through the internal
        // non-Send continuation trait. Keep that task on its current scheduler
        // until the continuation completes; it remains runnable and can be
        // stolen normally afterward. This check must happen before either the
        // lifecycle record or task is removed.
        if self
            .pool
            .get_task(&key)
            .is_some_and(|task| task.interp.yielding_bif.is_some())
        {
            self.requeue_declined_steal(&key);
            return;
        }
        // Pack the lifecycle record (eligibility-checked inside pack_for_migration).
        // None here means the pid is absent (already gone -- nothing to restore) or
        // ineligible (`is_migratable` false: system / trap / mid-introspect). For an
        // ineligible-but-present process we restore the run-queue token; an absent
        // pid is a no-op (reenqueue checks the task exists).
        let Some(process) = self.kernel.table.pack_for_migration(&key) else {
            self.requeue_declined_steal(&key);
            return;
        };
        // Pack the execution record. If there is no task (a task-less Rust-side
        // process), re-install the process and decline -- a process with no BEAM
        // task cannot be meaningfully migrated to run BEAM code on the thief.
        let Some(task) = self.pool.pack_task(&key) else {
            self.kernel.table.install_migrated(key, process);
            return;
        };
        // The process was on our run queue iff pack_task scrubbed it from there;
        // a migrated process from the run queue is runnable. We resolve runnable
        // from the lifecycle status (Runnable / Running both resume on the thief).
        let runnable = matches!(
            process.status,
            dreamvm_process::ProcessStatus::Runnable | dreamvm_process::ProcessStatus::Running
        );
        // Publish the override before routing the handoff, so any send that races
        // the in-flight handoff can resolve the new home.
        self.env.migration_override.set(key.clone(), dest_home);
        // Pack and route the handoff onto the destination's inbox.
        let payload = crate::MigratableProcess::new(pid, process, task, runnable);
        let signal = CrossSchedSignal::Migrate(
            dreamvm_resources::cross_sched::MigratePayload::new(Box::new(payload)),
        );
        // The destination's inbox is reached the same way every cross-sched signal
        // is: via the outbox `senders[dest_home]`. `route_migration_to` enqueues
        // directly (the target home is the destination, not the pid's resolved home).
        self.kernel.table.route_migration_to(dest_home, signal);
        // Wakeup poke: nudge the destination's inbox notify so a parked destination
        // wakes and drains the handoff within one loop trip instead of the full park
        // interval (M2 wired the poke M1 left a stub). A missed poke costs at most
        // one park interval, never a hang -- the bounded-latency posture.
        if let Some(steal) = &self.steal {
            steal.notify_home(dest_home);
        }
    }

    /// Restore the run-queue token a declined steal removed (multi-scheduler M2).
    ///
    /// The thief's steal probe pops a candidate's token off this scheduler's
    /// run-queue deque (`Stealer::steal`) to *select* it; if the resulting
    /// `MigrateRequest` is then declined (port-pin / cooldown / ineligible), the
    /// records remain in this scheduler's tables but the run-queue token is gone --
    /// the process would silently stop being scheduled. This re-enqueues the pid so
    /// it runs again here. Idempotent (the pool's `in_queue` set dedups, so if the
    /// token was not actually removed, or a wakeup already re-enqueued it, this is a
    /// no-op) and a no-op for an absent pid or a parked (`Waiting`) one that should
    /// stay off the run queue.
    fn requeue_declined_steal(&mut self, pid: &ErlPid) {
        // Only re-enqueue a process that should be on the run queue: it has a task
        // here and its lifecycle status is Runnable (a parked/Waiting or exiting
        // process must not be forced back onto the queue). A busy candidate the
        // thief selected was Runnable in the deque, so this restores exactly the
        // token the steal removed.
        let is_runnable = self
            .kernel.table
            .get(pid)
            .map(|p| p.status == ProcessStatus::Runnable)
            .unwrap_or(false);
        if is_runnable && self.pool.get_task(pid).is_some() {
            // Use `reenqueue_stolen`, not `reenqueue`: the thief's raw
            // `Stealer::steal()` removed the deque token but left `in_queue`
            // claiming the pid is queued, so the dedup-guarded `reenqueue` would
            // no-op and the process would stay stranded. `reenqueue_stolen` clears
            // the stale claim and forces the token back onto the deque.
            self.pool.reenqueue_stolen(pid);
        }
    }

    /// Install a migrated process under the thief's `&mut` (multi-scheduler M1).
    ///
    /// Downcasts the opaque payload back to the concrete `MigratableProcess`,
    /// seats the `Process` in this table and the `Task` in this pool, and enqueues
    /// the pid on the run queue iff it was runnable. The override already points
    /// here (the victim published it), so this scheduler is now the authoritative
    /// home.
    fn install_migration(&mut self, payload: dreamvm_resources::cross_sched::MigratePayload) {
        // Fault-injection seam (test-only, compiled OUT in the default build via the
        // `fault-inject` feature): stall the thief BEFORE it seats the records,
        // stretching the transit window during which the process is resident in
        // NEITHER table (packed off the victim, not yet installed here). A racing
        // reply + wake must be buffered / forwarded and flushed correctly across this
        // widened gap.
        #[cfg(feature = "fault-inject")]
        dreamvm_resources::fault_inject::point(
            dreamvm_resources::fault_inject::Point::MigrationTransit,
        );
        let boxed = payload.into_inner().as_any();
        let Ok(records) = boxed.downcast::<crate::MigratableProcess>() else {
            debug_assert!(false, "Migrate payload was not a MigratableProcess");
            return;
        };
        let crate::MigratableProcess {
            pid,
            process,
            task,
            runnable,
        } = *records;
        let key = pid.into_inner();
        self.kernel.table.install_migrated(key.clone(), *process);
        // Stamp the install slot so the M2 steal-cooldown guard keeps this
        // freshly-arrived process pinned-by-recency (it cannot be re-stolen for
        // STEAL_COOLDOWN_SLOTS), breaking the steal-back ping-pong.
        self.pool
            .install_migrated(key.clone(), *task, runnable, self.slot_clock);
        // Migration mailbox-strand flush (K-A chunk 5d): any deliverable signal
        // that raced ahead of this handoff (a reply the replier routed to us the
        // instant the override named us, before the records arrived) was buffered
        // in `pending_migration_arrivals` rather than dropped against the absent
        // pid. The records are now seated, so re-apply the buffered signals in
        // arrival order -- they deliver into the freshly installed mailbox / signal
        // queue, closing the strand that otherwise stalled a cross-scheduler
        // gen_server:call to its timeout. A `Send` reply that unparks the now-local
        // process goes through the same `apply_local_cross_sched_signal` it would
        // have taken had it not lost the race, so the wakeup + FIFO are preserved.
        if let Some(buffered) = self.pending_migration_arrivals.remove(&key) {
            for signal in buffered {
                self.apply_local_cross_sched_signal(signal);
            }
        }
        if let Some(buffered) = self.pending_migration_queries.remove(&key) {
            for query in buffered {
                self.apply_substrate_query(query);
            }
        }
        // Decoupled-delivery arrival ingest (ADR 0022): a message may have been
        // STAGED into this process's migration-stable producer during the in-flight
        // window (after `pack_for_migration` removed it from the victim but before
        // it seated here), with its `Wake` hint posted to the now-stale
        // pre-migration home -- so neither delivered here nor buffered above. The
        // payload is safe in the producer regardless; ingest it now that the
        // records are seated + queue a wakeup, so a parked receiver whose message
        // raced the handoff is delivered-to and woken rather than stranded. The
        // directory home only refreshes at THIS install, so ingesting on arrival is
        // what closes the stale-home Wake window. Idempotent (an empty producer is a
        // no-op; the wakeup gates on status).
        let ingested_arrival = self.kernel.table.ingest_with_activity(&key);
        // A handoff can also carry work already folded into the lifecycle
        // record (notably an exit signal accepted by the prior owner before it
        // packed the process). Wake for that carried observable work as well as
        // newly-ingested staging. Do not wake solely because an old unmatched
        // message remains below a selective-receive save pointer: that process
        // was legitimately parked before migration and should stay parked.
        let carried_arrival = self.kernel.table.get(&key).is_some_and(|process| {
            process.inbox.has_unscanned_message() || !process.inbox.signal_is_empty()
        });
        let needs_wake = ingested_arrival || carried_arrival;
        // Default build: install_migration's needed re-wake is hook-free.
        // Under `fault-inject` the negative-control swallow (see the `Wake`-drain arm
        // above) can drop it, leaving a reply ingested during the transit window
        // stranded -- the rig's teeth check.
        #[cfg(not(feature = "fault-inject"))]
        if needs_wake {
            self.kernel.table.pending_wakeups.push(key);
        }
        #[cfg(feature = "fault-inject")]
        if needs_wake && !dreamvm_resources::fault_inject::swallow_migration_wakes() {
            self.kernel.table.pending_wakeups.push(key);
        }
        // M2: count the migration (the fairness oracle asserts a bounded ceiling;
        // a livelocking steal policy would blow it).
        self.env
            .migration_count
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    // -----------------------------------------------------------------------
    // drain_host_ops -- erly-host NodeSubstrate effect drain (ADR 0015 C2)
    // -----------------------------------------------------------------------

    /// Drain the [`HostOp`] effect channel and apply every queued op under the
    /// scheduler's `&mut ProcessTable`.
    ///
    /// This is the scheduler-side half of the two-half `NodeSubstrate` split
    /// (ADR 0015). The erly host drive task (C3) runs as a tokio task and
    /// therefore cannot hold `&mut ProcessTable` (ADR 0014: one table per
    /// scheduler, by value, never shared). Each state-mutating
    /// `NodeSubstrate` op becomes a typed [`HostOp`] queued in the process
    /// kernel. This drain applies it on the scheduler thread, where the mutable
    /// process table is available.
    ///
    /// Called at slot entry from [`Self::run_one`], ordered alongside
    /// [`Self::drain_dist_inbox`] and before `pool.dequeue`. Non-blocking:
    /// `try_recv` returns immediately when the channel is empty, so a scheduler
    /// without hosts or application handles does not block here.
    ///
    /// # The op -> primitive mapping
    ///
    /// Each variant maps onto an existing scheduler primitive:
    ///
    /// - [`HostOp::Reply`] and [`HostOp::Send`] -> ordinary send delivery.
    /// - [`HostOp::Register`] / [`HostOp::Unregister`] -> `register_name` /
    ///   `unregister_name`.
    /// - [`HostOp::TerminateLocal`] -> `exit_process(_, Normal)` for a `None`
    ///   reason (orderly teardown), or `exit_process(_, Abnormal(reason))` for a
    ///   `Some(term)` reason (the P2 exit-to-peers panic path).
    /// - [`HostOp::Monitor`] / [`HostOp::Demonitor`] -> the local monitor
    ///   primitives / the remote dist-monitor queues.
    /// - [`HostOp::Link`] / [`HostOp::Unlink`] -> `link` / `unlink`.
    /// - [`HostOp::MonitorNodes`] -> the full-info topology subscription and
    ///   connected-node snapshot.
    /// - [`HostOp::Exit`] -> a `Signal::Exit` into the target's queue.
    /// - [`HostOp::SpawnReply`] -> the `pending_dist_spawn_req_replies` queue.
    ///
    /// Send and reply effects use `ProcessTable::deliver_send`, which owns
    /// local and remote routing. A target owned by another scheduler therefore
    /// crosses the same inbox as a BEAM `!`, rather than being dropped from the
    /// draining scheduler's local table.
    pub(super) fn drain_host_ops(&mut self) {
        for op in self.kernel.take_host_ops() {
            self.apply_host_op(op);
        }
    }

    // -----------------------------------------------------------------------
    // drive_rust_hosts -- supervised erly host mailbox forwarding (ADR 0015)
    // -----------------------------------------------------------------------

    /// Drive every installed supervised host's mailbox once, then reap any host
    /// whose process has exited.
    ///
    /// This is the scheduler-side half of the ADR 0015 host seam that lets a
    /// `gen_server:call(file_server_2, Req)` complete under the normal run
    /// loop. A DREAM caller's call enqueues a `'$gen_call'` envelope into the
    /// host's `ProcessTable` mailbox (via name resolution + `ProcessTable::send`);
    /// `DriveRustProcess::drive` flushes that mailbox through the host's
    /// `handle_message`, which forwards the envelope to the host's tokio drive
    /// task. The task serves the request and pushes a `HostOp::Reply`, which the
    /// adjacent `drain_host_ops` delivers into the caller's mailbox. Without
    /// this drive the envelope would sit in the host mailbox forever and the
    /// caller would hang -- the exact reason `file_server_2` never booted
    /// end-to-end before the host registry landed.
    ///
    /// Ordered alongside `drain_host_ops` in the `run_one` prologue. Empty for
    /// every scheduler that installs no host, so this is a no-op there.
    /// Convert every pending SIGNAL in each installed native host's signal
    /// queue into a mailbox message (or an exit) -- the non-interpreter analog
    /// of `dreamvm_interp::drain_signals` (v0.8 C1).
    ///
    /// A native `RustProcess` runs no bytecode, so nothing drives its signal
    /// queue on its own: without this, a monitor `DOWN` (a supervised child's
    /// crash) or a linked `EXIT` delivered to a supervised host would sit in its
    /// signal queue forever and never reach `handle_message`. This mirrors the
    /// per-signal handling the interpreter's `LoopRec` drain performs (and the
    /// ADR-0015 conformance harness reproduces): a `Down` becomes the OTP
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
    fn drain_native_process_signals(&mut self, pid: &ErlPid) {
        self.kernel.drain_native_process_signals(pid);
    }

    pub(super) fn drive_rust_hosts(&mut self) {
        if self.kernel.rust_hosts_is_empty() {
            return;
        }

        let pending_work_defaults = self.kernel.table.pending_work_defaults().get();
        let queue_checks_armed =
            !pending_work_defaults.is_empty() || self.kernel.table.has_pending_work_limited_processes();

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
                self.kernel.table.get(&pid).and_then(|process| {
                    let limit = self
                        .kernel
                        .table
                        .pending_work_defaults()
                        .effective(process.pending_work_limits())
                        .pending_signals()?;
                    (process.pending_signal_len() as u64 >= limit.get())
                        .then_some((pid, limit))
                })
            })
            .collect();
        for (pid, limit) in overloaded {
                let atom = self
                    .env
                    .atom_table
                    .intern("signal_queue_overflow")
                    .expect("atom table cap");
                let reason = Term::tuple(vec![
                    Term::atom_indexed(atom),
                    Term::int(i64::from(limit)),
                ]);
                self.terminate_process_immediately(&pid, ExitReason::Abnormal(reason));
        }

        if self.kernel.rust_hosts_is_empty() {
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
                self.kernel.table.get(&pid).and_then(|process| {
                    let limit = self
                        .kernel
                        .table
                        .pending_work_defaults()
                        .effective(process.pending_work_limits())
                        .pending_messages()?;
                    (process.pending_message_len() as u64 >= limit.get())
                        .then_some((pid, limit))
                })
            })
            .collect();
        for (pid, limit) in overloaded {
                let atom = self
                    .env
                    .atom_table
                    .intern("message_queue_overflow")
                    .expect("atom table cap");
                let reason = Term::tuple(vec![
                    Term::atom_indexed(atom),
                    Term::int(i64::from(limit)),
                ]);
                self.terminate_process_immediately(&pid, ExitReason::Abnormal(reason));
        }

        if self.kernel.rust_hosts_is_empty() {
            return;
        }
        let pass_start = std::time::Instant::now();
        let ledger = &mut self.drive_ledger;
        let (_progressed, fatal_exits) = self
            .kernel
            .drive_rust_hosts_with(|kind, messages, elapsed| {
                ledger.record_host(kind, messages, elapsed);
            });
        ledger.record_pass(pass_start.elapsed());
        for (pid, reason) in fatal_exits {
            self.terminate_process_immediately(&pid, reason);
        }
    }

    /// Drive the installed native hosts once, in isolation, for the R3
    /// drive-pass diagnostic bench (`benches/drive_pass.rs`). Not part of the
    /// stable API; it only exists so the bench can time the drive pass without
    /// the rest of `run_one`. Behaviour is identical to the per-slot call.
    #[doc(hidden)]
    pub fn drive_rust_hosts_for_bench(&mut self) {
        self.drive_rust_hosts();
    }

    // -----------------------------------------------------------------------
    // drain_substrate_queries -- authoritative-read hatch (ADR 0015 C10)
    // -----------------------------------------------------------------------

    /// Drain the [`SubstrateQuery`] request channel and answer each query under
    /// the scheduler's `&mut ProcessTable`, replying over the query's one-shot.
    ///
    /// This is the scheduler-side half of the authoritative-read hatch (ADR
    /// 0015 C10): the request/reply mirror of [`Self::drain_host_ops`]. The
    /// push-only `HostOp` channel cannot answer a host's `is_process_alive` /
    /// `whereis` for an arbitrary pid/name -- those need a *read* of the
    /// authoritative table the tokio host task cannot hold (ADR 0014). The
    /// global host therefore sends a [`SubstrateQuery`] carrying a one-shot
    /// reply `Sender` and blocks its drive-task thread on the receiver; this
    /// drain reads the table here, on the scheduler thread, and fills the
    /// reply. Because the answerer (this thread) is distinct from the blocked
    /// host thread, there is no deadlock -- the same cross-thread handshake the
    /// `HostOp` effect channel uses, just bidirectional.
    ///
    /// Called at slot entry from [`Self::run_one`], immediately after
    /// `drain_host_ops`. This provides effect-before-query ordering when both
    /// operations apply on this scheduler. A query alone still cannot order an
    /// effect routed to another scheduler; callers needing that relationship
    /// first wait for the applied-quiescence marker shared by the scheduler set.
    /// Non-blocking: `try_recv` returns immediately on an empty channel, which
    /// is every slot until a query host drives it.
    ///
    /// # The query -> primitive mapping
    ///
    /// - [`SubstrateQuery::IsProcessAlive`] -> `ProcessTable::is_alive(pid)` for
    ///   a local pid; `true` for a non-local pid (the owning node is
    ///   authoritative for remote liveness, the `global:where/1` contract). A
    ///   dropped reply receiver (the host gave up / shut down) is a benign
    ///   no-op.
    /// - [`SubstrateQuery::Whereis`] -> `ProcessTable::whereis_name(name)`,
    ///   resolved to a pid (or `None` for an unregistered / non-pid name).
    /// - [`SubstrateQuery::BreakInfo`] -> `Scheduler::render_break_info(kind)`,
    ///   walking the live tables to render the ERTS break-menu state dump (the
    ///   `p`/`i`/`l`/`d`/`D`/`k` keys). See `break_info.rs`.
    ///
    /// Pid-scoped queries route through the same residency resolver as process
    /// signals. Node-scoped queries remain on the receiving scheduler; the
    /// process-derived variants need explicit sibling aggregation before they
    /// can claim complete node-wide results at `N > 1`.
    /// Run queued child factories and cleanup requests under `&mut Scheduler`.
    ///
    /// The `&mut Scheduler` sibling of [`Self::drain_substrate_queries`]: a
    /// Rust hosts cannot hold `&mut Scheduler`, so they push a
    /// [`crate::SpawnChildRequest`] and wait off-thread. Successful factories
    /// return an armed child lease; cleanup requests reap leases that were not
    /// claimed. Requests are collected first so the channel borrow is released
    /// before each factory runs against `&mut self`.
    pub(super) fn drain_spawn_child_requests(&mut self) {
        // Collect first: a factory takes `&mut Scheduler`, so the kernel must
        // release its receiver borrow before the factory runs.
        let requests = self.kernel.take_spawn_child_requests();
        let cleanup = self.kernel.spawn_child_sender();
        for req in requests {
            let (factory, reply) = match req.into_kind() {
                crate::spawn_child::SpawnChildRequestKind::Spawn { factory, reply } => {
                    (factory, reply)
                }
                crate::spawn_child::SpawnChildRequestKind::Reap { pid } => {
                    self.reap_pending_fiber_bootstrap(&pid);
                    self.terminate_process_immediately(&pid, dreamvm_process::ExitReason::Kill);
                    continue;
                }
            };
            // Run the factory under catch_unwind: a panicking child factory is a
            // child-START failure delivered to the waiting supervisor, NEVER a
            // scheduler-thread death (the P-family rule -- the scheduler survives
            // everything a child does, exactly as `RustProcessHost::drive`
            // isolates a panicking process body). `AssertUnwindSafe` is sound for
            // the same reason it is there: the panic tears the half-spawned child
            // down and the scheduler continues; no observer sees a torn `T`. The
            // `CaughtDispatch` guard tells the daemon panic hook this panic is
            // being isolated, so it skips the VM-crash banner.
            let result = {
                let _caught = dreamvm_resources::CaughtDispatch::new();
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| factory(self)))
            }
            .unwrap_or_else(|payload| {
                let msg = payload
                    .downcast_ref::<&str>()
                    .map(|s| (*s).to_owned())
                    .or_else(|| payload.downcast_ref::<String>().cloned())
                    .unwrap_or_else(|| "<non-string panic payload>".to_owned());
                let msg = dreamvm_resources::truncate_panic_message(&msg).to_owned();
                Err(Box::new(crate::ChildFactoryPanic::new(msg)))
            });
            reply.send(result.map(|pid| crate::SpawnChildLease::new(pid, cleanup.clone())));
        }
    }

    pub(super) fn drain_substrate_queries(&mut self) {
        for mut query in self.kernel.take_queries() {
            let process_target = query.process_target().cloned();
            if let Some(pid) = process_target.as_ref()
                && self.kernel.table.is_local_node(pid.node())
            {
                if self.is_inbound_migration_target(pid) {
                    self.pending_migration_queries
                        .entry(pid.clone())
                        .or_default()
                        .push(query);
                    continue;
                }
                if !self.kernel.table.home_is_local(pid)
                    && let Some(home) = self.kernel.table.resolve_home(pid)
                {
                    let Some(local_query) = self.kernel.route_substrate_query(home, query) else {
                        continue;
                    };
                    query = local_query;
                }
            }
            self.apply_substrate_query(query);
        }
    }

    fn apply_substrate_query(&mut self, query: SubstrateQuery) {
        match query {
            SubstrateQuery::IsProcessAlive { pid, reply } => {
                let alive = if self.kernel.table.is_local_node(pid.node()) {
                    self.kernel.table.is_alive(&pid)
                } else {
                    // Non-local pid: owning node authoritative -> alive.
                    true
                };
                // A dropped receiver means the host stopped waiting; ignore.
                let _ = reply.send(alive);
            }
            SubstrateQuery::Whereis { name, reply } => {
                let resolved = match self.kernel.table.whereis_name(&AtomIndex::pack(name, 0, 0)) {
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
                if let Some((reply, shared)) =
                    self.kernel.fanout_system_info_query(reply, shared)
                {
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
                if let Some((kind, reply)) = self.kernel.fanout_break_info_query(
                    BreakInfoKind::PortInfo,
                    reply,
                    Vec::new(),
                ) {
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
                    entries.sort_by(|a, b| b.pid.id().cmp(&a.pid.id()));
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
            // --- typed introspection reads (E3, the off-VM twin) --------
            //
            // An off-VM caller cannot read the scheduler-owned ProcessTable
            // in place, so it round-trips here; we answer under `&mut self`
            // on the scheduler thread. Each mirrors the on-scheduler `Env`
            // read of the same name (`dreamvm_bif_traits::Env`), reading the
            // SAME table / node-pool source so the two twins never diverge.
            SubstrateQuery::Registered { reply } => {
                let _ = reply.send(self.kernel.table.registered_atoms());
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
                let _ = reply.send(self.kernel.table.process_summary(&pid));
            }
            SubstrateQuery::Memory { reply } => {
                self.kernel
                    .fanout_memory_query(SubstrateQuery::Memory { reply });
            }
            SubstrateQuery::MemoryPart { aggregation } => {
                aggregation.contribute(self.kernel.table.memory_stats());
            }
            SubstrateQuery::LargestProcessMemoryPart { pid, aggregation } => {
                let bytes = self
                    .kernel
                    .table
                    .get(&pid)
                    .map(|process| process.memory_bytes());
                aggregation.contribute(pid, bytes);
            }
        }
    }

    /// Apply a single [`HostOp`] under `&mut ProcessTable`.
    ///
    /// Split out of [`Self::drain_host_ops`] so the per-op mapping reads as a
    /// flat `match` over the wire enum. Every arm is a thin adapter onto an
    /// existing primitive -- no new node-state machinery lives here.
    fn apply_host_op(&mut self, op: HostOp) {
        let Some(op) = self.kernel.route_substrate_timer_op(op) else {
            return;
        };
        match op {
            HostOp::Reply { from, to, msg } => {
                self.apply_host_send(from, SendDest::LocalPid(to), msg.into_term());
            }

            // Fire-and-forget send (OTP `!`). Local targets land in a mailbox +
            // wakeup; remote targets route onto the existing `pending_dist_sends`
            // queue the daemon already flushes.
            HostOp::Send { from, dest, msg } => {
                self.apply_host_send(from, dest, msg.into_term())
            }

            HostOp::LargestProcessMemory { requester, tag } => {
                if !self
                    .kernel
                    .fanout_largest_process_memory(requester.clone(), tag.clone())
                {
                    let message = self
                        .kernel
                        .largest_local_process_memory_message(tag.into_term());
                    self.apply_host_send(
                        requester.clone(),
                        SendDest::LocalPid(requester),
                        message,
                    );
                }
            }

            // Bind `name` -> `pid` in the scheduler's OWN name table (closing
            // the disjoint-name-table gap, ADR 0015 step 2). A duplicate
            // registration (name taken / pid already named) is a host-side
            // logic error; the table returns Err and we drop it -- the host's
            // `spawn_local_named` already recorded the name in its snapshot, so
            // the table is the authority on conflict. Admit the host-supplied
            // atom into this VM's atom table before registering it. Inbound
            // distribution deliberately resolves registered names through that
            // admission table without interning peer-supplied bytes.
            HostOp::Register { name, pid } => {
                if let Ok(name) = self.env.atom_table.intern(name.as_str()) {
                    let _ = self.kernel.table.register_name(name, pid);
                }
            }

            HostOp::Unregister { name } => {
                self.kernel.table.unregister_name(&AtomIndex::pack(name, 0, 0));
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
            HostOp::TerminateLocal { pid, reason } => {
                let exit_reason = match reason {
                    None => ExitReason::Normal,
                    Some(term) => term_to_exit_reason_sched(term.into_term()),
                };
                self.terminate_process_immediately(&pid, exit_reason);
            }

            HostOp::BeginHostedExit { pid, reason } => {
                let reason = term_to_exit_reason_sched(reason.into_term());
                self.kernel.mark_hosted_exit(&pid, &reason);
            }

            HostOp::CompleteHostedExit { pid, reason } => {
                if !matches!(
                    self.kernel.table.get(&pid).map(|process| &process.status),
                    Some(ProcessStatus::Exiting(_))
                ) {
                    return;
                }
                let reason = term_to_exit_reason_sched(reason.into_term());
                self.terminate_process_immediately(&pid, reason);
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

            HostOp::CommitMonitor {
                from,
                target,
                ref_,
            } => self.apply_host_monitor(from, target, ref_, None),

            HostOp::Demonitor { from, ref_, ack } => {
                self.apply_host_demonitor(from, ref_, ack)
            }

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
                if let Some(process) = self.kernel.table.get_mut(&subscriber) {
                    process.flags.monitor_nodes_subscribe(
                        dreamvm_process::MonitorNodesOpts::NATIVE_FULL,
                    );
                    process
                        .flags
                        .arm_kernel(dreamvm_process::KernelMask::NODES);
                    let nodes = dreamvm_bif_erlang::lifecycle::connected_node_names()
                        .iter()
                        .filter_map(|name| erly_symbols::NodeName::parse(name).ok())
                        .collect();
                    ack.complete(Ok(ProcessEffectOutcome::NodeSnapshot(nodes)));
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
            HostOp::Exit { from, to, reason } => {
                let exit_reason = term_to_exit_reason_sched(reason.into_term());
                if self.kernel.table.is_alive(&to)
                    && let Some(proc) = self.kernel.table.get_mut(&to)
                {
                    let normal_kills = from == to;
                    proc.push_signal(Signal::Exit {
                        from: DreamPid::new(from),
                        reason: exit_reason,
                        link_exit: false,
                        normal_kills,
                        trace_token: None,
                        priority: false,
                    });
                    self.kernel.table.pending_wakeups.push(to);
                }
            }

            // Reply to an inbound SPAWN_REQUEST (erpc): route onto the existing
            // `pending_dist_spawn_req_replies` queue the daemon flushes as a
            // DOP_SPAWN_REPLY wire frame. Inert for file_server_2; load-bearing
            // for the erpc host (ADR 0015 C9).
            //
            // The requester pid is threaded through
            // `NodeSubstrate::reply_spawn_request(request_ref, requester, ...)`
            // (erly ADR 0035): it is the OTP `{DOP_SPAWN_REPLY, Ref, To, ...}`
            // `To`, not recoverable from `request_ref` alone. `peer_node` is the
            // requester's node and `to` is the requester pid -- exactly what the
            // BEAM-native dist SPAWN_REQUEST path builds (`DistEvent::SpawnRequest`
            // below uses `to: from_inner` / `peer_node = from.node()`), and what
            // `DreamNode::send_spawn_reply` + the daemon flush
            // (`flush_pending_dist_spawn_req_replies`) expect.
            HostOp::SpawnReply {
                request_ref,
                requester,
                response,
            } => {
                let peer_node = requester.node().as_str().to_owned();
                let to = requester;
                let reply = match response {
                    SpawnReplyResponse::Accepted { pid } => PendingDistSpawnReply {
                        peer_node,
                        to,
                        request_id: request_ref,
                        result: Some(pid),
                        error_reason: String::new(),
                        link_setup: false,
                        monitor_setup: false,
                    },
                    SpawnReplyResponse::Refused { reason } => PendingDistSpawnReply {
                        peer_node,
                        to,
                        request_id: request_ref,
                        result: None,
                        error_reason: reason.as_str().to_owned(),
                        link_setup: false,
                        monitor_setup: false,
                    },
                };
                self.kernel.table.pending_dist_spawn_req_replies.push(reply);
            }

            // Native file-device get_until VM-apply trampoline (KA-3): spawn a
            // transient process to evaluate one `catch module:function(args)`
            // tokenizer step. See `apply_host_apply_mfa`.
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
                args.into_iter().map(dreamvm_term::OffHeapTerm::into_term).collect(),
            ),

            // Native-callback-into-BEAM (dist coordinator / TLS hook / socket
            // op): evaluate `catch module:function(args)` and hand the outcome
            // back through a native one-shot channel. See `apply_host_apply_mfa_native`.
            HostOp::ApplyMfaNative {
                token,
                module,
                function,
                args,
            } => self.apply_host_apply_mfa_native(
                token,
                module,
                function,
                args.into_iter().map(dreamvm_term::OffHeapTerm::into_term).collect(),
            ),

            // Native-callback-into-BEAM, fun form (a TLS `sni_fun` / `verify_fun`
            // -- a closure value, not an `M:F`): enter the closure body and hand
            // the outcome back through a native one-shot channel. See
            // `apply_host_apply_fun_native`.
            HostOp::ApplyFunNative { token, fun, args } => {
                self.apply_host_apply_fun_native(
                    token,
                    fun.into_term(),
                    args.into_iter().map(dreamvm_term::OffHeapTerm::into_term).collect(),
                )
            }

            // Arm a native timer in this scheduler's wheel under the ref minted
            // by the caller. Process-home calls receive the result through
            // `ack`; the older substrate bridge is push-only and omits it.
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
                    self.kernel.table.prepare_native_timer_with_ref(
                        ref_,
                        dest.as_term(),
                        after_ms,
                        msg.into_term(),
                        wrapped,
                    )
                } else {
                    self.kernel.table.arm_native_timer_with_ref(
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

            HostOp::CommitNativeTimer { ref_ } => {
                self.kernel.table.commit_prepared_native_timer(&ref_);
            }

            HostOp::ArmSubstrateTimer {
                owner: _,
                dest,
                after_ms,
                msg,
                wrapped,
                ack,
            } => {
                let dest = Term::pid(dreamvm_term::Pid::new(dest));
                match self.kernel.table.arm_native_timer(
                    &dest,
                    after_ms,
                    msg.into_term(),
                    wrapped,
                ) {
                    Ok(ref_) => ack.complete(
                        dreamvm_node_substrate::SubstrateTimerOutcome::Armed(ref_),
                    ),
                    Err(_) => ack.complete(
                        dreamvm_node_substrate::SubstrateTimerOutcome::Rejected,
                    ),
                }
            }

            // Cancel a timer under its caller-minted ref. The push-only
            // substrate bridge omits `ack`; process homes return the remaining
            // duration to their caller.
            HostOp::CancelNativeTimer { ref_, ack } => {
                let remaining = self.kernel.table.access_native_timer(&ref_, true);
                if let Some(ack) = ack {
                    ack.complete(Ok(ProcessEffectOutcome::TimerAccess(remaining)));
                }
            }


            HostOp::CancelSubstrateTimer {
                owner: _,
                ref_,
                ack,
            } => {
                let remaining = self.kernel.table.access_native_timer(&ref_, true);
                ack.complete(dreamvm_node_substrate::SubstrateTimerOutcome::Cancelled(
                    remaining,
                ));
            }

            HostOp::ReadNativeTimer { ref_, ack } => {
                let remaining = self.kernel.table.access_native_timer(&ref_, false);
                ack.complete(Ok(ProcessEffectOutcome::TimerAccess(remaining)));
            }

            // Off-VM `eval` (v0.8 C3, R4): register the channel alias and spawn a
            // crash-isolated, BEAM-visible runner. See `apply_host_eval`.
            HostOp::Eval {
                alias,
                module,
                function,
                args,
            } => self.apply_host_eval(
                alias,
                module,
                function,
                args.into_iter().map(dreamvm_term::OffHeapTerm::into_term).collect(),
            ),

            // Cancel a timed-out eval: unregister the alias and kill the runner.
            // See `apply_host_cancel_channel_alias`.
            HostOp::CancelChannelAlias { alias } => self.apply_host_cancel_channel_alias(alias),

            // Off-VM gen_call (v0.8 C3): register the reply channel alias and send
            // the '$gen_call' envelope to the server. See `apply_host_call`.
            HostOp::Call {
                alias,
                from,
                dest,
                envelope,
            } => self.apply_host_call(alias, from, dest, envelope),
            HostOp::Wait {
                alias,
                watcher,
                target,
            } => self.apply_host_wait(alias, watcher, target),
            HostOp::QuiescenceFence { ack } => self.kernel.accept_quiescence_fence(ack),
        }
    }

    /// Dispatch a [`HostOp::Call`] (the off-VM direct-wire `Node::call`, v0.8 C3).
    ///
    /// Pops the reply sender the [`EvalHandle`](dreamvm_node_substrate::EvalHandle)
    /// deposited under `alias`, registers it as a channel alias (so the server's
    /// alias-tagged `gen:reply` routes back to the off-VM caller via the
    /// `reply_gen_call` local-alias route), then delivers the `'$gen_call'`
    /// envelope to the resolved server through the ordinary send path. A `None`
    /// deposit-pop means the caller cancelled before the drain saw this op.
    fn apply_host_call(
        &mut self,
        alias: ErlRef,
        from: ErlPid,
        dest: SendDest,
        envelope: dreamvm_term::OffHeapTerm,
    ) {
        let sender = self.kernel.take_pending_eval(&alias);
        let Some(sender) = sender else {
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
                .table
                .whereis_name(&AtomIndex::pack(name.clone(), 0, 0))
                .and_then(|target| match target {
                    RegName::Pid(pid) => Some(pid),
                    RegName::Port(_) => None,
                }),
            SendDest::RemotePid(pid) => {
                self.kernel
                    .table
                    .insert_channel_alias(alias.clone(), sender);
                self.kernel
                    .table
                    .queue_off_vm_remote_channel_monitor(PendingOffVmRemoteChannelMonitor {
                        ref_: alias,
                        wire_watcher: from,
                        target: OffVmRemoteChannelTarget::Pid(pid.clone()),
                        action: OffVmRemoteAction::Call(envelope),
                    });
                return;
            }
            SendDest::RemoteName { node, name } => {
                self.kernel
                    .table
                    .insert_channel_alias(alias.clone(), sender);
                self.kernel
                    .table
                    .queue_off_vm_remote_channel_monitor(PendingOffVmRemoteChannelMonitor {
                        ref_: alias,
                        wire_watcher: from,
                        target: OffVmRemoteChannelTarget::Name {
                            node: node.clone(),
                            name: name.clone(),
                        },
                        action: OffVmRemoteAction::Call(envelope),
                    });
                return;
            }
            SendDest::AliasRef { .. } | SendDest::LocalAliasRef { .. } => {
                self.kernel.table.insert_channel_alias(alias, sender);
                self.apply_host_send(from, dest, envelope.into_term());
                return;
            }
        };

        let Some(target) = local_target else {
            sender.server_down(Term::atom(erly_symbols::Atom::known("noproc")));
            return;
        };
        match self.kernel.table.insert_monitored_channel_alias(
            alias,
            target.clone(),
            sender,
        ) {
            Ok(()) => {
                self.apply_host_send(from, SendDest::LocalPid(target), envelope.into_term())
            }
            Err(sender) => {
                sender.server_down(Term::atom(erly_symbols::Atom::known("noproc")));
            }
        }
    }

    fn apply_host_wait(&mut self, alias: ErlRef, watcher: ErlPid, target: ErlPid) {
        let Some(sender) = self.kernel.take_pending_eval(&alias) else {
            return;
        };
        if !self.kernel.table.is_local_node(target.node()) {
            self.kernel
                .table
                .insert_channel_alias(alias.clone(), sender);
            self.kernel
                .table
                .queue_off_vm_remote_channel_monitor(PendingOffVmRemoteChannelMonitor {
                    ref_: alias,
                    wire_watcher: watcher,
                    target: OffVmRemoteChannelTarget::Pid(target),
                    action: OffVmRemoteAction::MonitorOnly,
                });
            return;
        }
        match self
            .kernel
            .table
            .insert_monitored_channel_alias(alias, target, sender)
        {
            Ok(()) => {}
            Err(sender) => {
                sender.server_down(Term::atom(erly_symbols::Atom::known("noproc")));
            }
        }
    }

    /// Dispatch a [`HostOp::Eval`] (the off-VM `eval` primitive, v0.8 C3).
    ///
    /// Pops the [`CompletionSender`](dreamvm_process::CompletionSender) the
    /// [`EvalHandle`](dreamvm_node_substrate::EvalHandle) deposited under `alias`
    /// (a boxed `FnOnce` cannot ride the `Clone + Eq` `HostOp` wire), registers it
    /// as a channel alias so the runner's outcome routes back to the off-VM
    /// caller, then spawns the crash-isolated runner via the shared
    /// [`Self::spawn_apply_trampoline`]. The runner is a REAL transient process:
    /// its exit (any reason) is the monitor -- the scheduler exit arm routes
    /// `{Ref, Outcome}` through the alias, `Outcome` being the return value or
    /// `{'EXIT', Reason}` on a raise (OTP `catch`).
    ///
    /// A `None` from the deposit-pop means the caller cancelled before the drain
    /// saw this op: nothing to register, nothing to spawn.
    fn apply_host_eval(
        &mut self,
        alias: ErlRef,
        module: erly_symbols::Atom,
        function: erly_symbols::Atom,
        args: Vec<Term>,
    ) {
        let sender = self.kernel.take_pending_eval(&alias);
        let Some(sender) = sender else {
            // The caller cancelled before the drain: no reply route to register.
            return;
        };
        // Register the channel alias (A3/R1): the runner's `{Ref, Outcome}` routes
        // to this off-VM caller. Taking the sender later IS the unregister.
        self.kernel.table.insert_channel_alias(alias.clone(), sender);

        // Spawn the runner. On an unresolvable target `spawn_apply_trampoline`
        // delivers `{'EXIT', undef}` SYNCHRONOUSLY through the just-registered
        // EvalAlias route (taking the alias), and returns `None` -- so there is no
        // runner to track. Otherwise record the runner pid so cancellation can
        // kill it by alias.
        if let Some(runner) = self.spawn_apply_trampoline(
            module,
            function,
            args,
            crate::io::ApplyResultRoute::EvalAlias {
                alias: alias.clone(),
            },
        ) {
            debug_assert!(
                self.io.apply_result_routes.contains_key(&runner),
                "every eval runner must retain its scheduler-local result route"
            );
            self.io.eval_runners.insert(alias, runner);
        }
    }

    /// Dispatch a [`HostOp::CancelChannelAlias`].
    ///
    /// Unregisters the channel alias (a late reply then hits a spent alias and
    /// drops silently) and, if the runner is still alive, removes its transient
    /// result route and kills it (`exit(runner, kill)`): an abandoned eval must
    /// not run forever -- OTP's `erpc` kills the runner on timeout too. Also drops
    /// any reply sender still in `eval_pending` (a cancel that raced ahead of the
    /// `Eval` op's drain), which closes the caller's reply route.
    fn apply_host_cancel_channel_alias(&mut self, alias: ErlRef) {
        let _ = self.kernel.table.take_channel_alias(&alias);
        self.kernel.cancel_pending_eval(&alias);
        if let Some(runner) = self.io.eval_runners.remove(&alias) {
            // Drop the runner's result route first so its teardown cannot try to
            // deliver a (now-unregistered) reply, then reclaim the slot with an
            // untrappable kill (`ExitReason::Kill` -> `killed`).
            self.io.apply_result_routes.remove(&runner);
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
    fn apply_host_apply_mfa(
        &mut self,
        device_pid: ErlPid,
        token: u64,
        module: erly_symbols::Atom,
        function: erly_symbols::Atom,
        args: Vec<Term>,
    ) {
        self.spawn_apply_trampoline(
            module,
            function,
            args,
            crate::io::ApplyResultRoute::Device { device_pid, token },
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
    fn apply_host_apply_mfa_native(
        &mut self,
        token: u64,
        module: erly_symbols::Atom,
        function: erly_symbols::Atom,
        args: Vec<Term>,
    ) {
        let reply = self.io.native_apply_pending.lock().unwrap().remove(&token);
        let Some(reply) = reply else {
            // No pending sender: the native caller dropped the receiver before
            // the drain (or a duplicate token). Nothing to resume.
            return;
        };
        self.spawn_apply_trampoline(
            module,
            function,
            args,
            crate::io::ApplyResultRoute::Native { reply },
        );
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
    fn apply_host_apply_fun_native(&mut self, token: u64, fun: Term, args: Vec<Term>) {
        let reply = self.io.native_apply_pending.lock().unwrap().remove(&token);
        let Some(reply) = reply else {
            // No pending sender: the native caller dropped the receiver before
            // the drain (or a duplicate token). Nothing to resume.
            return;
        };
        let route = crate::io::ApplyResultRoute::Native { reply };

        let ReprView::Fun(closure) = fun.view() else {
            // Not a closure: the native consumer handed a non-fun through the fun
            // path. Deliver `{'EXIT', undef}` (the unresolvable-target shape) so
            // the caller stops rather than hanging.
            let undef = Term::tuple(vec![self.intern_atom("EXIT"), self.intern_atom("undef")]);
            self.deliver_apply_outcome(route, undef);
            return;
        };
        // Autoload the defining module BEFORE resolving the wire-decoded fun:
        // resolution needs the lambda's `MakeFun3` in the loaded module. Embedded
        // mode keeps the no-autoload contract (caller pre-loads).
        if self.env.boot_mode.get() != dreamvm_config::BootMode::Embedded
            && !self.env.modules.read().unwrap().contains(&closure.module)
        {
            let _ = self.ensure_module_loaded(&closure.module);
        }

        // Recover the real `(function, fun_label)` for a wire-decoded fun (no-op
        // for a locally-minted closure that already carries a real label). The
        // applier has no home module, so resolution consults the module table.
        let module_table = self.module_table();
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
        self.spawn_apply_trampoline(
            closure.module.atom().clone(),
            closure.function.atom().clone(),
            combined,
            route,
        );
    }

    /// Shared core of the VM-apply trampoline (KA-3 file device +
    /// native-callback-into-BEAM): resolve `module:function/arity`, and either
    /// spawn a transient BEAM process to evaluate `catch module:function(args)`
    /// (recording `route` so `run_one`'s exit arm delivers the outcome to the
    /// route's sink) or -- if the target is unresolvable -- deliver `{'EXIT',
    /// undef}` directly so the caller stops rather than hanging.
    fn spawn_apply_trampoline(
        &mut self,
        module: erly_symbols::Atom,
        function: erly_symbols::Atom,
        args: Vec<Term>,
        route: crate::io::ApplyResultRoute,
    ) -> Option<ErlPid> {
        let arity = args.len() as u32;
        let module_idx = AtomIndex::pack(module, 0, 0);
        let function_idx = AtomIndex::pack(function, 0, 0);

        // Autoload the target module if absent (mirrors `drain_spawn_intents`:
        // OTP's spawn path triggers `code:ensure_loaded` for an unloaded target).
        // Embedded mode keeps the no-autoload semantics (caller pre-loads).
        if self.env.boot_mode.get() != dreamvm_config::BootMode::Embedded
            && !self.env.modules.read().unwrap().contains(&module_idx)
        {
            let _ = self.ensure_module_loaded(&module_idx);
        }

        // Resolve the module + confirm the function exists. If either is missing
        // the apply is `undef`: deliver `{'EXIT', undef}` so the caller stops
        // rather than hanging (see the fn doc).
        let module_arc = self
            .env
            .modules
            .read()
            .unwrap()
            .get(&module_idx)
            .map(Arc::clone);
        let resolvable = module_arc.as_ref().is_some_and(|m| {
            m.functions
                .iter()
                .any(|f| f.name == function_idx && f.arity == arity)
        });
        let Some(module_arc) = module_arc.filter(|_| resolvable) else {
            // OTP's apply of an absent M:F/arity raises `{undef, [{M, F, Args,
            // []}]}` (the same shape the spawn path builds); `catch` wraps it as
            // `{'EXIT', Reason}`. The trace names the target so a native caller
            // (the C4 import boundary) can classify a stale target structurally.
            let (reason, stacktrace) =
                self.build_undef_exception(&module_idx, &function_idx, &args);
            match route {
                crate::io::ApplyResultRoute::EvalAlias { alias } => {
                    self.deliver_eval_raise(alias, ExceptionClass::Error, reason, stacktrace);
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
            return None;
        };

        // Spawn the transient applier and register its one-shot result route
        // BEFORE it can run (the spawn only enqueues a Task; it is dequeued on a
        // later slot, by which time the route is in place).
        let applier_pid = self.spawn_module_arc(
            module_arc,
            crate::EntryPoint {
                function: function_idx,
                args,
            },
            SpawnOpts::default(),
        );
        self.io
            .apply_result_routes
            .insert(applier_pid.clone(), route);
        Some(applier_pid)
    }

    /// Spawn the `enabled/3` stage of a custom `erl_tracer` module trace event.
    ///
    /// Applies `Module:enabled(Tag, State, Tracee)` on a transient BEAM process
    /// (the native-callback-into-BEAM trampoline). The follow-on `trace/5`
    /// payload -- `State`, `Tag`, `TraceTerm`, `Opts` -- is ETF-encoded into the
    /// [`ApplyResultRoute::ModuleTraceEnabled`] route so it survives to the
    /// applier's exit (a later slot), where [`Self::handle_module_trace_enabled`]
    /// inspects the `enabled/3` verdict. If any payload term is unencodable the
    /// event is dropped (a benign no-op: a tracer state that cannot cross the ETF
    /// boundary cannot be handed to a callback anyway).
    ///
    /// OTP: `send_to_tracer_nif` calls `enabled` then, on `trace`, the trace
    /// callback (`erl_trace.c` `call_enabled_tracer` + `send_to_tracer_nif_raw`).
    fn spawn_module_trace_enabled(&mut self, intent: dreamvm_bif_erlang::trace::ModuleTraceIntent) {
        let dreamvm_bif_erlang::trace::ModuleTraceIntent {
            module,
            state,
            tracee,
            tag,
            term,
            opts,
        } = intent;

        // ETF-encode the follow-on payload (the `trace/5` args) for cross-slot
        // storage in the route. Encode BEFORE consuming the VM terms for the
        // `enabled/3` args below.
        let (Ok(state_etf), Ok(tag_etf), Ok(term_etf), Ok(opts_etf)) = (
            dreamvm_etf::dream_to_etf_unindexed(&state),
            dreamvm_etf::dream_to_etf_unindexed(&tag),
            dreamvm_etf::dream_to_etf_unindexed(&term),
            dreamvm_etf::dream_to_etf_unindexed(&opts),
        ) else {
            return;
        };

        let payload = Box::new(crate::io::ModuleTracePayload {
            module: module.clone(),
            tracee: tracee.clone(),
            state: state_etf,
            tag: tag_etf,
            term: term_etf,
            opts: opts_etf,
        });

        // `enabled(Tag, State, Tracee)` -- VM-term args, valid this slot.
        let enabled_fn = erly_symbols::Atom::from_utf8(b"enabled").expect("static atom");
        let args = vec![tag, state, Term::pid(DreamPid::new(tracee))];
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
                let at = &self.env.atom_table;
                let (Ok(tag), Ok(state), Ok(term), Ok(opts)) = (
                    dreamvm_etf::etf_to_dream(&payload.tag, at),
                    dreamvm_etf::etf_to_dream(&payload.state, at),
                    dreamvm_etf::etf_to_dream(&payload.term, at),
                    dreamvm_etf::etf_to_dream(&payload.opts, at),
                ) else {
                    return;
                };
                let trace_fn = erly_symbols::Atom::from_utf8(b"trace").expect("static atom");
                let args = vec![
                    tag,
                    state,
                    Term::pid(DreamPid::new(payload.tracee)),
                    term,
                    opts,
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
                // exit arm), where the per-slot `CURRENT_VM` is cleared; install
                // this scheduler's VM so `remove_module_tracer` clears the entry
                // in the right `module_tracers` map, then restore the off-slot
                // state.
                dreamvm_bif_erlang::set_current_vm(Arc::clone(&self.env.vm_registries));
                dreamvm_bif_erlang::trace::remove_module_tracer(&mut self.kernel.table, &payload.tracee);
                dreamvm_bif_erlang::clear_current_vm();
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
    pub(super) fn route_transient_apply_result(&mut self, pid: &ErlPid, result: Term) {
        if self.io.apply_result_routes.is_empty() {
            return;
        }
        if let Some(route) = self.io.apply_result_routes.remove(pid) {
            self.deliver_apply_outcome(route, result);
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
    fn deliver_apply_outcome(&mut self, route: crate::io::ApplyResultRoute, result: Term) {
        match route {
            crate::io::ApplyResultRoute::Device { device_pid, token } => {
                self.deliver_apply_result(device_pid, token, result);
            }
            crate::io::ApplyResultRoute::Native { reply } => {
                match dreamvm_etf::dream_to_etf_unindexed(&result) {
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

    fn continue_fiber_after_resolver(
        &mut self,
        payload: crate::io::FiberResolverPayload,
        result: Term,
    ) {
        let crate::io::FiberResolverPayload { fiber, operation } = payload;
        if !matches!(
            self.kernel.table.get(&fiber).and_then(|process| process.fiber_park()),
            Some(FiberPark::ResolverPending { .. })
        ) {
            return;
        }
        let resolved = match result.view() {
            ReprView::Pid(pid) => Some(Term::pid(DreamPid::new(pid.inner().clone()))),
            _ => None,
        };
        match (operation, resolved) {
            (crate::io::FiberResolvedOperation::Send { msg }, Some(destination)) => {
                let msg = msg.into_term();
                self.emit_native_send_trace(&fiber, destination.clone(), msg.clone());
                let _ = self
                    .kernel.table
                    .deliver_send(&fiber, &destination, &msg, true);
                if let Some(process) = self.kernel.table.get_mut(&fiber) {
                    process.set_fiber_park(FiberPark::Deliver(FiberDeliver::EffectDone));
                }
            }
            (crate::io::FiberResolvedOperation::Send { .. }, None) => {
                if let Some(process) = self.kernel.table.get_mut(&fiber) {
                    process.set_fiber_park(FiberPark::Deliver(
                        FiberDeliver::EffectUnroutable,
                    ));
                }
            }
            (
                crate::io::FiberResolvedOperation::Call { req, deadline_ms },
                Some(destination),
            ) => {
                self.apply_fiber_gen_call(&fiber, destination, req.into_term(), deadline_ms);
            }
            (crate::io::FiberResolvedOperation::Call { .. }, None) => {
                if let Some(process) = self.kernel.table.get_mut(&fiber) {
                    process.set_fiber_park(FiberPark::Deliver(FiberDeliver::CallNoProc));
                }
            }
        }
        self.kernel.table.publish_pending_trap(&fiber);
    }

    /// Route a transient applier's raised exception without first collapsing
    /// it into OTP `catch`'s `{'EXIT', Reason}` shape. Eval callers receive the
    /// class, reason, and stacktrace separately; legacy apply consumers retain
    /// their existing catch-shaped result.
    pub(super) fn route_transient_apply_exception(
        &mut self,
        pid: &ErlPid,
        class: ExceptionClass,
        reason: Term,
        stacktrace: Term,
        caught_reason: Term,
    ) {
        if self.io.apply_result_routes.is_empty() {
            return;
        }
        let Some(route) = self.io.apply_result_routes.remove(pid) else {
            return;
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
    }

    fn deliver_fiber_eval_return(&mut self, fiber: ErlPid, result: Term) {
        let Some(deadline_ms) = self.fiber_eval_deadline(&fiber) else {
            return;
        };
        self.kernel.table.clear_fiber_wake(&fiber);
        if let Some(process) = self.kernel.table.get_mut(&fiber) {
            let outcome = if dreamvm_timer::now_ms() >= deadline_ms {
                FiberPark::Deliver(FiberDeliver::EvalTimedOut)
            } else {
                FiberPark::Deliver(FiberDeliver::EvalReturn(
                    dreamvm_term::OffHeapTerm::detach(&result),
                ))
            };
            process.set_fiber_park(outcome);
        }
        self.kernel.table.publish_pending_trap(&fiber);
    }

    fn deliver_fiber_eval_raise(
        &mut self,
        fiber: ErlPid,
        class: ExceptionClass,
        reason: Term,
        stacktrace: Term,
    ) {
        let Some(deadline_ms) = self.fiber_eval_deadline(&fiber) else {
            return;
        };
        self.kernel.table.clear_fiber_wake(&fiber);
        if let Some(process) = self.kernel.table.get_mut(&fiber) {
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
        }
        self.kernel.table.publish_pending_trap(&fiber);
    }

    fn fiber_eval_deadline(&self, fiber: &ErlPid) -> Option<u64> {
        match self.kernel.table.get(fiber)?.fiber_park()? {
            FiberPark::EvalPending { deadline_ms, .. } => Some(*deadline_ms),
            _ => None,
        }
    }

    /// Deliver an eval runner's outcome `{Ref, Outcome}` through its channel
    /// alias to the waiting off-VM caller (v0.8 C3). Taking the channel alias IS
    /// the unregister, so a runner that finishes after cancellation (which
    /// already took the alias) drops silently -- BEAM-faithful reply-to-a-spent-
    /// alias hygiene. Clears the `eval_runners` bookkeeping for a normally
    /// completing runner (a no-op after a cancel already removed it).
    ///
    /// The reply term is detached off-heap before it crosses the channel to the
    /// off-VM caller's thread (the boundary-detach discipline the alias
    /// resolution point itself follows).
    fn deliver_eval_return(&mut self, alias: ErlRef, result: Term) {
        let outcome = Term::tuple(vec![self.intern_atom("return"), result]);
        self.deliver_eval_outcome(alias, outcome);
    }

    fn deliver_eval_raise(
        &mut self,
        alias: ErlRef,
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

    fn deliver_eval_outcome(&mut self, alias: ErlRef, outcome: Term) {
        self.io.eval_runners.remove(&alias);
        let alias_term = Term::reference(DreamRef::new(alias.clone()));
        let reply = Term::tuple(vec![alias_term, outcome]);
        #[cfg(feature = "unsafe-arena")]
        let reply = reply.copy_into(&mut dreamvm_term::Arena::off_heap());
        if let Some(sender) = self.kernel.table.take_channel_alias(&alias) {
            sender.send(reply);
        }
    }

    /// Build `{'$file_io_apply_result', token, result}` and deliver it into the
    /// device pid's mailbox; the `FileDeviceDriver` drains it next slot and
    /// resumes the suspended get_until loop.
    ///
    /// The message must be heap-independent: the device reads it on a LATER slot,
    /// after this slot's process arena may have collected (the same C4 escape the
    /// message-send seam makes -- `Mailbox::push` stores the term verbatim, so
    /// the caller owns the off-heaping).
    fn deliver_apply_result(&mut self, device_pid: ErlPid, token: u64, result: Term) {
        let msg = Term::tuple(vec![
            self.intern_atom("$file_io_apply_result"),
            Term::int(token as i64),
            result,
        ]);
        #[cfg(feature = "unsafe-arena")]
        let msg = msg.copy_into(&mut dreamvm_term::Arena::off_heap());
        // A dropped device (closed before the result arrived) is a benign no-op:
        // `send` returns false and the result is discarded.
        self.kernel.table.send(&device_pid, msg);
    }

    /// Apply a [`HostOp::Send`] through the ordinary process-send route.
    ///
    /// Native effects act on behalf of the process named by `from`. Using
    /// `deliver_send` preserves its send tracing and sequence-trace token while
    /// routing local pids, registered names, aliases, and migrated processes to
    /// their current owner. Remote targets enter the same distribution queue as
    /// a BEAM `!` operation.
    fn apply_host_send(&mut self, from: ErlPid, dest: SendDest, msg: Term) {
        let target = match dest {
            SendDest::LocalPid(pid) | SendDest::RemotePid(pid) => {
                Term::pid(DreamPid::new(pid))
            }
            SendDest::LocalName(name) => Term::atom(name),
            SendDest::RemoteName { node, name } => {
                Term::tuple2(Term::atom(name), Term::atom(node))
            }
            SendDest::AliasRef { alias_ref, .. } | SendDest::LocalAliasRef { alias_ref } => {
                Term::reference(DreamRef::new(alias_ref))
            }
        };
        self.emit_native_send_trace(&from, target.clone(), msg.clone());
        let _ = self.kernel.table.deliver_send(&from, &target, &msg, true);
    }

    fn apply_process_monitor(
        &mut self,
        watcher: &ErlPid,
        target: &ErlPid,
        ref_: ErlRef,
    ) -> Result<ProcessEffectOutcome, ProcessEffectError> {
        if self.kernel.table.is_local_node(target.node()) {
            let target = self
                .kernel
                .table
                .canonical_local_pid(target)
                .expect("local node has a canonical pid")
                .into_owned();
            let routed = (!self.kernel.table.home_is_local(&target)
                && self
                    .kernel.table
                    .try_route_cross_sched(CrossSchedSignal::Monitor {
                        target: DreamPid::new(target.clone()),
                        from: DreamPid::new(watcher.clone()),
                        mref: DreamRef::new(ref_.clone()),
                    }))
                || self
                    .kernel.table
                    .route_delivery_via_directory(CrossSchedSignal::Monitor {
                        target: DreamPid::new(target.clone()),
                        from: DreamPid::new(watcher.clone()),
                        mref: DreamRef::new(ref_.clone()),
                    });
            if routed {
                if let Some(process) = self.kernel.table.get_mut(watcher) {
                    process
                        .rare_mut()
                        .monitors_out
                        .insert(ref_, target.clone());
                }
                return Ok(ProcessEffectOutcome::Done);
            }
            if self
                .kernel.table
                .monitor(watcher, &target, ref_.clone())
                .is_none()
            {
                self.kernel.table
                    .deliver_immediate_pid_down(watcher, &ref_, &target);
            }
            return Ok(ProcessEffectOutcome::Done);
        }
        if !self.kernel.table.has_distribution_identity() {
            return Err(ProcessEffectError::RemoteUnsupported);
        }

        if let Some(process) = self.kernel.table.get_mut(watcher) {
            process
                .rare_mut()
                .monitors_out
                .insert(ref_.clone(), target.clone());
        }
        self.kernel.table.pending_dist_monitors.push(PendingDistMonitor {
            target_node: target.node().as_str().to_owned(),
            watcher: watcher.clone(),
            target: target.clone(),
            ref_,
            watched_name: None,
        });
        dreamvm_bif_erlang::lifecycle::enqueue_auto_connect(target.node().as_str());
        Ok(ProcessEffectOutcome::Done)
    }

    fn apply_process_demonitor(&mut self, watcher: &ErlPid, ref_: ErlRef) -> bool {
        let target = self.kernel.table.get(watcher).and_then(|process| {
            process
                .rare_opt()
                .and_then(|rare| rare.monitors_out.get(&ref_).cloned())
        });
        let Some(target) = target else {
            return false;
        };

        if !self.kernel.table.is_local_node(target.node()) {
            self.kernel.table
                .pending_dist_demonitors
                .push(PendingDistDemonitor {
                    target_node: target.node().as_str().to_owned(),
                    watcher: watcher.clone(),
                    target: target.clone(),
                    ref_: ref_.clone(),
                    watched_name: None,
                });
        } else if !self.kernel.table.home_is_local(&target) {
            self.kernel.table
                .try_route_cross_sched(CrossSchedSignal::Demonitor {
                    target: DreamPid::new(target.clone()),
                    mref: DreamRef::new(ref_.clone()),
                });
        }
        self.kernel.table
            .demonitor(watcher, &target, &MonitorRef(ref_), false)
    }

    fn apply_process_link(
        &mut self,
        from: &ErlPid,
        to: &ErlPid,
    ) -> Result<ProcessEffectOutcome, ProcessEffectError> {
        if !self.kernel.table.is_alive(from) {
            return Err(ProcessEffectError::ProcessGone);
        }
        if self.kernel.table.is_local_node(to.node()) {
            let to = self
                .kernel
                .table
                .canonical_local_pid(to)
                .expect("local node has a canonical pid")
                .into_owned();
            let routed_link = CrossSchedSignal::Link {
                target: DreamPid::new(to.clone()),
                from: DreamPid::new(from.clone()),
            };
            if self
                .kernel
                .table
                .route_delivery_via_directory(routed_link.clone())
                || self.kernel.table.try_route_cross_sched(routed_link)
            {
                if let Some(process) = self.kernel.table.get_mut(from) {
                    let rare = process.rare_mut();
                    rare.links.insert(to.clone());
                    rare.links_unlinking.remove(&to);
                }
                return Ok(ProcessEffectOutcome::Done);
            }
            return if self.kernel.table.link(from, &to) {
                Ok(ProcessEffectOutcome::Done)
            } else {
                Err(ProcessEffectError::NoProcess)
            };
        }
        if !self.kernel.table.has_distribution_identity() {
            return Err(ProcessEffectError::RemoteUnsupported);
        }

        if let Some(process) = self.kernel.table.get_mut(from) {
            let rare = process.rare_mut();
            rare.links.insert(to.clone());
            rare.links_unlinking.remove(to);
        }
        self.kernel.table.pending_dist_links.push(PendingDistLink {
            target_node: to.node().as_str().to_owned(),
            local: from.clone(),
            remote: to.clone(),
        });
        Ok(ProcessEffectOutcome::Done)
    }

    /// Validate an async link without publishing either half.
    fn validate_process_link(
        &self,
        from: &ErlPid,
        to: &ErlPid,
    ) -> Result<ProcessEffectOutcome, ProcessEffectError> {
        if !self.kernel.table.is_alive(from) {
            return Err(ProcessEffectError::ProcessGone);
        }
        if self.kernel.table.is_local_node(to.node()) {
            return if self.kernel.table.is_alive_observed(to) {
                let to = self
                    .kernel
                    .table
                    .canonical_local_pid(to)
                    .expect("local node has a canonical pid");
                let commit = from != to.as_ref()
                    && self
                        .kernel
                        .table
                        .get(from)
                        .and_then(|process| process.rare_opt())
                        .is_none_or(|rare| !rare.links.contains(to.as_ref()));
                Ok(ProcessEffectOutcome::LinkPrepared { commit })
            } else {
                Err(ProcessEffectError::NoProcess)
            };
        }
        if self.kernel.table.has_distribution_identity() {
            let commit = self
                .kernel
                .table
                .get(from)
                .and_then(|process| process.rare_opt())
                .is_none_or(|rare| !rare.links.contains(to));
            Ok(ProcessEffectOutcome::LinkPrepared { commit })
        } else {
            Err(ProcessEffectError::RemoteUnsupported)
        }
    }

    /// Publish a validated link without another fallible acknowledgement.
    fn commit_process_link(&mut self, from: &ErlPid, to: &ErlPid) {
        if self.kernel.table.is_local_node(to.node())
            && !self.kernel.table.is_alive_observed(to)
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

    fn publish_link_noproc(&mut self, from: &ErlPid, to: &ErlPid) {
        if let Some(process) = self.kernel.table.get_mut(from) {
            process.rare_mut().links.insert(to.clone());
            process.push_signal(Signal::Exit {
                from: DreamPid::new(to.clone()),
                reason: ExitReason::Abnormal(Term::atom(Atom::known("noproc"))),
                link_exit: true,
                normal_kills: false,
                trace_token: None,
                priority: false,
            });
            if process.wake_eligible() || process.status == ProcessStatus::TrapWaiting {
                self.kernel.table.pending_wakeups.push(from.clone());
            }
        }
    }

    fn apply_process_unlink(
        &mut self,
        from: &ErlPid,
        to: &ErlPid,
    ) -> Result<ProcessEffectOutcome, ProcessEffectError> {
        if !self.kernel.table.is_alive(from) {
            return Err(ProcessEffectError::ProcessGone);
        }
        if self.kernel.table.is_local_node(to.node()) {
            let to = self
                .kernel
                .table
                .canonical_local_pid(to)
                .expect("local node has a canonical pid")
                .into_owned();
            let linked = self
                .kernel.table
                .get(from)
                .and_then(|process| process.rare_opt())
                .is_some_and(|rare| rare.links.contains(&to));
            let unlinking = self
                .kernel.table
                .get(from)
                .and_then(|process| process.rare_opt())
                .is_some_and(|rare| rare.links_unlinking.contains_key(&to));
            if linked && !unlinking && !self.kernel.table.home_is_local(&to) {
                let id = self
                    .kernel.table
                    .get(from)
                    .expect("live process has a table entry")
                    .next_unlink_id();
                if self
                    .kernel.table
                    .try_route_cross_sched(CrossSchedSignal::Unlink {
                        target: DreamPid::new(to.clone()),
                        from: DreamPid::new(from.clone()),
                        id,
                    })
                {
                    if let Some(process) = self.kernel.table.get_mut(from) {
                        process
                            .rare_mut()
                            .links_unlinking
                            .insert(to.clone(), id);
                    }
                    return Ok(ProcessEffectOutcome::Done);
                }
            }
            let _ = self.kernel.table.unlink(from, &to);
            return Ok(ProcessEffectOutcome::Done);
        }
        if !self.kernel.table.has_distribution_identity() {
            return Err(ProcessEffectError::RemoteUnsupported);
        }

        let Some(process) = self.kernel.table.get(from) else {
            return Err(ProcessEffectError::ProcessGone);
        };
        let Some(rare) = process.rare_opt() else {
            return Ok(ProcessEffectOutcome::Done);
        };
        if !rare.links.contains(to) || rare.links_unlinking.contains_key(to) {
            return Ok(ProcessEffectOutcome::Done);
        }
        let id = process.next_unlink_id();
        if let Some(process) = self.kernel.table.get_mut(from) {
            process
                .rare_mut()
                .links_unlinking
                .insert(to.clone(), id);
        }
        self.kernel.table.pending_dist_unlinks.push(PendingDistUnlink {
            target_node: to.node().as_str().to_owned(),
            id,
            local: from.clone(),
            remote: to.clone(),
        });
        Ok(ProcessEffectOutcome::Done)
    }

    /// Validate a deferred monitor without making it observable.
    fn validate_host_monitor(
        &self,
        from: &ErlPid,
        target: &HostMonitorTarget,
    ) -> Result<ProcessEffectOutcome, ProcessEffectError> {
        if !self.kernel.table.is_alive(from) {
            return Err(ProcessEffectError::ProcessGone);
        }
        match target {
            HostMonitorTarget::Pid(pid)
                if !self.kernel.table.is_local_node(pid.node())
                    && !self.kernel.table.has_distribution_identity() =>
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
        from: ErlPid,
        target: HostMonitorTarget,
        ref_: ErlRef,
        ack: Option<ProcessEffectAck>,
    ) {
        if !self.kernel.table.is_alive(&from) {
            if let Some(ack) = ack {
                ack.complete(Err(ProcessEffectError::ProcessGone));
            }
            return;
        }
        match target {
            HostMonitorTarget::Pid(target_pid) => {
                let outcome = self.apply_process_monitor(&from, &target_pid, ref_);
                if let Some(ack) = ack {
                    ack.complete(outcome);
                }
                return;
            }
            HostMonitorTarget::Name(name) => {
                // Local registered name (the seam's MonitorTarget::Name is
                // always local -- remote named monitoring is a distribution op,
                // not a substrate op). ADR 0015 C10 / C5 GAP 2: the DOWN object
                // for a name-target monitor is `{Name, node()}`, not the
                // resolved pid, and an unregistered name fires a synchronous
                // `DOWN(noproc)` (OTP `erts_monitor` resolves the name at
                // monitor-creation time and delivers the noproc DOWN on a miss).
                let name_idx = AtomIndex::pack(name, 0, 0);
                if !self.kernel.table.monitor_by_name(&from, &name_idx, ref_.clone()) {
                    // Unregistered (or raced-to-exit) name: deliver the
                    // synchronous noproc DOWN carrying the `{Name, node()}`
                    // object + wake the watcher.
                    self.kernel.table
                        .deliver_immediate_named_down(&from, &ref_, &name_idx, "noproc");
                }
            }
        }
        if let Some(ack) = ack {
            ack.complete(Ok(ProcessEffectOutcome::Done));
        }
    }

    /// Apply a [`HostOp::Demonitor`].
    ///
    /// The host holds only the monitor `ref_` (the trait is `demonitor(from,
    /// ref)`); the local `ProcessTable::demonitor` primitive needs the target
    /// pid. Resolve the target from the observer's `monitors_out[ref]`. If the
    /// observer no longer holds the ref (already demonitored / observer gone),
    /// it is a no-op locally. A remote target routes onto the dist-demonitor
    /// queue before the observer-side record is removed.
    fn apply_host_demonitor(
        &mut self,
        from: ErlPid,
        ref_: ErlRef,
        ack: Option<ProcessEffectAck>,
    ) {
        if !self.kernel.table.is_alive(&from) {
            if let Some(ack) = ack {
                ack.complete(Err(ProcessEffectError::ProcessGone));
            }
            return;
        }
        let active = self.apply_process_demonitor(&from, ref_);
        if let Some(ack) = ack {
            ack.complete(Ok(ProcessEffectOutcome::Demonitored(active)));
        }
    }

    /// Apply a batch of [`DistEvent`]s to the local `ProcessTable`.
    ///
    /// This is the scheduler-drain half of the task-#5 collect+apply split.
    /// The dist coordinator calls `collect_dist_events` to push events onto a
    /// `DistInboxSender` without touching the `ProcessTable`; the scheduler
    /// calls this method at slot entry (chunk 3+) to perform all `ProcessTable`
    /// mutations.
    ///
    /// At chunk 2 this method was also called directly by the node coordinator's
    /// `poll_all` compatibility path via `process_table_mut()`. In chunk 3 the
    /// primary call site moves to `Self::drain_dist_inbox` (slot entry).
    /// The `&mut ProcessTable` compat path in `DreamNode::poll_all` remains
    /// as bridge state until chunk 4 removes it.
    ///
    /// # Q1 -- noproc MONITOR_P_EXIT reply
    ///
    /// When a `MonitorP` event finds the target pid absent, OTP replies with
    /// `DOP_MONITOR_P_EXIT reason=noproc` (`dist.c:2379-2412`). The scheduler
    /// cannot send wire-level control messages directly (no socket handle). At
    /// chunk 2, `apply_events_to_table` in `dreamvm-distribution` (layer 8)
    /// still handles the noproc reply in the `route_events` path. This method
    /// handles only the pure `ProcessTable` mutations; noproc reply generation
    /// via the scheduler-only path is deferred to chunk 4.
    ///
    /// # Q3 -- DEMONITOR_P async window
    ///
    /// OTP also has an async window between a peer sending `DEMONITOR_P` and
    /// the target draining the signal (demonitor is async at the target's
    /// signal drain in OTP). DREAM-faithful: a spurious DOWN arriving in this
    /// window is silently ignored by the local monitor-resolve logic (unknown
    /// ref -> drop). Confirmed BEAM-compat.
    #[cfg_attr(feature = "unsafe-arena", allow(unsafe_code))]
    pub fn apply_dist_events(&mut self, events: Vec<DistEvent>) {
        use dreamvm_process::signal_queue::Signal;

        for event in events {
            // The distribution coordinator's initial shard choice races process
            // migration. Re-resolve at the owning-scheduler boundary and forward
            // the complete event -- including trace tokens and detached payloads
            // -- before materializing any process-local terms. The destination
            // repeats this check, so a second migration cannot strand the event.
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
                    self.kernel.table
                        .deliver_external_user(
                            to.inner(),
                            msg.into_term(),
                            trace_token.map(dreamvm_term::OffHeapTerm::into_term),
                        );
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
                        self.kernel.table.whereis_name(&name_idx)
                    else {
                        continue;
                    };
                    // `target` from `RegName::Pid` is `erly_symbols::Pid`.
                    //
                    // Inbound dist `DOP_REG_SEND` (op 6) / `DOP_REG_SEND_TT` (op 16)
                    // is a USER message: `deliver_external_user` INSTALLS the carried
                    // `_TT` token and RESETS on the tokenless (`NIL`) plain send --
                    // the receiver never PRESERVES for a user message (#96a).
                    self.kernel.table.deliver_external_user(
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
                    // Already stripped at collect time; unwrap wrapper only.
                    let key = to.into_inner();
                    if let Some(proc) = self.kernel.table.get_mut(&key) {
                        proc.push_signal(signal);
                        self.kernel.table.pending_wakeups.push(key);
                    }
                }

                DistEvent::Link { to, from } => {
                    // `Signal::Link.from` is `dreamvm_term::Pid`.
                    let signal = Signal::Link { from: from.clone() };
                    // Already stripped at collect time; unwrap wrapper only.
                    let key = to.into_inner();
                    if let Some(proc) = self.kernel.table.get_mut(&key) {
                        proc.push_signal(signal);
                        self.kernel.table.pending_wakeups.push(key);
                    } else {
                        // OTP `dist.c`'s DOP_LINK arm replies with `noproc` when
                        // the local target is already gone and retires the exact
                        // connection-owned link entry.
                        self.kernel.table.pending_dist_relationship_noprocs.push(
                            PendingDistRelationshipNoproc::Link {
                                local: key,
                                remote: from.into_inner(),
                            },
                        );
                    }
                }

                DistEvent::MonitorP { to, ref_, by } => {
                    // Already stripped at collect time; unwrap wrapper only.
                    let key = to.into_inner();
                    if let Some(proc) = self.kernel.table.get_mut(&key) {
                        // Live target: deliver Signal::Monitor.
                        // `Signal::Monitor.ref_id` is `erly_symbols::Ref`;
                        // `Signal::Monitor.by` is `dreamvm_term::Pid`.
                        let signal = Signal::Monitor {
                            ref_id: ref_.into_inner(),
                            by,
                        };
                        proc.push_signal(signal);
                        self.kernel.table.pending_wakeups.push(key);
                    } else {
                        // Noproc: target is absent.  OTP replies immediately with
                        // `DOP_MONITOR_P_EXIT reason=noproc` (`dist.c:2379-2412`)
                        // so the remote `monitor/2` resolves instead of hanging.
                        // Park the reply; the daemon drains it via
                        // `take_pending_dist_replies` and routes it through
                        // `DreamNode::send_monitor_p_exit_noproc` (Q1, chunk 4a).
                        let peer_node = by.inner().node().as_str().to_owned();
                        self.io.pending_dist_replies.push(NoprocReply {
                            peer_node,
                            watcher: by.into_inner(),
                            to: key,
                            ref_: ref_.into_inner(),
                            // Pid-target monitor: the watched slot is the `to`
                            // pid, not a name.
                            watched_name: None,
                        });
                    }
                }

                DistEvent::DemonitorP { to, ref_ } => {
                    // Already stripped at collect time; unwrap wrapper only.
                    let key = to.into_inner();
                    if let Some(proc) = self.kernel.table.get_mut(&key) {
                        // Keep monitor and demonitor in the target's signal
                        // order. The monitor may still be queued even though
                        // its wire event was drained first; mutating
                        // `monitors_in` here would let that older signal
                        // recreate the relationship after cancellation.
                        proc.push_signal(Signal::Demonitor {
                            ref_id: ref_.into_inner(),
                        });
                        self.kernel.table.pending_wakeups.push(key);
                    }
                }

                // OTP's inbound registered-name monitor is keyed by ref and
                // remains attached to the process selected at monitor time.
                DistEvent::DemonitorPName { name: _, ref_ } => {
                    let Some(target) = self
                        .kernel.table
                        .cancel_inbound_dist_name_monitor(ref_.inner())
                    else {
                        continue;
                    };
                    if let Some(proc) = self.kernel.table.get_mut(&target) {
                        proc.push_signal(Signal::Demonitor {
                            ref_id: ref_.into_inner(),
                        });
                        self.kernel.table.pending_wakeups.push(target);
                    }
                }

                DistEvent::MonitorPExit {
                    recipient,
                    ref_,
                    from,
                    reason,
                } => {
                    let ref_ = self
                        .kernel
                        .table
                        .localize_ref_for_lookup(ref_.inner())
                        .into_owned();
                    let reason = reason.into_term();
                    let DistMonitorRecipient::Process(to) = recipient else {
                        self.kernel
                            .table
                            .complete_channel_alias_server_down(&ref_, reason);
                        continue;
                    };
                    // Already stripped at collect time; unwrap wrapper only.
                    let key = to.into_inner();
                    if let Some(proc) = self.kernel.table.get_mut(&key) {
                        let object = match from {
                            DistMonitorObject::Pid(pid) => MonitorObject::Pid(pid),
                            DistMonitorObject::Name(_) => {
                                let Some((name, node)) = proc
                                    .rare_opt()
                                    .and_then(|rare| rare.name_monitors_out.get(&ref_))
                                    .cloned()
                                else {
                                    continue;
                                };
                                MonitorObject::Name { name, node }
                            }
                        };
                        let signal = Signal::Down {
                            ref_id: ref_,
                            object,
                            reason,
                        };
                        proc.push_signal(signal);
                        self.kernel.table.pending_wakeups.push(key);
                    }
                }

                DistEvent::Unlink { to, from, id } => {
                    // `Signal::Unlink.from` is `dreamvm_term::Pid`.
                    // Pass the distribution id through so drain_signals can ack.
                    let signal = Signal::Unlink {
                        from: from.clone(),
                        id,
                    };
                    // Already stripped at collect time; unwrap wrapper only.
                    let key = to.clone().into_inner();
                    if let Some(proc) = self.kernel.table.get_mut(&key) {
                        proc.push_signal(signal);
                        self.kernel.table.pending_wakeups.push(key.clone());
                        if id != 0 {
                            // UNLINK_ID_ACK reply: generated by the layer-8 path
                            // (`apply_events_to_table`). The scheduler-only path
                            // (chunk 3+) will queue the reply. For now it is
                            // handled by the route_events fallback (Q2 compat).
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
                    let key = to.into_inner();
                    if let Some(proc) = self.kernel.table.get_mut(&key) {
                        proc.push_signal(signal);
                        self.kernel.table.pending_wakeups.push(key);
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
                    let key = to.into_inner();
                    if let Some(proc) = self.kernel.table.get_mut(&key) {
                        proc.push_signal(signal);
                        self.kernel.table.pending_wakeups.push(key);
                    }
                    // Dead pid: silent drop per OTP.
                }

                // MonitorPName -- DOP_MONITOR_P targeting a registered name.
                // Resolve the name; deliver Signal::Monitor or queue noproc.
                //
                // OTP: dist.c:2375-2412 (`is_atom(watched)` branch).
                DistEvent::MonitorPName { name, ref_, by } => {
                    // For a name-target monitor the wire noproc reply must name
                    // the *watched name* in the `Watched` slot (OTP `dist.c:2407`
                    // -- `watched` is the atom from the `is_atom(watched)` branch
                    // at 2367-2371), so the remote watcher delivers the immediate
                    // DOWN as `{Name, Node}`. `NoprocReply.to` is unused once
                    // `watched_name` is set; pass a sentinel pid for the field.
                    let sentinel_pid = || {
                        erly_symbols::Pid::new(
                            "nonode@nohost"
                                .parse::<erly_symbols::Atom>()
                                .expect("static atom"),
                            0,
                            0,
                            0,
                        )
                    };
                    let peer_node = by.inner().node().as_str().to_owned();
                    let watcher_erl = by.inner().clone();
                    let noproc_reply = |to: erly_symbols::Pid| crate::NoprocReply {
                        peer_node: peer_node.clone(),
                        watcher: watcher_erl.clone(),
                        to,
                        ref_: ref_.clone().into_inner(),
                        watched_name: Some(name.clone()),
                    };
                    let Some(name_idx) = self.env.atom_table.by_name(&name) else {
                        // Name not interned: cannot be registered -> noproc.
                        self.io
                            .pending_dist_replies
                            .push(noproc_reply(sentinel_pid()));
                        continue;
                    };
                    let target_pid_opt = match self.kernel.table.whereis_name(&name_idx) {
                        Some(dreamvm_process::RegName::Pid(p)) => Some(p),
                        _ => None,
                    };
                    match target_pid_opt {
                        Some(target) => {
                            let peer_node = by.inner().node().as_str().to_owned();
                            let routed_monitor = CrossSchedSignal::Monitor {
                                target: DreamPid::new(target.clone()),
                                from: by.clone(),
                                mref: ref_.clone(),
                            };
                            let routed = (!self.kernel.table.home_is_local(&target)
                                && self
                                    .kernel
                                    .table
                                    .try_route_cross_sched(routed_monitor.clone()))
                                || self
                                    .kernel
                                    .table
                                    .route_delivery_via_directory(routed_monitor);
                            if routed {
                                // Registered names are node-global, so the name
                                // can resolve to a process owned by a sibling
                                // scheduler. Keep the connection-side binding on
                                // this scheduler (the distribution connection's
                                // owner), while the ordered monitor signal takes
                                // the ordinary cross-scheduler delivery path.
                                self.kernel.table.bind_inbound_dist_name_monitor(
                                    peer_node,
                                    ref_.inner().clone(),
                                    target,
                                );
                            } else if let Some(proc) = self.kernel.table.get_mut(&target) {
                                let signal = Signal::Monitor {
                                    ref_id: ref_.clone().into_inner(),
                                    by,
                                };
                                proc.push_signal(signal);
                                self.kernel.table.pending_wakeups.push(target.clone());
                                self.kernel.table.bind_inbound_dist_name_monitor(
                                    peer_node,
                                    ref_.inner().clone(),
                                    target,
                                );
                            } else {
                                // Name resolved but process gone: noproc.
                                self.io.pending_dist_replies.push(noproc_reply(target));
                            }
                        }
                        None => {
                            // Unregistered name or port target: noproc.
                            self.io
                                .pending_dist_replies
                                .push(noproc_reply(sentinel_pid()));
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
                } => {
                    let Some(name_idx) = self.env.atom_table.by_name(&name) else {
                        continue; // name never interned: drop
                    };
                    let Some(dreamvm_process::RegName::Pid(target)) =
                        self.kernel.table.whereis_name(&name_idx)
                    else {
                        continue; // unregistered name or port target: drop
                    };
                    let exit_reason = term_to_exit_reason_sched(reason_term.into_term());
                    let signal = Signal::Exit {
                        from,
                        reason: exit_reason,
                        link_exit: false, // ALTACT exit is a direct exit/2
                        normal_kills: false,
                        trace_token: None,
                        // RegExit (name-targeted exit) is a plain EXIT2; the prio
                        // bit is not read for a name-targeted exit.
                        priority: false,
                    };
                    if let Some(proc) = self.kernel.table.get_mut(&target) {
                        proc.push_signal(signal);
                        self.kernel.table.pending_wakeups.push(target);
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
                } => {
                    let alias_inner = alias.into_inner();
                    let Some(owner) = self.kernel.table.resolve_alias(&alias_inner) else {
                        continue; // alias deregistered / unaliased: no-op
                    };
                    // EEP-76: honour the wire prio bit ONLY when the resolved
                    // alias is an active priority alias (OTP's receiver-side
                    // `prio & ERTS_ML_FLG_PRIO_ALIAS` gate,
                    // `erl_proc_sig_queue.c:4670`) -- the exit-signal twin of the
                    // AliasSend priority gate below.
                    let is_prio = priority && self.kernel.table.is_priority_alias(&alias_inner);
                    let exit_reason = term_to_exit_reason_sched(reason_term.into_term());
                    let signal = Signal::Exit {
                        from,
                        reason: exit_reason,
                        link_exit: false, // ALTACT exit is a direct exit/2
                        normal_kills: false,
                        trace_token: None,
                        priority: is_prio,
                    };
                    if let Some(proc) = self.kernel.table.get_mut(&owner) {
                        proc.push_signal(signal);
                        self.kernel.table.pending_wakeups.push(owner);
                    }
                }

                // AliasSend -- deliver a message via a process or off-VM
                // channel alias.
                //
                // Resolve `alias` in `ProcessTable::alias_table`; deliver to the
                // owning pid.  Silent drop when the alias is absent (deregistered
                // via `erlang:unalias/1` or demonitor-with-flush), matching OTP
                // `erts_proc_sig_send_alias_msg` semantics.
                //
                // OTP citation: `dist.c:2555-2576`.
                DistEvent::AliasSend {
                    alias,
                    msg,
                    priority,
                } => {
                    let alias_inner = alias.into_inner();
                    // EEP-76: priority only when the wire flag was set AND the
                    // resolved alias is an active priority alias (OTP's
                    // `prio & ERTS_ML_FLG_PRIO_ALIAS` receiver-side gate).
                    let is_prio = priority && self.kernel.table.is_priority_alias(&alias_inner);
                    let msg = msg.into_term();
                    if let Some(owner) = self.kernel.table.resolve_alias(&alias_inner) {
                        self.kernel.table
                            .deliver_external_prio(&owner, msg, is_prio);
                    } else if let Some(sender) = self.kernel.table.take_channel_alias(&alias_inner) {
                        sender.send(msg);
                    }
                    // Alias absent or owner dead: silent drop. A channel alias
                    // is one-shot, so a late second reply follows that path.
                }

                // NodeUp -- deliver {nodeup, Node} / {nodeup, Node, Info} to
                // every process whose monitor_nodes_count is non-zero.
                //
                // This is the scheduler-side counterpart of the deleted
                // `DreamNode::drain_pending_nodeups` (task #5 chunk 3b):
                // the node coordinator pushes DistEvent::NodeUp when a peer
                // joins, and the scheduler fan-out fires at slot entry.
                //
                // OTP citation: `net_kernel.erl::mark_nodeup_send` fans
                // `{nodeup, Node, Info}` to each monitor_nodes/2 subscriber.
                DistEvent::NodeUp {
                    node,
                    connection_id,
                    is_hidden,
                } => {
                    apply_nodeup_to_subscribers(
                        &node,
                        connection_id,
                        is_hidden,
                        &mut self.kernel.table,
                        &self.env.atom_table,
                    );
                    // ADR 0015 C11: also forward the event into the net_kernel
                    // host's mailbox (additive; a no-op when no host is
                    // registered).
                    forward_node_event_to_net_kernel(
                        &node,
                        true,
                        "",
                        &mut self.kernel.table,
                        &self.env.atom_table,
                    );
                }

                // NodeDown -- synthesize EXIT signals (links), DOWN signals
                // (local-origin monitors), and {nodedown, Node} deliveries
                // (monitor_nodes subscribers).
                //
                // This is the scheduler-side counterpart of the deleted
                // `DreamNode::nodedown_fanout` / `deliver_nodedown_to_subscribers`
                // (task #5 chunk 3b): the node coordinator pushes
                // DistEvent::NodeDown when a peer drops, and the scheduler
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
                    apply_nodedown_to_table(
                        &node,
                        cause,
                        is_hidden,
                        notify_node_observers,
                        link_pairs,
                        local_monitors,
                        &mut self.kernel.table,
                        &self.env.atom_table,
                    );
                    // ADR 0015 C11: forward the nodedown into the net_kernel
                    // host's mailbox carrying the wire-level cause atom (the same
                    // `nodedown_reason` the emulator subscriber fan-out uses).
                    if notify_node_observers {
                        let reason = cause.nodedown_reason_atom();
                        forward_node_event_to_net_kernel(
                            &node,
                            false,
                            reason,
                            &mut self.kernel.table,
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
                    request_id,
                    from,
                    group_leader,
                    module,
                    function,
                    args,
                    link,
                    monitor,
                    ..
                } => {
                    use dreamvm_process::{DistSpawnOutcome, PendingDistSpawnReply};

                    let peer_node = from.inner().node().as_str().to_string();
                    let from_inner = from.inner().clone();
                    let request_ref = request_id.inner().clone();

                    // Atom-table exhaustion is the one pre-spawn failure: a
                    // flooding peer cannot mint unbounded module/function atoms.
                    // OTP replies `system_limit` on `erl_create_process`
                    // failure (`dist.c:3003`); an interning failure here is the
                    // same class of resource-cap failure.
                    let (Ok(module_idx), Ok(func_idx)) = (
                        self.env.atom_table.intern(&module),
                        self.env.atom_table.intern(&function),
                    ) else {
                        self.kernel.table
                            .pending_dist_spawn_req_replies
                            .push(PendingDistSpawnReply {
                                peer_node,
                                to: from_inner,
                                request_id: request_id.into_inner(),
                                result: None,
                                error_reason: "system_limit".to_owned(),
                                link_setup: false,
                                monitor_setup: false,
                            });
                        continue;
                    };

                    let spawn_args = collect_list_terms(&args);
                    let outcome = self.kernel.table.apply_dist_spawn_request(
                        &from_inner,
                        &request_ref,
                        group_leader.into_inner(),
                        module_idx,
                        func_idx,
                        spawn_args,
                        link,
                        monitor,
                    );

                    let reply = match outcome {
                        DistSpawnOutcome::Spawned {
                            child,
                            link_setup,
                            monitor_setup,
                        } => PendingDistSpawnReply {
                            peer_node,
                            to: from_inner,
                            request_id: request_id.into_inner(),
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
                            request_id: request_id.into_inner(),
                            result: None,
                            error_reason: "system_limit".to_owned(),
                            link_setup: false,
                            monitor_setup: false,
                        },
                    };
                    self.kernel.table.pending_dist_spawn_req_replies.push(reply);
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
                    monitor,
                } => {
                    let key = to.into_inner();
                    let request_id = self
                        .kernel
                        .table
                        .localize_ref_for_lookup(request_id.inner())
                        .into_owned();

                    // Abandoned request (`erlang:spawn_request_abandon/1`): drop
                    // the reply with NO side effect -- no message, no origin
                    // monitor, no custom DOWN tag. The `rpc`/`erpc` timeout path
                    // abandons the request so the timed-out reply never reaches
                    // the caller (OTP `spawn_request_abandon/1` semantics).
                    if self
                        .kernel
                        .table
                        .take_dist_spawn_abandoned(&key, &request_id)
                    {
                        self.kernel
                            .table
                            .take_dist_spawn_reply_state(&key, &request_id);
                        continue;
                    }

                    // Look up the initiator-side reply state the BIF recorded
                    // (reply tag + reply-mode flags + monitor DOWN tag), keyed by
                    // the spawn ref. Absent -> OTP defaults (tag `spawn_reply`,
                    // both messages enabled, no custom DOWN tag).
                    let reply_state = self
                        .kernel
                        .table
                        .take_dist_spawn_reply_state(&key, &request_id);

                    // Install the initiator's local origin monitor. With the
                    // `monitor` spawn option the requester watches the new child
                    // keyed on the spawn ref; the reverse `DOP_MONITOR_P_EXIT`
                    // delivers a `Signal::Down` on the child's exit, but the
                    // interpreter gates that Down on `monitors_out` still holding
                    // the ref (the demonitor-race guard). The initiating BIF
                    // (`erts_internal:dist_spawn_request/4`) does not record the
                    // origin monitor, so without this the Down is discarded and
                    // the `[monitor]` DOWN never reaches the caller. OTP records
                    // the origin monitor optimistically at request time
                    // (`dist.c:6107`, `am_pending`); the confirming reply is the
                    // first point DREAM learns the child pid + that the monitor
                    // was actually established, so it installs `monitors_out[
                    // spawn_ref] = child` here. Only on a successful spawn whose
                    // reply set `ERTS_DIST_SPAWN_FLAG_MONITOR`.
                    if ok
                        && monitor
                        && let Some(proc) = self.kernel.table.get_mut(&key)
                    {
                        proc.rare_mut()
                            .monitors_out
                            .insert(request_id.clone(), pid.inner().clone());
                    }

                    // The `{monitor, [{tag, T}]}` custom DOWN tag: record it keyed
                    // by the spawn ref so the reverse `DOP_MONITOR_P_EXIT` Down
                    // renames `'DOWN'` -> `T`. Only on a confirmed monitored
                    // success (the monitor that will fire the DOWN).
                    if ok
                        && monitor
                        && let Some(tag) = reply_state.as_ref().and_then(|s| s.monitor_tag.clone())
                    {
                        self.kernel.table
                            .monitor_tags
                            .insert(request_id.clone(), tag);
                    }

                    // Honour the `{reply, Mode}` gating: suppress the success
                    // message under `SPAWN_NO_SMSG` (error_only/no), the error
                    // message under `SPAWN_NO_EMSG` (success_only/no). OTP
                    // `erl_proc_sig_queue.c:5784,5849` (`handle_dist_spawn_reply`).
                    let suppressed = match &reply_state {
                        Some(s) if ok => s.no_smsg,
                        Some(s) => s.no_emsg,
                        None => false,
                    };
                    if suppressed {
                        continue;
                    }

                    // Build the reply with the recorded tag (default `spawn_reply`).
                    let reply_tag = match reply_state.as_ref().map(|s| s.reply_tag.clone()) {
                        Some(t) => t.into_term(),
                        None => {
                            let Ok(idx) = self.env.atom_table.intern("spawn_reply") else {
                                continue;
                            };
                            Term::atom_indexed(idx)
                        }
                    };
                    let (Ok(ok_idx), Ok(error_idx)) = (
                        self.env.atom_table.intern("ok"),
                        self.env.atom_table.intern("error"),
                    ) else {
                        continue;
                    };

                    let msg = if ok {
                        Term::tuple(vec![
                            reply_tag,
                            Term::reference(DreamRef::new(request_id)),
                            Term::atom_indexed(ok_idx),
                            Term::pid(DreamPid::new(pid.into_inner())),
                        ])
                    } else {
                        let reason = match self.env.atom_table.intern(&error_reason) {
                            Ok(idx) => Term::atom_indexed(idx),
                            Err(_) => Term::atom_indexed(error_idx.clone()),
                        };
                        Term::tuple(vec![
                            reply_tag,
                            Term::reference(DreamRef::new(request_id)),
                            Term::atom_indexed(error_idx),
                            reason,
                        ])
                    };

                    if self.kernel.table.deliver_external(&key, msg) {
                        self.pool.wake(key);
                    }
                }

                DistEvent::BusyDistPort { sus_pid, dist_port } => {
                    // busy_dist_port system_monitor hook (busy_port chunk 4-5).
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
                        let port_term = Term::port(dist_port);
                        let msg = build_busy_port_monitor_msg(
                            sus_pid.inner(),
                            port_term,
                            true,
                            &self.env.atom_table,
                        );
                        self.kernel.table.send(&mon_pid, msg);
                        // Wake the monitor if it was parked on receive (the same
                        // park/unpark contract as the busy_port drain).
                        if self
                            .kernel.table
                            .get(&mon_pid)
                            .map(|p| p.wake_eligible())
                            .unwrap_or(false)
                        {
                            if let Some(proc) = self.kernel.table.get_mut(&mon_pid) {
                                proc.status = ProcessStatus::Runnable;
                            }
                            self.pool.wake(mon_pid);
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
                    self.kernel.table
                        .suspend_on_dist_port(sus_pid.inner(), dist_port.inner());
                }

                DistEvent::ResumeDistSenders { dist_port } => {
                    // busy_dist_port down-crossing: the peer's outbound queue
                    // drained below `+zdbbl / 2`, so EVERY sender parked on this
                    // port resumes at once (the port-keyed resume-all). Each
                    // resumed sender with no other suspend hold is flipped to
                    // Runnable and pushed onto `pending_wakeups`; the
                    // `drain_table_signal_wakeups()` later in this same slot
                    // (run_loop/mod.rs, after the inbox drain) re-enqueues them --
                    // the identical park/unpark contract the cross-scheduler
                    // `resume_process` arm uses.
                    //
                    // OTP: `dist.c:4720`
                    // `erts_resume_processes(get_suspended_on_de(dep))`.
                    self.kernel.table.resume_dist_port(dist_port.inner());
                }
            }
        }
    }

    fn forward_dist_event_to_current_owner(&self, event: &DistEvent) -> bool {
        let Some(target) = event.target_pid() else {
            return false;
        };
        if self.kernel.table.get(target.inner()).is_some() {
            return false;
        }
        let Some(home) = self.kernel.table.inbox_owner(target.inner()) else {
            return false;
        };
        if self.kernel.table.scheduler_home() == Some(home) {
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

    /// Deliver async socket (A7) and port messages into owner mailboxes, then
    /// wake any parked owners.
    ///
    /// This is the scheduler-side half of two reader-task -> mpsc -> mailbox
    /// pumps that were previously unwired:
    ///
    /// - **Sockets** (A7): `setopts({active, _})` arms a tokio reader task that
    ///   pushes `SocketMessage`s onto a channel held by
    ///   `dreamvm_resources::socket_delivery`. `socket_delivery::drain` applies
    ///   the active-mode state machine (once / N / true) and returns the
    ///   deliveries; each becomes `{tcp|ssl, Socket, Data}` /
    ///   `{tcp|ssl_closed, Socket}` / `{tcp|ssl_error, Socket, Reason}`, with a
    ///   trailing `{tcp|ssl_passive, Socket}` when active:N reaches zero.
    /// - **Ports**: `PortTable::drain_port_messages` was implemented but never
    ///   called, so even port stdout never reached a mailbox. It is wired here
    ///   alongside sockets. Each `PortMessage` becomes `{Port, {data, Data}}` /
    ///   `{Port, eof}` / `{Port, {exit_status, N}}` / `{Port, closed}`.
    ///
    /// Delivery uses `ProcessTable::send`, which appends to the mailbox without
    /// changing process status; the scheduler is the sole authority on the
    /// Waiting -> Runnable transition, so a parked owner is explicitly woken
    /// here (the A4 park/unpark contract). An owner that has already exited is
    /// simply skipped -- the message is dropped, matching OTP, where a message
    /// to a dead pid is silently discarded.
    ///
    /// OTP message shapes: sockets -- `erts/emulator/drivers/common/inet_drv.c`
    /// (`tcp_message`/`tcp_closed_message`/`tcp_error_message`/
    /// `packet_passive_message`); ports -- `erts/emulator/beam/io.c`
    /// `deliver_read_message`.
    pub(crate) fn deliver_async_io_messages(&mut self) {
        // Multi-scheduler correctness: the socket-delivery registry and the
        // inet_async inbox are per-VM (shared across the N scheduler threads),
        // but every socket-owning / accept-awaiting process lives in exactly
        // one scheduler's table. Both drains are destructive, so a scheduler
        // that consumed a delivery for a process it does not own would drop the
        // message (owner absent from its local table) and the data would be
        // lost forever -- the connection hangs and never reaches the app.
        //
        // Each scheduler therefore takes only the deliveries whose owner is
        // actually present in its own table, leaving the rest queued for the
        // owning scheduler's next slot. We filter on `ProcessTable::contains`
        // (actual residency) rather than `home_is_local` (the pid.id() % N
        // resolver) because BEAM `spawn` placement is LOCAL at R6: a process is
        // created on the scheduler running the spawning code, which need not be
        // the home the modulo resolver names. Residency is the authoritative
        // truth; the resolver is only a routing hint that can disagree with it
        // for a locally-spawned child. At N=1 every local-node pid resides in
        // the single table, so the filter keeps everything -- byte-identical to
        // the pre-multi-scheduler drain.
        //
        // The table borrow lives only for the duration of each `drain_where`
        // call (it returns an owned Vec), so the loop bodies below are free to
        // re-borrow `self` mutably for mailbox delivery.

        // --- Sockets (A7) ---
        let table = &self.kernel.table;
        let socket_deliveries = self
            .env
            .socket_delivery_registry
            .drain_where(|owner| table.contains(owner.inner()));
        for delivery in socket_deliveries {
            let owner: ErlPid = delivery.owner.clone().into_inner();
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
            if self.kernel.table.get(&owner).is_none() {
                continue;
            }
            // #47: build the active-delivery term on the OWNER's young `Region`
            // so a `{mode, list}` charlist (a `FramedList` frame or a `Datagram`
            // list datagram, both consed inside `message_term`) is GC-reclaimable
            // instead of off-slot immortal `Box`-RAII. The owner is not running
            // (we hold its table), so the bump is race-free; cleared right after
            // the build. `deliver_to_mailbox` -> `copy_message_home` then re-homes
            // the message into the same region -- a bounded, reclaimable
            // transient, exactly as the trap-resume path does.
            #[cfg(feature = "unsafe-arena")]
            #[allow(unsafe_code)]
            let arena_guard = self.kernel.table.get_mut(&owner).map(|process| {
                // SAFETY: the parked owner remains table-owned through this
                // message build and the guard drops before delivery can exit it.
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

        // --- inet_async completions (task #90: prim_inet:async_accept/2) ---
        //
        // Each `InetAsyncCompletion` carries a fully-formed
        // `{inet_async, ListenSocket, Ref, Result}` term and the destination
        // pid. Deliver it the same way as active-mode socket messages: push
        // into the mailbox and wake a parked owner. Dead-pid delivery is
        // silently skipped (same policy as sockets and ports).
        //
        // OTP shape: `inet_drv.c` `async_reply` ->
        // `{inet_async, ListenSocket, Ref, {ok, AcceptedSocket} | {error, Reason}}`.
        let table = &self.kernel.table;
        let completions = self
            .env
            .inet_async_inbox
            .drain_where(|to| table.contains(to.inner()));
        for completion in completions {
            let owner: ErlPid = completion.to.into_inner();
            if self.kernel.table.get(&owner).is_none() {
                continue; // owner exited before completion; drop silently
            }
            self.deliver_to_mailbox(&owner, completion.msg.into_term());
        }

        // --- Ports (fix: drain_port_messages was never called) ---
        if self.io.port_table.has_pending_messages() {
            let port_msgs = self.io.port_table.drain_port_messages();
            for (port, owner_pid, msg) in port_msgs {
                // Skip if the owner has already exited.
                if self.kernel.table.get(&owner_pid).is_none() {
                    // The port may still be lingering after a natural EOF whose
                    // owner has since died; drop its table entry so it does not
                    // leak. (`close_ports_for_owner` already ran on owner exit for
                    // ports that were still open then, but an EOF event can arrive
                    // a slot later.)
                    if matches!(msg, PortMessage::Exit) {
                        self.kernel.table.unregister_port(&port);
                        self.io.port_table.remove_port(port.id());
                    }
                    continue;
                }
                match msg {
                    // Natural child EOF without the `eof` option: the port
                    // terminates and the owner receives a port-exit *signal*, not a
                    // mailbox tuple. OTP: `erts_deliver_port_exit(prt,
                    // prt->common.id, am_normal, 0, 0)` (`io.c`).
                    PortMessage::Exit => {
                        self.deliver_port_exit_signal(
                            &port,
                            &owner_pid,
                            ExitReason::Normal,
                        );
                        // The terminated port leaves the table (OTP `terminate_port`).
                        self.kernel.table.unregister_port(&port);
                        self.io.port_table.remove_port(port.id());
                    }
                    other => {
                        let binary_mode = self
                            .io
                            .port_table
                            .get(port.id())
                            .map(|p| p.binary_mode)
                            .or_else(|| self.io.port_table.ram_file_binary_mode(port.id()))
                            .unwrap_or(false);
                        let port_term = Term::port(dreamvm_term::Port::new(port));
                        // #47/#53: build the port message term on the OWNER's
                        // young `Region` so a `{mode, list}` `{Port, {data,
                        // Charlist}}` (or a `ram_file` list reply) conses
                        // GC-reclaimable instead of off-slot immortal `Box`-RAII,
                        // mirroring the active-socket owner-region install above.
                        // The owner is parked (we hold its table), so the bump is
                        // race-free; cleared right after the build.
                        #[cfg(feature = "unsafe-arena")]
                        #[allow(unsafe_code)]
                        let arena_guard = self.kernel.table.get_mut(&owner_pid).map(|process| {
                            // SAFETY: the parked owner remains table-owned
                            // through this message build.
                            unsafe { process.heap.install_arena() }
                        });
                        let msg_term = self.port_message_term(&port_term, &other, binary_mode);
                        #[cfg(feature = "unsafe-arena")]
                        drop(arena_guard);
                        self.deliver_to_mailbox(&owner_pid, msg_term);
                    }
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
        for sig_name in self.kernel.table.take_pending_signal_arms() {
            dreamvm_bif_erlang::arm_signal_watcher(&sig_name, Arc::clone(&self.env.vm_registries));
        }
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
                        self.kernel.table.whereis_name(&server_name_idx)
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
                for sub in self.kernel.table.signal_subscribers_for(&event.signal_name) {
                    let msg = Term::tuple(vec![
                        self.intern_atom("notify"),
                        Term::atom_indexed(signal_atom_idx.clone()),
                    ]);
                    if !self.kernel.table.deliver_routed(&sub, msg) {
                        self.kernel.table.prune_signal_subscriber(&event.signal_name, &sub);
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
        if self.io.port_table.has_ip_tracers() {
            if dreamvm_bif_erlang::trace::has_pending_ip_traces() {
                let pending_ip_traces = dreamvm_bif_erlang::trace::drain_pending_ip_traces();
                for (port_id, term) in pending_ip_traces {
                    self.io.port_table.route_trace_to_ip_tracer(port_id, &term);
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
        // transient applier (`docs/design/native-callback-into-beam.md`). Spawn
        // the `enabled/3` stage here; its outcome (via the `ModuleTraceEnabled`
        // route) spawns the follow-on `trace/5` stage or honors `remove`.
        //
        // Gate on `has_module_tracers`: when no module tracer is registered,
        // the thread-local check is pure waste (~2% of ring's cycles).
        if dreamvm_bif_erlang::trace::has_module_tracers()
            && dreamvm_bif_erlang::trace::has_pending_module_traces()
        {
            for intent in dreamvm_bif_erlang::trace::drain_pending_module_traces() {
                self.spawn_module_trace_enabled(intent);
            }
        }
    }

    /// Resume processes whose blocking-I/O BIF trap (K1) has completed.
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
    pub(super) fn resume_completed_traps(&mut self) {
        let noop_waker = futures_util::task::noop_waker_ref();
        let mut noop_cx = std::task::Context::from_waker(noop_waker);

        for pid in self.kernel.table.pids_with_pending_traps() {
            // v0.8 D3: a FIBER's trap resumes through a dedicated branch -- it
            // re-polls its `FiberFuture` under the ambient channel, gated by
            // `fiber_park`, and applies its next park desire to `Process`
            // state. `is_fiber` is set only on fiber processes, so this one
            // flag read routes it and the plain I/O trap path below is
            // untouched (zero overhead on the non-fiber path).
            if matches!(self.kernel.table.get(&pid), Some(p) if p.flags.is_fiber) {
                // ADR 0033 invariant 1: a `FiberFuture` pins to the thread of its
                // FIRST poll. While this scheduler is deferring (it has been
                // driven, but is not yet on the OS thread it will die on -- the
                // daemon's boot phase), we must not take that first poll here: it
                // would pin the coroutine to a thread the scheduler is about to
                // leave. Leave the trap published and the process `TrapWaiting`;
                // the poll happens on the first slot after
                // `claim_fiber_home_thread`. An un-started coroutine has an empty
                // stack, so the intervening move is trivially safe.
                //
                // `pids_with_pending_traps` DRAINS the publication index, so the
                // deferral skip must RE-PUBLISH. This is distinct from a normal
                // parked fiber, whose mailbox or timer event republishes it:
                // deferral has intentionally prevented the body from recording
                // any park condition yet.
                if self.defer_fiber_polls {
                    if self
                        .kernel.table
                        .get(&pid)
                        .is_some_and(|p| p.pending_trap.is_some())
                    {
                        self.kernel.table.publish_pending_trap(&pid);
                    }
                    continue;
                }
                self.poll_fiber_trap(&pid);
                continue;
            }

            let Some(proc) = self.kernel.table.get_mut(&pid) else {
                continue;
            };

            // C4 (#47): install the RESUMING process's young `Region` as the
            // current arena for the poll. A trap future whose OUTER body builds
            // its result term during this poll -- the recv family via
            // `trap_io_build` -- then cons-allocates into THAT region
            // (GC-reclaimable) instead of the off-slot `Box`-RAII immortal form a
            // tokio-worker build strands (the leak). Cleared right after the
            // poll. The process is parked (`TrapWaiting`), so this scheduler
            // thread holds the only `&mut` to its `ProcessHeap` (`Send + !Sync`);
            // the bump is race-free, exactly as `copy_message_home` bumps a
            // parked receiver's region. `young_region_ptr` addresses the move-
            // stable `Region` struct (not a slab), so it stays valid across a
            // mid-poll slab growth. Read before borrowing `pending_trap`.
            #[cfg(feature = "unsafe-arena")]
            // SAFETY: the parked process remains exclusively table-owned
            // through this poll; the guard drops before lifecycle changes.
            let arena_guard = unsafe { proc.heap.install_arena() };

            let Some(fut) = proc.pending_trap.as_mut() else {
                continue;
            };
            // `TrapFuture = Pin<Box<dyn Future>>`. `as_mut()` gives
            // `Pin<&mut dyn Future>`, which implements `Future::poll`.
            let poll_result = fut.as_mut().poll(&mut noop_cx);
            #[cfg(feature = "unsafe-arena")]
            drop(arena_guard);
            match poll_result {
                std::task::Poll::Pending => {
                    self.kernel.table.publish_pending_trap(&pid);
                    continue;
                }
                std::task::Poll::Ready(outcome) => {
                    self.resolve_ready_trap(&pid, outcome);
                }
            }
        }
    }

    /// v0.8 D3: resume a FIBER's trap -- the fiber-aware branch of
    /// [`Self::resume_completed_traps`].
    ///
    /// A fiber IS a `Process` whose whole execution is one `FiberFuture` in
    /// `pending_trap`. Unlike an I/O trap it does not resolve off a side
    /// channel; the scheduler OWNS resolution here. Before resuming the
    /// coroutine we check whether the fiber's recorded [`FiberPark`] is
    /// satisfied ([`Self::resolve_fiber_wake`]); if not, we keep the trap
    /// published and return WITHOUT polling (the coroutine stays suspended at
    /// its yield -- resuming it every slot would hand it a stale payload). When
    /// it IS satisfied -- or on the first poll -- we install the ambient
    /// channel with the resolved [`Resume`], poll the future (running the
    /// body), and either apply its next park desire to `Process` state
    /// (`Pending`) or resolve the completed body through the shared trap tail
    /// (`Ready`), exactly as an I/O trap would.
    #[cfg_attr(feature = "unsafe-arena", allow(unsafe_code))]
    fn poll_fiber_trap(&mut self, pid: &ErlPid) {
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
        let (poll_result, desire) = {
            let Some(proc) = self.kernel.table.get_mut(pid) else {
                return;
            };
            // Same #47 arena discipline as the I/O trap path: a body that
            // builds its result term during THIS poll cons-allocates into the
            // resuming process's young region, not off-slot.
            #[cfg(feature = "unsafe-arena")]
            // SAFETY: the parked process remains exclusively table-owned
            // through this poll.
            let arena_guard = unsafe { proc.heap.install_arena() };
            let Some(fut) = proc.pending_trap.as_mut() else {
                return;
            };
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
            (poll_result, desire)
        };

        match poll_result {
            std::task::Poll::Pending => {
                let desire = desire.expect("a fiber that yields Pending must record a park desire");
                self.apply_fiber_desire(pid, desire);
                self.kernel.table.publish_pending_trap(pid);
            }
            std::task::Poll::Ready(outcome) => {
                // The body returned (a result term, or a caught panic -> the
                // {rust_panic, Msg} exit): `resolve_ready_trap` injects
                // `X[0]`/the exception, the ip is the synthetic `Return`, and
                // the process exits through the existing normal/abnormal paths.
                self.resolve_ready_trap(pid, outcome);
            }
        }
    }

    /// Resolve whether a parked fiber's wake condition is satisfied: `Some`
    /// with the [`Resume`] payload to hand the coroutine, or `None` to keep it
    /// parked (its mailbox or timer event republishes it later). On the FIRST
    /// poll (no `fiber_park` yet) returns `Resume::Start`. `None` also covers a
    /// vanished process.
    #[cfg_attr(feature = "unsafe-arena", allow(unsafe_code))]
    fn resolve_fiber_wake(&mut self, pid: &ErlPid) -> Option<Resume> {
        let park = match self.kernel.table.get_mut(pid)?.take_fiber_park() {
            None => return Some(Resume::Start),
            Some(park) => park,
        };
        let now = dreamvm_timer::now_ms();
        match park {
            FiberPark::Sleep { deadline_ms } => {
                let proc = self.kernel.table.get_mut(pid)?;
                if now >= deadline_ms {
                    Some(Resume::TimerFired)
                } else {
                    proc.set_fiber_park(FiberPark::Sleep { deadline_ms });
                    None
                }
            }
            FiberPark::RecvAny { deadline_ms } => {
                // BEAM plain receive-any: take the HEAD of the queue (any
                // shape), delivering the BARE term. A5's ref-scan cannot
                // express this (ADR 0033, the D3 mailbox adjudication).
                match dreamvm_rust_process::take_native_message(&mut self.kernel.table, pid) {
                    Some(term) => {
                        self.kernel.table.clear_fiber_wake(pid);
                        if let Some(proc) = self.kernel.table.get_mut(pid) {
                            proc.trap_wants_mailbox = false;
                        }
                        Some(Resume::Message(term))
                    }
                    None => {
                        if deadline_ms.is_some_and(|d| now >= d) {
                            self.kernel.table.clear_fiber_wake(pid);
                            if let Some(proc) = self.kernel.table.get_mut(pid) {
                                proc.trap_wants_mailbox = false;
                            }
                            Some(Resume::TimedOut)
                        } else {
                            self.kernel.table
                                .get_mut(pid)?
                                .set_fiber_park(FiberPark::RecvAny { deadline_ms });
                            None
                        }
                    }
                }
            }
            FiberPark::RecvRefs => {
                // Reuse the A5 machinery: the scan state lives on
                // `mailbox_await`. The `{ok, Msg}` A5 resolution wrap is
                // unwrapped here so the fiber's `recv_refs` verb delivers the
                // bare reply its contract names.
                let proc = self.kernel.table.get_mut(pid)?;
                #[cfg(feature = "unsafe-arena")]
                // SAFETY: the parked process remains table-owned while its
                // mailbox-await state is resolved.
                let arena_guard = unsafe { proc.heap.install_arena() };
                let resolution = proc.resolve_mailbox_await();
                #[cfg(feature = "unsafe-arena")]
                drop(arena_guard);
                match resolution {
                    Some(MailboxAwaitResolution::Matched {
                        reply,
                        message,
                        token,
                        ..
                    }) => {
                        dreamvm_bif_erlang::seq_trace::apply_native_receive_semantics(
                            &mut self.kernel.table,
                            pid,
                            &message,
                            token,
                        );
                        Some(Resume::Message(unwrap_ok_reply(reply)))
                    }
                    Some(MailboxAwaitResolution::TimedOut { .. }) => Some(Resume::TimedOut),
                    // StillWaiting (state re-installed by resolve) or a
                    // self-healed empty state: re-park.
                    _ => {
                        proc.set_fiber_park(FiberPark::RecvRefs);
                        None
                    }
                }
            }
            FiberPark::GenCall { reply_ref, server } => {
                // Same selective reference wait as RecvRefs, but the matched
                // term is a gen_call reply or a monitor DOWN (the poller armed
                // the await on the single correlation ref at wire-out).
                // Interpret it into a typed call outcome rather than delivering
                // it bare.
                let resolution = {
                    let proc = self.kernel.table.get_mut(pid)?;
                    #[cfg(feature = "unsafe-arena")]
                    // SAFETY: the parked process remains table-owned while its
                    // mailbox-await state is resolved.
                    let arena_guard = unsafe { proc.heap.install_arena() };
                    let resolution = proc.resolve_mailbox_await();
                    #[cfg(feature = "unsafe-arena")]
                    drop(arena_guard);
                    resolution
                };
                match resolution {
                    Some(MailboxAwaitResolution::Matched {
                        reply,
                        message,
                        token,
                        ..
                    }) => {
                        dreamvm_bif_erlang::seq_trace::apply_native_receive_semantics(
                            &mut self.kernel.table,
                            pid,
                            &message,
                            token,
                        );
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
                        self.cleanup_fiber_gen_call_monitor(pid, &server, reply_ref, true, true);
                        Some(Resume::TimedOut)
                    }
                    // Still waiting: re-park unchanged.
                    _ => {
                        self.kernel.table
                            .get_mut(pid)?
                            .set_fiber_park(FiberPark::GenCall { reply_ref, server });
                        None
                    }
                }
            }
            FiberPark::ResolverPending { runner } => {
                self.kernel.table
                    .get_mut(pid)?
                    .set_fiber_park(FiberPark::ResolverPending { runner });
                None
            }
            FiberPark::EvalPending {
                runner,
                deadline_ms,
            } if now >= deadline_ms => {
                self.kernel.table.clear_fiber_wake(pid);
                if let Some(runner) = runner {
                    self.io.apply_result_routes.remove(&runner);
                    self.terminate_process_immediately(&runner, ExitReason::Kill);
                }
                Some(Resume::EvalTimedOut)
            }
            FiberPark::EvalPending {
                runner,
                deadline_ms,
            } => {
                self.kernel.table.get_mut(pid)?.set_fiber_park(FiberPark::EvalPending {
                    runner,
                    deadline_ms,
                });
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
                FiberDeliver::TimerAccess(remaining) => Resume::TimerAccess(remaining),
                FiberDeliver::NodeSnapshot(nodes) => Resume::NodeSnapshot(nodes),
                FiberDeliver::EvalReturn(term) => Resume::EvalReturn(term.into_term()),
                FiberDeliver::EvalRaised {
                    class,
                    reason,
                    stacktrace,
                } => Resume::EvalRaised {
                    class,
                    reason: reason.into_term(),
                    stacktrace: stacktrace.into_term(),
                },
                FiberDeliver::EvalTimedOut => Resume::EvalTimedOut,
                FiberDeliver::SelfPid(pid) => Resume::SelfPid(DreamPid::new(pid)),
                FiberDeliver::CallNoProc => Resume::CallFailed(Term::atom(
                    erly_symbols::Atom::from_utf8(b"noproc").expect("static ascii atom"),
                )),
                FiberDeliver::CallUnroutable => Resume::CallUnroutable,
            }),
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
                    self.kernel.table.clear_fiber_wake(pid);
                    return Some(build_multi_call_done(
                        servers,
                        replies,
                        server_down,
                        unroutable,
                        timed_out,
                    ));
                }
                // Drain the next matched reply / DOWN off the shared await.
                let resolution = {
                    let proc = self.kernel.table.get_mut(pid)?;
                    #[cfg(feature = "unsafe-arena")]
                    // SAFETY: the parked process remains table-owned while its
                    // mailbox-await state is resolved.
                    let arena_guard = unsafe { proc.heap.install_arena() };
                    let resolution = proc.resolve_mailbox_await();
                    #[cfg(feature = "unsafe-arena")]
                    drop(arena_guard);
                    resolution
                };
                let mut consumed_match = false;
                if let Some(MailboxAwaitResolution::Matched {
                    reply,
                    message,
                    token,
                    ..
                }) = resolution
                {
                    consumed_match = true;
                    dreamvm_bif_erlang::seq_trace::apply_native_receive_semantics(
                        &mut self.kernel.table,
                        pid,
                        &message,
                        token,
                    );
                    if let Some((mref, matched)) = split_gen_call_match(&unwrap_ok_reply(reply))
                        && let Some(pos) = pending.iter().position(|(_, r, _)| r == &mref)
                    {
                        let (index, mref, server) = pending.remove(pos);
                        match matched {
                            // A DOWN already consumed the monitor.
                            MultiMatch::Down(reason) => server_down.push((
                                index,
                                dreamvm_term::OffHeapTerm::detach(&reason),
                            )),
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
                    self.kernel.table.clear_fiber_wake(pid);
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
                    let refs = pending
                        .iter()
                        .map(|(_, r, _)| DreamRef::new(r.clone()))
                        .collect();
                    self.install_fiber_ref_await(pid, refs);
                    self.kernel.table
                        .get_mut(pid)?
                        .set_fiber_park(FiberPark::MultiCall {
                            servers,
                            pending,
                            replies,
                            server_down,
                            unroutable,
                            timed_out,
                            deadline_abs,
                        });
                    // More than one reply may already be queued. A consumed
                    // match changes the watched-ref set, so schedule one
                    // immediate rescan before going event-idle. If no queued
                    // message matches the smaller set, that rescan leaves the
                    // trap unpublished until the next arrival or deadline.
                    if consumed_match {
                        self.kernel.table.publish_pending_trap(pid);
                    }
                    None
                }
            }
        }
    }

    /// Apply the park [`Desire`] a fiber body just yielded to `Process` state:
    /// record the matching [`FiberPark`], and for `MailboxRefs` install the A5
    /// `mailbox_await` state (arming its deadline timer) it resolves through.
    fn apply_fiber_desire(&mut self, pid: &ErlPid, desire: Desire) {
        let now = dreamvm_timer::now_ms();
        match desire {
            Desire::SleepMs(ms) => {
                let deadline_ms = now.saturating_add(ms);
                let _ = self.kernel.table.arm_fiber_wake(pid, deadline_ms);
                if let Some(proc) = self.kernel.table.get_mut(pid) {
                    proc.set_fiber_park(FiberPark::Sleep { deadline_ms });
                }
            }
            Desire::MailboxAny { deadline_ms } => {
                let deadline = deadline_ms.map(|ms| now.saturating_add(ms));
                if let Some(deadline) = deadline {
                    let _ = self.kernel.table.arm_fiber_wake(pid, deadline);
                }
                if let Some(proc) = self.kernel.table.get_mut(pid) {
                    proc.trap_wants_mailbox = true;
                    proc.set_fiber_park(FiberPark::RecvAny {
                        deadline_ms: deadline,
                    });
                }
            }
            Desire::MailboxRefs { refs, deadline_ms } => {
                // Arm the deadline timer (borrows the table) before the state
                // write. On fire, `expire_timers` sets the state's `timed_out`
                // flag, which `resolve_mailbox_await` reads on the next poll.
                let deadline = deadline_ms.map(|ms| now + ms);
                let timeout_ref = deadline.and_then(|d| self.kernel.table.arm_await_timeout(pid, d));
                if let Some(proc) = self.kernel.table.get_mut(pid) {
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
                }
            }
            Desire::SelfPid => {
                if let Some(proc) = self.kernel.table.get_mut(pid) {
                    proc.set_fiber_park(FiberPark::Deliver(FiberDeliver::SelfPid(pid.clone())));
                }
            }
            Desire::ArmPgMask => {
                // Arm the PG kernel-mask bit so this fiber's later
                // `{Ref, join|leave, Group, Pids}` sends classify as PgJoin/PgLeave
                // (the same `arm_kernel` C7's `monitor_nodes`/`trap_signal` use).
                if let Some(proc) = self.kernel.table.get_mut(pid) {
                    proc.flags.arm_kernel(dreamvm_process::KernelMask::PG);
                    proc.set_fiber_park(FiberPark::Deliver(FiberDeliver::EffectDone));
                }
            }
            Desire::MonitorNodes => {
                if let Some(proc) = self.kernel.table.get_mut(pid) {
                    proc.flags.monitor_nodes_subscribe(
                        dreamvm_process::MonitorNodesOpts::NATIVE_FULL,
                    );
                    proc.flags.arm_kernel(dreamvm_process::KernelMask::NODES);
                }
                let nodes = dreamvm_bif_erlang::lifecycle::connected_node_names()
                    .iter()
                    .filter_map(|name| erly_symbols::NodeName::parse(name).ok())
                    .collect();
                if let Some(proc) = self.kernel.table.get_mut(pid) {
                    proc.set_fiber_park(FiberPark::Deliver(FiberDeliver::NodeSnapshot(nodes)));
                }
            }
            Desire::Eval {
                module,
                function,
                args,
                deadline_ms,
            } => {
                let deadline_ms = now.saturating_add(deadline_ms);
                let _ = self.kernel.table.arm_fiber_wake(pid, deadline_ms);
                if let Some(process) = self.kernel.table.get_mut(pid) {
                    process.set_fiber_park(FiberPark::EvalPending {
                        runner: None,
                        deadline_ms,
                    });
                } else {
                    return;
                }
                let runner = self.spawn_apply_trampoline(
                    module,
                    function,
                    args.into_iter().map(|arg| arg.into_term()).collect(),
                    crate::io::ApplyResultRoute::FiberEval { fiber: pid.clone() },
                );
                if let Some(runner) = runner
                    && let Some(process) = self.kernel.table.get_mut(pid)
                    && matches!(process.fiber_park(), Some(FiberPark::EvalPending { .. }))
                {
                    process.set_fiber_park(FiberPark::EvalPending {
                        runner: Some(runner),
                        deadline_ms,
                    });
                }
            }
            Desire::Send { dest, msg } => {
                // Use the ordinary process send primitive so local routing,
                // remote distribution, wakeups, and seq-trace token handling
                // stay identical to a BEAM process executing `!`.
                self.emit_native_send_trace(pid, dest.clone(), msg.clone());
                let _ = self.kernel.table.deliver_send(pid, &dest, &msg, true);
                if let Some(proc) = self.kernel.table.get_mut(pid) {
                    proc.set_fiber_park(FiberPark::Deliver(FiberDeliver::EffectDone));
                }
            }
            Desire::ResolveSend { module, name, msg } => {
                self.start_fiber_resolver(
                    pid,
                    module,
                    name,
                    crate::io::FiberResolvedOperation::Send { msg },
                );
            }
            Desire::Link { target } => {
                let outcome = match self.apply_process_link(pid, &target) {
                    Ok(ProcessEffectOutcome::Done) => FiberDeliver::EffectDone,
                    Err(ProcessEffectError::NoProcess) => FiberDeliver::EffectNoProcess,
                    Err(ProcessEffectError::RemoteUnsupported) => {
                        FiberDeliver::EffectRemoteUnsupported
                    }
                    other => unreachable!("fiber link returned {other:?}"),
                };
                if let Some(proc) = self.kernel.table.get_mut(pid) {
                    proc.set_fiber_park(FiberPark::Deliver(outcome));
                }
            }
            Desire::Unlink { target } => {
                let outcome = match self.apply_process_unlink(pid, &target) {
                    Ok(ProcessEffectOutcome::Done) => FiberDeliver::EffectDone,
                    Err(ProcessEffectError::RemoteUnsupported) => {
                        FiberDeliver::EffectRemoteUnsupported
                    }
                    other => unreachable!("fiber unlink returned {other:?}"),
                };
                if let Some(proc) = self.kernel.table.get_mut(pid) {
                    proc.set_fiber_park(FiberPark::Deliver(outcome));
                }
            }
            Desire::Monitor { target, ref_ } => {
                let outcome = match self.apply_process_monitor(pid, &target, ref_) {
                    Ok(ProcessEffectOutcome::Done) => FiberDeliver::EffectDone,
                    Err(ProcessEffectError::RemoteUnsupported) => {
                        FiberDeliver::EffectRemoteUnsupported
                    }
                    other => unreachable!("fiber monitor returned {other:?}"),
                };
                if let Some(proc) = self.kernel.table.get_mut(pid) {
                    proc.set_fiber_park(FiberPark::Deliver(outcome));
                }
            }
            Desire::Demonitor { ref_ } => {
                let active = self.apply_process_demonitor(pid, ref_);
                if let Some(proc) = self.kernel.table.get_mut(pid) {
                    proc.set_fiber_park(FiberPark::Deliver(FiberDeliver::Demonitored(active)));
                }
            }
            Desire::ArmTimer {
                ref_,
                dest,
                delay_ms,
                msg,
                wrapped,
            } => {
                self.kernel.table
                    .arm_native_timer_with_ref(ref_, &dest, delay_ms, msg, wrapped)
                    .expect("fiber validated its local timer destination");
                if let Some(proc) = self.kernel.table.get_mut(pid) {
                    proc.set_fiber_park(FiberPark::Deliver(FiberDeliver::EffectDone));
                }
            }
            Desire::AccessTimer { ref_, cancel } => {
                let remaining = self.kernel.table.access_native_timer(&ref_, cancel);
                if let Some(proc) = self.kernel.table.get_mut(pid) {
                    proc.set_fiber_park(FiberPark::Deliver(FiberDeliver::TimerAccess(remaining)));
                }
            }
            Desire::GenCall {
                server,
                req,
                deadline_ms,
            } => self.apply_fiber_gen_call(pid, server, req, deadline_ms),
            Desire::ResolveGenCall {
                module,
                name,
                req,
                deadline_ms,
            } => {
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
            } => self.apply_fiber_multi_call(pid, servers, req, deadline_ms),
        }
    }

    /// Run a `global` or `via` destination's `whereis_name/1` callback in a
    /// transient BEAM process. The fiber's trap becomes event-idle until the
    /// apply-result route continues the retained send or call.
    fn start_fiber_resolver(
        &mut self,
        fiber: &ErlPid,
        module: erly_symbols::Atom,
        name: dreamvm_term::OffHeapTerm,
        operation: crate::io::FiberResolvedOperation,
    ) {
        if let Some(process) = self.kernel.table.get_mut(fiber) {
            process.set_fiber_park(FiberPark::ResolverPending { runner: None });
        } else {
            return;
        }
        let argument = name.as_term().clone();
        let runner = self.spawn_apply_trampoline(
            module,
            erly_symbols::Atom::known("whereis_name"),
            vec![argument],
            crate::io::ApplyResultRoute::FiberResolver(Box::new(
                crate::io::FiberResolverPayload {
                    fiber: fiber.clone(),
                    operation,
                },
            )),
        );
        if let Some(runner) = runner
            && let Some(process) = self.kernel.table.get_mut(fiber)
            && matches!(
                process.fiber_park(),
                Some(FiberPark::ResolverPending { .. })
            )
        {
            process.set_fiber_park(FiberPark::ResolverPending {
                runner: Some(runner),
            });
        }
    }

    /// Emit the ordinary sender-side `erlang:trace/3` event for a send that
    /// originates outside the bytecode interpreter.
    ///
    /// Fiber and host-process effects still act on behalf of a real process.
    /// Reading that process's trace state here keeps their sends observable at
    /// the same pre-delivery point as the interpreter's `send` opcode.
    fn emit_native_send_trace(&mut self, sender: &ErlPid, to: Term, msg: Term) {
        use dreamvm_bif_erlang::trace::{emit_send_event, process_trace_pair};
        use dreamvm_trace::flags::TRACE_SEND;

        let (flags, tracer) = process_trace_pair(&self.kernel.table, sender);
        if flags & TRACE_SEND != 0
            && let Some(tracer) = tracer
        {
            emit_send_event(&mut self.kernel.table, sender, &tracer, msg, to);
        }
    }

    /// The gen_call wire-out for a fiber `call` or `multi_call`, implemented
    /// against the `ProcessTable` as
    /// `dreamvm_messaging::gen_call_send` would against an `Env` (the poller has
    /// no `Env`, but it holds `&mut Scheduler`): mint the correlation ref,
    /// monitor `server_pid`, and send OTP's local-infinity plain-ref
    /// `{'$gen_call', {caller, Mref}, Req}` envelope. Remote destinations use
    /// the same distribution monitor/send queues as BEAM `monitor/2` and `!`.
    /// Returns the correlation ref (the reply tag / `DOWN` ref), or `None` if a
    /// local server is not monitorable (nothing to await).
    fn wire_out_gen_call(
        &mut self,
        caller: &ErlPid,
        server: &FiberCallTarget,
        req: Term,
    ) -> Option<ErlRef> {
        let counter = dreamvm_term::next_ref_counter();
        let (lo, hi) = dreamvm_term::ref_counter_words(counter);
        let node = self.kernel.table.local_node().clone();
        let mref = ErlRef::new(node, 0, &[lo, hi, 0]).expect("fresh monitor ref: valid words");
        let remote = !self.kernel.table.is_local_node(server.node());
        match server {
            FiberCallTarget::Pid(server_pid) if remote => {
                let caller_proc = self.kernel.table.get_mut(caller)?;
                caller_proc
                    .rare_mut()
                    .monitors_out
                    .insert(mref.clone(), server_pid.clone());
                self.kernel.table.pending_dist_monitors.push(PendingDistMonitor {
                    target_node: server_pid.node().as_str().to_owned(),
                    watcher: caller.clone(),
                    target: server_pid.clone(),
                    ref_: mref.clone(),
                    watched_name: None,
                });
                dreamvm_bif_erlang::lifecycle::enqueue_auto_connect(server_pid.node().as_str());
            }
            FiberCallTarget::Pid(server_pid) => {
                self.kernel.table.monitor(caller, server_pid, mref.clone())?;
            }
            FiberCallTarget::RemoteName { name, node } => {
                dreamvm_bif_erlang::process::setup_remote_name_monitor(
                    &mut self.kernel.table,
                    caller,
                    name,
                    node,
                    &mref,
                )
                .ok()?;
            }
        }
        // {'$gen_call', {self(), Mref}, Req}
        let from = Term::tuple2(
            Term::pid(DreamPid::new(caller.clone())),
            Term::reference(DreamRef::new(mref.clone())),
        );
        let gen_call = Term::atom(erly_symbols::Atom::known("$gen_call"));
        let envelope = Term::tuple3(gen_call, from, req);
        match server {
            FiberCallTarget::Pid(server_pid) if remote => {
                let target = Term::pid(DreamPid::new(server_pid.clone()));
                let _ = self.kernel.table.deliver_send(caller, &target, &envelope, true);
            }
            FiberCallTarget::Pid(server_pid) => {
                self.kernel.table.send(server_pid, envelope);
            }
            FiberCallTarget::RemoteName { name, node } => {
                let target = Term::tuple2(
                    Term::atom_indexed(name.clone()),
                    Term::atom_indexed(node.clone()),
                );
                let _ = self.kernel.table.deliver_send(caller, &target, &envelope, true);
            }
        }
        Some(mref)
    }

    /// Tear down one fiber call monitor. A live remote monitor needs an
    /// outbound `DEMONITOR_P`; a matched remote `DOWN` is already one-shot and
    /// only needs observer-side cleanup. Local calls stay on the ordinary table
    /// demonitor path.
    fn cleanup_fiber_gen_call_monitor(
        &mut self,
        caller: &ErlPid,
        server: &FiberCallTarget,
        mref: ErlRef,
        flush: bool,
        notify_remote: bool,
    ) {
        let remote = !self.kernel.table.is_local_node(server.node());
        let cancelled_before_flush = remote
            && self
                .kernel.table
                .cancel_pending_dist_gen_call(caller, server, &mref);
        if notify_remote && remote && !cancelled_before_flush {
            self.kernel.table
                .pending_dist_demonitors
                .push(PendingDistDemonitor {
                    target_node: server.node().as_str().to_owned(),
                    watcher: caller.clone(),
                    target: server.monitor_pid(),
                    ref_: mref.clone(),
                    watched_name: server.watched_name().cloned(),
                });
        }
        self.kernel.table
            .demonitor(caller, &server.monitor_pid(), &MonitorRef(mref), flush);
    }

    /// Install the `mailbox_await` scan for `pid` watching exactly `refs` (no
    /// wheel timeout -- the fiber deadline arms are checked per poll in
    /// [`Self::resolve_fiber_wake`], mirroring the `RecvAny` deadline).
    fn install_fiber_ref_await(&mut self, pid: &ErlPid, refs: Vec<DreamRef>) {
        if let Some(proc) = self.kernel.table.get_mut(pid) {
            let removals_snapshot = proc.inbox.removals();
            proc.mailbox_await = Some(Box::new(MailboxAwaitState {
                spec: MailboxAwait::new(refs, None),
                watermark: 0,
                removals_snapshot,
                timed_out: false,
                timeout_ref: None,
            }));
            proc.trap_wants_mailbox = true;
        }
    }

    /// The single-server `call` wire-out + park (see [`Self::wire_out_gen_call`]).
    /// A server that cannot be monitored parks [`FiberDeliver::CallNoProc`]
    /// (resumes `CallFailed(noproc)`), never a hang. The reply / `DOWN` / deadline
    /// resolve through [`Self::resolve_fiber_wake`]'s `GenCall` arm.
    fn apply_fiber_gen_call(
        &mut self,
        pid: &ErlPid,
        server: Term,
        req: Term,
        deadline_ms: Option<u64>,
    ) {
        let park = |table: &mut dreamvm_process::ProcessTable, deliver| {
            if let Some(proc) = table.get_mut(pid) {
                proc.set_fiber_park(FiberPark::Deliver(deliver));
            }
        };
        let server = match self.resolve_fiber_dest(&server) {
            Ok(server) => server,
            Err(deliver) => {
                park(&mut self.kernel.table, deliver);
                return;
            }
        };
        let Some(mref) = self.wire_out_gen_call(pid, &server, req) else {
            let failure = match server {
                FiberCallTarget::RemoteName { .. } => FiberDeliver::CallUnroutable,
                FiberCallTarget::Pid(_) => FiberDeliver::CallNoProc,
            };
            park(&mut self.kernel.table, failure);
            return;
        };
        // Arm the deadline and selective reference wait, then park.
        let now = dreamvm_timer::now_ms();
        let deadline = deadline_ms.map(|ms| now + ms);
        let timeout_ref = deadline.and_then(|d| self.kernel.table.arm_await_timeout(pid, d));
        if let Some(proc) = self.kernel.table.get_mut(pid) {
            let removals_snapshot = proc.inbox.removals();
            proc.mailbox_await = Some(Box::new(MailboxAwaitState {
                spec: MailboxAwait::new(vec![DreamRef::new(mref.clone())], deadline_ms),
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
        }
    }

    /// The `multi_call` scatter: one gen_call wire-out per server, all watched
    /// by a single selective reference wait and gathered across polls by
    /// [`Self::resolve_fiber_wake`]'s `MultiCall` arm under one shared deadline.
    /// Servers that cannot be monitored fail up front.
    fn apply_fiber_multi_call(
        &mut self,
        pid: &ErlPid,
        servers: Vec<Term>,
        req: Term,
        deadline_ms: Option<u64>,
    ) {
        let mut input_servers = Vec::with_capacity(servers.len());
        let mut pending: Vec<(usize, ErlRef, ErlPid)> = Vec::with_capacity(servers.len());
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
                None if self.kernel.table.is_local_node(server_pid.node()) => {
                    let reason = Term::atom(
                        erly_symbols::Atom::from_utf8(b"noproc").expect("static ascii atom"),
                    );
                    server_down.push((index, dreamvm_term::OffHeapTerm::detach(&reason)));
                }
                None => unroutable.push(index),
            }
        }
        let deadline_abs = deadline_ms.map(|ms| dreamvm_timer::now_ms().saturating_add(ms));
        let refs: Vec<DreamRef> = pending
            .iter()
            .map(|(_, r, _)| DreamRef::new(r.clone()))
            .collect();
        if !refs.is_empty() {
            self.install_fiber_ref_await(pid, refs);
        }
        if !pending.is_empty()
            && let Some(deadline) = deadline_abs
        {
            let _ = self.kernel.table.arm_fiber_wake(pid, deadline);
        }
        if let Some(proc) = self.kernel.table.get_mut(pid) {
            proc.set_fiber_park(FiberPark::MultiCall {
                servers: input_servers,
                pending,
                replies: Vec::new(),
                server_down,
                unroutable,
                timed_out: Vec::new(),
                deadline_abs,
            });
        }
    }

    /// Resolve a fiber call destination without losing remote registered names.
    fn resolve_fiber_dest(&self, dest: &Term) -> Result<FiberCallTarget, FiberDeliver> {
        match dest.view() {
            ReprView::Pid(p) => Ok(FiberCallTarget::Pid(p.inner().clone())),
            ReprView::Atom(a) => {
                let idx = AtomIndex::pack(a.atom().clone(), 0, 0);
                match self.kernel.table.whereis_name(&idx) {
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
                if !self.kernel.table.is_local_node(node.atom()) {
                    return Ok(FiberCallTarget::RemoteName {
                        name: name.clone(),
                        node: node.clone(),
                    });
                }
                match self.kernel.table.whereis_name(name) {
                    Some(RegName::Pid(pid)) => Ok(FiberCallTarget::Pid(pid)),
                    _ => Err(FiberDeliver::CallNoProc),
                }
            }
            _ => Err(FiberDeliver::CallNoProc),
        }
    }

    /// Shared trap-resolution tail: consume a COMPLETED trap poll for `pid`,
    /// clearing the trap, homing the result (or detaching the exception), and
    /// re-enqueuing the process.
    ///
    /// Two callers, one discipline (A2): [`Self::resume_completed_traps`] (the
    /// per-slot poll) and [`Self::interrupt_trap_with_exit_signal`] (the
    /// exit-interrupt poll-once, which delivers an already-completed op's REAL
    /// outcome instead of clobbering it with `{error, closed}`).
    #[cfg_attr(feature = "unsafe-arena", allow(unsafe_code))]
    fn resolve_ready_trap(&mut self, pid: &ErlPid, outcome: Result<Term, Exception>) {
        let extra_reductions = dreamvm_error::extra_reductions::take_extra_reductions();
        if extra_reductions != 0 {
            let scaled = extra_reductions
                .saturating_mul(LatencyPolicy::COST_MULTIPLIER_NUMERATOR)
                .checked_div(LatencyPolicy::COST_MULTIPLIER_DENOMINATOR)
                .unwrap_or(0) as u64;
            self.env.vm_registries.runtime_metrics.add_reductions(scaled);
            if let Some(process) = self.kernel.table.get_mut(pid) {
                process.reductions = process.reductions.saturating_add(scaled);
            }
        }
        let Some(proc) = self.kernel.table.get_mut(pid) else {
            return;
        };
        proc.pending_trap = None;
        proc.status = ProcessStatus::Runnable;
        match outcome {
            Ok(result) => {
                // Home the trap result into the RESUMING process's young
                // `Region` (GC-reclaimable), NOT `off_heap` (immortal
                // `Box`-RAII the Cheney GC never reclaims -- the #47 leak: a
                // `{mode, list}` recv strands its whole payload per call). A
                // recv result already built in-region during the poll is
                // re-homed here into the SAME region; the transient copy is
                // GC-reclaimable, so it stays leak-free (collapsing the second
                // copy is the #37 perf refinement, not a correctness matter).
                // A cross-process trap reply (`io:get_line` charlist,
                // `process_info` list) built in the OWNER's region is deep-
                // copied here into the resuming process's region -- the same
                // no-dangling-pointer discipline `copy_message_home` follows.
                // Under flip-OFF `copy_into` is `clone`, so the default build
                // is byte-identical. `young_region_ptr` addresses the
                // move-stable `Region` struct, so re-reading it here (after
                // the caller's poll) returns the same region the poll built
                // into -- the process is parked, no GC ran in between.
                #[cfg(feature = "unsafe-arena")]
                // SAFETY: the copied result is installed in x0 of this same
                // parked process before it can run or collect. The intervening
                // socket-mode check cannot schedule a collection, and the
                // register bank is part of this heap's GC root set.
                let mut dest = unsafe { proc.heap.young_arena() };
                #[cfg(not(feature = "unsafe-arena"))]
                let mut dest = dreamvm_term::Arena::off_heap();
                let result = result.copy_into(&mut dest);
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
                if let Some(task) = self.pool.get_task_mut(pid) {
                    task.interp.x_regs[0] = result;
                }
                self.sync_task_priority(pid);
                tracing::trace!(
                    target: "dreamvm_sched::trap_resume",
                    "pending_trap_wake_ok",
                );
            }
            Err(exc) => {
                // Detach the exception's terms off-heap (as for the Ok arm).
                // `detach_from_arena` is `unsafe-arena`-gated (a no-op-shaped
                // deep copy otherwise), so the detach is feature-gated; the
                // flip-OFF build keeps the exception as-is (byte-identical).
                #[cfg(feature = "unsafe-arena")]
                let exc = {
                    let mut exc = exc;
                    exc.detach_from_arena();
                    exc
                };
                if let Some(task) = self.pool.get_task_mut(pid) {
                    task.interp.exception = Some(exc);
                }
                self.sync_task_priority(pid);
                tracing::trace!(
                    target: "dreamvm_sched::trap_resume",
                    "pending_trap_wake_err",
                );
            }
        }
        self.pool.wake(pid.clone());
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
    /// The poll-once is the A2 exit-interrupt narrowing (ADR 0030): an op that
    /// already COMPLETED delivers its real result/exception through the shared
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
    /// caller-visible deviation from OTP, stated under "Exit signals while trapped" in
    /// `docs/design/native-boundary-substrate.md`: OTP
    /// either delivers the real result later (dirty NIFs, yielding BIFs) or
    /// never interrupts the blocking op at all (message-driven I/O like
    /// `prim_inet` accept, where a survivor's `{'EXIT',..}` sits unmatched in
    /// the mailbox while accept keeps blocking). DREAM chooses promptness: a
    /// supervisor `exit(Pid, shutdown)` must reach a process blocked in
    /// `gen_tcp:accept infinity`. Excluded from the differential suites.
    ///
    /// Either way the process re-enters its loop, hits its next `receive`, and
    /// drains the exit signal there -- where the up-to-date `trap_exit` flag
    /// decides terminate-vs-message (A.15). `Term::tuple`/`Term::atom` build
    /// heap-independent `Box`-RAII terms, so the abandon result is safe to hand
    /// to the resuming process under the C4 flip without an arena copy.
    #[cfg_attr(feature = "unsafe-arena", allow(unsafe_code))]
    pub(crate) fn interrupt_trap_with_exit_signal(&mut self, pid: &ErlPid) {
        // OTP's `erts_code_purger` owns hard-purge progress independently of
        // the process that made the request. DREAM retains that progress on the
        // trapped caller, so an exit must not cancel its trap and drop unsent
        // victim batches. Leave the signal queued and keep polling the purge;
        // the interpreter drains it immediately after the completion barrier,
        // before any post-purge BEAM instruction can run.
        let hard_purge_in_flight = self.kernel.table.get(pid).is_some_and(|process| {
            process
                .rare_opt()
                .and_then(|rare| rare.pending_purge_scan.as_ref())
                .is_some_and(|scan| scan.is_hard)
        });
        if hard_purge_in_flight {
            self.kernel.table.publish_pending_trap(pid);
            return;
        }

        // BEAM-COMPAT (the non-negotiable axis): a FATAL signal -- a direct
        // `exit(Pid, kill)` (unconditional, untrappable) or an abnormal exit to
        // a non-trapping process -- terminates the target with NO further user
        // code. It must NOT take the poll-once-and-resume path below: resuming
        // hands the abandoned trap's `{error, closed}` back as the BIF's RETURN
        // VALUE, and the process then runs its CONTINUATION (the code after the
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
            .kernel.table
            .get(pid)
            .is_some_and(|p| p.has_pending_fatal_exit())
        {
            // Drop the parked op: the process is dying and a result has no one
            // left to receive it. Do NOT resume it -- resuming would re-enter
            // the interpreter AFTER the trapping call and run the continuation.
            if let Some(proc) = self.kernel.table.get_mut(pid) {
                proc.pending_trap = None;
                proc.mailbox_await = None;
                proc.trap_wants_mailbox = false;
            }
            // Apply the fatal exit HERE, from the signal itself, so no bytecode
            // can execute between the signal and the death. Non-fatal signals
            // queued ahead of it are consumed in order (they are inert for a
            // dying process: a `normal` exit to a non-trapping owner, a monitor
            // bookkeeping op); the FIRST fatal one terminates.
            let trap_exit = self
                .kernel.table
                .get(pid)
                .map(|p| p.flags.trap_exit)
                .unwrap_or(false);
            while let Some(signal) = self.kernel.table.get_mut(pid).and_then(|p| p.next_signal()) {
                if let dreamvm_process::Signal::Exit {
                    reason,
                    link_exit,
                    normal_kills,
                    ..
                } = signal
                {
                    let fatal = match &reason {
                        dreamvm_process::ExitReason::Normal => normal_kills && !trap_exit,
                        dreamvm_process::ExitReason::Abnormal(_) => !trap_exit,
                        dreamvm_process::ExitReason::Kill => !link_exit || !trap_exit,
                    };
                    if fatal {
                        // `kill` becomes the observable reason `killed` for
                        // links/monitors, exactly as OTP does.
                        let applied = match reason {
                            dreamvm_process::ExitReason::Kill => {
                                dreamvm_process::ExitReason::Abnormal(Term::atom(
                                    erly_symbols::Atom::from_utf8(b"killed").expect("static atom"),
                                ))
                            }
                            other => other,
                        };
                        tracing::trace!(
                            target: "dreamvm_sched::trap_resume",
                            "fatal_exit_killed_trap_parked_process_without_resuming",
                        );
                        self.terminate_process_immediately(pid, applied);
                        return;
                    }
                }
            }
            // Unreachable in practice (`has_pending_fatal_exit` just said one is
            // queued), but if the queue changed under us, fall through to the
            // ordinary resume path rather than stranding the process.
        }

        // A fiber has no interpreter loop to turn a trapped exit signal into an
        // `{'EXIT', ...}` mailbox message. Fold its native signals first, then
        // resume through the ordinary fiber poller so the per-poll channel is
        // installed and the waiting receive gets the lifecycle delivery.
        if self
            .kernel.table
            .get(pid)
            .is_some_and(|process| process.flags.is_fiber)
        {
            self.drain_native_process_signals(pid);
            if self.defer_fiber_polls {
                if self
                    .kernel.table
                    .get(pid)
                    .is_some_and(|process| process.pending_trap.is_some())
                {
                    self.kernel.table.publish_pending_trap(pid);
                }
                return;
            }
            self.poll_fiber_trap(pid);
            return;
        }

        let noop_waker = futures_util::task::noop_waker_ref();
        let mut noop_cx = std::task::Context::from_waker(noop_waker);

        // v0.8 A5: a mailbox-awaiting process (`TrapWaiting` + `mailbox_await`,
        // no `pending_trap`) interrupted by an exit signal. Poll-once analog of
        // the trap path: scan the inbox ONCE -- a queued match delivers
        // `{ok, Msg}` (and a concurrently-fired deadline delivers `timeout`);
        // an unresolved await is abandoned with `X[0] = interrupted` (the
        // documented A5-internal cancellation shape). Either way the process
        // resumes, hits its next receive, and drains the exit signal there.
        // Keeps A2's per-class reasoning: a resolvable await delivers its real
        // result; only an unresolved one is abandoned for signal promptness.
        let mailbox_resolution = {
            let Some(proc) = self.kernel.table.get_mut(pid) else {
                return;
            };
            if proc.mailbox_await.is_some() {
                #[cfg(feature = "unsafe-arena")]
                // SAFETY: the parked process remains table-owned while its
                // mailbox-await state is resolved.
                let arena_guard = unsafe { proc.heap.install_arena() };
                let resolution = proc.resolve_mailbox_await();
                #[cfg(feature = "unsafe-arena")]
                drop(arena_guard);
                resolution
            } else {
                None
            }
        };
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
                    dreamvm_bif_erlang::seq_trace::apply_native_receive_semantics(
                        &mut self.kernel.table,
                        pid,
                        &message,
                        token,
                    );
                    dreamvm_bif_erlang::process::cleanup_mailbox_await(pid, &spec, &mut self.kernel.table);
                    spec.finish(
                        dreamvm_error::MailboxAwaitEvent::Message(message),
                        reply,
                    )
                }
                dreamvm_process::MailboxAwaitResolution::TimedOut { reply, spec } => {
                    dreamvm_bif_erlang::process::cleanup_mailbox_await(pid, &spec, &mut self.kernel.table);
                    spec.finish(dreamvm_error::MailboxAwaitEvent::TimedOut, reply)
                }
                // StillWaiting (or a self-healed empty state): force-abandon.
                // `resolve_mailbox_await` left the state installed on
                // StillWaiting, so clear it here.
                dreamvm_process::MailboxAwaitResolution::StillWaiting => {
                    let spec = self.kernel.table.get_mut(pid).and_then(|proc| {
                        let state = proc.mailbox_await.take();
                        proc.trap_wants_mailbox = false;
                        state.map(|state| state.spec)
                    });
                    let interrupted = atom(b"interrupted");
                    if let Some(spec) = spec {
                        dreamvm_bif_erlang::process::cleanup_mailbox_await(
                            pid,
                            &spec,
                            &mut self.kernel.table,
                        );
                        spec.finish(
                            dreamvm_error::MailboxAwaitEvent::Interrupted,
                            interrupted,
                        )
                    } else {
                        Ok(interrupted)
                    }
                }
            };
            if let Some(proc) = self.kernel.table.get_mut(pid) {
                proc.status = ProcessStatus::Runnable;
            }
            result
        });
        if let Some(result) = mailbox_result {
            if let Some(task) = self.pool.get_task_mut(pid) {
                match result {
                    Ok(result) => task.interp.x_regs[0] = result,
                    Err(exception) => task.interp.exception = Some(exception),
                }
            }
            self.sync_task_priority(pid);
            tracing::trace!(
                target: "dreamvm_sched::trap_resume",
                "mailbox_await_interrupted_by_exit_signal",
            );
            self.pool.wake(pid.clone());
            return;
        }

        let Some(proc) = self.kernel.table.get_mut(pid) else {
            return;
        };
        // Poll once under the same arena discipline as
        // `resume_completed_traps` (#47): a completed future's outer body
        // builds its result term during THIS poll, so it must cons-allocate
        // into the resuming process's young region, not off-slot.
        #[cfg(feature = "unsafe-arena")]
        // SAFETY: the parked process remains exclusively table-owned through
        // this poll; the guard drops before lifecycle changes.
        let arena_guard = unsafe { proc.heap.install_arena() };
        let poll_result = if let Some(fut) = proc.pending_trap.as_mut() {
            fut.as_mut().poll(&mut noop_cx)
        } else {
            // No trap installed (a `TrapWaiting` park owned by the apply_fun
            // seam): nothing to poll; take the abandon arm below, which
            // resumes the process exactly as before A2.
            std::task::Poll::Pending
        };
        #[cfg(feature = "unsafe-arena")]
        drop(arena_guard);

        if let std::task::Poll::Ready(outcome) = poll_result {
            tracing::trace!(
                target: "dreamvm_sched::trap_resume",
                "trap_exit_interrupt_delivers_completed_result",
            );
            self.resolve_ready_trap(pid, outcome);
            return;
        }

        // Still pending: abandon the op and resume with `{error, closed}`.
        let Some(proc) = self.kernel.table.get_mut(pid) else {
            return;
        };
        proc.pending_trap = None;
        proc.status = ProcessStatus::Runnable;

        let atom =
            |s: &[u8]| Term::atom(erly_symbols::Atom::from_utf8(s).expect("static atom fits"));
        let result = Term::tuple(vec![atom(b"error"), atom(b"closed")]);
        if let Some(task) = self.pool.get_task_mut(pid) {
            task.interp.x_regs[0] = result;
        }
        self.sync_task_priority(pid);
        tracing::trace!(
            target: "dreamvm_sched::trap_resume",
            "trap_interrupted_by_exit_signal",
        );
        self.pool.wake(pid.clone());
    }

    /// Append `msg` to `pid`'s mailbox (if it is live) and wake it when parked.
    ///
    /// A no-op if `pid` is not in the table (already exited): OTP silently drops
    /// a message sent to a dead process.
    pub(super) fn deliver_to_mailbox(&mut self, pid: &ErlPid, msg: Term) {
        if !self.kernel.table.send(pid, msg) {
            return; // dead/unknown target: message dropped (OTP semantics).
        }
        // Wake a parked owner: Waiting -> Runnable + re-enqueue (A4 contract).
        if self
            .kernel.table
            .get(pid)
            .map(|p| p.wake_eligible())
            .unwrap_or(false)
        {
            if let Some(proc) = self.kernel.table.get_mut(pid) {
                proc.status = ProcessStatus::Runnable;
            }
            self.sync_task_priority(pid);
            self.pool.wake(pid.clone());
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
    ///   here for faithfulness to the general port-exit contract, e.g. a future
    ///   `driver_failure_atom` path.)
    pub(crate) fn deliver_port_exit_signal(
        &mut self,
        port: &erly_symbols::Port,
        owner_pid: &ErlPid,
        reason: ExitReason,
    ) {
        let trapping = self
            .kernel.table
            .get(owner_pid)
            .map(|p| p.flags.trap_exit)
            .unwrap_or(false);

        if trapping {
            let exit_atom = self.intern_atom("EXIT");
            let port_term = Term::port(dreamvm_term::Port::new(port.clone()));
            let reason_term = reason.into_term(&self.env.atom_table);
            let msg = Term::tuple(vec![exit_atom, port_term, reason_term]);
            self.deliver_to_mailbox(owner_pid, msg);
        } else if !reason.is_normal() {
            // Non-trapping owner, abnormal reason: the owner dies with it.
            self.terminate_process_immediately(owner_pid, reason);
        }
        // Non-trapping owner + `normal`: silently consumed (owner survives).
    }

    /// Drain spawn intents from the `ProcessTable` and create `Task<P>`s.
    ///
    /// Walks all processes in `Runnable` state that have a `spawn_intent`
    /// field set. For each such process, creates a `Task<P>` with the
    /// resolved entry IP and enqueues it at Normal priority.
    ///
    /// Called after each `run_one` slot and on `Drained` to ensure no orphaned
    /// spawn intents remain.
    pub(super) fn drain_spawn_intents(&mut self) {
        // Published candidates with pending spawn intents. The index is
        // mutation-driven, so the empty slot path does not scan every process.
        let pids_with_intents: Vec<ErlPid> = self.kernel.table.pids_with_spawn_intents();

        // Multi-scheduler M3: the children this drain freshly enqueues onto the
        // local run queue. After the drain, a child whose pid-id home resolves to
        // a sibling is re-homed there (spawn-placement re-homing) -- collected here
        // so the re-home pass runs after every child has its `Task` installed.
        // Empty (and the re-home pass inert) at N=1.
        let mut freshly_spawned: Vec<ErlPid> = Vec::new();

        for pid in pids_with_intents {
            if self.pool.has_task(&pid) {
                if self
                    .kernel.table
                    .get(&pid)
                    .is_some_and(|proc| proc.spawn_intent.is_some())
                {
                    self.kernel.table.publish_spawn_intent(&pid);
                }
                continue;
            }

            // Take the intent, clearing it from the process.
            let intent = match self.kernel.table.take_spawn_intent(&pid) {
                Some(intent) => intent,
                None => continue,
            };

            match intent {
                dreamvm_process::SpawnIntent::Mfa {
                    module: intent_module,
                    function: intent_function,
                    args: intent_args,
                } => {
                    // The shared module table is authoritative. Same-slot loads
                    // enter it before this drain. A task-local lookup remains as
                    // a fallback for low-level schedulers whose callers supplied
                    // a module directly without registering it; that lookup must
                    // match the requested module name.
                    let arity = intent_args.len() as u32;

                    // Spawn-target IS a native BIF (e.g. `spawn(erlang, node, [])`
                    // or `erpc:multicall`'s `spawn_request(N, erlang, node, [])`).
                    // OTP runs the child through `spawn_init({M,F,A})` ->
                    // `apply(M, F, A)`, which dispatches the BIF and the process
                    // exits `normal` with the (discarded) result -- NOT the
                    // preloaded `M.beam` body, which for a C-BIF declaration is
                    // just `erlang:nif_error(undefined)`. DREAM resolves the
                    // bytecode entry below and would jump straight into that
                    // `nif_error` stub (exiting `{undefined, ...}`), because the
                    // BIF intercept normally fires at the `call_ext` *call site*
                    // and the spawn-intent path jumps *into* the body. So
                    // intercept a registered BIF here, mirroring the
                    // `op_call_ext` precedence (native BIF wins over the autoloaded
                    // stub). Immediate results terminate the child. Async traps,
                    // CPU continuations, and mailbox awaits become ordinary
                    // process-owned state and resume across slots. Higher-order
                    // callbacks remain a documented residual because the
                    // scheduler-level shortcut has no interpreter callback frame.
                    // The module/function are
                    // gated on the BIF tables, so a user `M:F/A` that shares a
                    // BIF's name is never mis-dispatched (it is not registered).
                    let mut yielding_spawn_bif = None;
                    let mut trapping_spawn_bif = None;
                    let mut awaiting_spawn_bif = None;
                    if let Some(outcome) = self.dispatch_spawn_target_bif(
                        &pid,
                        &intent_module,
                        &intent_function,
                        &intent_args,
                    ) {
                        match outcome {
                            SpawnTargetBifDispatch::Complete(reason) => {
                                self.terminate_process_immediately(&pid, reason);
                                continue;
                            }
                            SpawnTargetBifDispatch::Yielding(continuation) => {
                                yielding_spawn_bif = Some(continuation);
                            }
                            SpawnTargetBifDispatch::Trapping(future) => {
                                trapping_spawn_bif = Some(future);
                            }
                            SpawnTargetBifDispatch::Awaiting(spec) => {
                                awaiting_spawn_bif = Some(spec);
                            }
                        }
                    }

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
                    if self.env.boot_mode.get() != dreamvm_config::BootMode::Embedded
                        && !self.env.modules.read().unwrap().contains(&intent_module)
                    {
                        let _ = self.ensure_module_loaded(&intent_module);
                    }
                    // Read lock: held only for the Arc::clone, released before
                    // any subsequent module-registry access (Chunk 5 snapshot
                    // discipline).
                    let module_arc_opt = self
                        .env
                        .modules
                        .read()
                        .unwrap()
                        .get(&intent_module)
                        .map(Arc::clone);
                    let native_continuation = yielding_spawn_bif.is_some()
                        || trapping_spawn_bif.is_some()
                        || awaiting_spawn_bif.is_some();
                    let module: Arc<DreamModule> = if let Some(module) = module_arc_opt {
                        module
                    } else if let Some(module) = self.pool.module_named(&intent_module) {
                        Arc::clone(module)
                    } else if native_continuation {
                        // A native continuation needs a Task code anchor even
                        // though it never enters bytecode. Use DREAM's synthetic
                        // trampoline module rather than attributing it to an
                        // arbitrary application task.
                        crate::fiber::installed_fiber_module(self)
                    } else {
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
                    };

                    // Resolve the entry IP by function name + arity.
                    let entry_ip = if native_continuation {
                        // A native continuation resumes in the slot-entry
                        // prelude and either parks, yields again, or terminates
                        // the child. It never enters the native module's
                        // nif_error stub; zero is only a bookkeeping anchor for
                        // trace/module ownership while the continuation lives.
                        Some(0)
                    } else {
                        module
                            .functions
                            .iter()
                            .find(|f| f.name == intent_function && f.arity == arity)
                            .and_then(|f| module.label_offsets.get(&f.entry).copied())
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
                            // Verified live against OTP 29.0.1: `spawn_monitor`,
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

                    // Build the pid term from the process table.
                    let pid_term = match self.kernel.table.get(&pid) {
                        Some(p) => p.pid.clone(),
                        None => continue,
                    };

                    // Build the ProcessImpl for the spawned process.
                    let mut interp = ProcessImpl::<LatencyPolicy>::new(pid_term.clone());
                    interp.set_args(&intent_args);
                    interp.ip = entry_ip;
                    if let Some(continuation) = yielding_spawn_bif {
                        interp.yielding_bif = Some(continuation);
                    }
                    if awaiting_spawn_bif.is_some() {
                        interp.mailbox_await_parked = true;
                    }
                    if interp.yielding_bif.is_some()
                        || trapping_spawn_bif.is_some()
                        || awaiting_spawn_bif.is_some()
                    {
                        // spawn(M,F,A) discards the BIF value and exits normal
                        // once the continuation completes. An exception clears
                        // this one-shot in the ordinary slot-entry unwind path.
                        interp.terminate_on_resume = true;
                    }

                    // Clone the MFA atoms for initial_call BEFORE moving into Task.
                    let initial_call_mfa = (intent_module.clone(), intent_function.clone(), arity);

                    // Determine the effective priority for this child.
                    // OTP: `erl_create_process` uses the spawn-opts priority
                    // when `SPO_USE_ARGS` is set, otherwise `PRIORITY_NORMAL`.
                    // The process table carries `proc.flags.priority` (set by
                    // `spawn_opt` / `process_flag` before this drain runs).
                    let proc_priority = self
                        .kernel.table
                        .get(&pid)
                        .map(|p| crate::queue::Priority::from_process_priority(p.flags.priority))
                        .unwrap_or(Priority::Normal);

                    // Build the Task and enqueue at the process's priority.
                    // Arc::clone is a cheap refcount bump; all processes running
                    // the same module share one instruction stream.
                    let task = Task::new(
                        pid_term,
                        interp,
                        Arc::clone(&module),
                        proc_priority,
                    );

                    if let Some(proc) = self.kernel.table.get_mut(&pid) {
                        proc.status = ProcessStatus::Runnable;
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
                        if proc.initial_call.is_none() {
                            proc.initial_call = Some(initial_call_mfa);
                        }
                    }
                    // Enqueue at the FRONT of the priority sub-queue so the
                    // child runs before any process that was already runnable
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
                    if let Some(future) = trapping_spawn_bif {
                        self.pool.insert_parked(&pid, task);
                        self.kernel.table.install_pending_trap(&pid, future);
                    } else {
                        self.pool.enqueue_front(pid.clone(), task, proc_priority);
                    }
                    if let Some(spec) = awaiting_spawn_bif {
                        let deadline = spec.deadline_ms.map(|ms| dreamvm_timer::now_ms() + ms);
                        let timeout_ref =
                            deadline.and_then(|at| self.kernel.table.arm_await_timeout(&pid, at));
                        if let Some(proc) = self.kernel.table.get_mut(&pid) {
                            let removals_snapshot = proc.inbox.removals();
                            proc.mailbox_await = Some(Box::new(MailboxAwaitState {
                                spec,
                                watermark: 0,
                                removals_snapshot,
                                timed_out: false,
                                timeout_ref,
                            }));
                            proc.trap_wants_mailbox = true;
                        }
                    }
                    // M3: this child is now a candidate for spawn-placement
                    // re-homing (re-homed below iff its pid-id home is a sibling).
                    freshly_spawned.push(pid);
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
                    let inner = dreamvm_term::Term::tuple(vec![closure, dreamvm_term::Term::nil()]);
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
                    // Verified live against OTP 29.0.1.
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
                    let inner = dreamvm_term::Term::tuple(vec![badfun_atom, tuple]);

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

        // Multi-scheduler R6: make routing agree with where a child ACTUALLY
        // lives. A BEAM `spawn` creates its child on THIS scheduler (the one
        // running the spawning code -- "spawn placement is local at R6"), but
        // the pure `pid.id() % N` resolver names a possibly-different home. That
        // disagreement silently drops every cross-scheduler signal aimed at a
        // locally-spawned child: the sender routes by the resolver to the wrong
        // sibling, whose table does not contain the child, so the signal (a
        // message, a monitor DOWN, a gen_server reply) is dropped -- the
        // multi-scheduler inbound-IO stall (ADR 0014). The Phoenix/ThousandIsland
        // serving chain spawns its acceptor and per-connection handler processes
        // this way, so the request never completes.
        //
        // Publish each freshly-spawned child's REAL home (this scheduler's home
        // index) into the shared override directory, so the wrapped resolver
        // (`override.get(pid).unwrap_or(pure)`) routes every scheduler's signals
        // to where the child resides. The entry is scrubbed on the child's exit
        // (`exit_policy.rs`), keeping the directory bounded. This is the
        // residency-truth analogue of OTP's per-process scheduler binding: a
        // process stays put unless explicitly migrated, and every scheduler
        // resolves its owner correctly.
        //
        // Distribution across cores: multi-scheduler M6 spawn-placement balancing.
        // A BEAM `spawn` creates its child on THIS scheduler; static placement
        // (the M3 default) keeps it here, which piles every per-connection handler
        // of an accept-on-one-scheduler serving workload onto the acceptor's
        // scheduler while the other N-1 sit idle (DREAM does not scale with cores
        // on the Phoenix/ThousandIsland saturation workload). OTP balances at the
        // SAME point: `select_enqueue_run_queue` calls `erts_check_emigration_need`
        // on every enqueue (incl. a fresh process's first), emigrating an unbound
        // process toward a less-loaded run queue (`erl_process.c:6660`). M6 applies
        // that emigrate-at-first-enqueue to DREAM.
        //
        // An ordinary freshly-spawned bytecode child has run zero instructions,
        // so the record move carries no scheduler-bound execution state. A native
        // BIF entry may already have installed a trap; `is_migratable` pins that
        // child here and the local override published below keeps routing coherent.
        // This makes M6 safe + load-spreading for workloads whose spawned
        // children inherit no I/O resource (the ring/spawn/compute trees). It is
        // NOT safe for the SERVING connection-handler, though: ThousandIsland
        // hands the accepted connection SOCKET to the handler it spawns, so that
        // "fresh" child DOES carry a socket resource bound to the acceptor's
        // scheduler -- re-homing it severs the socket and the connection stalls
        // (measured at `+S 32`). So
        // the serving daemon keeps M6 OFF (`daemon_cmd.rs`); enabling it is for
        // resource-free spawn workloads only, until the inherited socket resource
        // can migrate with the process (the sequenced R6 plan, ADR 0014 "After
        // R6"). This is the same async-I/O-migration hazard that keeps the daemon's
        // steal-on-idle trigger off, surfacing at spawn time.
        //
        // When placement is OFF (default / N=1 / the daemon) the child stays local,
        // and we
        // publish `child -> my_home` so the pure `pid.id() % N` resolver agrees
        // with where it actually lives (the M3 residency-coherence fix). When ON,
        // each fresh child is re-homed round-robin across the N schedulers; a child
        // routed to a sibling is packed + handed off here (its first slot runs on
        // the sibling), spreading the burst across cores. A child whose round-robin
        // target IS this scheduler stays put (the local override publish). Inert at
        // N=1 (no outbox -> `cross_sched_home` is `None`).
        if let Some(my_home) = self.kernel.table.cross_sched_home() {
            let n = self.scheduler_count() as usize;
            for child in std::mem::take(&mut freshly_spawned) {
                let target = if self.spawn_placement_enabled && n > 1 {
                    let t = (self.spawn_placement_cursor % n as u64) as usize;
                    self.spawn_placement_cursor = self.spawn_placement_cursor.wrapping_add(1);
                    t
                } else {
                    my_home
                };
                if target == my_home {
                    // Stays local: keep routing coherent with actual residency.
                    self.env.migration_override.set(child.clone(), my_home);
                } else {
                    // Re-home to a sibling. `pack_and_route_migration` packs the
                    // (pristine) records and routes the handoff; it declines + keeps
                    // local for an ineligible child (a system process is
                    // `!is_migratable`), restoring the run-queue token. A declined
                    // child is left with NO override entry, so the pure resolver
                    // would name `pid.id() % N` -- possibly wrong. Publish the local
                    // override FIRST so a decline leaves coherent routing; the
                    // successful handoff path overwrites it with the sibling home.
                    self.env.migration_override.set(child.clone(), my_home);
                    self.pack_and_route_migration(DreamPid::new(child), target);
                }
            }
        }

        // Wake observers of early-exit children. An MFA-not-found child (above)
        // and a `BadArityFun` child both crash on this drain via
        // `exit_process`, which enqueues the DOWN / EXIT signal into a
        // monitoring / linked parent and pushes that parent onto
        // `pending_wakeups` IFF it is parked (`Waiting`). The per-slot
        // `drain_table_signal_wakeups` already ran at the TOP of this `run_one`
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
        self.drain_table_signal_wakeups();
    }

    /// Build the OTP `undef` exit reason for an MFA-not-found spawn child:
    /// `{undef, [{M, F, Args, []}]}`.
    ///
    /// The child runs `erts_internal:spawn_init({M,F,A})` -> `apply(M, F, A)`;
    /// an absent `M:F/arity` raises `undef` whose single stacktrace frame is
    /// `{M, F, Args, []}` -- the actual argument list (not the arity) in the
    /// third slot and the location info `[]` in the fourth. Verified live
    /// against OTP 29.0.1 for `spawn_monitor`, `spawn(M,F,A)`, and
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

    /// Dispatch a spawn-target MFA that is a registered native BIF, returning
    /// its immediate exit reason or process-owned continuation. Returns `None`
    /// when `M:F/arity` is not a BIF so the caller resolves bytecode as usual.
    ///
    /// Mirrors OTP's `spawn_init({M,F,A}) -> apply(M, F, A)`: a process whose
    /// initial call is a BIF runs the BIF and exits (the return value is
    /// discarded). On success -> `Normal`; on a raised exception -> the
    /// OTP-faithful crash reason for the class. Async traps, CPU continuations,
    /// and mailbox awaits are retained on the child and driven through the same
    /// scheduler paths as an ordinary BIF call.
    ///
    /// The process-BIF table (`wants_process` BIFs like `erlang:node/0`,
    /// `erlang:self/0`) is checked first because those are the common spawn-as-BIF
    /// targets and need the `&mut ProcessTable`; then the plain BIF table for
    /// context-free BIFs. A user module export that merely shares a BIF name is
    /// never registered in either table, so it is left to the bytecode path.
    fn dispatch_spawn_target_bif(
        &mut self,
        pid: &ErlPid,
        module: &AtomIndex,
        function: &AtomIndex,
        args: &[Term],
    ) -> Option<SpawnTargetBifDispatch> {
        let mod_name = module.atom().as_str();
        let fun_name = function.atom().as_str();
        let arity = args.len() as u32;
        let caller = DreamPid::new(pid.clone());

        // Process-context BIF (needs &mut ProcessTable).
        if let Some(idx) = self
            .env
            .bifs
            .process_bif_table
            .lookup(mod_name, fun_name, arity)
        {
            let raw_cost = self
                .env
                .bifs
                .process_bif_table
                .cost(idx, args)
                .expect("resolved process BIF must have a reduction cost");
            self.charge_spawn_target_bif_reductions(pid, raw_cost);
            let result =
                self.env
                    .bifs
                    .process_bif_table
                    .dispatch(idx, &caller, args, &mut self.kernel.table);
            self.charge_spawn_target_bif_reductions(
                pid,
                dreamvm_error::extra_reductions::take_extra_reductions(),
            );
            return Some(match result {
                dreamvm_error::NativeOutcome::Trap(future) => {
                    SpawnTargetBifDispatch::Trapping(future)
                }
                dreamvm_error::NativeOutcome::Yielding(continuation) => {
                    SpawnTargetBifDispatch::Yielding(continuation)
                }
                dreamvm_error::NativeOutcome::AwaitMailbox(spec) => {
                    SpawnTargetBifDispatch::Awaiting(spec)
                }
                result => SpawnTargetBifDispatch::Complete(
                    self.spawn_target_bif_exit_reason(result),
                ),
            });
        }

        // Context-free BIF (no ProcessTable). Process-context BIFs reach the
        // plain table via sentinel indices (>= PROCESS_BIF_SENTINEL_BASE) and
        // panic if dispatched here; they were already handled by the process-BIF
        // arm above. `entry_view` returns `Some` only for a real dispatchable
        // inventory/ext entry (a sentinel's index is past the table), so it is
        // the public guard that keeps a sentinel out of `dispatch`.
        if let Some(bif_ref) = self.env.bifs.bif_table.lookup(mod_name, fun_name, arity)
            && self.env.bifs.bif_table.entry_view(bif_ref).is_some()
        {
            let raw_cost = self.env.bifs.bif_table.reduction_cost(bif_ref, args);
            self.charge_spawn_target_bif_reductions(pid, raw_cost);
            let result = self.env.bifs.bif_table.dispatch(bif_ref, args);
            self.charge_spawn_target_bif_reductions(
                pid,
                dreamvm_error::extra_reductions::take_extra_reductions(),
            );
            return Some(match result {
                dreamvm_error::NativeOutcome::Trap(future) => {
                    SpawnTargetBifDispatch::Trapping(future)
                }
                dreamvm_error::NativeOutcome::Yielding(continuation) => {
                    SpawnTargetBifDispatch::Yielding(continuation)
                }
                dreamvm_error::NativeOutcome::AwaitMailbox(spec) => {
                    SpawnTargetBifDispatch::Awaiting(spec)
                }
                result => SpawnTargetBifDispatch::Complete(
                    self.spawn_target_bif_exit_reason(result),
                ),
            });
        }

        None
    }

    fn charge_spawn_target_bif_reductions(&mut self, pid: &ErlPid, raw_cost: u32) {
        let scaled = raw_cost
            .saturating_mul(LatencyPolicy::COST_MULTIPLIER_NUMERATOR)
            .checked_div(LatencyPolicy::COST_MULTIPLIER_DENOMINATOR)
            .unwrap_or(0) as u64;
        if scaled == 0 {
            return;
        }
        if let Some(process) = self.kernel.table.get_mut(pid) {
            process.reductions = process.reductions.saturating_add(scaled);
        }
        self.env.vm_registries.runtime_metrics.add_reductions(scaled);
    }

    /// Map a synchronous spawn-target BIF result to the child's `ExitReason`.
    /// Success (any `Term`) -> `Normal` (the return is discarded, OTP-faithful).
    /// A raised exception -> the class-appropriate uncaught crash reason:
    /// `error:R` -> `{R, Stacktrace}`, `exit:R` -> `R`, `throw:V` ->
    /// `{nocatch, V}` (OTP `beam_common.c` exit-reason construction). The
    /// stacktrace is the BIF's (often empty here), matching what an immediately-
    /// crashing spawned BIF produces.
    fn spawn_target_bif_exit_reason(&self, result: dreamvm_error::NativeOutcome) -> ExitReason {
        use dreamvm_error::NativeOutcome;
        match result {
            // Immediate values return normally. Async, CPU-yielding, and
            // mailbox-await outcomes are intercepted before this helper.
            // Higher-order callbacks still lack the interpreter frame required
            // to resume through this scheduler-level shortcut.
            NativeOutcome::Return(_)
            | NativeOutcome::ApplyFunCall { .. } => ExitReason::Normal,
            NativeOutcome::Trap(_) | NativeOutcome::Yielding(_) | NativeOutcome::AwaitMailbox(_) => {
                unreachable!("spawn-target continuation must be classified before exit mapping")
            }
            NativeOutcome::Except(exc) => {
                let reason = match exc.class {
                    dreamvm_error::Class::Exit => exc.value,
                    dreamvm_error::Class::Throw => {
                        let nocatch = dreamvm_term::Term::atom_indexed(
                            self.env
                                .atom_table
                                .intern("nocatch")
                                .expect("atom table cap exceeded"),
                        );
                        dreamvm_term::Term::tuple(vec![nocatch, exc.value])
                    }
                    dreamvm_error::Class::Error => {
                        // {Reason, Stacktrace}; the BIF's stacktrace is usually
                        // empty for an immediate spawn-as-BIF crash.
                        dreamvm_term::Term::tuple(vec![exc.value, dreamvm_term::Term::nil()])
                    }
                };
                ExitReason::Abnormal(reason)
            }
        }
    }
}

/// Arm a freshly-connected socket's parked active-mode reader, if the trap
/// result is a `{ok, Socket}` whose `Socket` carries one.
///
/// A `gen_tcp:connect` socket defaults to `{active, true}` (OTP
/// `connect_options/2`), but the connect trap future runs on a tokio worker
/// thread with no installed socket-delivery registry, so it parks the desired
/// mode on the `SocketState` (`set_pending_active`) instead of arming. This runs
/// on the slot thread inside `resume_completed_traps` (where the per-VM registry
/// is installed) and hands the result term to
/// `dreamvm_bif_inet::arm_pending_connect_active`, which arms the reader iff a
/// mode was parked. Any other trap result (`{error, _}`, an accept/recv/send
/// result, a non-tuple) carries no parked mode, so this is a cheap no-op.
/// Unwrap the `{ok, Msg}` A5 resolution shape to the bare `Msg` (v0.8 D3).
///
/// `resolve_mailbox_await` always returns `Matched({ok, Msg})` (the A5-internal
/// shape a bytecode `receive` consumes); a fiber's `recv_refs` verb delivers
/// the reply itself, so the poll wrap unwraps it here. Anything not a 2-tuple
/// passes through unchanged (defensive -- resolve always builds `{ok, Msg}`).
fn unwrap_ok_reply(reply: Term) -> Term {
    match reply.view() {
        ReprView::Tuple(elems) if elems.len() == 2 => elems[1].clone(),
        _ => reply,
    }
}

/// Interpret a fiber `call`'s matched mailbox message (the A5 `{ok, _}` wrap
/// already stripped) into the typed resume the `call` verb decodes: a gen_call
/// reply `{Mref, Reply}` -> [`Resume::Message`] carrying the bare `Reply`; a
/// monitor `{'DOWN', Mref, process, Server, Reason}` -> [`Resume::CallFailed`]
/// carrying `Reason` (the server died mid-call). The correlation ref already
/// gated the match, so position -- not ref equality -- distinguishes the two.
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

fn is_gen_call_down(msg: &Term) -> bool {
    matches!(
        msg.view(),
        ReprView::Tuple(elems)
            if elems.len() == 5
                && matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "DOWN")
    )
}

/// A `multi_call` gather match: which correlation ref answered, and how.
enum MultiMatch {
    /// A gen_call reply `{Mref, Reply}` -- the bare `Reply` body.
    Reply(Term),
    /// A monitor `{'DOWN', Mref, ..}` -- the server died mid-call.
    Down(Term),
}

/// Split a `multi_call` gather match (the A5 `{ok, _}` wrap already stripped)
/// into its correlation ref + [`MultiMatch`], so the gather can route it to the
/// pending server. `None` for an unexpected shape (defensively ignored).
fn split_gen_call_match(msg: &Term) -> Option<(ErlRef, MultiMatch)> {
    let ReprView::Tuple(elems) = msg.view() else {
        return None;
    };
    // {'DOWN', Ref, process, Server, Reason} -- ref at element 1.
    if elems.len() == 5
        && matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "DOWN")
        && let ReprView::Ref(r) = elems[1].view()
    {
        return Some((
            r.inner().clone(),
            MultiMatch::Down(elems[4].clone()),
        ));
    }
    // {Mref, Reply} -- ref at element 0.
    if elems.len() == 2
        && let ReprView::Ref(r) = elems[0].view()
    {
        return Some((r.inner().clone(), MultiMatch::Reply(elems[1].clone())));
    }
    None
}

/// Build the `multi_call` completion resume: map the detached replies + failures
/// to their term-level pids (the replies stay [`dreamvm_term::OffHeapTerm`] so
/// their backing survives the resume hand-off into the verb).
fn build_multi_call_done(
    servers: Vec<ErlPid>,
    replies: Vec<(usize, dreamvm_term::OffHeapTerm)>,
    server_down: Vec<(usize, dreamvm_term::OffHeapTerm)>,
    unroutable: Vec<usize>,
    timed_out: Vec<usize>,
) -> Resume {
    use dreamvm_fiber::channel::MultiCallCompletion;

    let mut completions: Vec<Option<MultiCallCompletion>> =
        std::iter::repeat_with(|| None).take(servers.len()).collect();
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
                    DreamPid::new(pid),
                    completion.expect("every fiber multi-call slot must complete"),
                )
            })
            .collect(),
    }
}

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

#[cfg(test)]
mod migration_locality_tests {
    use std::collections::HashMap;

    use super::*;
    use crate::io::{
        ApplyResultRoute, FiberResolvedOperation, FiberResolverPayload, ModuleTracePayload,
    };

    fn pid(id: u32) -> ErlPid {
        ErlPid::new(Atom::known("nonode@nohost"), id, 0, 0)
    }

    fn reference(id: u32) -> ErlRef {
        ErlRef::new(Atom::known("nonode@nohost"), 0, &[id]).expect("valid test ref")
    }

    fn route_cases(tracee: &ErlPid) -> Vec<(&'static str, ApplyResultRoute)> {
        let (native_reply, _native_receiver) = tokio::sync::oneshot::channel();
        vec![
            (
                "device",
                ApplyResultRoute::Device {
                    device_pid: pid(20),
                    token: 1,
                },
            ),
            (
                "native",
                ApplyResultRoute::Native {
                    reply: native_reply,
                },
            ),
            (
                "fiber resolver",
                ApplyResultRoute::FiberResolver(Box::new(FiberResolverPayload {
                    fiber: pid(21),
                    operation: FiberResolvedOperation::Send {
                        msg: dreamvm_term::OffHeapTerm::detach(&Term::atom(Atom::known("hello"))),
                    },
                })),
            ),
            (
                "fiber eval",
                ApplyResultRoute::FiberEval { fiber: pid(22) },
            ),
            (
                "module tracer enabled",
                ApplyResultRoute::ModuleTraceEnabled(Box::new(ModuleTracePayload {
                    module: Atom::known("tracer"),
                    tracee: tracee.clone(),
                    state: erly_etf::Term::Nil,
                    tag: erly_etf::Term::Nil,
                    term: erly_etf::Term::Nil,
                    opts: erly_etf::Term::Nil,
                })),
            ),
            ("discard", ApplyResultRoute::Discard),
            (
                "eval alias",
                ApplyResultRoute::EvalAlias {
                    alias: reference(1),
                },
            ),
        ]
    }

    #[test]
    fn every_apply_result_route_pins_its_runner() {
        let tracee = pid(30);
        let unrelated = pid(31);

        for (index, (name, route)) in route_cases(&tracee).into_iter().enumerate() {
            let runner = pid(100 + index as u32);
            let routes = HashMap::from([(runner.clone(), route)]);
            assert!(
                apply_result_routes_pin_pid(&routes, &runner),
                "{name} runner must stay with its scheduler-local completion route"
            );
            assert!(
                !apply_result_routes_pin_pid(&routes, &unrelated),
                "{name} must not pin an unrelated process"
            );
        }
    }

    #[test]
    fn module_trace_enabled_route_also_pins_its_tracee() {
        let tracee = pid(40);
        let runner = pid(41);
        let (_, route) = route_cases(&tracee)
            .into_iter()
            .find(|(name, _)| *name == "module tracer enabled")
            .expect("module tracer route case");
        let routes = HashMap::from([(runner.clone(), route)]);

        assert!(apply_result_routes_pin_pid(&routes, &runner));
        assert!(apply_result_routes_pin_pid(&routes, &tracee));
        assert!(!apply_result_routes_pin_pid(&routes, &pid(42)));
    }
}
